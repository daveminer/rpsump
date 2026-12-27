//! Records what the pool is doing once a minute, and turns that into charts
//! and a heating rate.

use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};
use serde::Serialize;

use crate::{
    hydro::{
        heater::Heater,
        pool_controller::{
            state::{Led, PoolMode, PoolState},
            PoolController,
        },
        pool_pump::{PoolPump, PoolPumpSpeed},
    },
    repository::{models::pool_sample::PoolSample, Repo},
};

const SAMPLE_EVERY: Duration = Duration::from_secs(60);
const SAMPLE_SECS: i64 = 60;
const PRUNE_EVERY: u32 = 24 * 60;
const KEEP_DAYS: i64 = 400;

/// The display repeats each temperature every 20 seconds or so.
const TEMPERATURE_MAX_AGE: Duration = Duration::from_secs(2 * 60);

/// Enough for a chart on a phone, whatever the period.
const MAX_POINTS: i64 = 240;

/// A longer gap than this splits a heating session.
const MAX_GAP_SECS: i64 = 180;
/// Shorter or smaller sessions say more about rounding than about the heater.
const MIN_SESSION_SECS: i64 = 20 * 60;
const MIN_SESSION_RISE_F: f32 = 3.0;
const SESSIONS_USED: usize = 5;

/// Runs forever. A database problem is logged and the next sample tried.
pub async fn run(repo: Repo, controller: PoolController, heater: Heater, pump: PoolPump) {
    let mut ticks = tokio::time::interval(SAMPLE_EVERY);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut until_prune = 0;

    loop {
        ticks.tick().await;

        let sample = sample(
            &controller.state(),
            controller.stale_after(),
            pump.speed().await,
            heater.is_on().await,
            Instant::now(),
        );
        if let Err(e) = repo.create_pool_sample(sample).await {
            tracing::error!("Could not record the pool's state: {e}");
        }

        if until_prune == 0 {
            until_prune = PRUNE_EVERY;
            let oldest = Utc::now().naive_utc() - TimeDelta::days(KEEP_DAYS);
            if let Err(e) = repo.delete_pool_samples_before(oldest).await {
                tracing::error!("Could not delete old pool samples: {e}");
            }
        }
        until_prune -= 1;
    }
}

fn sample(
    state: &PoolState,
    stale_after: Duration,
    speed: PoolPumpSpeed,
    heater_on: bool,
    now: Instant,
) -> PoolSample {
    let leds = state.current_leds(stale_after, now);
    let mode = leds.and_then(|leds| leds.mode());
    let pump_running = leds.is_some_and(|leds| leds.is_lit(Led::Filter)) && speed.moves_water();
    let water = match mode {
        Some(PoolMode::Pool) => state.temperatures.pool,
        Some(PoolMode::Spa) => state.temperatures.spa,
        _ => None,
    };
    let fresh = |at: Instant| now.saturating_duration_since(at) <= TEMPERATURE_MAX_AGE;

    PoolSample {
        created_at: Utc::now().naive_utc(),
        mode: mode.map(|mode| mode.name().to_string()),
        water_f: water
            .filter(|r| pump_running && fresh(r.at))
            .map(|r| r.value),
        air_f: state
            .temperatures
            .air
            .filter(|r| fresh(r.at))
            .map(|r| r.value),
        pump_running,
        pump_speed: speed.name().to_string(),
        heater_on,
    }
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct History {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    /// Oldest first. Periods without samples are left out.
    pub points: Vec<Point>,
    pub heater_secs: i64,
    pub pump_secs: i64,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Point {
    pub at: DateTime<Utc>,
    /// The latest mode in this period. The water temperature belongs to it.
    pub mode: Option<String>,
    pub water_f: Option<f32>,
    pub air_f: Option<f32>,
    /// The share of the time, from 0 to 1.
    pub heater: f32,
    pub pump: f32,
}

/// `samples` must be in order.
pub fn summarize(samples: &[PoolSample], from: NaiveDateTime, to: NaiveDateTime) -> History {
    let span = (to - from).num_seconds().max(1);
    let width = (span as u64).div_ceil(MAX_POINTS as u64) as i64;
    let width = width.max(SAMPLE_SECS);
    let bucket = |s: &PoolSample| (s.created_at - from).num_seconds() / width;

    let points = samples
        .chunk_by(|a, b| bucket(a) == bucket(b))
        .map(|chunk| point(chunk, from + TimeDelta::seconds(bucket(&chunk[0]) * width)))
        .collect();
    let secs =
        |on: fn(&PoolSample) -> bool| samples.iter().filter(|s| on(s)).count() as i64 * SAMPLE_SECS;

    History {
        from: from.and_utc(),
        to: to.and_utc(),
        points,
        heater_secs: secs(|s| s.heater_on),
        pump_secs: secs(|s| s.pump_running),
    }
}

fn point(chunk: &[PoolSample], at: NaiveDateTime) -> Point {
    let mode = chunk.last().and_then(|s| s.mode.clone());
    let share = |on: fn(&PoolSample) -> bool| {
        chunk.iter().filter(|s| on(s)).count() as f32 / chunk.len() as f32
    };

    Point {
        at: at.and_utc(),
        water_f: average(
            chunk
                .iter()
                .filter(|s| s.mode == mode)
                .filter_map(|s| s.water_f),
        ),
        air_f: average(chunk.iter().filter_map(|s| s.air_f)),
        heater: share(|s| s.heater_on),
        pump: share(|s| s.pump_running),
        mode,
    }
}

fn average(values: impl Iterator<Item = f32>) -> Option<f32> {
    let (sum, count) = values.fold((0.0, 0), |(sum, count), v| (sum + v, count + 1));
    (count > 0).then(|| (sum / count as f32 * 10.0).round() / 10.0)
}

/// How fast the spa heats, in °F per hour: the median of recent sessions.
/// `samples` must be in order and all taken while heating the spa.
pub fn spa_heating_rate(samples: &[PoolSample]) -> Option<f32> {
    let gap = |a: &PoolSample, b: &PoolSample| (b.created_at - a.created_at).num_seconds();
    let mut rates: Vec<f32> = samples
        .chunk_by(|a, b| gap(a, b) <= MAX_GAP_SECS)
        .filter_map(|session| {
            let (first, last) = (session.first()?, session.last()?);
            let secs = gap(first, last);
            let rise = last.water_f? - first.water_f?;
            (secs >= MIN_SESSION_SECS && rise >= MIN_SESSION_RISE_F)
                .then(|| rise * 3600.0 / secs as f32)
        })
        .collect();

    let mut recent = rates.split_off(rates.len().saturating_sub(SESSIONS_USED));
    recent.sort_by(f32::total_cmp);
    // The lower one of two in the middle: starting early is the better mistake.
    recent.get(recent.len().saturating_sub(1) / 2).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hydro::pool_controller::{
        frame::Frame,
        state::tests::{display_payload, led_payload},
    };

    const STALE: Duration = Duration::from_secs(10);

    fn start() -> NaiveDateTime {
        DateTime::from_timestamp(1_800_000_000, 0)
            .unwrap()
            .naive_utc()
    }

    fn at(minute: i64, mode: &str, water_f: Option<f32>, heater_on: bool) -> PoolSample {
        PoolSample {
            created_at: start() + TimeDelta::minutes(minute),
            mode: Some(mode.into()),
            water_f,
            air_f: Some(60.0),
            pump_running: water_f.is_some(),
            pump_speed: "low".into(),
            heater_on,
        }
    }

    fn state(leds: &[Led], now: Instant) -> PoolState {
        let mut state = PoolState {
            connected: true,
            ..Default::default()
        };
        for (kind, payload) in [
            ([1, 2], led_payload(leds, &[])),
            ([1, 3], display_payload("Pool Temp 62°F", "")),
            ([1, 3], display_payload("Spa Temp 99°F", "")),
            ([1, 3], display_payload("Air Temp 50°F", "")),
        ] {
            state.apply(Ok(Frame { kind, payload }), now);
        }
        state
    }

    #[test]
    fn records_the_active_body() {
        let now = Instant::now();
        let spa = state(&[Led::Spa, Led::Filter], now);
        let sample = sample(&spa, STALE, PoolPumpSpeed::Low, true, now);

        assert_eq!(sample.mode.as_deref(), Some("spa"));
        assert_eq!(sample.water_f, Some(99.0));
        assert_eq!(sample.air_f, Some(50.0));
        assert!(sample.pump_running && sample.heater_on);
    }

    #[test]
    fn records_no_water_temperature_without_flow() {
        let now = Instant::now();
        let filter_off = state(&[Led::Pool], now);
        let running = state(&[Led::Pool, Led::Filter], now);

        for (state, speed) in [
            (&filter_off, PoolPumpSpeed::Low),
            (&running, PoolPumpSpeed::Off),
        ] {
            let sample = sample(state, STALE, speed, false, now);
            assert_eq!(sample.water_f, None);
            assert!(!sample.pump_running);
        }
    }

    #[test]
    fn records_a_silent_controller_as_unknown() {
        let now = Instant::now();
        let old = state(&[Led::Pool, Led::Filter], now);
        let later = now + Duration::from_secs(300);
        let sample = sample(&old, STALE, PoolPumpSpeed::Low, false, later);

        assert_eq!(
            (sample.mode, sample.water_f, sample.air_f),
            (None, None, None)
        );
    }

    #[test]
    fn summarizes_into_few_points() {
        let samples: Vec<_> = (0..24 * 60)
            .map(|m| at(m, "pool", Some(80.0), m < 60))
            .collect();
        let history = summarize(&samples, start(), start() + TimeDelta::days(1));

        assert_eq!(history.points.len(), 240);
        assert_eq!(history.heater_secs, 3600);
        assert_eq!(history.pump_secs, 24 * 3600);
        assert_eq!(history.points[0].heater, 1.0);
        assert_eq!(history.points[239].heater, 0.0);
    }

    #[test]
    fn does_not_mix_pool_and_spa_temperatures() {
        let samples = [
            at(0, "pool", Some(60.0), false),
            at(1, "spa", Some(100.0), false),
            at(2, "spa", Some(101.0), false),
        ];
        let history = summarize(&samples, start(), start() + TimeDelta::days(1));

        assert_eq!(history.points.len(), 1);
        assert_eq!(history.points[0].mode.as_deref(), Some("spa"));
        assert_eq!(history.points[0].water_f, Some(100.5));
    }

    #[test]
    fn an_empty_history_is_fine() {
        let history = summarize(&[], start(), start());
        assert!(history.points.is_empty());
        assert_eq!(spa_heating_rate(&[]), None);
    }

    /// An hour of heating at `rate`, starting at `minute`.
    fn session(minute: i64, rate: f32) -> Vec<PoolSample> {
        (0..=60)
            .map(|m| at(minute + m, "spa", Some(70.0 + rate * m as f32 / 60.0), true))
            .collect()
    }

    #[test]
    fn learns_the_median_rate_of_recent_sessions() {
        let rates = [50.0, 8.0, 9.0, 30.0, 10.0, 7.0];
        let samples: Vec<_> = rates
            .iter()
            .enumerate()
            .flat_map(|(i, rate)| session(i as i64 * 1000, *rate))
            .collect();

        // The first is too long ago to count.
        assert_eq!(spa_heating_rate(&samples).map(f32::round), Some(9.0));
        // Of two, the slower.
        let two = [session(0, 12.0), session(1000, 6.0)].concat();
        assert_eq!(spa_heating_rate(&two).map(f32::round), Some(6.0));
    }

    #[test]
    fn ignores_sessions_that_are_too_short_or_flat() {
        assert_eq!(spa_heating_rate(&session(0, 30.0)[..15]), None);
        assert_eq!(spa_heating_rate(&session(0, 1.0)), None);
    }
}
