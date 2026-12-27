//! What the bus has told us so far. Pure; no I/O and no clock of its own.

use std::time::{Duration, Instant};

use serde::Serialize;
use thiserror::Error;

use super::frame::{Frame, FrameError};

pub(super) const KEEP_ALIVE: [u8; 2] = [0x01, 0x01];
const LEDS: [u8; 2] = [0x01, 0x02];
const DISPLAY: [u8; 2] = [0x01, 0x03];

/// The top bit of a display character makes it blink; the rest is the character.
const LCD_CHARACTER: u8 = 0x7f;

/// The degree sign in the controller's LCD character set (`0xdf` when blinking).
const LCD_DEGREE: u8 = 0x5f;

/// The panel repeats its LEDs about every 2 seconds.
const LEDS_MAX_AGE: Duration = Duration::from_secs(10);

/// Panel LEDs, by bit position in an LED frame.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[repr(u8)]
pub enum Led {
    Heater1 = 0,
    Valve3 = 1,
    CheckSystem = 2,
    Pool = 3,
    Spa = 4,
    Filter = 5,
    Lights = 6,
    Aux1 = 7,
    Aux2 = 8,
    Service = 9,
    Aux3 = 10,
    Aux4 = 11,
    Aux5 = 12,
    Aux6 = 13,
    Valve4 = 14,
    Spillover = 15,
    SystemOff = 16,
}

impl Led {
    const ALL: [Led; 17] = [
        Led::Heater1,
        Led::Valve3,
        Led::CheckSystem,
        Led::Pool,
        Led::Spa,
        Led::Filter,
        Led::Lights,
        Led::Aux1,
        Led::Aux2,
        Led::Service,
        Led::Aux3,
        Led::Aux4,
        Led::Aux5,
        Led::Aux6,
        Led::Valve4,
        Led::Spillover,
        Led::SystemOff,
    ];

    fn mask(self) -> u32 {
        1 << (self as u8)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Leds {
    on: u32,
    blinking: u32,
}

impl Leds {
    fn parse(payload: &[u8]) -> Option<Self> {
        let word = |start: usize| -> Option<u32> {
            let bytes = payload.get(start..start + 4)?;
            Some(u32::from_le_bytes(bytes.try_into().ok()?))
        };

        Some(Self {
            on: word(0)?,
            blinking: word(4)?,
        })
    }

    /// True when the LED is on or blinking.
    pub fn is_lit(&self, led: Led) -> bool {
        (self.on | self.blinking) & led.mask() != 0
    }

    /// True when the LED is on and not blinking.
    pub fn is_steady(&self, led: Led) -> bool {
        self.on & !self.blinking & led.mask() != 0
    }

    pub fn lit(&self) -> Vec<Led> {
        Led::ALL.into_iter().filter(|l| self.is_lit(*l)).collect()
    }

    pub fn blinking(&self) -> Vec<Led> {
        Led::ALL
            .into_iter()
            .filter(|led| self.blinking & led.mask() != 0)
            .collect()
    }

    /// The selected mode. `None` unless exactly one mode LED is lit, so an
    /// unclear panel is never reported as a definite mode.
    pub fn mode(&self) -> Option<PoolMode> {
        let modes = [
            (Led::Pool, PoolMode::Pool),
            (Led::Spa, PoolMode::Spa),
            (Led::Spillover, PoolMode::Spillover),
        ];
        let mut lit = modes.iter().filter(|(led, _)| self.is_lit(*led));

        match (lit.next(), lit.next()) {
            (Some((_, mode)), None) => Some(*mode),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PoolMode {
    Pool,
    Spa,
    Spillover,
}

impl PoolMode {
    pub fn name(self) -> &'static str {
        match self {
            PoolMode::Pool => "pool",
            PoolMode::Spa => "spa",
            PoolMode::Spillover => "spillover",
        }
    }
}

/// A value and when it was received.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reading<T> {
    pub value: T,
    pub at: Instant,
}

/// Temperatures are in Fahrenheit. There is one water sensor, so only the
/// active body's reading keeps updating; the other just gets older.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Temperatures {
    pub pool: Option<Reading<f32>>,
    pub spa: Option<Reading<f32>>,
    pub air: Option<Reading<f32>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameCounts {
    pub valid: u64,
    pub bad_checksum: u64,
    pub malformed: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PoolState {
    /// Whether the serial port is open. Says nothing about the bus behind it.
    pub connected: bool,
    pub last_frame: Option<Instant>,
    pub leds: Option<Reading<Leds>>,
    /// The last clear mode, and when it was first seen. The first one heard
    /// counts as new, since a change may have been under way before we listened.
    pub mode_since: Option<Reading<PoolMode>>,
    pub display: Option<Reading<[String; 2]>>,
    /// How long the display last said the filter stays off for the valves.
    pub filter_off_time: Option<Reading<Duration>>,
    /// How long the display last said spa mode will run.
    pub spa_countdown: Option<Reading<Duration>>,
    pub temperatures: Temperatures,
    pub frames: FrameCounts,
}

/// Why no key may be pressed right now.
#[derive(Clone, Copy, Debug, Error, PartialEq)]
pub enum Blocked {
    #[error("The pool controller isn't responding.")]
    NoContact,
    #[error("The pool controller is in Service or System Off mode.")]
    LockedOut,
}

impl PoolState {
    /// The current LEDs, if they are recent and nobody has locked the panel.
    /// Service mode is how a technician keeps remotes off while working.
    pub fn usable_leds(&self, now: Instant) -> Result<Reading<Leds>, Blocked> {
        let leds = self
            .leds
            .filter(|r| self.connected && now.saturating_duration_since(r.at) <= LEDS_MAX_AGE)
            .ok_or(Blocked::NoContact)?;

        if leds.value.is_lit(Led::Service) || leds.value.is_lit(Led::SystemOff) {
            return Err(Blocked::LockedOut);
        }

        Ok(leds)
    }

    pub fn apply(&mut self, result: Result<Frame, FrameError>, now: Instant) {
        let frame = match result {
            Ok(frame) => frame,
            Err(FrameError::Checksum { .. }) => {
                self.frames.bad_checksum += 1;
                return;
            }
            Err(FrameError::Malformed) => {
                self.frames.malformed += 1;
                return;
            }
        };

        self.frames.valid += 1;
        self.last_frame = Some(now);

        match frame.kind {
            KEEP_ALIVE => {}
            LEDS => {
                if let Some(value) = Leds::parse(&frame.payload) {
                    self.leds = Some(Reading { value, at: now });

                    if let Some(mode) = value.mode() {
                        if self.mode_since.map(|m| m.value) != Some(mode) {
                            self.mode_since = Some(Reading {
                                value: mode,
                                at: now,
                            });
                        }
                    }
                }
            }
            DISPLAY => self.apply_display(display_lines(&frame.payload), now),
            kind => tracing::debug!("Unhandled pool controller frame {kind:02x?}"),
        }
    }

    /// How much of the spa's time limit is left. `None` when not in spa mode or
    /// the display hasn't said yet.
    pub fn spa_time_left(&self, now: Instant) -> Option<Duration> {
        let mode = self.mode_since.filter(|m| m.value == PoolMode::Spa)?;
        self.countdown_left(mode.at, now)
    }

    /// The countdown as it stands at `now`, ignoring one shown before `since`,
    /// which belongs to an earlier spa session.
    pub fn countdown_left(&self, since: Instant, now: Instant) -> Option<Duration> {
        let shown = self.spa_countdown.filter(|r| r.at >= since)?;
        let age = now.saturating_duration_since(shown.at);
        Some(shown.value.saturating_sub(age))
    }

    /// The LEDs, unless the bus or its LED frames have gone quiet.
    pub fn current_leds(&self, stale_after: Duration, now: Instant) -> Option<Leds> {
        let age = |at: Instant| now.saturating_duration_since(at);
        let heard = self.last_frame.is_some_and(|at| age(at) <= stale_after);

        self.leds
            .filter(|leds| heard && age(leds.at) <= LEDS_MAX_AGE.max(stale_after))
            .map(|leds| leds.value)
    }

    fn apply_display(&mut self, lines: [String; 2], now: Instant) {
        if let Some((source, value)) = parse_temperature(&lines) {
            let reading = Some(Reading { value, at: now });

            match source {
                TemperatureSource::Pool => self.temperatures.pool = reading,
                TemperatureSource::Spa => self.temperatures.spa = reading,
                TemperatureSource::Air => self.temperatures.air = reading,
            }
        }

        if let Some(value) = parse_filter_off_time(&lines) {
            self.filter_off_time = Some(Reading { value, at: now });
        }

        if let Some(value) = parse_spa_countdown(&lines) {
            self.spa_countdown = Some(Reading { value, at: now });
        }

        self.display = Some(Reading {
            value: lines,
            at: now,
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TemperatureSource {
    Pool,
    Spa,
    Air,
}

/// Splits display text into the panel's two equal lines.
fn display_lines(payload: &[u8]) -> [String; 2] {
    let text = payload.strip_suffix(&[0]).unwrap_or(payload);
    let (top, bottom) = text.split_at(text.len() / 2);

    [top, bottom].map(|line| {
        let line: String = line
            .iter()
            .filter_map(|byte| match byte & LCD_CHARACTER {
                LCD_DEGREE => Some('°'),
                character @ 0x20..=0x7e => Some(char::from(character)),
                _ => None,
            })
            .collect();
        line.trim().to_string()
    })
}

/// Reads `Pool Temp 84°F` and its spa and air equivalents. Anything else,
/// including a temperature without a unit, is ignored rather than guessed at.
fn parse_temperature(lines: &[String; 2]) -> Option<(TemperatureSource, f32)> {
    let text = lines.join(" ");
    let mut words = text.split_whitespace();

    let source = match words.next()? {
        "Pool" => TemperatureSource::Pool,
        "Spa" => TemperatureSource::Spa,
        "Air" => TemperatureSource::Air,
        _ => return None,
    };

    if words.next()? != "Temp" {
        return None;
    }

    let rest: String = words.collect();
    let (value, celsius) = match rest.strip_suffix("°F") {
        Some(value) => (value, false),
        None => (rest.strip_suffix("°C")?, true),
    };
    let value = f32::from(value.parse::<i16>().ok()?);

    Some((source, if celsius { value * 1.8 + 32.0 } else { value }))
}

/// Reads `Filter Off 35sec`, shown while the valves turn.
fn parse_filter_off_time(lines: &[String; 2]) -> Option<Duration> {
    let text = lines.join(" ");
    let (_, rest) = text.split_once("Filter Off")?;
    let seconds = rest
        .trim()
        .strip_suffix("sec")?
        .trim()
        .parse::<u16>()
        .ok()?;

    Some(Duration::from_secs(seconds.into()))
}

/// Reads `Spa-CountDn 5:59 remaining`, in hours and minutes.
fn parse_spa_countdown(lines: &[String; 2]) -> Option<Duration> {
    let text = lines.join(" ");
    let rest = text.trim().strip_prefix("Spa-CountDn")?;
    let (hours, minutes) = rest.strip_suffix("remaining")?.trim().split_once(':')?;
    let (hours, minutes) = (hours.parse::<u8>().ok()?, minutes.parse::<u8>().ok()?);

    Some(Duration::from_secs(
        (u64::from(hours) * 60 + u64::from(minutes)) * 60,
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::hydro::pool_controller::frame::FrameDecoder;
    use rstest::rstest;

    pub(crate) fn led_payload(on: &[Led], blinking: &[Led]) -> Vec<u8> {
        let word = |leds: &[Led]| leds.iter().fold(0, |bits, led| bits | led.mask());
        let mut payload = word(on).to_le_bytes().to_vec();
        payload.extend_from_slice(&word(blinking).to_le_bytes());
        payload
    }

    /// Two 20-character lines and a terminator, as the panel sends them.
    pub(crate) fn display_payload(top: &str, bottom: &str) -> Vec<u8> {
        let mut payload: Vec<u8> = format!("{top:^20}{bottom:^20}")
            .chars()
            .map(|c| if c == '°' { LCD_DEGREE } else { c as u8 })
            .collect();
        payload.push(0);
        payload
    }

    fn frame(kind: [u8; 2], payload: Vec<u8>) -> Result<Frame, FrameError> {
        Ok(Frame { kind, payload })
    }

    fn after_display(top: &str, bottom: &str) -> PoolState {
        let mut state = PoolState::default();
        state.apply(frame(DISPLAY, display_payload(top, bottom)), Instant::now());
        state
    }

    // Bit values from the MIT-licensed swilson/aqualogic library.
    #[rstest]
    #[case(Led::Heater1, 0x0000_0001)]
    #[case(Led::Pool, 0x0000_0008)]
    #[case(Led::Spa, 0x0000_0010)]
    #[case(Led::Filter, 0x0000_0020)]
    #[case(Led::Service, 0x0000_0200)]
    #[case(Led::Spillover, 0x0000_8000)]
    #[case(Led::SystemOff, 0x0001_0000)]
    fn led_bits_match_the_protocol(#[case] led: Led, #[case] mask: u32) {
        assert_eq!(led.mask(), mask);
    }

    #[test]
    fn reads_lit_and_blinking_leds() {
        // Little-endian: pool + filter on, lights blinking.
        let leds = Leds::parse(&[0x28, 0, 0, 0, 0x40, 0, 0, 0]).unwrap();

        assert_eq!(leds.lit(), vec![Led::Pool, Led::Filter, Led::Lights]);
        assert_eq!(leds.blinking(), vec![Led::Lights]);
        assert_eq!(leds.mode(), Some(PoolMode::Pool));
    }

    #[rstest]
    #[case(&[Led::Pool], Some(PoolMode::Pool))]
    #[case(&[Led::Spa], Some(PoolMode::Spa))]
    #[case(&[Led::Spillover], Some(PoolMode::Spillover))]
    #[case::none_lit(&[Led::Filter], None)]
    #[case::contradictory(&[Led::Pool, Led::Spa], None)]
    fn mode_needs_exactly_one_led(#[case] on: &[Led], #[case] mode: Option<PoolMode>) {
        assert_eq!(Leds::parse(&led_payload(on, &[])).unwrap().mode(), mode);
    }

    #[test]
    fn a_short_led_frame_keeps_the_last_reading() {
        let mut state = PoolState::default();
        state.apply(frame(LEDS, led_payload(&[Led::Spa], &[])), Instant::now());
        let before = state.leds;

        state.apply(frame(LEDS, vec![0x08, 0, 0]), Instant::now());

        assert!(before.is_some());
        assert_eq!(state.leds, before);
    }

    #[rstest]
    #[case::one_line("Pool Temp  84°F", "", 84.0)]
    #[case::two_lines("Pool Temp", "84°F", 84.0)]
    #[case::three_digits("Pool Temp  102°F", "", 102.0)]
    #[case::spaced_unit("Pool Temp 84 °F", "", 84.0)]
    #[case::celsius("Pool Temp 40°C", "", 104.0)]
    #[case::below_zero("Pool Temp -4°F", "", -4.0)]
    fn reads_temperatures(#[case] top: &str, #[case] bottom: &str, #[case] expected: f32) {
        let state = after_display(top, bottom);
        assert_eq!(state.temperatures.pool.unwrap().value, expected);
        assert_eq!(state.temperatures.spa, None);
        assert_eq!(state.temperatures.air, None);
    }

    #[rstest]
    #[case::steady(0x5f)]
    #[case::blinking(0xdf)]
    fn reads_either_degree_sign(#[case] degree: u8) {
        let mut state = PoolState::default();
        let mut payload = [b"Pool Temp 62".as_slice(), &[degree], b"F"].concat();
        payload.resize(40, b' ');

        state.apply(frame(DISPLAY, payload), Instant::now());

        assert_eq!(state.temperatures.pool.unwrap().value, 62.0);
    }

    #[test]
    fn keeps_each_source_apart() {
        let mut state = after_display("Spa Temp 99°F", "");
        state.apply(
            frame(DISPLAY, display_payload("Air Temp 48°F", "")),
            Instant::now(),
        );

        assert_eq!(state.temperatures.pool, None);
        assert_eq!(state.temperatures.spa.unwrap().value, 99.0);
        assert_eq!(state.temperatures.air.unwrap().value, 48.0);
    }

    #[rstest]
    #[case::not_measured("Pool Temp", "--")]
    #[case::no_unit("Pool Temp 84", "")]
    #[case::garbled("Pool Temp 8?°F", "")]
    #[case::heater_setting("Spa Heater1 102°F", "")]
    #[case::other("Filter Pump", "Turned Off")]
    #[case::blank("", "")]
    fn ignores_everything_else(#[case] top: &str, #[case] bottom: &str) {
        let state = after_display(top, bottom);
        assert_eq!(state.temperatures, Temperatures::default());
        assert_eq!(
            state.display.unwrap().value,
            [top.to_string(), bottom.to_string()]
        );
    }

    #[test]
    fn survives_an_empty_display_frame() {
        let mut state = PoolState::default();
        state.apply(frame(DISPLAY, vec![]), Instant::now());
        assert_eq!(state.frames.valid, 1);
    }

    #[test]
    fn errors_are_counted_but_are_not_contact() {
        let mut state = PoolState::default();
        state.apply(Err(FrameError::Malformed), Instant::now());
        state.apply(
            Err(FrameError::Checksum {
                expected: 1,
                received: 2,
            }),
            Instant::now(),
        );

        assert_eq!(state.last_frame, None);
        assert_eq!(state.frames.malformed, 1);
        assert_eq!(state.frames.bad_checksum, 1);
    }

    #[test]
    fn an_unknown_frame_still_counts_as_contact() {
        let mut state = PoolState::default();
        state.apply(frame([0x0c, 0x01], vec![1, 2]), Instant::now());
        assert!(state.last_frame.is_some());
    }

    /// Decodes a recording; returns the final state and each distinct display.
    fn replay(recording: &[u8]) -> (PoolState, Vec<[String; 2]>) {
        let mut decoder = FrameDecoder::default();
        let mut state = PoolState::default();
        let mut displays = Vec::new();

        for byte in recording {
            if let Some(result) = decoder.push(*byte) {
                state.apply(result, Instant::now());
                let display = state.display.as_ref().map(|d| d.value.clone());
                displays.extend(display.filter(|d| !displays.contains(d)));
            }
        }

        assert_eq!(state.frames.bad_checksum, 0);
        assert_eq!(state.frames.malformed, 0);
        assert!(state.frames.valid > 400);
        (state, displays)
    }

    /// From spa to pool with the wireless remote, recorded 2026-12-26.
    #[test]
    fn reads_a_recording_of_a_switch() {
        let (state, displays) = replay(include_bytes!("testdata/spa-to-pool.bin"));

        assert!(displays.contains(&["Pool Only".into(), "Filter Off 35sec".into()]));
        assert_eq!(
            state.filter_off_time.map(|r| r.value),
            Some(Duration::from_secs(35))
        );
        assert_eq!(state.mode_since.map(|r| r.value), Some(PoolMode::Pool));
        // The controller does not turn the filter back on by itself.
        assert_eq!(state.leds.unwrap().value.lit(), vec![Led::Pool]);
    }

    #[test]
    fn counts_down_between_displays_within_one_session() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let countdown = || frame(DISPLAY, display_payload("Spa-CountDn", "1:30 remaining"));
        let mut state = PoolState::default();

        state.apply(countdown(), at(0));
        state.apply(frame(LEDS, led_payload(&[Led::Spa], &[])), at(10));
        // Shown before this session started.
        assert_eq!(state.spa_time_left(at(11)), None);

        state.apply(countdown(), at(20));
        let left = Duration::from_secs(90 * 60 - 40);
        assert_eq!(state.spa_time_left(at(60)), Some(left));
        assert_eq!(state.spa_time_left(at(100_000)), Some(Duration::ZERO));

        state.apply(frame(LEDS, led_payload(&[Led::Pool], &[])), at(70));
        assert_eq!(state.spa_time_left(at(71)), None);
    }

    #[test]
    fn notes_when_the_mode_changed() {
        let start = Instant::now();
        let mut state = PoolState::default();
        let mut apply = |leds: &[Led], secs| {
            let at = start + Duration::from_secs(secs);
            state.apply(frame(LEDS, led_payload(leds, &[])), at);
            state
                .mode_since
                .map(|r| (r.value, (r.at - start).as_secs()))
        };

        assert_eq!(apply(&[Led::Filter], 0), None);
        assert_eq!(apply(&[Led::Pool], 1), Some((PoolMode::Pool, 1)));
        assert_eq!(apply(&[Led::Pool, Led::Spa], 2), Some((PoolMode::Pool, 1)));
        assert_eq!(apply(&[Led::Pool], 3), Some((PoolMode::Pool, 1)));
        assert_eq!(apply(&[Led::Spa], 4), Some((PoolMode::Spa, 4)));
    }

    // Both recorded from the real controller on 2026-12-26.
    #[test]
    fn reads_a_recording_of_pool_mode() {
        let (state, displays) = replay(include_bytes!("testdata/pool-mode.bin"));

        assert_eq!(state.temperatures.pool.map(|t| t.value), Some(62.0));
        assert_eq!(state.temperatures.air.map(|t| t.value), Some(59.0));
        assert_eq!(state.temperatures.spa, None);

        let leds = state.leds.unwrap().value;
        assert_eq!(leds.lit(), vec![Led::Pool, Led::Filter]);
        assert!(leds.blinking().is_empty());
        assert!(displays.contains(&["Saturday".into(), "5:40P".into()]));
        assert!(displays.contains(&["Heat Pump".into(), "Manual Off".into()]));
    }

    #[test]
    fn reads_a_recording_of_spa_mode() {
        let (state, displays) = replay(include_bytes!("testdata/spa-mode.bin"));

        assert_eq!(state.temperatures.spa.map(|t| t.value), Some(62.0));
        assert_eq!(state.temperatures.air.map(|t| t.value), Some(60.0));
        assert_eq!(state.temperatures.pool, None);

        let leds = state.leds.unwrap().value;
        assert_eq!(leds.lit(), vec![Led::Spa, Led::Filter]);
        assert_eq!(leds.mode(), Some(PoolMode::Spa));
        assert!(leds.blinking().is_empty());
        assert!(displays.contains(&["Spa-CountDn".into(), "5:59 remaining".into()]));
        let left = state.spa_time_left(Instant::now()).unwrap();
        assert_eq!(left.as_secs() / 60, 5 * 60 + 57);
    }
}
