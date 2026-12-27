//! Notices trouble with the pool, and emails about it once per occurrence.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use serde::Serialize;

use crate::{
    config::MailerConfig,
    email::send_pool_alert,
    hydro::{
        pool_controller::{
            state::{Led, PoolState},
            PoolController,
        },
        pool_pump::{PoolPump, PoolPumpSpeed},
        weather::WeatherClient,
    },
};

const CHECK_EVERY: Duration = Duration::from_secs(30);

/// The Aqua Logic's freeze protection starts at about this air temperature.
const FREEZE_AIR_F: f32 = 38.0;
/// A forecast this low is worth acting on while there is still time.
const FREEZE_FORECAST_F: f32 = 34.0;
const AIR_MAX_AGE: Duration = Duration::from_secs(5 * 60);

/// A problem that goes away for less than this is still the same one.
const RESOLVED_AFTER: Duration = Duration::from_secs(10 * 60);
/// How long a gap may be before a problem has been noticed for long enough.
const PENDING_GAP: Duration = Duration::from_secs(60);
const EMAIL_RETRY: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AlertKind {
    CheckSystem,
    ControllerSilent,
    NoFlow,
    Freezing,
    FreezeForecast,
}

impl AlertKind {
    /// How long it must last first, so that a blip or a restart stays quiet.
    fn delay(self) -> Duration {
        Duration::from_secs(match self {
            AlertKind::CheckSystem => 60,
            AlertKind::ControllerSilent => 5 * 60,
            AlertKind::NoFlow => 10 * 60,
            AlertKind::Freezing => 5 * 60,
            AlertKind::FreezeForecast => 5 * 60,
        })
    }

    fn subject(self) -> &'static str {
        match self {
            AlertKind::CheckSystem => "Pool: Check System light is on",
            AlertKind::ControllerSilent => "Pool: no contact with the controller",
            AlertKind::NoFlow => "Pool: the pump isn't moving water",
            AlertKind::Freezing => "Pool: freezing and no water moving",
            AlertKind::FreezeForecast => "Pool: freeze forecast",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Alert {
    pub kind: AlertKind,
    pub message: String,
}

struct Conditions<'a> {
    state: &'a PoolState,
    stale_after: Duration,
    /// For when the controller was never heard from.
    started: Instant,
    speed: PoolPumpSpeed,
    forecast_low_f: Option<f32>,
    now: Instant,
}

/// Everything wrong right now.
fn problems(c: &Conditions) -> Vec<Alert> {
    let mut found = Vec::new();
    let mut add = |kind, message: String| found.push(Alert { kind, message });
    let age = |at: Instant| c.now.saturating_duration_since(at);
    let speed_moves_water = c.speed.moves_water();

    let leds = c.state.current_leds(c.stale_after, c.now);
    if let Some(leds) = leds {
        if leds.is_lit(Led::CheckSystem) {
            add(
                AlertKind::CheckSystem,
                "The Check System light is on. The controller's display says why.".into(),
            );
        }
        if leds.is_lit(Led::Filter) && !speed_moves_water {
            add(
                AlertKind::NoFlow,
                format!(
                    "The filter is on, but the pump speed is \"{}\", so no water is moving. \
                     Select another speed.",
                    c.speed.name()
                ),
            );
        }
    } else if age(c.state.last_frame.unwrap_or(c.started)) > c.stale_after {
        add(
            AlertKind::ControllerSilent,
            "The pool controller has gone quiet. Check its power and the adapter in the Pi's box."
                .into(),
        );
    }

    let air = c.state.temperatures.air;
    if let Some(air) = air.filter(|r| age(r.at) <= AIR_MAX_AGE && r.value <= FREEZE_AIR_F) {
        let filter_on = leds.is_some_and(|leds| leds.is_lit(Led::Filter));
        if !(filter_on && speed_moves_water) {
            let action = if speed_moves_water {
                "Turn the filter on."
            } else {
                "Select a pump speed, and make sure the filter is on."
            };
            add(
                AlertKind::Freezing,
                format!(
                    "It is {:.0} °F at the pool and no water is moving, so pipes could freeze. {action}",
                    air.value
                ),
            );
        }
    }

    if let Some(low) = c.forecast_low_f.filter(|low| *low <= FREEZE_FORECAST_F) {
        // With a speed selected, the controller's own freeze protection works.
        if !speed_moves_water {
            add(
                AlertKind::FreezeForecast,
                format!(
                    "The forecast low is {low:.0} °F. The controller's freeze protection can't \
                     move water while the pump speed is \"{}\". Select another speed.",
                    c.speed.name()
                ),
            );
        }
    }

    found
}

struct Tracked {
    alert: Alert,
    since: Instant,
    last_seen: Instant,
    raised: bool,
    emailed: bool,
    last_attempt: Option<Instant>,
}

#[derive(Default)]
struct Tracker(Vec<Tracked>);

impl Tracker {
    fn update(&mut self, found: Vec<Alert>, now: Instant) {
        for alert in found {
            match self.0.iter_mut().find(|t| t.alert.kind == alert.kind) {
                Some(tracked) => {
                    tracked.alert = alert;
                    tracked.last_seen = now;
                }
                None => self.0.push(Tracked {
                    alert,
                    since: now,
                    last_seen: now,
                    raised: false,
                    emailed: false,
                    last_attempt: None,
                }),
            }
        }

        self.0.retain(|t| {
            let gap = if t.raised {
                RESOLVED_AFTER
            } else {
                PENDING_GAP
            };
            now.saturating_duration_since(t.last_seen) < gap
        });
        for tracked in &mut self.0 {
            if tracked.last_seen == now && now - tracked.since >= tracked.alert.kind.delay() {
                tracked.raised = true;
            }
        }
    }

    fn raised(&self) -> Vec<Alert> {
        let raised = self.0.iter().filter(|t| t.raised);
        raised.map(|t| t.alert.clone()).collect()
    }

    fn unsent(&mut self, now: Instant) -> impl Iterator<Item = &mut Tracked> {
        self.0.iter_mut().filter(move |t| {
            let waiting = t.last_attempt.is_some_and(|at| now - at < EMAIL_RETRY);
            t.raised && !t.emailed && !waiting
        })
    }
}

/// The current alerts, for the web app.
#[derive(Clone, Default)]
pub struct AlertBoard(Arc<Mutex<Vec<Alert>>>);

impl AlertBoard {
    pub fn current(&self) -> Vec<Alert> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set(&self, alerts: Vec<Alert>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = alerts;
    }
}

/// Runs forever. `mailer` is `None` when alerts should only show in the app.
pub async fn run(
    board: AlertBoard,
    controller: PoolController,
    pump: PoolPump,
    weather: WeatherClient,
    mailer: Option<MailerConfig>,
) {
    let started = Instant::now();
    let mut tracker = Tracker::default();

    loop {
        let (speed, forecast_low_f) = (pump.speed().await, weather.forecast_low_f().await);
        let now = Instant::now();
        let found = problems(&Conditions {
            state: &controller.state(),
            stale_after: controller.stale_after(),
            started,
            speed,
            forecast_low_f,
            now,
        });
        tracker.update(found, now);
        board.set(tracker.raised());

        for tracked in tracker.unsent(now) {
            tracked.last_attempt = Some(now);
            let Alert { kind, message } = &tracked.alert;
            tracing::warn!("Pool alert: {message}");

            tracked.emailed = match &mailer {
                None => true,
                Some(mailer) => match send_pool_alert(mailer, kind.subject(), message).await {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::error!("Could not email a pool alert: {e}");
                        false
                    }
                },
            };
        }

        tokio::time::sleep(CHECK_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::hydro::pool_controller::{
        frame::Frame,
        state::tests::{display_payload, led_payload},
    };

    const STALE: Duration = Duration::from_secs(10);
    const MINUTE: Duration = Duration::from_secs(60);

    fn kinds(leds: &[Led], air: i32, speed: PoolPumpSpeed, low: Option<f32>) -> Vec<AlertKind> {
        let now = Instant::now();
        let mut state = PoolState::default();
        for (kind, payload) in [
            ([1, 2], led_payload(leds, &[])),
            ([1, 3], display_payload(&format!("Air Temp {air}°F"), "")),
        ] {
            state.apply(Ok(Frame { kind, payload }), now);
        }
        let found = problems(&Conditions {
            state: &state,
            stale_after: STALE,
            started: now,
            speed,
            forecast_low_f: low,
            now,
        });
        found.into_iter().map(|a| a.kind).collect()
    }

    use AlertKind::*;
    use PoolPumpSpeed::{High, Low, Off};
    const RUNNING: &[Led] = &[Led::Pool, Led::Filter];

    #[rstest]
    #[case::all_well(RUNNING, 60, Low, Some(50.0), &[])]
    #[case::resting(&[Led::Pool], 60, Low, Some(50.0), &[])]
    #[case::no_forecast(RUNNING, 60, Low, None, &[])]
    #[case::check_system(&[Led::Pool, Led::Filter, Led::CheckSystem], 60, Low, None, &[CheckSystem])]
    #[case::no_speed(RUNNING, 60, Off, None, &[NoFlow])]
    #[case::faulty_speed(RUNNING, 60, High, None, &[NoFlow])]
    #[case::cold_but_running(RUNNING, 30, Low, Some(20.0), &[])]
    #[case::cold_and_filter_off(&[Led::Pool], 38, Low, Some(20.0), &[Freezing])]
    #[case::cold_and_no_speed(RUNNING, 38, Off, None, &[NoFlow, Freezing])]
    #[case::cold_night_coming(&[Led::Pool], 50, Off, Some(34.0), &[FreezeForecast])]
    #[case::cool_night_coming(&[Led::Pool], 50, Off, Some(35.0), &[])]
    fn finds_problems(
        #[case] leds: &[Led],
        #[case] air: i32,
        #[case] speed: PoolPumpSpeed,
        #[case] low: Option<f32>,
        #[case] expected: &[AlertKind],
    ) {
        assert_eq!(kinds(leds, air, speed, low), expected);
    }

    #[test]
    fn notices_a_controller_that_was_never_heard() {
        let started = Instant::now();
        let silent = |after: Duration| {
            problems(&Conditions {
                state: &PoolState::default(),
                stale_after: STALE,
                started,
                speed: Low,
                forecast_low_f: None,
                now: started + after,
            })
            .len()
        };
        assert_eq!(silent(Duration::from_secs(5)), 0);
        assert_eq!(silent(MINUTE), 1);
    }

    fn alert() -> Vec<Alert> {
        vec![Alert {
            kind: CheckSystem,
            message: "Look".into(),
        }]
    }

    #[test]
    fn raises_only_what_lasts_and_emails_once() {
        let start = Instant::now();
        let mut tracker = Tracker::default();

        tracker.update(alert(), start);
        assert!(tracker.raised().is_empty());
        tracker.update(alert(), start + MINUTE);
        assert_eq!(tracker.raised(), alert());
        assert_eq!(tracker.unsent(start + MINUTE).count(), 1);

        for tracked in tracker.unsent(start + MINUTE) {
            tracked.emailed = true;
        }
        // A short pause doesn't make it a new problem.
        tracker.update(vec![], start + 5 * MINUTE);
        tracker.update(alert(), start + 6 * MINUTE);
        assert_eq!(tracker.unsent(start + 6 * MINUTE).count(), 0);

        // A long one does.
        tracker.update(vec![], start + 20 * MINUTE);
        assert!(tracker.raised().is_empty());
        tracker.update(alert(), start + 21 * MINUTE);
        tracker.update(alert(), start + 22 * MINUTE);
        assert_eq!(tracker.unsent(start + 22 * MINUTE).count(), 1);
    }

    #[test]
    fn a_blip_is_not_an_alert() {
        let start = Instant::now();
        let mut tracker = Tracker::default();
        tracker.update(alert(), start);
        tracker.update(vec![], start + MINUTE);
        tracker.update(alert(), start + 2 * MINUTE);
        assert!(tracker.raised().is_empty());
    }

    #[test]
    fn waits_before_trying_a_failed_email_again() {
        let start = Instant::now();
        let mut tracker = Tracker::default();
        tracker.update(alert(), start);
        let raised = start + MINUTE;
        tracker.update(alert(), raised);
        for tracked in tracker.unsent(raised) {
            tracked.last_attempt = Some(raised);
        }

        assert_eq!(tracker.unsent(raised + MINUTE).count(), 0);
        assert_eq!(tracker.unsent(raised + EMAIL_RETRY).count(), 1);
    }
}
