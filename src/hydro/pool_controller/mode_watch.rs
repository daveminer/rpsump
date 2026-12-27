//! Looks after the equipment when the mode changes, whoever changed it: this
//! app, the remote, the panel, or the end of the spa's time limit.

use std::time::{Duration, Instant};

use tokio::{sync::watch, time::timeout_at};

use crate::hydro::heater::Heater;

use super::{
    control::{now, settles_at, Controls},
    state::{Led, PoolMode, PoolState, Reading},
};

/// The display counts whole minutes and shows them only every 20 seconds or
/// so. With this little left, a change to pool was the time running out.
const COUNTDOWN_OVER: Duration = Duration::from_secs(2 * 60);

/// The filter counts as on if it was lit this shortly before the change.
const FILTER_SEEN_WITHIN: Duration = Duration::from_secs(10);

/// Runs until the bus thread is gone. `controls` is `None` when read-only; the
/// heater is still looked after, since that is our own relay.
pub async fn run(
    mut state: watch::Receiver<PoolState>,
    heater: Heater,
    controls: Option<Controls>,
) {
    let mut mode: Option<Reading<PoolMode>> = None;
    let mut filter_lit_at: Option<Instant> = None;

    loop {
        let current = state.borrow_and_update().clone();

        if let Some(new) = current.mode_since.filter(|new| Some(*new) != mode) {
            // The first mode we hear of isn't a change, as far as we know.
            if let Some(old) = mode {
                let filter_was_on =
                    filter_lit_at.is_some_and(|at| at + FILTER_SEEN_WITHIN >= new.at);
                let timed_out = old.value == PoolMode::Spa
                    && new.value == PoolMode::Pool
                    && current
                        .countdown_left(old.at, new.at)
                        .is_some_and(|left| left <= COUNTDOWN_OVER);

                // Off, and kept off while the valves turn. Not turned back on.
                let _heater_hold = heater.hold_off().await;
                tracing::info!("Mode is now {:?}; the heater was turned off.", new.value);

                // The app's own switches restore the filter themselves.
                let restorer = controls.as_ref().filter(|c| !c.is_changing_mode());
                match restorer.filter(|_| timed_out && filter_was_on) {
                    Some(controls) => controls.restore_filter().await,
                    None => wait_until_settled(&mut state).await,
                }
            }
            mode = Some(new);
            // Changes made during the wait are picked up right away.
            continue;
        }

        if let Some(leds) = current.leds.filter(|r| r.value.is_lit(Led::Filter)) {
            filter_lit_at = Some(leds.at);
        }

        if state.changed().await.is_err() {
            return;
        }
    }
}

async fn wait_until_settled(state: &mut watch::Receiver<PoolState>) {
    loop {
        let settles_at = settles_at(&state.borrow_and_update());
        let Some(settles_at) = settles_at.filter(|at| now() < *at) else {
            return;
        };

        // Only an earlier wake-up means there is something new to look at.
        if let Ok(Err(_)) = timeout_at(settles_at.into(), state.changed()).await {
            tokio::time::sleep_until(settles_at.into()).await;
            return;
        }
    }
}
