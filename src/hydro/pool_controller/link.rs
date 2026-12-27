//! The serial port, behind a trait so the bus reader can be tested without one.

use std::{
    io,
    time::{Duration, Instant},
};

use anyhow::{ensure, Error};
use rppal::uart::{Parity, Uart};

const BAUD_RATE: u32 = 19_200;
const DATA_BITS: u8 = 8;
const STOP_BITS: u8 = 2;
const READ_TIMEOUT: Duration = Duration::from_millis(500);

pub trait SerialLink {
    /// Waits briefly for data. `Ok(0)` means nothing arrived in time; an error
    /// means the port has to be reopened.
    fn read(&mut self, buffer: &mut [u8]) -> Result<usize, Error>;

    /// Queues all of `bytes` for sending without waiting for them to go out.
    fn write(&mut self, bytes: &[u8]) -> Result<(), Error>;
}

pub struct UartLink {
    uart: Uart,
}

impl UartLink {
    pub fn open(path: &str) -> Result<Self, Error> {
        let mut uart = Uart::with_path(path, BAUD_RATE, Parity::None, DATA_BITS, STOP_BITS)?;
        uart.set_read_mode(0, READ_TIMEOUT)?;

        Ok(Self { uart })
    }
}

impl SerialLink for UartLink {
    fn read(&mut self, buffer: &mut [u8]) -> Result<usize, Error> {
        let started = Instant::now();
        let count = self.uart.read(buffer)?;
        check_disconnected(count, started.elapsed())?;

        Ok(count)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let count = self.uart.write(bytes)?;
        // The rest can't follow later: the time to answer would have passed.
        ensure!(count == bytes.len(), "only part of a key press was sent");

        Ok(())
    }
}

/// An unplugged USB adapter can make reads return "no data" at once instead of
/// failing. Without this the reader would spin on a dead port.
fn check_disconnected(count: usize, elapsed: Duration) -> Result<(), io::Error> {
    if count == 0 && elapsed < READ_TIMEOUT / 4 {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "serial port closed; is the adapter unplugged?",
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instant_empty_read_means_unplugged() {
        assert!(check_disconnected(0, Duration::from_millis(1)).is_err());
    }

    #[test]
    fn a_timeout_or_data_does_not() {
        assert!(check_disconnected(0, READ_TIMEOUT).is_ok());
        assert!(check_disconnected(1, Duration::ZERO).is_ok());
    }
}
