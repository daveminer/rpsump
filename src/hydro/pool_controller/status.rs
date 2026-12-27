//! The `GET /pool/status` response.

use std::time::{Duration, Instant};

use serde::Serialize;

use super::{
    control::{ModeChange, Step, TargetMode},
    state::{FrameCounts, Led, PoolMode, PoolState, Reading},
};

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PoolStatus {
    pub enabled: bool,
    /// False when the server is set to only listen.
    pub can_control: bool,
    /// Whether the serial port is open.
    pub connected: bool,
    /// True when the bus has been silent too long, or was never heard.
    pub stale: bool,
    pub last_frame_age_secs: Option<u64>,
    /// `null` while stale. So is everything in `panel`.
    pub mode: Option<PoolMode>,
    pub panel: Option<Panel>,
    /// Until the controller ends spa mode by itself.
    pub spa_minutes_left: Option<u64>,
    /// The latest change this app made or finished off, such as turning the
    /// filter back on when the spa's time ran out.
    pub mode_change: Option<ModeChangeStatus>,
    pub temperatures: TemperatureStatus,
    pub frames: FrameCounts,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Panel {
    pub age_secs: u64,
    pub lit: Vec<Led>,
    pub blinking: Vec<Led>,
    pub display: Option<[String; 2]>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeChangeStatus {
    pub target: TargetMode,
    pub step: Step,
    pub error: Option<String>,
}

impl From<ModeChange> for ModeChangeStatus {
    fn from(change: ModeChange) -> Self {
        Self {
            target: change.target,
            step: change.step,
            error: change.error.map(|e| e.to_string()),
        }
    }
}

/// Always carries an age, because the last known temperature is still useful
/// when it is old, as long as it isn't mistaken for a current one.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TemperatureStatus {
    pub pool: Option<Temperature>,
    pub spa: Option<Temperature>,
    pub air: Option<Temperature>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Temperature {
    pub fahrenheit: f32,
    pub age_secs: u64,
}

impl PoolStatus {
    /// What the bus says, without controls.
    pub fn new(enabled: bool, state: &PoolState, stale_after: Duration, now: Instant) -> Self {
        let age = |at: Instant| now.saturating_duration_since(at);
        let temperature = |reading: Option<Reading<f32>>| {
            reading.map(|r| Temperature {
                fahrenheit: r.value,
                age_secs: age(r.at).as_secs(),
            })
        };

        let heard_recently = state.last_frame.is_some_and(|at| age(at) <= stale_after);
        let stale = !heard_recently;
        let leds = state.leds.filter(|_| !stale);

        Self {
            enabled,
            can_control: false,
            mode_change: None,
            connected: state.connected,
            stale,
            last_frame_age_secs: state.last_frame.map(|at| age(at).as_secs()),
            mode: leds.and_then(|r| r.value.mode()),
            panel: leds.map(|r| Panel {
                age_secs: age(r.at).as_secs(),
                lit: r.value.lit(),
                blinking: r.value.blinking(),
                display: state.display.as_ref().map(|d| d.value.clone()),
            }),
            spa_minutes_left: state
                .spa_time_left(now)
                .filter(|_| !stale)
                .map(|left| left.as_secs().div_ceil(60)),
            temperatures: TemperatureStatus {
                pool: temperature(state.temperatures.pool),
                spa: temperature(state.temperatures.spa),
                air: temperature(state.temperatures.air),
            },
            frames: state.frames,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::hydro::pool_controller::{
        frame::Frame,
        state::tests::{display_payload, led_payload},
    };

    const STALE_AFTER: Duration = Duration::from_secs(10);

    fn heard_at(at: Instant) -> PoolState {
        let mut state = PoolState {
            connected: true,
            ..Default::default()
        };
        for (kind, payload) in [
            ([1, 2], led_payload(&[Led::Pool, Led::Filter], &[])),
            ([1, 3], display_payload("Pool Temp 84°F", "")),
        ] {
            state.apply(Ok(Frame { kind, payload }), at);
        }
        state
    }

    #[test]
    fn reports_a_live_bus() {
        let start = Instant::now();
        let status = PoolStatus::new(
            true,
            &heard_at(start),
            STALE_AFTER,
            start + Duration::from_secs(3),
        );

        assert_eq!(
            serde_json::to_value(status).unwrap(),
            json!({
                "enabled": true,
                "canControl": false,
                "modeChange": null,
                "connected": true,
                "stale": false,
                "lastFrameAgeSecs": 3,
                "mode": "pool",
                "panel": {
                    "ageSecs": 3,
                    "lit": ["pool", "filter"],
                    "blinking": [],
                    "display": ["Pool Temp 84°F", ""],
                },
                "spaMinutesLeft": null,
                "temperatures": {
                    "pool": { "fahrenheit": 84.0, "ageSecs": 3 },
                    "spa": null,
                    "air": null,
                },
                "frames": { "valid": 2, "badChecksum": 0, "malformed": 0 },
            })
        );
    }

    #[test]
    fn a_silent_bus_has_no_current_mode() {
        let start = Instant::now();
        let status = PoolStatus::new(
            true,
            &heard_at(start),
            STALE_AFTER,
            start + Duration::from_secs(60),
        );

        assert!(status.stale);
        assert_eq!(status.mode, None);
        assert_eq!(status.panel, None);
        assert_eq!(status.temperatures.pool.unwrap().age_secs, 60);
    }

    #[test]
    fn a_bus_never_heard_is_stale() {
        let status = PoolStatus::new(true, &PoolState::default(), STALE_AFTER, Instant::now());
        assert!(status.stale);
        assert_eq!(status.last_frame_age_secs, None);
    }
}
