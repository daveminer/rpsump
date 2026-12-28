//! Decides whether the pool heater may run. It has no clock and does no I/O;
//! `pool_heat` applies its decisions.
//!
//! The rule throughout is that anything unknown, old or contradictory means
//! "don't heat". See `docs/pool-controller-integration.md`.

use std::time::{Duration, Instant};

use serde::Serialize;

use super::{
    pool_controller::state::{Led, PoolMode, PoolState, Reading},
    pool_pump::PoolPumpSpeed,
};

/// No setting can raise a target above this. It is the UL limit for spas.
pub const ABSOLUTE_MAX_F: f32 = 104.0;

/// Heating starts this far below the target, and stops at the target.
const START_BELOW_TARGET_F: f32 = 1.0;

/// Extra warmth needed before heating resumes after a cold-air stop.
const AIR_MARGIN_F: f32 = 2.0;

/// Outside this range the sensor is faulty, not the water.
const PLAUSIBLE_WATER_F: std::ops::RangeInclusive<f32> = 33.0..=110.0;

/// Until water has moved for this long, the sensor may be reading water that
/// was sitting in the pipe.
const FLOW_SETTLE: Duration = Duration::from_secs(3 * 60);

/// The heat pump enforces its own restart delay; this avoids relying on it.
const MIN_OFF: Duration = Duration::from_secs(5 * 60);

/// Once started, heating runs at least this long, unless something is wrong. A
/// reading that flickers around the target would otherwise switch the heater
/// on for a few seconds at a time.
const MIN_ON: Duration = Duration::from_secs(5 * 60);

/// How far past the target the water may get while finishing `MIN_ON`.
const MIN_ON_OVERSHOOT_F: f32 = 1.0;

/// Temperatures appear only as the panel's display rotates through them.
const TEMPERATURE_MAX_AGE: Duration = Duration::from_secs(5 * 60);

const LEDS_MAX_AGE: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
pub struct ThermostatConfig {
    /// Pump speeds that give the heater enough flow. Empty means never heat.
    pub heating_speeds: Vec<PoolPumpSpeed>,
    pub max_pool_f: f32,
    pub max_spa_f: f32,
    pub min_air_f: f32,
    /// How long the bus may be silent before nothing it said can be trusted.
    pub stale_after: Duration,
}

/// What the user asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeatRequest {
    pub enabled: bool,
    pub pool_f: f32,
    pub spa_f: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Decision {
    Heat,
    Off(OffReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum OffReason {
    Disabled,
    /// The pool controller has gone quiet, or its LEDs have.
    ControllerSilent,
    /// Service mode or System Off.
    ControllerLockedOut,
    /// Not clearly in pool or spa mode. Includes spillover.
    NotPoolOrSpa,
    TargetTooHigh,
    FilterOff,
    PumpTooSlow,
    WaitingForFlow,
    NoWaterTemperature,
    ImplausibleWaterTemperature,
    NoAirTemperature,
    AirTooCold,
    AtTarget,
    RestartDelay,
}

/// Call `decide` every few seconds, including while heating is disabled, so
/// that it sees when the flow started.
#[derive(Debug)]
pub struct Thermostat {
    config: ThermostatConfig,
    /// When the current heating began, or `None` while not heating.
    heating_since: Option<Instant>,
    /// When heating last stopped. The heater's history before startup is
    /// unknown, so startup counts as a stop.
    stopped_at: Instant,
    /// The mode water has been flowing in, and since when.
    flow: Option<(PoolMode, Instant)>,
    air_too_cold: bool,
}

impl Thermostat {
    pub fn new(config: ThermostatConfig, now: Instant) -> Self {
        Self {
            config,
            heating_since: None,
            stopped_at: now,
            flow: None,
            air_too_cold: false,
        }
    }

    pub fn decide(
        &mut self,
        state: &PoolState,
        speed: PoolPumpSpeed,
        request: &HeatRequest,
        now: Instant,
    ) -> Decision {
        let air = fresh(state.temperatures.air, TEMPERATURE_MAX_AGE, now);
        self.update_air(air);

        // Checked even when disabled, to keep track of the flow.
        let flowing = self.check_flow(state, speed, now);

        let result = if request.enabled {
            flowing.and_then(|(mode, since)| {
                self.check_heat(state, request, mode, since, air.is_some(), now)
            })
        } else {
            Err(OffReason::Disabled)
        };

        match result {
            Ok(()) => {
                self.heating_since.get_or_insert(now);
                Decision::Heat
            }
            Err(reason) => {
                if self.heating_since.take().is_some() {
                    self.stopped_at = now;
                }
                Decision::Off(reason)
            }
        }
    }

    /// Returns the active mode and when its flow began. Any interruption, or a
    /// change of mode, starts the wait again.
    fn check_flow(
        &mut self,
        state: &PoolState,
        speed: PoolPumpSpeed,
        now: Instant,
    ) -> Result<(PoolMode, Instant), OffReason> {
        let previous = self.flow.take();
        let mode = self.flowing_mode(state, speed, now)?;

        let since = match previous {
            Some((before, since)) if before == mode => since,
            _ => now,
        };
        self.flow = Some((mode, since));

        Ok((mode, since))
    }

    fn flowing_mode(
        &self,
        state: &PoolState,
        speed: PoolPumpSpeed,
        now: Instant,
    ) -> Result<PoolMode, OffReason> {
        let heard = state
            .last_frame
            .is_some_and(|at| now.saturating_duration_since(at) <= self.config.stale_after);
        let leds = fresh(state.leds, LEDS_MAX_AGE, now)
            .filter(|_| heard)
            .ok_or(OffReason::ControllerSilent)?
            .value;

        if leds.is_lit(Led::Service) || leds.is_lit(Led::SystemOff) {
            return Err(OffReason::ControllerLockedOut);
        }

        let mode = match leds.mode() {
            Some(mode @ (PoolMode::Pool | PoolMode::Spa)) => mode,
            Some(PoolMode::Spillover) | None => return Err(OffReason::NotPoolOrSpa),
        };

        // A blinking Filter LED can mean something other than "running".
        if !leds.is_steady(Led::Filter) {
            return Err(OffReason::FilterOff);
        }

        if speed == PoolPumpSpeed::Off || !self.config.heating_speeds.contains(&speed) {
            return Err(OffReason::PumpTooSlow);
        }

        Ok(mode)
    }

    fn check_heat(
        &self,
        state: &PoolState,
        request: &HeatRequest,
        mode: PoolMode,
        flowing_since: Instant,
        air_known: bool,
        now: Instant,
    ) -> Result<(), OffReason> {
        let (target, limit, reading) = match mode {
            PoolMode::Pool => (
                request.pool_f,
                self.config.max_pool_f,
                state.temperatures.pool,
            ),
            PoolMode::Spa => (request.spa_f, self.config.max_spa_f, state.temperatures.spa),
            PoolMode::Spillover => return Err(OffReason::NotPoolOrSpa),
        };

        // Requires both to be true, so a NaN is refused too.
        if !(target <= limit && target <= ABSOLUTE_MAX_F) {
            return Err(OffReason::TargetTooHigh);
        }

        let settled_at = flowing_since + FLOW_SETTLE;
        if now < settled_at {
            return Err(OffReason::WaitingForFlow);
        }

        let water = fresh(reading, TEMPERATURE_MAX_AGE, now)
            .filter(|reading| reading.at >= settled_at)
            .ok_or(OffReason::NoWaterTemperature)?
            .value;

        if !PLAUSIBLE_WATER_F.contains(&water) {
            return Err(OffReason::ImplausibleWaterTemperature);
        }

        if !air_known {
            return Err(OffReason::NoAirTemperature);
        }

        if self.air_too_cold {
            return Err(OffReason::AirTooCold);
        }

        // Between the two thresholds, carry on with whatever we were doing.
        let wanted = match self.heating_since {
            Some(since) if now.saturating_duration_since(since) < MIN_ON => {
                // Never past a limit, however short the run has been.
                water < (target + MIN_ON_OVERSHOOT_F).min(limit).min(ABSOLUTE_MAX_F)
            }
            Some(_) => water < target,
            None => water <= target - START_BELOW_TARGET_F,
        };
        if !wanted {
            return Err(OffReason::AtTarget);
        }

        if self.heating_since.is_none() && now.saturating_duration_since(self.stopped_at) < MIN_OFF
        {
            return Err(OffReason::RestartDelay);
        }

        Ok(())
    }

    fn update_air(&mut self, air: Option<Reading<f32>>) {
        if let Some(air) = air {
            let needed = if self.air_too_cold {
                self.config.min_air_f + AIR_MARGIN_F
            } else {
                self.config.min_air_f
            };
            self.air_too_cold = air.value < needed;
        }
    }
}

fn fresh<T>(reading: Option<Reading<T>>, max_age: Duration, now: Instant) -> Option<Reading<T>> {
    reading.filter(|r| now.saturating_duration_since(r.at) <= max_age)
}

#[cfg(test)]
mod tests {
    use rand::{rngs::StdRng, RngExt, SeedableRng};
    use rstest::rstest;

    use super::*;
    use crate::hydro::pool_controller::{
        frame::Frame,
        state::tests::{display_payload, led_payload},
    };

    const TICK: Duration = Duration::from_secs(5);
    const REQUEST: HeatRequest = HeatRequest {
        enabled: true,
        pool_f: 84.0,
        spa_f: 100.0,
    };

    fn config() -> ThermostatConfig {
        ThermostatConfig {
            heating_speeds: vec![PoolPumpSpeed::Med, PoolPumpSpeed::Max],
            max_pool_f: 90.0,
            max_spa_f: 100.0,
            min_air_f: 50.0,
            stale_after: Duration::from_secs(10),
        }
    }

    /// A pool and its controller, advanced one tick at a time. Every tick
    /// sends fresh frames for whatever is currently being reported.
    struct Pool {
        thermostat: Thermostat,
        state: PoolState,
        now: Instant,
        on: Vec<Led>,
        blinking: Vec<Led>,
        water: Option<String>,
        air: Option<String>,
        speed: PoolPumpSpeed,
        request: HeatRequest,
    }

    impl Pool {
        /// Pool mode, running, 80 degrees with a target of 84.
        fn new() -> Self {
            let now = Instant::now();
            Self {
                thermostat: Thermostat::new(config(), now),
                state: PoolState::default(),
                now,
                on: vec![Led::Pool, Led::Filter],
                blinking: vec![],
                water: Some("Pool Temp 80°F".into()),
                air: Some("Air Temp 70°F".into()),
                speed: PoolPumpSpeed::Med,
                request: REQUEST,
            }
        }

        /// Heating has just begun.
        fn just_started() -> Self {
            let mut pool = Self::new();
            assert_eq!(pool.run(MIN_OFF), Decision::Heat);
            pool
        }

        /// Heating, and past its minimum time.
        fn heating() -> Self {
            let mut pool = Self::just_started();
            assert_eq!(pool.run(MIN_ON), Decision::Heat);
            pool
        }

        fn send(&mut self, kind: [u8; 2], payload: Vec<u8>) {
            self.state.apply(Ok(Frame { kind, payload }), self.now);
        }

        fn report(&mut self) {
            self.send([1, 2], led_payload(&self.on, &self.blinking));
            for text in [self.water.clone(), self.air.clone()].into_iter().flatten() {
                self.send([1, 3], display_payload(&text, ""));
            }
        }

        fn decide(&mut self) -> Decision {
            self.thermostat
                .decide(&self.state, self.speed, &self.request, self.now)
        }

        fn tick(&mut self) -> Decision {
            self.now += TICK;
            self.report();
            self.decide()
        }

        fn run(&mut self, time: Duration) -> Decision {
            let mut decision = self.tick();
            for _ in 1..time.as_secs() / TICK.as_secs() {
                decision = self.tick();
            }
            decision
        }

        fn water(&mut self, text: &str) {
            self.water = Some(text.into());
        }
    }

    fn off(reason: OffReason) -> Decision {
        Decision::Off(reason)
    }

    #[test]
    fn heats_cool_water_once_everything_is_ready() {
        let mut pool = Pool::new();
        assert_eq!(pool.tick(), off(OffReason::WaitingForFlow));
        assert_eq!(pool.run(FLOW_SETTLE), off(OffReason::RestartDelay));
        assert_eq!(pool.run(MIN_OFF - FLOW_SETTLE), Decision::Heat);
    }

    /// Each of these stops the heater on the very next decision, even
    /// if it has only just started.
    #[rstest]
    #[case::disabled(|p: &mut Pool| p.request.enabled = false, OffReason::Disabled)]
    #[case::service(|p: &mut Pool| p.on.push(Led::Service), OffReason::ControllerLockedOut)]
    #[case::service_blinking(|p: &mut Pool| p.blinking = vec![Led::Service], OffReason::ControllerLockedOut)]
    #[case::system_off(|p: &mut Pool| p.on.push(Led::SystemOff), OffReason::ControllerLockedOut)]
    #[case::spillover(|p: &mut Pool| p.on = vec![Led::Spillover, Led::Filter], OffReason::NotPoolOrSpa)]
    #[case::no_mode(|p: &mut Pool| p.on = vec![Led::Filter], OffReason::NotPoolOrSpa)]
    #[case::two_modes(|p: &mut Pool| p.on.push(Led::Spa), OffReason::NotPoolOrSpa)]
    #[case::mode_change(|p: &mut Pool| p.on = vec![Led::Spa, Led::Filter], OffReason::WaitingForFlow)]
    #[case::filter_off(|p: &mut Pool| p.on = vec![Led::Pool], OffReason::FilterOff)]
    #[case::filter_blinking(|p: &mut Pool| p.blinking = vec![Led::Filter], OffReason::FilterOff)]
    #[case::pump_off(|p: &mut Pool| p.speed = PoolPumpSpeed::Off, OffReason::PumpTooSlow)]
    #[case::pump_slow(|p: &mut Pool| p.speed = PoolPumpSpeed::Low, OffReason::PumpTooSlow)]
    #[case::pump_unapproved(|p: &mut Pool| p.speed = PoolPumpSpeed::High, OffReason::PumpTooSlow)]
    #[case::target_over_limit(|p: &mut Pool| p.request.pool_f = 91.0, OffReason::TargetTooHigh)]
    #[case::target_nan(|p: &mut Pool| p.request.pool_f = f32::NAN, OffReason::TargetTooHigh)]
    #[case::water_too_hot(|p: &mut Pool| p.water("Pool Temp 140°F"), OffReason::ImplausibleWaterTemperature)]
    #[case::water_too_cold(|p: &mut Pool| p.water("Pool Temp 0°F"), OffReason::ImplausibleWaterTemperature)]
    #[case::air_cold(|p: &mut Pool| p.air = Some("Air Temp 49°F".into()), OffReason::AirTooCold)]
    #[case::past_target(|p: &mut Pool| p.water("Pool Temp 85°F"), OffReason::AtTarget)]
    #[case::target_lowered(|p: &mut Pool| p.request.pool_f = 75.0, OffReason::AtTarget)]
    fn stops_at_once(#[case] change: fn(&mut Pool), #[case] reason: OffReason) {
        for mut pool in [Pool::just_started(), Pool::heating()] {
            change(&mut pool);
            assert_eq!(pool.tick(), off(reason));
        }
    }

    #[test]
    fn stops_when_the_bus_goes_quiet() {
        let mut pool = Pool::heating();
        pool.now += Duration::from_secs(10);
        assert_eq!(pool.decide(), Decision::Heat);
        pool.now += Duration::from_secs(1);
        assert_eq!(pool.decide(), off(OffReason::ControllerSilent));
    }

    #[test]
    fn stops_when_only_keep_alives_arrive() {
        let mut pool = Pool::heating();
        pool.now += LEDS_MAX_AGE + TICK;
        pool.send([1, 1], vec![]);
        assert_eq!(pool.decide(), off(OffReason::ControllerSilent));
    }

    #[test]
    fn stops_when_the_water_temperature_gets_old() {
        let mut pool = Pool::heating();
        pool.water = None;
        assert_eq!(pool.run(TEMPERATURE_MAX_AGE), Decision::Heat);
        assert_eq!(pool.tick(), off(OffReason::NoWaterTemperature));
    }

    #[test]
    fn stops_when_the_air_temperature_gets_old() {
        let mut pool = Pool::heating();
        pool.air = None;
        assert_eq!(pool.run(TEMPERATURE_MAX_AGE), Decision::Heat);
        assert_eq!(pool.tick(), off(OffReason::NoAirTemperature));
    }

    #[test]
    fn never_heats_on_a_temperature_from_before_the_flow_settled() {
        let mut pool = Pool::new();
        pool.run(FLOW_SETTLE - TICK);
        pool.water = None;
        assert_eq!(
            pool.run(Duration::from_secs(60)),
            off(OffReason::NoWaterTemperature)
        );
    }

    #[test]
    fn a_brief_flow_interruption_restarts_the_wait() {
        let mut pool = Pool::heating();
        pool.on = vec![Led::Pool];
        pool.tick();
        pool.on = vec![Led::Pool, Led::Filter];

        assert_eq!(pool.tick(), off(OffReason::WaitingForFlow));
        assert_eq!(pool.run(FLOW_SETTLE - TICK), off(OffReason::WaitingForFlow));
        assert_ne!(pool.tick(), off(OffReason::WaitingForFlow));
    }

    #[test]
    fn changing_between_approved_speeds_keeps_heating() {
        let mut pool = Pool::heating();
        pool.speed = PoolPumpSpeed::Max;
        assert_eq!(pool.tick(), Decision::Heat);
    }

    #[test]
    fn holds_the_target_without_rapid_cycling() {
        let mut pool = Pool::heating();
        pool.water("Pool Temp 83°F");
        assert_eq!(pool.tick(), Decision::Heat);

        pool.water("Pool Temp 84°F");
        assert_eq!(pool.tick(), off(OffReason::AtTarget));

        // Cool enough straight away, but not for at least five minutes.
        pool.water("Pool Temp 83°F");
        assert_eq!(pool.run(MIN_OFF - TICK), off(OffReason::RestartDelay));
        assert_eq!(pool.tick(), Decision::Heat);
    }

    /// Seen on the real spa on 2026-12-27: heat was called for 5 seconds.
    #[test]
    fn a_flickering_reading_does_not_cut_heating_short() {
        let mut pool = Pool::new();
        pool.water("Pool Temp 84°F");
        assert_eq!(pool.run(MIN_OFF), off(OffReason::AtTarget));

        pool.water("Pool Temp 83°F");
        assert_eq!(pool.tick(), Decision::Heat);
        pool.water("Pool Temp 84°F");
        assert_eq!(pool.run(MIN_ON - TICK), Decision::Heat);
        assert_eq!(pool.tick(), off(OffReason::AtTarget));
    }

    #[test]
    fn the_minimum_time_never_heats_at_a_limit() {
        // The target is the limit, so there is no room to overshoot.
        let mut pool = Pool::just_started();
        pool.request.pool_f = 90.0;
        pool.water("Pool Temp 89°F");
        assert_eq!(pool.tick(), Decision::Heat);
        pool.water("Pool Temp 90°F");
        assert_eq!(pool.tick(), off(OffReason::AtTarget));

        // The absolute limit holds even if the configured one is higher.
        let mut pool = Pool::new();
        pool.thermostat.config.max_spa_f = 120.0;
        pool.request.spa_f = 104.0;
        pool.on = vec![Led::Spa, Led::Filter];
        pool.water("Spa Temp 103°F");
        assert_eq!(pool.run(MIN_OFF), Decision::Heat);
        pool.water("Spa Temp 104°F");
        assert_eq!(pool.tick(), off(OffReason::AtTarget));
    }

    #[test]
    fn between_thresholds_it_keeps_doing_what_it_was_doing() {
        // 84.2 °F, against a pool target of 84.5.
        let mut pool = Pool::new();
        pool.request.pool_f = 84.5;
        pool.water("Pool Temp 29°C");
        assert_eq!(pool.run(MIN_OFF), off(OffReason::AtTarget));

        let mut pool = Pool::heating();
        pool.request.pool_f = 84.5;
        pool.water("Pool Temp 29°C");
        assert_eq!(pool.tick(), Decision::Heat);
    }

    #[test]
    fn cold_air_needs_a_margin_before_resuming() {
        let mut pool = Pool::heating();
        pool.air = Some("Air Temp 49°F".into());
        pool.tick();

        pool.air = Some("Air Temp 51°F".into());
        assert_eq!(pool.run(MIN_OFF), off(OffReason::AirTooCold));

        pool.air = Some("Air Temp 52°F".into());
        assert_eq!(pool.tick(), Decision::Heat);
    }

    #[test]
    fn spa_mode_uses_the_spa_target_and_temperature() {
        let mut pool = Pool::new();
        pool.on = vec![Led::Spa, Led::Filter];
        // The pool's reading alone must not count for the spa.
        assert_eq!(pool.run(MIN_OFF), off(OffReason::NoWaterTemperature));

        pool.water("Spa Temp 99°F");
        assert_eq!(pool.tick(), Decision::Heat);
        pool.water("Spa Temp 100°F");
        assert_eq!(pool.tick(), off(OffReason::AtTarget));
    }

    #[test]
    fn no_setting_allows_more_than_the_absolute_limit() {
        let mut pool = Pool::new();
        pool.thermostat.config.max_spa_f = 120.0;
        pool.on = vec![Led::Spa, Led::Filter];
        pool.water("Spa Temp 99°F");

        pool.request.spa_f = 105.0;
        assert_eq!(pool.run(MIN_OFF), off(OffReason::TargetTooHigh));
        pool.request.spa_f = 104.0;
        assert_eq!(pool.tick(), Decision::Heat);
    }

    #[test]
    fn listing_off_as_a_heating_speed_does_not_allow_it() {
        let mut pool = Pool::new();
        pool.thermostat.config.heating_speeds = vec![PoolPumpSpeed::Off];
        pool.speed = PoolPumpSpeed::Off;
        assert_eq!(pool.run(MIN_OFF), off(OffReason::PumpTooSlow));
    }

    #[test]
    fn enabling_after_a_long_run_needs_no_new_flow_wait() {
        let mut pool = Pool::new();
        pool.request.enabled = false;
        assert_eq!(pool.run(MIN_OFF), off(OffReason::Disabled));
        pool.request.enabled = true;
        assert_eq!(pool.tick(), Decision::Heat);
    }

    /// Whatever happens, and in whatever order, heating implies safe conditions.
    #[test]
    fn random_histories_never_heat_unsafely() {
        let mut rng = StdRng::seed_from_u64(11);
        let mut heated = 0;

        for _ in 0..200 {
            let mut pool = Pool::new();
            let (mut degrees, mut air) = (80, 70);
            let mut was_heating = false;
            let mut started_at = pool.now;
            let mut stopped_at = pool.now;
            let mut unsafe_at = pool.now;

            for _ in 0..500 {
                if rng.random_bool(0.02) {
                    match rng.random_range(0..7) {
                        0 => pool.on = vec![Led::Pool],
                        1 => pool.on = vec![Led::Spa, Led::Filter],
                        2 => pool.on.push(Led::Service),
                        3 => pool.speed = PoolPumpSpeed::Low,
                        4 if rng.random_bool(0.5) => degrees = rng.random_range(82..87),
                        4 => degrees = rng.random_range(20..130),
                        5 => air = rng.random_range(40..60),
                        _ => pool.request.enabled = !pool.request.enabled,
                    }
                } else if rng.random_bool(0.05) {
                    pool.on = vec![Led::Pool, Led::Filter];
                    pool.speed = PoolPumpSpeed::Med;
                    (degrees, air) = (80, 70);
                }
                pool.water = Some(format!("Pool Temp {degrees}°F"));
                pool.air = Some(format!("Air Temp {air}°F"));

                let heating = pool.tick() == Decision::Heat;
                let flowing =
                    pool.on == [Led::Pool, Led::Filter] && pool.speed == PoolPumpSpeed::Med;
                if !flowing {
                    unsafe_at = pool.now;
                }

                if heating {
                    heated += 1;
                    assert!(pool.request.enabled && flowing);
                    if !was_heating {
                        started_at = pool.now;
                    }
                    let finishing = degrees == 84 && pool.now - started_at < MIN_ON;
                    assert!(
                        (33..84).contains(&degrees) || finishing,
                        "heated at {degrees}"
                    );
                    assert!(air >= 50, "heated in {air} degree air");
                    assert!(pool.now - unsafe_at >= FLOW_SETTLE);
                    if !was_heating {
                        assert!(pool.now - stopped_at >= MIN_OFF);
                    }
                } else if was_heating {
                    stopped_at = pool.now;
                }
                was_heating = heating;
            }
        }

        assert!(
            heated > 1000,
            "only heated {heated} times; test proves little"
        );
    }
}
