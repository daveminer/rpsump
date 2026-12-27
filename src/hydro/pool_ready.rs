//! "Spa ready by 7 pm": starts early enough for the spa to be warm on time.
//!
//! Selects a pump speed if needed, switches to spa, turns the filter on, and
//! gives the thermostat its target. When spa mode ends, heating goes back to
//! how it was. A plan is lost on restart, just as heating starts disabled then.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use tokio::sync::Notify;

use crate::{
    hydro::{
        pool_controller::{
            control::{Controls, Equipment, Outcome, Step, TargetMode},
            state::{PoolMode, PoolState},
            PoolController,
        },
        pool_heat::HeatControl,
        pool_history::spa_heating_rate,
        pool_pump::PoolPump,
        thermostat::HeatRequest,
    },
    repository::Repo,
};

const CHECK_EVERY: Duration = Duration::from_secs(10);
const RETRY_EVERY: TimeDelta = TimeDelta::minutes(1);
const MAX_ATTEMPTS: u32 = 3;
const MAX_AHEAD: TimeDelta = TimeDelta::hours(48);

/// °F per hour, until there is history to learn from. On the slow side.
const DEFAULT_RATE_F: f32 = 10.0;
const PLAUSIBLE_RATE_F: std::ops::RangeInclusive<f32> = 2.0..=60.0;
const HISTORY: TimeDelta = TimeDelta::days(120);

/// Starting early costs less than a cold spa.
const SAFETY_FACTOR: f32 = 1.15;
/// For the valves, the flow to settle and the heater's restart delay.
const SETUP: TimeDelta = TimeDelta::minutes(10);
/// The controller ends spa mode after 6 hours; this leaves one to enjoy it.
const MAX_LEAD: TimeDelta = TimeDelta::hours(5);
/// Assumed when no temperature was ever seen.
const UNKNOWN_WATER_F: f32 = 55.0;
/// The thermostat lets the water drift this far below the target.
const READY_BELOW_TARGET_F: f32 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ReadyStep {
    Waiting,
    /// Switching to spa.
    Starting,
    Heating,
    Ready,
    Failed,
}

#[derive(Clone, Debug)]
struct Plan {
    id: u64,
    at: DateTime<Utc>,
    spa_f: f32,
    step: ReadyStep,
    attempts: u32,
    retry_at: Option<DateTime<Utc>>,
    error: Option<String>,
    /// Set once this plan has changed the thermostat.
    heat: Option<HeatChange>,
}

#[derive(Clone, Copy, Debug)]
struct HeatChange {
    before: HeatRequest,
    revision: u64,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadyStatus {
    pub at: DateTime<Utc>,
    pub spa_f: f32,
    pub step: ReadyStep,
    /// While waiting: when it will start, and when the spa should be warm.
    /// The latter is after `at` if there isn't enough time.
    pub starts_at: Option<DateTime<Utc>>,
    pub expected_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
}

#[derive(Default)]
struct Shared {
    plan: Option<Plan>,
    next_id: u64,
    rate_f: Option<f32>,
}

#[derive(Clone)]
pub struct ReadyBy {
    shared: Arc<Mutex<Shared>>,
    changed: Arc<Notify>,
    controller: PoolController,
    heat: HeatControl,
}

impl ReadyBy {
    pub fn new(controller: PoolController, heat: HeatControl) -> Self {
        Self {
            shared: Arc::default(),
            changed: Arc::default(),
            controller,
            heat,
        }
    }

    /// Replaces any earlier plan. The error is for the person asking.
    pub fn set(&self, at: DateTime<Utc>, spa_f: f32) -> Result<(), String> {
        let now = Utc::now();
        if at <= now || at - now > MAX_AHEAD {
            return Err("Choose a time in the next 48 hours.".into());
        }
        self.heat.validate(&HeatRequest {
            spa_f,
            ..self.heat.request()
        })?;

        self.cancel();
        let mut shared = self.lock();
        shared.next_id += 1;
        shared.plan = Some(Plan {
            id: shared.next_id,
            at,
            spa_f,
            step: ReadyStep::Waiting,
            attempts: 0,
            retry_at: None,
            error: None,
            heat: None,
        });
        drop(shared);

        self.changed.notify_one();
        Ok(())
    }

    /// Also stops the heating that the plan started. The pool stays in
    /// whichever mode it is in.
    pub fn cancel(&self) {
        let mut shared = self.lock();
        if let Some(plan) = shared.plan.take() {
            self.undo_heat(&plan);
        }
    }

    pub fn status(&self) -> Option<ReadyStatus> {
        let shared = self.lock();
        let plan = shared.plan.as_ref()?;
        let waiting = plan.step == ReadyStep::Waiting;
        let needed = heating_time(plan.spa_f, &self.controller.state(), shared.rate_f);
        let starts_at = start_time(plan.at, needed).max(Utc::now());

        Some(ReadyStatus {
            at: plan.at,
            spa_f: plan.spa_f,
            step: plan.step,
            starts_at: waiting.then_some(starts_at),
            expected_at: waiting.then_some(starts_at + needed),
            error: plan.error.clone(),
        })
    }

    /// Puts heating back as it was, unless a person has changed it since.
    fn undo_heat(&self, plan: &Plan) {
        if let Some(heat) = plan.heat {
            self.heat.set_if_unchanged(heat.before, heat.revision);
        }
    }

    /// Runs forever.
    pub async fn run(self, repo: Repo, controls: Controls, pump: PoolPump) {
        let mut plan_id = None;

        loop {
            // Learn from history once per plan.
            let current = self.lock().plan.as_ref().map(|plan| plan.id);
            if current != plan_id {
                plan_id = current;
                if current.is_some() {
                    self.learn_rate(repo).await;
                }
            }

            if let Some(id) = self.advance(Utc::now()) {
                let result = self.start(id, &controls, pump.clone()).await;
                self.started(id, result, Utc::now());
            }

            let _ = tokio::time::timeout(CHECK_EVERY, self.changed.notified()).await;
        }
    }

    async fn learn_rate(&self, repo: Repo) {
        let since = (Utc::now() - HISTORY).naive_utc();
        match repo.spa_heating_samples_since(since).await {
            Ok(samples) => {
                let rate = spa_heating_rate(&samples).filter(|r| PLAUSIBLE_RATE_F.contains(r));
                tracing::info!("The spa's heating rate, in °F per hour: {rate:?}");
                self.lock().rate_f = rate;
            }
            Err(e) => tracing::error!("Could not read the spa's heating history: {e}"),
        }
    }

    /// Moves the plan along. Returns its id when it is time to start it.
    fn advance(&self, now: DateTime<Utc>) -> Option<u64> {
        let state = self.controller.state();
        let mode = state
            .current_leds(self.controller.stale_after(), std::time::Instant::now())
            .and_then(|leds| leds.mode());

        let mut shared = self.lock();
        let rate = shared.rate_f;
        let plan = shared.plan.as_mut()?;

        match plan.step {
            ReadyStep::Waiting => {
                let needed = heating_time(plan.spa_f, &state, rate);
                if now < start_time(plan.at, needed) {
                    return None;
                }
                plan.step = ReadyStep::Starting;
                Some(plan.id)
            }
            ReadyStep::Starting => plan.retry_at.is_none_or(|at| now >= at).then_some(plan.id),
            ReadyStep::Heating | ReadyStep::Ready => {
                let changed_by_person = plan
                    .heat
                    .is_some_and(|heat| heat.revision != self.heat.revision());
                // Unknown isn't the same as over.
                let spa_ended = mode.is_some_and(|mode| mode != PoolMode::Spa);

                if spa_ended && now < plan.at && !changed_by_person {
                    self.undo_heat(plan);
                    fail(
                        plan,
                        "The pool left spa mode before the spa was due.".into(),
                    );
                } else if spa_ended || changed_by_person {
                    self.undo_heat(plan);
                    shared.plan = None;
                } else if let Some(water) = state.temperatures.spa {
                    if water.value >= plan.spa_f - READY_BELOW_TARGET_F {
                        plan.step = ReadyStep::Ready;
                    }
                }
                None
            }
            ReadyStep::Failed => None,
        }
    }

    async fn start(&self, id: u64, controls: &Controls, mut pump: PoolPump) -> Result<(), String> {
        let speeds = self.heat.heating_speeds();
        if !speeds.contains(&pump.speed().await) {
            let speed = *speeds
                .first()
                .ok_or("No pump speed is approved for heating.")?;
            tracing::info!("Selecting pump speed {speed:?} to heat the spa.");
            pump.on(speed).await.map_err(|e| e.to_string())?;
        }

        let outcome = controls
            .start_mode_change(TargetMode::Spa)
            .map_err(|e| e.to_string())?;
        if outcome == Outcome::Changed {
            while controls.is_changing_mode() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            let change = controls.mode_change();
            if let Some(change) = change.filter(|change| change.step == Step::Failed) {
                let error = change.error.map(|e| e.to_string());
                return Err(error.unwrap_or("The switch to spa failed.".into()));
            }
        }

        // It stays off after a switch if it was off before.
        controls
            .set(Equipment::Filter, true)
            .await
            .map_err(|e| e.to_string())?;

        // The plan may have been cancelled meanwhile.
        let mut shared = self.lock();
        if let Some(plan) = shared.plan.as_mut().filter(|plan| plan.id == id) {
            let (before, revision) = (self.heat.request(), self.heat.revision());
            let wanted = HeatRequest {
                enabled: true,
                spa_f: plan.spa_f,
                ..before
            };
            if self.heat.set_if_unchanged(wanted, revision) {
                plan.heat = Some(HeatChange { before, revision });
            }
        }

        Ok(())
    }

    fn started(&self, id: u64, result: Result<(), String>, now: DateTime<Utc>) {
        let mut shared = self.lock();
        let Some(plan) = shared.plan.as_mut().filter(|plan| plan.id == id) else {
            return;
        };

        match result {
            Ok(()) if plan.heat.is_some() => {
                plan.step = ReadyStep::Heating;
                plan.error = None;
            }
            Ok(()) => fail(plan, "The heating was changed during the start.".into()),
            Err(error) => {
                plan.attempts += 1;
                if plan.attempts >= MAX_ATTEMPTS {
                    fail(plan, error);
                } else {
                    tracing::warn!("Could not start heating the spa, will retry: {error}");
                    plan.error = Some(error);
                    plan.retry_at = Some(now + RETRY_EVERY);
                }
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn fail(plan: &mut Plan, error: String) {
    tracing::error!("The spa won't be ready on time: {error}");
    plan.step = ReadyStep::Failed;
    plan.error = Some(error);
}

fn heating_time(target_f: f32, state: &PoolState, rate_f: Option<f32>) -> TimeDelta {
    // The spa's reading may be from its last use, and it has cooled since. The
    // pool is a fair guess of how far.
    let known = [state.temperatures.spa, state.temperatures.pool];
    let water = known
        .into_iter()
        .flatten()
        .map(|reading| reading.value)
        .reduce(f32::min)
        .unwrap_or(UNKNOWN_WATER_F);

    let hours = (target_f - water).max(0.0) / rate_f.unwrap_or(DEFAULT_RATE_F);
    SETUP + TimeDelta::seconds((hours * SAFETY_FACTOR * 3600.0) as i64)
}

fn start_time(at: DateTime<Utc>, needed: TimeDelta) -> DateTime<Utc> {
    at - needed.min(MAX_LEAD)
}

#[cfg(test)]
#[path = "pool_ready_tests.rs"]
mod tests;
