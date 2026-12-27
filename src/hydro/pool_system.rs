//! Everything about the pool that builds on its controller: the thermostat,
//! "spa ready by", alerts and history.

use tokio::runtime::Handle;

use crate::{
    config::Settings,
    hydro::{
        pool_alerts::{self, AlertBoard},
        pool_controller::PoolController,
        pool_heat::{self, HeatControl},
        pool_history,
        pool_ready::ReadyBy,
        Hydro,
    },
};

/// Kept apart from `Hydro` so reading it never waits for that lock.
#[derive(Clone)]
pub struct PoolSystem {
    pub controller: PoolController,
    pub alerts: AlertBoard,
    /// `None` when the thermostat is disabled.
    pub heat: Option<HeatControl>,
    /// `None` unless the server may both press buttons and switch the heater.
    pub ready: Option<ReadyBy>,
}

impl PoolSystem {
    pub fn start(settings: &Settings, hydro: &Hydro, handle: &Handle) -> Self {
        let config = &settings.hydro.pool_controller;
        let (heater, pump) = (&hydro.heater, &hydro.pool_pump);
        let controller = PoolController::start(config, heater.clone(), handle.clone());
        let mut system = Self {
            controller: controller.clone(),
            alerts: AlertBoard::default(),
            heat: None,
            ready: None,
        };

        // Without the controller there is nothing to record, warn about or
        // heat by.
        if !config.enabled {
            return system;
        }

        handle.spawn(pool_history::run(
            hydro.repo,
            controller.clone(),
            heater.clone(),
            pump.clone(),
        ));
        handle.spawn(pool_alerts::run(
            system.alerts.clone(),
            controller.clone(),
            pump.clone(),
            hydro.weather.clone(),
            config.email_alerts.then(|| settings.mailer.clone()),
        ));

        let thermostat = &settings.hydro.thermostat;
        if thermostat.enabled {
            let heat = HeatControl::new(thermostat, controller.stale_after());
            handle.spawn(pool_heat::run(
                heat.clone(),
                controller.clone(),
                heater.clone(),
                pump.clone(),
            ));

            if let (true, Ok(controls)) = (heat.owns_heater(), controller.controls()) {
                let ready = ReadyBy::new(controller.clone(), heat.clone());
                let run = ready
                    .clone()
                    .run(hydro.repo, controls.clone(), pump.clone());
                handle.spawn(run);
                system.ready = Some(ready);
            }
            system.heat = Some(heat);
        }

        system
    }

    /// Whether the thermostat, and nothing else, switches the heater.
    pub fn thermostat_owns_heater(&self) -> bool {
        self.heat.as_ref().is_some_and(HeatControl::owns_heater)
    }
}
