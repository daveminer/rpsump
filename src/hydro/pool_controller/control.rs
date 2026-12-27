//! Lights, filter and pool/spa switching, by pressing keys and
//! watching the panel's LEDs.
//!
//! Presses can be lost and every key is a toggle or a cycle, so the rule
//! throughout is: press once, read the panel, and only then decide what's next.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::{
    runtime::Handle,
    sync::{mpsc, oneshot, watch, OwnedMutexGuard},
    time::timeout_at,
};

use crate::hydro::heater::Heater;

use super::{
    keys::{Key, KeyPress},
    state::{Blocked, Led, Leds, PoolMode, PoolState, Reading},
};

/// Presses per change before giving up. Some are expected to be lost.
const MAX_PRESSES: usize = 5;

/// The same while someone waits for an answer: the web app hangs up after 15 s.
const MAX_PRESSES_WHILE_WAITING: usize = 3;

/// The controller asks for keys about every 100 ms.
const SEND_WITHIN: Duration = Duration::from_secs(1);

/// The real panel updates its LEDs within 0.1 s of a press that registers.
/// This also allows for two of its regular updates, 2 s apart.
const CONFIRM_WITHIN: Duration = Duration::from_millis(4500);

/// How long the controller holds the filter off while the valves turn, unless
/// its display says longer ("Filter Off 35sec", recorded 2026-12-26).
const VALVE_TIME: Duration = Duration::from_secs(35);

/// Added to the valve time before touching the filter.
const VALVE_MARGIN: Duration = Duration::from_secs(10);

/// A longer time on the display than this is taken as a misreading.
const MAX_VALVE_TIME: Duration = Duration::from_secs(300);

/// Spillover is not offered: this controller doesn't seem to have it enabled,
/// and looking for a mode that isn't there would cycle the valves.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TargetMode {
    Pool,
    Spa,
}

impl From<TargetMode> for PoolMode {
    fn from(target: TargetMode) -> Self {
        match target {
            TargetMode::Pool => PoolMode::Pool,
            TargetMode::Spa => PoolMode::Spa,
        }
    }
}

/// Things with an on/off key and an LED. The names are what is wired up here;
/// the keys are labelled Lights, Aux1 and Filter.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Equipment {
    SpaLight,
    PoolLight,
    Filter,
}

impl Equipment {
    fn key_and_led(self) -> (Key, Led) {
        match self {
            Equipment::SpaLight => (Key::Lights, Led::Lights),
            Equipment::PoolLight => (Key::Aux1, Led::Aux1),
            Equipment::Filter => (Key::Filter, Led::Filter),
        }
    }
}

/// Keys that move through the panel's menus. No LED shows their effect, so the
/// person pressing has to watch the display.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum MenuKey {
    Menu,
    Left,
    Right,
    Plus,
    Minus,
}

impl From<MenuKey> for Key {
    fn from(key: MenuKey) -> Self {
        match key {
            MenuKey::Menu => Key::Menu,
            MenuKey::Left => Key::Left,
            MenuKey::Right => Key::Right,
            MenuKey::Plus => Key::Plus,
            MenuKey::Minus => Key::Minus,
        }
    }
}

#[derive(Clone, Copy, Debug, Error, PartialEq)]
pub enum ControlError {
    #[error("Pool controls are turned off on the server.")]
    ReadOnly,
    #[error("Another pool change is still running.")]
    Busy,
    #[error("The valves may still be turning. Try again in a minute.")]
    ValvesTurning,
    #[error("The pool controller doesn't show a clear mode.")]
    UnclearMode,
    #[error(transparent)]
    Blocked(#[from] Blocked),
    #[error("The pool controller didn't react to the button.")]
    NoReaction,
    #[error("The mode was changed somewhere else during the switch.")]
    ChangedElsewhere,
    #[error("The Configuration menu can only be changed at the panel.")]
    ConfigurationMenu,
    #[error("The filter didn't come back on. Check it at the panel.")]
    FilterStayedOff,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    AlreadyDone,
    /// For a mode change: started, and still running.
    Changed,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Step {
    /// Pressing the key and waiting for the panel to show the new mode.
    Selecting,
    /// The controller keeps the filter off so the valves can turn fully.
    ValvesTurning,
    RestoringFilter,
    Done,
    Failed,
}

/// The latest mode change this app made or finished off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModeChange {
    pub target: TargetMode,
    pub step: Step,
    pub error: Option<ControlError>,
}

/// Cheap to clone; clones share the same bus and the same "busy" state.
#[derive(Clone)]
pub struct Controls {
    state: watch::Receiver<PoolState>,
    keys: mpsc::Sender<KeyPress>,
    heater: Heater,
    /// Changes outlive the web request that asked for them.
    handle: Handle,
    /// Held for the whole of a change, so there is only ever one.
    busy: Arc<tokio::sync::Mutex<()>>,
    mode_change: Arc<Mutex<Option<ModeChange>>>,
}

impl Controls {
    pub fn new(
        state: watch::Receiver<PoolState>,
        keys: mpsc::Sender<KeyPress>,
        heater: Heater,
        handle: Handle,
    ) -> Self {
        Self {
            state,
            keys,
            heater,
            handle,
            busy: Arc::default(),
            mode_change: Arc::default(),
        }
    }

    pub fn mode_change(&self) -> Option<ModeChange> {
        *self.lock_mode_change()
    }

    /// Returns once the LED confirms it.
    pub async fn set(&self, equipment: Equipment, on: bool) -> Result<Outcome, ControlError> {
        let turn = self.take_turn()?;
        if equipment == Equipment::Filter && self.valves_may_be_turning() {
            return Err(ControlError::ValvesTurning);
        }

        let (key, led) = equipment.key_and_led();
        let controls = self.clone();

        // On its own task, so a browser that hangs up can't stop it half way.
        let task = self.handle.spawn(async move {
            let _turn = turn;
            // The heater must not run without water moving through it.
            let _heater_hold = match (equipment, on) {
                (Equipment::Filter, false) => Some(controls.heater.hold_off().await),
                _ => None,
            };
            controls
                .press_until(key, led, on, MAX_PRESSES_WHILE_WAITING)
                .await
        });

        task.await.unwrap_or_else(|e| {
            tracing::error!("Change stopped unexpectedly: {e}");
            Err(ControlError::NoReaction)
        })
    }

    /// Presses a menu key once. A lost press is not repeated: only the person
    /// watching the display can tell.
    pub async fn press_menu_key(&self, key: MenuKey) -> Result<(), ControlError> {
        let _turn = self.take_turn()?;
        self.leds()?;

        // It is locked, but someone may have unlocked it at the panel. It can
        // reset the whole system.
        if matches!(key, MenuKey::Plus | MenuKey::Minus) && self.shows_configuration_menu() {
            return Err(ControlError::ConfigurationMenu);
        }

        match self.press(key.into()).await? {
            true => Ok(()),
            false => Err(ControlError::NoReaction),
        }
    }

    fn shows_configuration_menu(&self) -> bool {
        let state = self.state.borrow();
        let display = state.display.as_ref();
        display.is_some_and(|d| d.value.join(" ").to_lowercase().contains("config"))
    }

    /// Checks that a switch is possible and starts it. Follow it through
    /// `mode_change`.
    pub fn start_mode_change(&self, target: TargetMode) -> Result<Outcome, ControlError> {
        let turn = self.take_turn()?;
        let leds = self.leds()?.value;
        let mode = leds.mode().ok_or(ControlError::UnclearMode)?;

        // Someone may have just switched at the panel. The filter is then off
        // only for the moment, and would wrongly look as if it had been off.
        if self.valves_may_be_turning() {
            return Err(ControlError::ValvesTurning);
        }

        if mode == target.into() {
            return Ok(Outcome::AlreadyDone);
        }

        self.set_step(target, Step::Selecting, None);

        let controls = self.clone();
        self.handle.spawn(async move {
            let _turn = turn;
            let filter_was_on = leds.is_lit(Led::Filter);
            let result = controls.change_mode(target, mode, filter_was_on).await;

            controls.finish(target, result);
        });

        Ok(Outcome::Changed)
    }

    async fn change_mode(
        &self,
        target: TargetMode,
        from: PoolMode,
        filter_was_on: bool,
    ) -> Result<(), ControlError> {
        // Off, and kept off until this returns. It is not turned back on.
        let _heater_hold = self.heater.hold_off().await;

        self.select_mode(target.into(), from).await?;

        self.set_step(target, Step::ValvesTurning, None);
        self.wait_for_valves(target.into()).await?;

        if filter_was_on {
            self.turn_filter_on(target).await?;
        }

        Ok(())
    }

    async fn turn_filter_on(&self, target: TargetMode) -> Result<(), ControlError> {
        self.set_step(target, Step::RestoringFilter, None);

        let pressed = self.press_until(Key::Filter, Led::Filter, true, MAX_PRESSES);
        match pressed.await {
            Ok(_) => Ok(()),
            Err(ControlError::NoReaction) => Err(ControlError::FilterStayedOff),
            Err(e) => Err(e),
        }
    }

    /// Whether a switch asked for through this app is still running.
    pub fn is_changing_mode(&self) -> bool {
        self.mode_change()
            .is_some_and(|change| !matches!(change.step, Step::Done | Step::Failed))
    }

    /// For when the spa's time ran out and the controller went back to pool by
    /// itself: waits for the valves, then turns the filter on.
    pub(super) async fn restore_filter(&self) {
        // A light change may be finishing. A mode change can't have started: it
        // is refused while the valves turn.
        let _turn = self.busy.lock().await;
        let target = TargetMode::Pool;
        self.set_step(target, Step::ValvesTurning, None);

        let result = match self.wait_for_valves(target.into()).await {
            Ok(()) => self.turn_filter_on(target).await,
            Err(e) => Err(e),
        };
        self.finish(target, result);
    }

    fn finish(&self, target: TargetMode, result: Result<(), ControlError>) {
        match result {
            Ok(()) => {
                tracing::info!("Switched to {target:?}.");
                self.set_step(target, Step::Done, None);
            }
            Err(e) => {
                tracing::error!("Could not finish switching to {target:?}: {e}");
                self.set_step(target, Step::Failed, Some(e));
            }
        }
    }

    /// The key cycles through the modes, so it can take more than one press
    /// even when none are lost.
    async fn select_mode(&self, target: PoolMode, from: PoolMode) -> Result<(), ControlError> {
        let mut mode = from;

        for _ in 0..MAX_PRESSES {
            let changed = self
                .press_and_watch(Key::PoolSpa, |leds| {
                    leds.mode().is_some_and(|shown| shown != mode)
                })
                .await?;

            // Unclear is not the same as unchanged: don't press again.
            mode = changed
                .unwrap_or(self.leds()?.value)
                .mode()
                .ok_or(ControlError::UnclearMode)?;

            if mode == target {
                return Ok(());
            }
        }

        Err(ControlError::NoReaction)
    }

    /// Waits out the valves without pressing anything, however the LEDs look.
    async fn wait_for_valves(&self, target: PoolMode) -> Result<(), ControlError> {
        let mut state = self.state.clone();

        // Recalculated each time: the display may turn out to ask for longer.
        while let Some(settles_at) = self.settles_at().filter(|at| now() < *at) {
            // An error means the bus thread is gone, so no news will ever come.
            if let Ok(Err(_)) = timeout_at(settles_at.into(), state.changed()).await {
                return Err(Blocked::NoContact.into());
            }

            match self.leds() {
                Ok(leds) if leds.value.mode().is_some_and(|mode| mode != target) => {
                    return Err(ControlError::ChangedElsewhere);
                }
                Err(e @ Blocked::LockedOut) => return Err(e.into()),
                // Lost contact may come back before the wait is over.
                _ => {}
            }
        }

        match self.leds()?.value.mode() {
            Some(mode) if mode == target => Ok(()),
            Some(_) => Err(ControlError::ChangedElsewhere),
            None => Err(ControlError::UnclearMode),
        }
    }

    /// Presses a toggle key until its LED is as wanted.
    async fn press_until(
        &self,
        key: Key,
        led: Led,
        on: bool,
        max_presses: usize,
    ) -> Result<Outcome, ControlError> {
        if self.leds()?.value.is_lit(led) == on {
            return Ok(Outcome::AlreadyDone);
        }

        for _ in 0..max_presses {
            let changed = self.press_and_watch(key, |leds| leds.is_lit(led) == on);
            if changed.await?.is_some() {
                return Ok(Outcome::Changed);
            }
        }

        Err(ControlError::NoReaction)
    }

    /// Presses once, then waits for LEDs that match. `None` means the panel
    /// has reported since and still doesn't match, so the press was lost.
    async fn press_and_watch(
        &self,
        key: Key,
        matches: impl Fn(&Leds) -> bool,
    ) -> Result<Option<Leds>, ControlError> {
        // It may have changed since the caller looked.
        let before = self.leds()?.value;
        if matches(&before) {
            return Ok(Some(before));
        }

        self.press(key).await?;

        // Watch even if it seems not to have been sent: it could have gone out
        // at the last moment, and pressing twice would undo it.
        let pressed = now();
        let deadline = pressed + CONFIRM_WITHIN;
        let mut state = self.state.clone();
        loop {
            let leds = self.leds()?;
            if matches(&leds.value) {
                return Ok(Some(leds.value));
            }

            let waited = timeout_at(deadline.into(), state.changed()).await;
            if !matches!(waited, Ok(Ok(()))) {
                break;
            }
        }

        // Without news from the panel since, there's no telling if it worked.
        if self.leds()?.at <= pressed {
            return Err(Blocked::NoContact.into());
        }

        Ok(None)
    }

    /// Hands one press to the bus thread. False if it wasn't sent in time.
    async fn press(&self, key: Key) -> Result<bool, ControlError> {
        let (sent, was_sent) = oneshot::channel();
        let expires = now() + SEND_WITHIN;
        let press = KeyPress { key, expires, sent };
        // The queue is only ever full while the port is closed.
        self.keys.try_send(press).map_err(|_| Blocked::NoContact)?;

        let was_sent = matches!(timeout_at(expires.into(), was_sent).await, Ok(Ok(())));
        if !was_sent {
            tracing::warn!("The pool controller gave no chance to press {key:?}.");
        }

        Ok(was_sent)
    }

    fn valves_may_be_turning(&self) -> bool {
        self.settles_at().is_some_and(|at| now() < at)
    }

    /// Separate, so the state isn't locked while the caller waits.
    fn settles_at(&self) -> Option<Instant> {
        settles_at(&self.state.borrow())
    }

    fn leds(&self) -> Result<Reading<Leds>, Blocked> {
        self.state.borrow().usable_leds(now())
    }

    fn take_turn(&self) -> Result<OwnedMutexGuard<()>, ControlError> {
        let busy = self.busy.clone();
        busy.try_lock_owned().map_err(|_| ControlError::Busy)
    }

    fn set_step(&self, target: TargetMode, step: Step, error: Option<ControlError>) {
        *self.lock_mode_change() = Some(ModeChange {
            target,
            step,
            error,
        });
    }

    fn lock_mode_change(&self) -> MutexGuard<'_, Option<ModeChange>> {
        self.mode_change
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// When the valves have certainly finished after the last mode change, whoever
/// made it. `None` if no mode has been seen.
pub(super) fn settles_at(state: &PoolState) -> Option<Instant> {
    let changed = state.mode_since?;
    let shown = state
        .filter_off_time
        .filter(|r| r.at >= changed.at && r.value <= MAX_VALVE_TIME)
        .map_or(Duration::ZERO, |r| r.value);

    Some(changed.at + shown.max(VALVE_TIME) + VALVE_MARGIN)
}

/// Tokio's clock, so that tests can skip the waiting.
pub(super) fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}

#[cfg(test)]
#[path = "control_tests.rs"]
pub(in crate::hydro) mod tests;
