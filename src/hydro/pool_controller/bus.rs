//! Reads the bus on its own thread and publishes what it learns.

use std::{
    thread,
    time::{Duration, Instant},
};

use anyhow::Error;
use tokio::sync::watch::Sender;

use super::{frame::FrameDecoder, link::SerialLink, state::PoolState};

/// Runs until every receiver is gone. Nothing here may panic or give up: the
/// rest of the app, including the sump's flood protection, must not depend on
/// the adapter being present.
pub fn run<L, F>(mut open: F, state: Sender<PoolState>, retry_delay: Duration)
where
    L: SerialLink,
    F: FnMut() -> Result<L, Error>,
{
    // Log a problem once, not on every retry.
    let mut reported = false;

    while !state.is_closed() {
        let error = match open() {
            Ok(link) => {
                tracing::info!("Pool controller serial port opened.");
                reported = false;
                state.send_modify(|s| s.connected = true);
                let error = listen(link, &state);
                state.send_modify(|s| s.connected = false);
                error
            }
            Err(e) => Some(e),
        };

        let Some(error) = error else { return };

        if !reported {
            tracing::error!("Pool controller serial port unavailable, retrying: {error:#}");
            reported = true;
        }

        thread::sleep(retry_delay);
    }
}

/// Returns the error that ended the connection, or `None` when no one is
/// listening any more.
fn listen<L: SerialLink>(mut link: L, state: &Sender<PoolState>) -> Option<Error> {
    let mut decoder = FrameDecoder::default();
    let mut buffer = [0; 256];

    while !state.is_closed() {
        let count = match link.read(&mut buffer) {
            Ok(count) => count,
            Err(e) => return Some(e),
        };

        for byte in &buffer[..count] {
            if let Some(result) = decoder.push(*byte) {
                state.send_modify(|s| s.apply(result, Instant::now()));
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, sync::mpsc};

    use anyhow::anyhow;
    use tokio::sync::watch;

    use super::*;
    use crate::hydro::pool_controller::{
        frame::encode,
        state::{
            tests::{display_payload, led_payload},
            Led, PoolMode,
        },
    };

    /// Hands out each chunk in turn, then fails like an unplugged adapter.
    struct FakeLink(VecDeque<Vec<u8>>);

    impl SerialLink for FakeLink {
        fn read(&mut self, buffer: &mut [u8]) -> Result<usize, Error> {
            let chunk = self.0.pop_front().ok_or_else(|| anyhow!("unplugged"))?;
            buffer[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    fn panel_traffic() -> Vec<u8> {
        [
            encode([0x01, 0x01], &[]),
            encode([0x01, 0x02], &led_payload(&[Led::Spa, Led::Filter], &[])),
            encode([0x01, 0x03], &display_payload("Spa Temp 99°F", "")),
        ]
        .concat()
    }

    #[test]
    fn builds_state_however_the_bytes_are_split() {
        let traffic = panel_traffic();

        for size in [1, 2, 3, 7, traffic.len()] {
            let link = FakeLink(traffic.chunks(size).map(<[u8]>::to_vec).collect());
            let (tx, rx) = watch::channel(PoolState::default());

            assert!(listen(link, &tx).is_some());

            let state = rx.borrow().clone();
            assert_eq!(state.frames.valid, 3, "chunks of {size}");
            assert_eq!(state.leds.unwrap().value.mode(), Some(PoolMode::Spa));
            assert_eq!(state.temperatures.spa.unwrap().value, 99.0);
        }
    }

    #[test]
    fn reconnects_after_failures_and_stops_when_unused() {
        let (tx, rx) = watch::channel(PoolState::default());
        let (opened_tx, opened) = mpsc::channel();
        let mut attempts = 0;

        // Missing at first, then unplugged after each burst of traffic.
        let open = move || {
            attempts += 1;
            let _ = opened_tx.send(attempts);
            if attempts == 1 {
                return Err(anyhow!("no such port"));
            }
            Ok(FakeLink(VecDeque::from([panel_traffic()])))
        };
        let reader = thread::spawn(move || run(open, tx, Duration::from_millis(1)));

        // The fourth attempt starts only after two complete connections.
        while opened.recv_timeout(Duration::from_secs(5)).unwrap() < 4 {}
        assert!(rx.borrow().frames.valid >= 6);

        drop(rx);
        reader.join().unwrap();
    }

    #[test]
    fn reports_a_lost_port_as_disconnected() {
        let (tx, rx) = watch::channel(PoolState::default());
        let (failed_tx, failed) = mpsc::channel();
        let mut link = Some(FakeLink(VecDeque::from([panel_traffic()])));

        let open = move || {
            link.take().ok_or_else(|| {
                let _ = failed_tx.send(());
                anyhow!("gone")
            })
        };
        let reader = thread::spawn(move || run(open, tx, Duration::from_millis(1)));

        failed.recv_timeout(Duration::from_secs(5)).unwrap();
        let state = rx.borrow().clone();
        assert!(!state.connected);
        assert_eq!(state.temperatures.spa.unwrap().value, 99.0);

        drop(rx);
        reader.join().unwrap();
    }
}
