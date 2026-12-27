//! Plans run against the simulated Aqua Logic. Its clock is tokio's paused one;
//! the plan's clock is passed in.

use tokio::sync::watch;

use super::*;
use crate::{
    config::ThermostatSettings,
    hydro::{
        pool_controller::control::tests::{gpio_with_memory, Panel, Sim},
        pool_pump::PoolPumpSpeed,
    },
    test_fixtures::settings::SETTINGS,
};

struct Setup {
    sim: Sim,
    heat: HeatControl,
    ready: ReadyBy,
    pump: PoolPump,
}

impl Setup {
    async fn new(panel: Panel) -> Self {
        let sim = Sim::start(panel).await;
        let controller = PoolController::fake(sim.state.clone());
        let settings = ThermostatSettings {
            enabled: true,
            dry_run: false,
            speeds: vec![PoolPumpSpeed::Low, PoolPumpSpeed::Max],
            max_pool_f: 90.0,
            max_spa_f: 104.0,
            min_air_f: 50.0,
        };
        let heat = HeatControl::new(&settings, Duration::from_secs(10));
        Self {
            ready: ReadyBy::new(controller, heat.clone()),
            heat,
            sim,
            pump: PoolPump::new(&SETTINGS.hydro.pool_pump, &gpio_with_memory()).unwrap(),
        }
    }

    /// Plans for 3 hours from now, and returns that time.
    fn plan(&self) -> DateTime<Utc> {
        let at = Utc::now() + TimeDelta::hours(3);
        self.ready.set(at, 100.0).unwrap();
        at
    }

    /// One turn of the loop.
    async fn tick(&self, now: DateTime<Utc>) {
        if let Some(id) = self.ready.advance(now) {
            let result = self
                .ready
                .start(id, &self.sim.controls, self.pump.clone())
                .await;
            self.ready.started(id, result, now);
        }
    }

    fn step(&self) -> Option<ReadyStep> {
        self.ready.status().map(|status| status.step)
    }
}

#[tokio::test(start_paused = true)]
async fn starts_in_time_and_puts_everything_back() {
    let mut panel = Panel::new(PoolMode::Pool);
    panel.filter = false;
    let setup = Setup::new(panel).await;
    let before = setup.heat.request();
    let at = setup.plan();

    // Too early: nothing may move yet.
    setup.tick(at - TimeDelta::hours(6)).await;
    assert_eq!(setup.step(), Some(ReadyStep::Waiting));
    assert!(setup.sim.keys().is_empty());
    assert_eq!(setup.pump.speed().await, PoolPumpSpeed::Off);

    setup.tick(at - TimeDelta::hours(1)).await;
    assert_eq!(setup.step(), Some(ReadyStep::Heating));
    assert_eq!(setup.pump.speed().await, PoolPumpSpeed::Low);
    assert!(setup.sim.panel().filter);
    let request = setup.heat.request();
    assert!(request.enabled);
    assert_eq!((request.pool_f, request.spa_f), (before.pool_f, 100.0));

    // The evening is over.
    setup.sim.switch(TargetMode::Pool).await.unwrap();
    setup.tick(at + TimeDelta::hours(2)).await;
    assert_eq!(setup.step(), None);
    assert_eq!(setup.heat.request(), before);
}

#[tokio::test(start_paused = true)]
async fn keeps_a_suitable_pump_speed() {
    let mut setup = Setup::new(Panel::new(PoolMode::Spa)).await;
    setup.pump.on(PoolPumpSpeed::Max).await.unwrap();
    let at = setup.plan();

    setup.tick(at).await;
    assert_eq!(setup.step(), Some(ReadyStep::Heating));
    assert_eq!(setup.pump.speed().await, PoolPumpSpeed::Max);
    assert!(setup.sim.keys().is_empty());
}

#[tokio::test(start_paused = true)]
async fn says_so_when_spa_mode_ends_too_soon() {
    let setup = Setup::new(Panel::new(PoolMode::Spa)).await;
    let at = setup.plan();
    setup.tick(at - TimeDelta::hours(1)).await;
    setup.sim.switch(TargetMode::Pool).await.unwrap();
    setup.tick(at - TimeDelta::minutes(30)).await;

    assert_eq!(setup.step(), Some(ReadyStep::Failed));
    assert!(!setup.heat.request().enabled);
}

#[tokio::test(start_paused = true)]
async fn cancelling_stops_the_heating_it_started() {
    let setup = Setup::new(Panel::new(PoolMode::Spa)).await;
    let at = setup.plan();
    setup.tick(at).await;
    assert!(setup.heat.request().enabled);

    setup.ready.cancel();
    assert!(!setup.heat.request().enabled);
    assert_eq!(setup.step(), None);
}

#[tokio::test(start_paused = true)]
async fn a_plan_cancelled_while_starting_never_heats() {
    let setup = Setup::new(Panel::new(PoolMode::Pool)).await;
    let at = setup.plan();
    let cancel = async {
        tokio::time::sleep(Duration::from_secs(20)).await;
        setup.ready.cancel();
    };
    tokio::join!(setup.tick(at), cancel);

    assert_eq!(setup.step(), None);
    assert!(!setup.heat.request().enabled);
}

#[tokio::test(start_paused = true)]
async fn leaves_a_persons_change_alone() {
    let setup = Setup::new(Panel::new(PoolMode::Spa)).await;
    let at = setup.plan();
    setup.tick(at).await;
    let theirs = HeatRequest {
        enabled: true,
        pool_f: 82.0,
        spa_f: 97.0,
    };
    setup.heat.set(theirs).unwrap();
    setup.tick(at).await;

    assert_eq!(setup.step(), None);
    assert_eq!(setup.heat.request(), theirs);
}

#[tokio::test(start_paused = true)]
async fn retries_a_few_times_and_then_gives_up() {
    let setup = Setup::new(Panel::new(PoolMode::Pool)).await;
    let at = setup.plan();
    setup.sim.panel().service = true;
    tokio::time::sleep(Duration::from_secs(10)).await;

    let start = at - TimeDelta::hours(1);
    setup.tick(start).await;
    setup.tick(start + TimeDelta::seconds(10)).await;
    setup.tick(start + TimeDelta::minutes(1)).await;
    assert_eq!(setup.step(), Some(ReadyStep::Starting));
    setup.tick(start + TimeDelta::minutes(2)).await;
    assert_eq!(setup.step(), Some(ReadyStep::Failed));
    assert!(setup.ready.status().unwrap().error.is_some());
    assert!(!setup.heat.request().enabled);
}

#[test]
fn refuses_impossible_plans() {
    let (_tx, rx) = watch::channel(PoolState::default());
    let settings = ThermostatSettings {
        max_spa_f: 102.0,
        ..SETTINGS.hydro.thermostat.clone()
    };
    let heat = HeatControl::new(&settings, Duration::from_secs(10));
    let ready = ReadyBy::new(PoolController::fake(rx), heat);
    let now = Utc::now();

    assert!(ready.set(now - TimeDelta::hours(1), 100.0).is_err());
    assert!(ready.set(now + TimeDelta::days(3), 100.0).is_err());
    assert!(ready.set(now + TimeDelta::hours(3), 103.0).is_err());
    assert!(ready.set(now + TimeDelta::hours(3), 102.0).is_ok());
}

#[test]
fn allows_more_time_for_colder_water_and_slower_heating() {
    use crate::hydro::pool_controller::state::Reading;

    let water = |spa: f32, pool: f32| {
        let reading = |value| {
            Some(Reading {
                value,
                at: std::time::Instant::now(),
            })
        };
        let mut state = PoolState::default();
        state.temperatures.spa = reading(spa);
        state.temperatures.pool = reading(pool);
        state
    };

    let warm = heating_time(100.0, &water(90.0, 90.0), Some(20.0));
    assert_eq!(warm, SETUP + TimeDelta::seconds(2070));
    // Yesterday's spa temperature says little; the pool's is a better guess.
    assert!(heating_time(100.0, &water(99.0, 60.0), Some(20.0)) > warm);
    assert!(heating_time(100.0, &water(90.0, 90.0), None) > warm);
    assert_eq!(heating_time(90.0, &water(95.0, 95.0), None), SETUP);

    // Never so early that the 6-hour limit comes before the guests.
    let at = Utc::now();
    assert_eq!(start_time(at, TimeDelta::hours(9)), at - MAX_LEAD);
}
