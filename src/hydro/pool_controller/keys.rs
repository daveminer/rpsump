//! The keys we may press, and how a press reaches the bus thread.

use std::time::Instant;

use tokio::sync::oneshot;

use super::frame::encode;

/// "Key press from a remote wired panel." Service mode locks these out, which
/// is why we don't pretend to be the main unit's own panel (`00 02`).
const REMOTE_KEY: [u8; 2] = [0x00, 0x03];

/// Every key the app is able to press. `SERVICE` is left out on purpose: it
/// also selects System Off, which overrides freeze protection.
///
/// All of these toggle or cycle, so never press one without knowing the
/// current state, and never repeat one without reading the state again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    PoolSpa,
    Filter,
    Lights,
}

impl Key {
    fn code(self) -> u16 {
        match self {
            Key::PoolSpa => 0x0040,
            Key::Filter => 0x0080,
            Key::Lights => 0x0100,
        }
    }

    /// The bytes of one press. The code is sent twice.
    pub fn frame(self) -> Vec<u8> {
        let code = self.code().to_le_bytes();
        encode(REMOTE_KEY, &[code, code].concat())
    }
}

/// A request for the bus thread to press a key once.
#[derive(Debug)]
pub struct KeyPress {
    pub key: Key,
    /// Never sent after this. A late press of a toggle could undo something
    /// that has changed since.
    pub expires: Instant,
    /// Told once the bytes are written. Dropped without a word if they won't be.
    pub sent: oneshot::Sender<()>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    // The vectors in docs/pool-controller-integration.md.
    #[rstest]
    #[case(Key::Lights, &[0x10, 0x02, 0x00, 0x03, 0x00, 0x01, 0x00, 0x01, 0x00, 0x17, 0x10, 0x03])]
    #[case(Key::PoolSpa, &[0x10, 0x02, 0x00, 0x03, 0x40, 0x00, 0x40, 0x00, 0x00, 0x95, 0x10, 0x03])]
    #[case(Key::Filter, &[0x10, 0x02, 0x00, 0x03, 0x80, 0x00, 0x80, 0x00, 0x01, 0x15, 0x10, 0x03])]
    fn frames_match_the_documented_bytes(#[case] key: Key, #[case] expected: &[u8]) {
        assert_eq!(key.frame(), expected);
    }
}
