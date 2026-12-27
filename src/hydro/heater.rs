use crate::hydro::gpio::Gpio;
use crate::{config::HeaterConfig, hydro::control::Control};
use anyhow::Error;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

#[derive(Clone)]
pub struct Heater {
    pub control: Control,
    held_off: Arc<AtomicBool>,
}

/// Keeps the heater off until dropped. Only one may exist at a time.
#[must_use]
pub struct HeaterHold(Arc<AtomicBool>);

impl Drop for HeaterHold {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl Heater {
    pub fn new(config: &HeaterConfig, gpio: &dyn Gpio) -> Result<Self, Error> {
        let control = Control::new("Pool Heater".into(), config.control_pin, gpio)?;
        Ok(Self {
            control,
            held_off: Arc::default(),
        })
    }

    /// Returns false, leaving the heater off, while something holds it off.
    #[must_use]
    pub async fn on(&mut self) -> bool {
        let pin = self.control.pin.clone();
        let mut lock = pin.lock().await;

        // Checked under the pin's lock, so it can't race with `hold_off`.
        if self.held_off.load(Ordering::SeqCst) {
            return false;
        }

        lock.on();
        true
    }

    /// Turns the heater off and refuses to turn it on until the hold is
    /// dropped. Dropping it does not turn the heater back on.
    pub async fn hold_off(&self) -> HeaterHold {
        let mut lock = self.control.lock().await;

        self.held_off.store(true, Ordering::SeqCst);
        lock.off();

        HeaterHold(self.held_off.clone())
    }

    pub async fn off(&mut self) {
        let pin = self.control.pin.clone();
        let mut lock = pin.lock().await;

        lock.off();
    }

    pub async fn is_on(&self) -> bool {
        let lock = self.control.lock().await;

        lock.is_on()
    }

    pub async fn is_off(&self) -> bool {
        let lock = self.control.lock().await;

        lock.is_off()
    }
}
