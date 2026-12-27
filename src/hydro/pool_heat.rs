//! Runs the thermostat: holds what was asked for, and drives the heater relay.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use serde::Serialize;

use crate::{
    config::ThermostatSettings,
    hydro::{
        heater::Heater,
        pool_controller::PoolController,
        pool_pump::{PoolPump, PoolPumpSpeed},
        thermostat::{Decision, HeatRequest, OffReason, Thermostat, ThermostatConfig},
    },
};

const DECIDE_EVERY: Duration = Duration::from_secs(5);
const MIN_TARGET_F: f32 = 40.0;

/// Cheap to clone; clones share the same request.
#[derive(Clone)]
pub struct HeatControl {
    config: ThermostatConfig,
    dry_run: bool,
    shared: Arc<Mutex<Shared>>,
}

struct Shared {
    request: HeatRequest,
    /// Goes up with every change made by a person.
    revision: u64,
    decision: Decision,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeatStatus {
    /// True while decisions are only logged and the relay is left alone.
    pub dry_run: bool,
    pub enabled: bool,
    pub pool_f: f32,
    pub spa_f: f32,
    pub max_pool_f: f32,
    pub max_spa_f: f32,
    /// Whether it is calling for heat, or would be if this weren't a dry run.
    pub heating: bool,
    pub off_reason: Option<OffReason>,
}

impl HeatControl {
    pub fn new(settings: &ThermostatSettings, stale_after: Duration) -> Self {
        Self {
            config: ThermostatConfig {
                heating_speeds: settings.speeds.clone(),
                max_pool_f: settings.max_pool_f,
                max_spa_f: settings.max_spa_f,
                min_air_f: settings.min_air_f,
                stale_after,
            },
            dry_run: settings.dry_run,
            // Off after a restart, like the pump speed.
            shared: Arc::new(Mutex::new(Shared {
                request: HeatRequest {
                    enabled: false,
                    pool_f: 80.0_f32.min(settings.max_pool_f),
                    spa_f: 100.0_f32.min(settings.max_spa_f),
                },
                revision: 0,
                decision: Decision::Off(OffReason::Disabled),
            })),
        }
    }

    /// Whether the thermostat, and nothing else, switches the heater.
    pub fn owns_heater(&self) -> bool {
        !self.dry_run
    }

    pub fn heating_speeds(&self) -> &[PoolPumpSpeed] {
        &self.config.heating_speeds
    }

    pub fn request(&self) -> HeatRequest {
        self.lock().request
    }

    pub fn revision(&self) -> u64 {
        self.lock().revision
    }

    /// Checks the limits. The message is for the person asking.
    pub fn validate(&self, request: &HeatRequest) -> Result<(), String> {
        for (name, target, max) in [
            ("pool", request.pool_f, self.config.max_pool_f),
            ("spa", request.spa_f, self.config.max_spa_f),
        ] {
            let max = max.min(crate::hydro::thermostat::ABSOLUTE_MAX_F);
            if !(MIN_TARGET_F..=max).contains(&target) {
                return Err(format!(
                    "The {name} target must be from {MIN_TARGET_F:.0} to {max:.0} °F."
                ));
            }
        }
        Ok(())
    }

    /// For a change made by a person.
    pub fn set(&self, request: HeatRequest) -> Result<(), String> {
        self.validate(&request)?;
        let mut shared = self.lock();
        shared.request = request;
        shared.revision += 1;
        Ok(())
    }

    pub fn disable(&self) {
        let mut shared = self.lock();
        shared.request.enabled = false;
        shared.revision += 1;
    }

    /// For "spa ready by": applies only if no person has changed anything
    /// since `revision`.
    pub(super) fn set_if_unchanged(&self, request: HeatRequest, revision: u64) -> bool {
        let mut shared = self.lock();
        let unchanged = shared.revision == revision;
        if unchanged {
            shared.request = request;
        }
        unchanged
    }

    pub fn status(&self) -> HeatStatus {
        let shared = self.lock();
        HeatStatus {
            dry_run: self.dry_run,
            enabled: shared.request.enabled,
            pool_f: shared.request.pool_f,
            spa_f: shared.request.spa_f,
            max_pool_f: self.config.max_pool_f,
            max_spa_f: self.config.max_spa_f,
            heating: shared.decision == Decision::Heat,
            off_reason: match shared.decision {
                Decision::Heat => None,
                Decision::Off(reason) => Some(reason),
            },
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Runs the thermostat and makes sure the relay opens if it ever stops.
pub async fn run(control: HeatControl, controller: PoolController, heater: Heater, pump: PoolPump) {
    let owns_heater = control.owns_heater();
    let mut relay = heater.clone();

    let task = tokio::spawn(decide_forever(control, controller, heater, pump));
    let ended = task.await;

    if owns_heater {
        relay.off().await;
    }
    tracing::error!("The thermostat stopped; the heater is off until a restart: {ended:?}");
}

async fn decide_forever(
    control: HeatControl,
    controller: PoolController,
    mut heater: Heater,
    pump: PoolPump,
) {
    let mut thermostat = Thermostat::new(control.config.clone(), Instant::now());
    let mut ticks = tokio::time::interval(DECIDE_EVERY);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        ticks.tick().await;

        let request = control.request();
        let speed = pump.speed().await;
        let decision = thermostat.decide(&controller.state(), speed, &request, Instant::now());

        if control.owns_heater() {
            match decision {
                // False while a mode change holds the heater off; the next
                // decisions will see the change for themselves.
                Decision::Heat => {
                    let _ = heater.on().await;
                }
                Decision::Off(_) => heater.off().await,
            }
        }

        let previous = std::mem::replace(&mut control.lock().decision, decision);
        if previous != decision {
            let mode = if control.dry_run { " (dry run)" } else { "" };
            tracing::info!("Thermostat{mode}: {decision:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control() -> HeatControl {
        let settings = ThermostatSettings {
            enabled: true,
            dry_run: false,
            speeds: vec![PoolPumpSpeed::Low],
            max_pool_f: 90.0,
            max_spa_f: 104.0,
            min_air_f: 50.0,
        };
        HeatControl::new(&settings, Duration::from_secs(10))
    }

    fn request(pool_f: f32, spa_f: f32) -> HeatRequest {
        HeatRequest {
            enabled: true,
            pool_f,
            spa_f,
        }
    }

    #[test]
    fn starts_disabled() {
        assert!(!control().status().enabled);
    }

    #[test]
    fn refuses_targets_outside_the_limits() {
        let control = control();
        for bad in [
            request(91.0, 100.0),
            request(80.0, 105.0),
            request(f32::NAN, 100.0),
            request(80.0, 20.0),
        ] {
            assert!(control.set(bad).is_err(), "{bad:?}");
        }
        assert!(!control.request().enabled);
        assert!(control.set(request(90.0, 104.0)).is_ok());
        assert!(control.request().enabled);
    }

    #[test]
    fn a_persons_change_wins_over_the_plan() {
        let control = control();
        let revision = control.revision();
        assert!(control.set_if_unchanged(request(80.0, 101.0), revision));

        control.disable();
        assert!(!control.set_if_unchanged(request(80.0, 102.0), revision));
        assert!(!control.request().enabled);
    }
}
