//! Framing for the pool controller's RS-485 bus. Pure; no I/O.
//!
//! ```text
//! 10 02 | type (2) | payload | checksum (2, big-endian) | 10 03
//! ```
//!
//! The checksum is the sum of every byte from `10 02` to the end of the
//! payload. A `10` in the type, payload or checksum is followed by an inserted
//! `00`, so `10 02` and `10 03` only ever mean start and end.

use thiserror::Error;

const DLE: u8 = 0x10;
const STX: u8 = 0x02;
const ETX: u8 = 0x03;

const TYPE_LEN: usize = 2;
const CHECKSUM_LEN: usize = 2;

/// The published limit is 61 bytes, but newer controllers also send a longer
/// display frame. This only stops a corrupted stream from growing the buffer.
const MAX_LEN: usize = 512;

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub kind: [u8; TYPE_LEN],
    pub payload: Vec<u8>,
}

#[derive(Debug, Error, PartialEq)]
pub enum FrameError {
    #[error("checksum mismatch: expected {expected:#06x}, received {received:#06x}")]
    Checksum { expected: u16, received: u16 },
    #[error("malformed frame")]
    Malformed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Position {
    /// Outside a frame, waiting for `10`.
    #[default]
    Outside,
    /// Outside a frame, after a `10`.
    OutsideEscape,
    Inside,
    /// Inside a frame, after a `10`.
    InsideEscape,
}

/// Turns a byte stream into frames. It can start anywhere in the stream, and
/// recovers at the next frame start after bad data.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    position: Position,
    content: Vec<u8>,
}

impl FrameDecoder {
    /// Consumes one byte; returns a result when that byte ends a frame or
    /// makes the current one invalid.
    pub fn push(&mut self, byte: u8) -> Option<Result<Frame, FrameError>> {
        match (self.position, byte) {
            (Position::Outside, DLE) => self.position = Position::OutsideEscape,
            (Position::Outside, _) => {}

            (Position::OutsideEscape, STX) => self.start(),
            (Position::OutsideEscape, DLE) => {}
            (Position::OutsideEscape, _) => self.position = Position::Outside,

            (Position::Inside, DLE) => self.position = Position::InsideEscape,
            (Position::Inside, _) => return self.append(byte),

            (Position::InsideEscape, 0) => {
                self.position = Position::Inside;
                return self.append(DLE);
            }
            (Position::InsideEscape, ETX) => {
                self.position = Position::Outside;
                return Some(self.finish());
            }
            // The end of the previous frame was lost.
            (Position::InsideEscape, STX) => {
                self.start();
                return Some(Err(FrameError::Malformed));
            }
            (Position::InsideEscape, _) => {
                self.position = Position::Outside;
                return Some(Err(FrameError::Malformed));
            }
        }

        None
    }

    fn start(&mut self) {
        self.content.clear();
        self.position = Position::Inside;
    }

    fn append(&mut self, byte: u8) -> Option<Result<Frame, FrameError>> {
        if self.content.len() == MAX_LEN {
            self.position = Position::Outside;
            return Some(Err(FrameError::Malformed));
        }

        self.content.push(byte);
        None
    }

    fn finish(&mut self) -> Result<Frame, FrameError> {
        if self.content.len() < TYPE_LEN + CHECKSUM_LEN {
            return Err(FrameError::Malformed);
        }

        let (body, sum) = self.content.split_at(self.content.len() - CHECKSUM_LEN);
        let received = u16::from_be_bytes([sum[0], sum[1]]);
        let expected = checksum(body);

        if received != expected {
            return Err(FrameError::Checksum { expected, received });
        }

        Ok(Frame {
            kind: [body[0], body[1]],
            payload: body[TYPE_LEN..].to_vec(),
        })
    }
}

fn checksum(body: &[u8]) -> u16 {
    body.iter()
        .fold(u16::from(DLE) + u16::from(STX), |sum, byte| {
            sum.wrapping_add(u16::from(*byte))
        })
}

/// Builds the bytes the controller would send. Test-only for now: the app has
/// no way to transmit.
#[cfg(test)]
pub(crate) fn encode(kind: [u8; TYPE_LEN], payload: &[u8]) -> Vec<u8> {
    let mut body = kind.to_vec();
    body.extend_from_slice(payload);
    let sum = checksum(&body);
    body.extend_from_slice(&sum.to_be_bytes());

    let mut bytes = vec![DLE, STX];
    for byte in body {
        bytes.push(byte);
        if byte == DLE {
            bytes.push(0);
        }
    }
    bytes.extend_from_slice(&[DLE, ETX]);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    const KEEP_ALIVE: [u8; 8] = [0x10, 0x02, 0x01, 0x01, 0x00, 0x14, 0x10, 0x03];

    fn decode(bytes: &[u8]) -> Vec<Result<Frame, FrameError>> {
        let mut decoder = FrameDecoder::default();
        bytes.iter().filter_map(|b| decoder.push(*b)).collect()
    }

    fn keep_alive() -> Result<Frame, FrameError> {
        Ok(Frame {
            kind: [0x01, 0x01],
            payload: vec![],
        })
    }

    // Vectors from docs/pool-controller-integration.md.
    #[rstest]
    #[case::keep_alive(&KEEP_ALIVE, [0x01, 0x01], &[])]
    #[case::lights(
        &[0x10, 0x02, 0x00, 0x03, 0x00, 0x01, 0x00, 0x01, 0x00, 0x17, 0x10, 0x03],
        [0x00, 0x03], &[0x00, 0x01, 0x00, 0x01]
    )]
    #[case::two_byte_checksum(
        &[0x10, 0x02, 0x00, 0x03, 0x80, 0x00, 0x80, 0x00, 0x01, 0x15, 0x10, 0x03],
        [0x00, 0x03], &[0x80, 0x00, 0x80, 0x00]
    )]
    #[case::escaped_payload(
        &[0x10, 0x02, 0x00, 0x03, 0x10, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x35, 0x10, 0x03],
        [0x00, 0x03], &[0x10, 0x00, 0x10, 0x00]
    )]
    fn matches_known_frames(#[case] bytes: &[u8], #[case] kind: [u8; 2], #[case] payload: &[u8]) {
        let expected = Frame {
            kind,
            payload: payload.to_vec(),
        };

        assert_eq!(decode(bytes), vec![Ok(expected)]);
        assert_eq!(encode(kind, payload), bytes);
    }

    #[test]
    fn round_trips_an_escaped_checksum() {
        // 12 + 01 + 01 + fc = 0110, so the checksum itself contains a 10.
        let bytes = encode([0x01, 0x01], &[0xfc]);
        assert_eq!(bytes[5..], [0x01, 0x10, 0x00, 0x10, 0x03]);
        assert_eq!(
            decode(&bytes),
            vec![Ok(Frame {
                kind: [0x01, 0x01],
                payload: vec![0xfc]
            })]
        );
    }

    #[test]
    fn finds_the_next_frame_when_started_midway() {
        for skip in 1..KEEP_ALIVE.len() {
            let mut bytes = KEEP_ALIVE[skip..].to_vec();
            bytes.extend_from_slice(&KEEP_ALIVE);

            assert_eq!(decode(&bytes), vec![keep_alive()], "skipped {skip}");
        }
    }

    #[test]
    fn rejects_a_bad_checksum_and_recovers() {
        let mut bytes = KEEP_ALIVE.to_vec();
        bytes[5] = 0x15;
        bytes.extend_from_slice(&KEEP_ALIVE);

        assert_eq!(
            decode(&bytes),
            vec![
                Err(FrameError::Checksum {
                    expected: 0x14,
                    received: 0x15
                }),
                keep_alive()
            ]
        );
    }

    #[test]
    fn a_truncated_frame_does_not_swallow_the_next() {
        let mut bytes = KEEP_ALIVE[..4].to_vec();
        bytes.extend_from_slice(&KEEP_ALIVE);

        assert_eq!(
            decode(&bytes),
            vec![Err(FrameError::Malformed), keep_alive()]
        );
    }

    #[test]
    fn rejects_an_empty_frame() {
        assert_eq!(
            decode(&[0x10, 0x02, 0x10, 0x03]),
            vec![Err(FrameError::Malformed)]
        );
    }

    #[test]
    fn an_endless_frame_is_abandoned() {
        let mut bytes = vec![0x10, 0x02];
        bytes.extend(std::iter::repeat_n(0x55, MAX_LEN * 2));
        bytes.extend_from_slice(&KEEP_ALIVE);

        assert_eq!(
            decode(&bytes),
            vec![Err(FrameError::Malformed), keep_alive()]
        );
    }

    #[test]
    fn noise_never_panics() {
        use rand::{rngs::StdRng, RngCore, SeedableRng};

        let mut noise = vec![0; 200_000];
        StdRng::seed_from_u64(7).fill_bytes(&mut noise);
        // Make the framing bytes common enough to exercise every transition.
        for byte in noise.iter_mut() {
            if *byte < 0x60 {
                *byte = [0x10, 0x02, 0x03, 0x00][usize::from(*byte % 4)];
            }
        }

        decode(&noise);
    }
}
