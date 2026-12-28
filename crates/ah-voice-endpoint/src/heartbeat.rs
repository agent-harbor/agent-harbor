// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The endpoint's heartbeat (`specs/Voice-Apps.md` § Health, "The heartbeat
//! request"; `specs/REST-Service/API.md` "Voice endpoints").
//!
//! One body for every endpoint, a phone's terminal app and a small board
//! alike. It carries no audio and no transcript, and unknown fields are
//! refused, so it cannot carry either by mistake.

use serde::{Deserialize, Serialize};

/// How often an endpoint beats.
pub const INTERVAL_SECS: u64 = 30;

/// The most `powerLog` samples a beat carries: one a minute for 24 h.
pub const MAX_POWER_LOG: usize = 24 * 60;
/// At most this many notes in a beat.
pub const MAX_NOTES: usize = 32;
/// A note's `key` is at most this many bytes of UTF-8.
pub const MAX_NOTE_KEY_BYTES: usize = 64;
/// A note's `reason`, `cannotListen` and `lastSpotterHit` are at most this
/// many bytes of UTF-8.
pub const MAX_TEXT_BYTES: usize = 512;

/// `POST /api/v1/voice/endpoints/{endpointId}/heartbeat`.
pub fn path(endpoint_id: &str) -> String {
    format!("/api/v1/voice/endpoints/{endpoint_id}/heartbeat")
}

/// Whether the endpoint listens now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListeningState {
    On,
    Off,
    /// A half-duplex endpoint plays sound of its own and does not listen;
    /// never counts towards `deaf`.
    Playing,
    /// A voice session (a dictation, a call) holds the microphone; never
    /// counts towards `deaf`, and the endpoint re-arms when it ends.
    Session,
}

/// The charger as the endpoint sees it. `HeldByCap` is a device on its
/// charger whose charge cap holds the battery (plugged in, not charging):
/// unlike `OnBattery`, it raises no "not charging".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChargingState {
    Charging,
    HeldByCap,
    Full,
    OnBattery,
}

/// One battery sample recorded while the hub was unreachable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PowerSample {
    /// RFC 3339.
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charging: Option<ChargingState>,
}

/// A configuration key the endpoint cannot honour (§ Endpoint configuration).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryNote {
    /// The key, as written in `voice-endpoints.toml` (`takeover.cec`,
    /// `spoken_line.duck`, `listening`).
    pub key: String,
    pub reason: String,
}

/// The heartbeat body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Heartbeat {
    pub uptime_secs: u64,
    pub listening: ListeningState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cannot_listen: Option<String>,
    /// Audio frames processed since the last beat.
    pub frames: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level_p50_dbfs: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level_p95_dbfs: Option<f32>,
    /// RFC 3339; left out in VAD-forward mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_spotter_hit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rssi_dbm: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature_c: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charging: Option<ChargingState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charge_capped: Option<bool>,
    /// The endpoint pipeline's restarts since the last beat (a phone's
    /// self-test); left out where there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restarts: Option<u32>,
    /// Oldest first, at most [`MAX_POWER_LOG`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub power_log: Vec<PowerSample>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<RegistryNote>,
}

impl Heartbeat {
    /// A beat with only the required fields.
    pub fn new(uptime_secs: u64, listening: ListeningState, frames: u64) -> Self {
        Self {
            uptime_secs,
            listening,
            cannot_listen: None,
            frames,
            level_p50_dbfs: None,
            level_p95_dbfs: None,
            last_spotter_hit: None,
            rssi_dbm: None,
            battery_pct: None,
            temperature_c: None,
            charging: None,
            charge_capped: None,
            restarts: None,
            power_log: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// Whether the hub accepts the beat beyond its shape: a `powerLog` of at
    /// most [`MAX_POWER_LOG`] samples, at most [`MAX_NOTES`] notes, and texts
    /// within [`MAX_NOTE_KEY_BYTES`] and [`MAX_TEXT_BYTES`].
    pub fn check(&self) -> Result<(), String> {
        if self.power_log.len() > MAX_POWER_LOG {
            return Err(format!("powerLog holds at most {MAX_POWER_LOG} samples"));
        }
        if self.notes.len() > MAX_NOTES {
            return Err(format!("notes holds at most {MAX_NOTES} notes"));
        }
        if self.notes.iter().any(|n| n.key.len() > MAX_NOTE_KEY_BYTES) {
            return Err(format!(
                "a note's key is at most {MAX_NOTE_KEY_BYTES} bytes"
            ));
        }
        let mut texts = self
            .notes
            .iter()
            .map(|n| n.reason.as_str())
            .chain(self.cannot_listen.as_deref())
            .chain(self.last_spotter_hit.as_deref());
        if texts.any(|t| t.len() > MAX_TEXT_BYTES) {
            return Err(format!(
                "reason, cannotListen and lastSpotterHit are at most {MAX_TEXT_BYTES} bytes"
            ));
        }
        Ok(())
    }

    /// Shorten the endpoint's own texts to what [`Self::check`] accepts:
    /// the first [`MAX_NOTES`] notes, each text cut at a character boundary.
    pub fn bound_texts(&mut self) {
        self.notes.truncate(MAX_NOTES);
        for n in &mut self.notes {
            cut_to(&mut n.key, MAX_NOTE_KEY_BYTES);
            cut_to(&mut n.reason, MAX_TEXT_BYTES);
        }
        for t in [&mut self.cannot_listen, &mut self.last_spotter_hit].into_iter().flatten() {
            cut_to(t, MAX_TEXT_BYTES);
        }
    }
}

/// Cut `s` to at most `max` bytes, at a character boundary.
fn cut_to(s: &mut String, max: usize) {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
}

/// Bound an endpoint's offline backlog before it is sent: the last 24 h
/// at most, oldest first, dropping the oldest samples beyond
/// [`MAX_POWER_LOG`].
pub fn bound_power_log(log: &mut Vec<PowerSample>) {
    if log.len() > MAX_POWER_LOG {
        log.drain(..log.len() - MAX_POWER_LOG);
    }
}

/// The hub's answer to a beat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatAck {
    pub config_version: String,
}

/// Median and 95th percentile of frame levels in dBFS (nearest rank), or
/// `None` for no frames.
pub fn level_percentiles(levels: &mut [f32]) -> Option<(f32, f32)> {
    if levels.is_empty() {
        return None;
    }
    levels.sort_by(|a, b| a.total_cmp(b));
    let rank = |p: usize| levels[((levels.len() * p).div_ceil(100)).saturating_sub(1)];
    Some((rank(50), rank(95)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_body_is_camel_case_and_minimal() {
        let beat = Heartbeat::new(42, ListeningState::Playing, 1500);
        assert_eq!(
            serde_json::to_value(&beat).unwrap(),
            serde_json::json!({"uptimeSecs": 42, "listening": "playing", "frames": 1500})
        );
        assert_eq!(path("ep-1"), "/api/v1/voice/endpoints/ep-1/heartbeat");
    }

    #[test]
    fn unknown_fields_are_refused() {
        for extra in ["audio", "transcript", "lastHit"] {
            let mut body = serde_json::json!({"uptimeSecs": 1, "listening": "on", "frames": 0});
            body[extra] = serde_json::json!("x");
            assert!(
                serde_json::from_value::<Heartbeat>(body).is_err(),
                "{extra}"
            );
        }
        assert!(
            serde_json::from_value::<Heartbeat>(
                serde_json::json!({"uptimeSecs": 1, "listening": "deaf", "frames": 0})
            )
            .is_err()
        );
    }

    #[test]
    fn every_field_round_trips() {
        let mut beat = Heartbeat::new(7, ListeningState::On, 3);
        beat.cannot_listen = Some("capture device missing".into());
        beat.level_p50_dbfs = Some(-50.0);
        beat.level_p95_dbfs = Some(-20.5);
        beat.rssi_dbm = Some(-61);
        beat.temperature_c = Some(48.5);
        beat.battery_pct = Some(80);
        beat.charging = Some(ChargingState::HeldByCap);
        beat.charge_capped = Some(true);
        beat.restarts = Some(2);
        beat.power_log = vec![PowerSample {
            at: "2026-12-24T10:00:00Z".into(),
            battery_pct: Some(79),
            charging: Some(ChargingState::OnBattery),
        }];
        beat.notes = vec![RegistryNote {
            key: "takeover.cec".into(),
            reason: "no CEC adapter".into(),
        }];
        let json = serde_json::to_value(&beat).unwrap();
        assert_eq!(json["powerLog"][0]["batteryPct"], 79);
        assert_eq!(json["powerLog"][0]["charging"], "on_battery");
        assert_eq!(json["charging"], "held_by_cap");
        assert_eq!(json["restarts"], 2);
        assert_eq!(json["notes"][0]["key"], "takeover.cec");
        assert_eq!(serde_json::from_value::<Heartbeat>(json).unwrap(), beat);
    }

    #[test]
    fn listening_and_charging_take_only_their_values() {
        for (v, ok) in [
            ("on", true),
            ("off", true),
            ("playing", true),
            ("session", true),
            ("deaf", false),
        ] {
            let body = serde_json::json!({"uptimeSecs": 1, "listening": v, "frames": 0});
            assert_eq!(serde_json::from_value::<Heartbeat>(body).is_ok(), ok, "{v}");
        }
        for (v, ok) in [
            ("charging", true),
            ("held_by_cap", true),
            ("full", true),
            ("on_battery", true),
            ("true", false),
        ] {
            let body =
                serde_json::json!({"uptimeSecs": 1, "listening": "on", "frames": 0, "charging": v});
            assert_eq!(serde_json::from_value::<Heartbeat>(body).is_ok(), ok, "{v}");
        }
        let body =
            serde_json::json!({"uptimeSecs": 1, "listening": "on", "frames": 0, "charging": true});
        assert!(serde_json::from_value::<Heartbeat>(body).is_err());
    }

    #[test]
    fn the_power_log_is_bounded_to_a_day() {
        let sample = |i: usize| PowerSample {
            at: format!("t{i}"),
            battery_pct: None,
            charging: Some(ChargingState::OnBattery),
        };
        let mut log: Vec<_> = (0..MAX_POWER_LOG + 10).map(sample).collect();
        let mut beat = Heartbeat::new(1, ListeningState::On, 0);
        beat.power_log = log.clone();
        assert!(beat.check().is_err());
        bound_power_log(&mut log);
        assert_eq!(log.len(), MAX_POWER_LOG);
        assert_eq!(log[0].at, "t10");
        beat.power_log = log;
        assert!(beat.check().is_ok());
    }

    #[test]
    fn percentiles_use_the_nearest_rank() {
        assert_eq!(level_percentiles(&mut []), None);
        let mut one = [-30.0];
        assert_eq!(level_percentiles(&mut one), Some((-30.0, -30.0)));
        let mut levels: Vec<f32> = (1..=100).rev().map(|i| -(i as f32)).collect();
        assert_eq!(level_percentiles(&mut levels), Some((-51.0, -6.0)));
    }

    #[test]
    fn notes_and_texts_are_bounded_and_an_endpoint_cuts_its_own_to_fit() {
        let note = |key: &str, reason: &str| RegistryNote {
            key: key.into(),
            reason: reason.into(),
        };
        let mut beat = Heartbeat::new(1, ListeningState::Off, 0);
        beat.notes = vec![note("takeover.cec", "no adapter"); MAX_NOTES];
        beat.cannot_listen = Some("é".repeat(MAX_TEXT_BYTES / 2));
        assert_eq!(beat.check(), Ok(()), "at the bounds");
        let over: [fn(&mut Heartbeat); 5] = [
            |b| b.notes.push(b.notes[0].clone()),
            |b| b.notes[3].key = "k".repeat(MAX_NOTE_KEY_BYTES + 1),
            |b| b.notes[3].reason = "r".repeat(MAX_TEXT_BYTES + 1),
            |b| b.cannot_listen = Some("é".repeat(MAX_TEXT_BYTES / 2) + "x"),
            |b| b.last_spotter_hit = Some("t".repeat(MAX_TEXT_BYTES + 1)),
        ];
        for (i, make_over) in over.iter().enumerate() {
            let mut b = beat.clone();
            make_over(&mut b);
            assert!(b.check().is_err(), "case {i} is over a bound");
            b.bound_texts();
            assert_eq!(b.check(), Ok(()), "case {i}, cut to fit");
        }
        // A two-byte character at the cut is dropped whole.
        let mut b = beat.clone();
        b.cannot_listen = Some(format!("x{}", "é".repeat(MAX_TEXT_BYTES / 2)));
        b.bound_texts();
        let cut = b.cannot_listen.unwrap();
        assert_eq!(cut.len(), MAX_TEXT_BYTES - 1);
        assert!(cut.starts_with('x') && cut[1..].chars().all(|c| c == 'é'));
    }
}
