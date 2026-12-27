//! Listens to the pool controller (Goldline/Hayward Aqua Logic) over RS-485, and
//! presses its keys when `POOL_CONTROLLER_READ_ONLY` is `false`.
//! See `docs/pool-controller-integration.md`.

use std::{
    thread,
    time::{Duration, Instant},
};

use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
};

use crate::{config::PoolControllerConfig, hydro::heater::Heater};

use self::{
    control::{ControlError, Controls},
    link::UartLink,
    state::PoolState,
    status::PoolStatus,
};

pub mod bus;
pub mod control;
pub mod frame;
pub mod keys;
pub mod link;
mod mode_watch;
pub mod state;
pub mod status;

const RETRY_DELAY: Duration = Duration::from_secs(5);

/// A cheap handle to the latest state. Kept apart from `Hydro` so reading it
/// never waits for that lock.
#[derive(Clone)]
pub struct PoolController {
    enabled: bool,
    stale_after: Duration,
    state: watch::Receiver<PoolState>,
    /// `None` when read-only. The bus thread then has nowhere to get keys from.
    controls: Option<Controls>,
}

impl PoolController {
    /// Starts the reader if enabled. Problems are logged, never returned: a
    /// missing adapter must not stop the app.
    pub fn start(config: &PoolControllerConfig, heater: Heater, handle: Handle) -> Self {
        let (tx, rx) = watch::channel(PoolState::default());

        let (controls, keys) = if config.enabled && !config.read_only {
            let (keys_tx, keys) = mpsc::channel(1);
            let controls = Controls::new(rx.clone(), keys_tx, heater.clone(), handle.clone());
            (Some(controls), Some(keys))
        } else {
            (None, None)
        };

        if config.enabled {
            handle.spawn(mode_watch::run(rx.clone(), heater, controls.clone()));

            match config.port.clone() {
                Some(port) => {
                    let reader = thread::Builder::new()
                        .name("pool-controller".into())
                        .spawn(move || bus::run(|| UartLink::open(&port), tx, keys, RETRY_DELAY));

                    if let Err(e) = reader {
                        tracing::error!("Could not start the pool controller reader: {e}");
                    }
                }
                None => tracing::error!(
                    "POOL_CONTROLLER_ENABLED is set without POOL_CONTROLLER_PORT; not listening."
                ),
            }
        }

        Self {
            enabled: config.enabled,
            stale_after: Duration::from_secs(config.stale_secs),
            state: rx,
            controls,
        }
    }

    /// A controller for tests, fed by hand.
    #[cfg(test)]
    pub(in crate::hydro) fn fake(state: watch::Receiver<PoolState>) -> Self {
        Self {
            enabled: true,
            stale_after: Duration::from_secs(10),
            state,
            controls: None,
        }
    }

    pub fn controls(&self) -> Result<&Controls, ControlError> {
        self.controls.as_ref().ok_or(ControlError::ReadOnly)
    }

    /// A copy of the latest state.
    pub fn state(&self) -> PoolState {
        self.state.borrow().clone()
    }

    pub fn stale_after(&self) -> Duration {
        self.stale_after
    }

    pub fn status(&self) -> PoolStatus {
        PoolStatus {
            can_control: self.controls.is_some(),
            mode_change: self
                .controls
                .as_ref()
                .and_then(Controls::mode_change)
                .map(Into::into),
            ..PoolStatus::new(
                self.enabled,
                &self.state.borrow(),
                self.stale_after,
                Instant::now(),
            )
        }
    }
}
