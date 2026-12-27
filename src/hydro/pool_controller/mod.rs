//! Listens to the pool controller (Goldline/Hayward Aqua Logic) over RS-485.
//! See `docs/pool-controller-integration.md`.
//!
//! Read-only: nothing in this module can transmit.

use std::{
    thread,
    time::{Duration, Instant},
};

use tokio::sync::watch;

use crate::config::PoolControllerConfig;

use self::{link::UartLink, state::PoolState, status::PoolStatus};

pub mod bus;
pub mod frame;
pub mod link;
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
}

impl PoolController {
    /// Starts the reader if enabled. Problems are logged, never returned: a
    /// missing adapter must not stop the app.
    pub fn start(config: &PoolControllerConfig) -> Self {
        let (tx, rx) = watch::channel(PoolState::default());

        if config.enabled {
            match config.port.clone() {
                Some(port) => {
                    let reader = thread::Builder::new()
                        .name("pool-controller".into())
                        .spawn(move || bus::run(|| UartLink::open(&port), tx, RETRY_DELAY));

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
        }
    }

    pub fn status(&self) -> PoolStatus {
        PoolStatus::new(
            self.enabled,
            &self.state.borrow(),
            self.stale_after,
            Instant::now(),
        )
    }
}
