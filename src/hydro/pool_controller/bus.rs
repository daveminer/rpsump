//! Reads the bus on its own thread, publishes what it learns, and sends key
//! presses when it is our turn to speak.

use std::{
    thread,
    time::{Duration, Instant},
};

use anyhow::Error;
use tokio::sync::{mpsc, watch::Sender};

use super::{
    frame::FrameDecoder,
    keys::KeyPress,
    link::SerialLink,
    state::{PoolState, KEEP_ALIVE},
};

/// Runs until every receiver is gone. Nothing here may panic or give up: the
/// rest of the app, including the sump's flood protection, must not depend on
/// the adapter being present.
///
/// Without `keys`, nothing is ever sent.
pub fn run<L, F>(
    mut open: F,
    state: Sender<PoolState>,
    mut keys: Option<mpsc::Receiver<KeyPress>>,
    retry_delay: Duration,
) where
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
                let error = listen(link, &state, keys.as_mut());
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
fn listen<L: SerialLink>(
    mut link: L,
    state: &Sender<PoolState>,
    mut keys: Option<&mut mpsc::Receiver<KeyPress>>,
) -> Option<Error> {
    let mut decoder = FrameDecoder::default();
    let mut buffer = [0; 256];

    while !state.is_closed() {
        let count = match link.read(&mut buffer) {
            Ok(count) => count,
            Err(e) => return Some(e),
        };

        // A keep-alive asks whether a key was pressed. Answer only if it is the
        // very last thing received; otherwise the bus has already moved on.
        let mut our_turn = false;

        for byte in &buffer[..count] {
            our_turn = false;
            if let Some(result) = decoder.push(*byte) {
                our_turn = result.as_ref().is_ok_and(|frame| frame.kind == KEEP_ALIVE);
                state.send_modify(|s| s.apply(result, Instant::now()));
            }
        }

        // A full buffer means more is waiting to be read.
        if our_turn && count < buffer.len() {
            if let Some(press) = keys.as_deref_mut().and_then(|keys| next_press(keys, state)) {
                if let Err(e) = link.write(&press.key.frame()) {
                    return Some(e);
                }
                let _ = press.sent.send(());
                tracing::info!("Pressed {:?} on the pool controller.", press.key);
            }
        }
    }

    None
}

/// The next press that is still wanted and allowed. Others are dropped, which
/// tells whoever asked that they were not sent.
fn next_press(keys: &mut mpsc::Receiver<KeyPress>, state: &Sender<PoolState>) -> Option<KeyPress> {
    while let Ok(press) = keys.try_recv() {
        let now = Instant::now();
        let wanted = now < press.expires && !press.sent.is_closed();

        if wanted && state.borrow().usable_leds(now).is_ok() {
            return Some(press);
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{mpsc, Arc, Mutex},
    };

    use anyhow::anyhow;
    use rstest::rstest;
    use tokio::sync::{oneshot, watch};

    use super::*;
    use crate::hydro::pool_controller::{
        frame::encode,
        keys::Key,
        state::{
            tests::{display_payload, led_payload},
            Led, PoolMode,
        },
    };

    /// Hands out each chunk in turn, then fails like an unplugged adapter.
    /// Remembers what was written.
    #[derive(Default)]
    struct FakeLink {
        chunks: VecDeque<Vec<u8>>,
        written: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    impl FakeLink {
        fn new(chunks: impl IntoIterator<Item = Vec<u8>>) -> Self {
            Self {
                chunks: chunks.into_iter().collect(),
                ..Default::default()
            }
        }
    }

    impl SerialLink for FakeLink {
        fn read(&mut self, buffer: &mut [u8]) -> Result<usize, Error> {
            let chunk = self
                .chunks
                .pop_front()
                .ok_or_else(|| anyhow!("unplugged"))?;
            buffer[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }

        fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
            self.written.lock().unwrap().push(bytes.to_vec());
            Ok(())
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
            let link = FakeLink::new(traffic.chunks(size).map(<[u8]>::to_vec));
            let (tx, rx) = watch::channel(PoolState::default());

            assert!(listen(link, &tx, None).is_some());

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
            Ok(FakeLink::new([panel_traffic()]))
        };
        let reader = thread::spawn(move || run(open, tx, None, Duration::from_millis(1)));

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
        let mut link = Some(FakeLink::new([panel_traffic()]));

        let open = move || {
            link.take().ok_or_else(|| {
                let _ = failed_tx.send(());
                anyhow!("gone")
            })
        };
        let reader = thread::spawn(move || run(open, tx, None, Duration::from_millis(1)));

        failed.recv_timeout(Duration::from_secs(5)).unwrap();
        let state = rx.borrow().clone();
        assert!(!state.connected);
        assert_eq!(state.temperatures.spa.unwrap().value, 99.0);

        drop(rx);
        reader.join().unwrap();
    }

    fn keep_alive() -> Vec<u8> {
        encode(KEEP_ALIVE, &[])
    }

    fn leds(on: &[Led]) -> Vec<u8> {
        encode([0x01, 0x02], &led_payload(on, &[]))
    }

    /// Plays `chunks` with one light press waiting. Returns what was written
    /// and whether the requester was told it was sent.
    fn play(chunks: Vec<Vec<u8>>, valid_for: Duration) -> (Vec<Vec<u8>>, bool) {
        let link = FakeLink::new(chunks);
        let written = link.written.clone();
        let (tx, _rx) = watch::channel(PoolState {
            connected: true,
            ..Default::default()
        });
        let (keys_tx, mut keys) = tokio::sync::mpsc::channel(1);
        let (sent, mut was_sent) = oneshot::channel();
        keys_tx
            .try_send(KeyPress {
                key: Key::Lights,
                expires: Instant::now() + valid_for,
                sent,
            })
            .unwrap();

        listen(link, &tx, Some(&mut keys));

        let written = written.lock().unwrap().clone();
        (written, was_sent.try_recv().is_ok())
    }

    const SOON: Duration = Duration::from_secs(60);

    #[test]
    fn answers_a_keep_alive_once() {
        let chunks = vec![leds(&[Led::Pool]), keep_alive(), keep_alive()];
        assert_eq!(play(chunks, SOON), (vec![Key::Lights.frame()], true));
    }

    #[rstest]
    #[case::not_asked(vec![leds(&[Led::Pool])])]
    #[case::too_late(vec![leds(&[Led::Pool]), [keep_alive(), leds(&[Led::Pool])].concat()])]
    #[case::next_frame_started(vec![leds(&[Led::Pool]), [keep_alive(), vec![0x10]].concat()])]
    #[case::state_unknown(vec![keep_alive()])]
    #[case::service(vec![leds(&[Led::Pool, Led::Service]), keep_alive()])]
    #[case::system_off(vec![leds(&[Led::SystemOff]), keep_alive()])]
    fn stays_silent(#[case] chunks: Vec<Vec<u8>>) {
        assert_eq!(play(chunks, SOON), (vec![], false));
    }

    #[test]
    fn never_sends_an_expired_press() {
        let chunks = vec![leds(&[Led::Pool]), keep_alive()];
        assert_eq!(play(chunks, Duration::ZERO), (vec![], false));
    }
}
