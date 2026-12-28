// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An endpoint's entry in `voice-endpoints.toml` (`specs/Voice-Apps.md` §
//! "Endpoint configuration", and "How an endpoint reads its entry").
//!
//! The hub and the endpoint parse the entry with these types, so both refuse
//! the same unknown keys and agree on every default. Every key may be left
//! out; the accessors give the spec's defaults where the spec fixes one.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// How the endpoint listens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Listening {
    /// The keyword spotter runs on the endpoint (the default).
    #[default]
    Spotter,
    /// Only the VAD runs on the endpoint; its speech segments go to the hub.
    VadForward,
}

/// The endpoint's echo cancellation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EchoCancel {
    Platform,
    Software,
    None,
}

/// A way to bring the endpoint on screen (§ Device classes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Takeover {
    Cec,
    Receiver,
    Tv,
}

/// A way to say a short line (§ Device classes, "Spoken lines").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SpokenLine {
    Pause,
    Duck,
    Local,
    Screen,
}

/// How a duck lowers the external output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DuckMethod {
    #[default]
    Ramp,
    Mute,
}

/// A receiver's or TV's network control.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceControl {
    /// The device's network-control protocol, for example `eiscp`.
    pub control: String,
    pub host: String,
}

/// The endpoint's own speaker, for `duck` and `local`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalSpeaker {
    pub device: String,
}

/// The duck's settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Duck {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<DuckMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ramp_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ramp_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute_level_db: Option<f64>,
}

/// The fixed duck defaults (§ Endpoint configuration).
pub const DUCK_RAMP_DB: f64 = 15.0;
pub const DUCK_RAMP_SECS: f64 = 1.5;
pub const DUCK_MUTE_LEVEL_DB: f64 = -20.0;

impl Duck {
    pub fn method(&self) -> DuckMethod {
        self.method.unwrap_or_default()
    }
    pub fn ramp_db(&self) -> f64 {
        self.ramp_db.unwrap_or(DUCK_RAMP_DB)
    }
    pub fn ramp_secs(&self) -> f64 {
        self.ramp_secs.unwrap_or(DUCK_RAMP_SECS)
    }
    pub fn mute_level_db(&self) -> f64 {
        self.mute_level_db.unwrap_or(DUCK_MUTE_LEVEL_DB)
    }
}

/// One endpoint's entry. Keys left out are `None`; the endpoint fills the
/// defaults the spec derives from the device (`echo_cancel`, `takeover`,
/// `spoken_line`) itself.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndpointEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listening: Option<Listening>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub echo_cancel: Option<EchoCancel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover: Option<Vec<Takeover>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spoken_line: Option<Vec<SpokenLine>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver: Option<DeviceControl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tv: Option<DeviceControl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_speaker: Option<LocalSpeaker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duck: Option<Duck>,
}

impl EndpointEntry {
    /// `listening`, defaulting to the spotter.
    pub fn listening(&self) -> Listening {
        self.listening.unwrap_or_default()
    }

    /// A short hash of the entry's canonical JSON: the `configVersion` an
    /// endpoint compares to learn that its entry changed.
    pub fn version(&self) -> String {
        let canonical = serde_json::to_vec(self).unwrap_or_default();
        hex::encode(&Sha256::digest(&canonical)[..8])
    }
}

/// `[rooms]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rooms {
    #[serde(default)]
    pub names: Vec<String>,
}

/// The whole file.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceEndpointsFile {
    #[serde(default)]
    pub rooms: Rooms,
    #[serde(default)]
    pub endpoints: BTreeMap<String, EndpointEntry>,
}

/// Why the file or an entry was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("voice-endpoints.toml: {0}")]
pub struct ConfigError(pub String);

impl VoiceEndpointsFile {
    /// Parse the file's text; unknown keys anywhere are refused.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        toml::from_str(text).map_err(|e| ConfigError(e.to_string()))
    }

    /// The entry under `device_name`, or the empty entry (every default).
    pub fn entry(&self, device_name: &str) -> EndpointEntry {
        self.endpoints.get(device_name).cloned().unwrap_or_default()
    }
}

/// `context_before`'s default and its most (§ The rolling buffer).
pub const CONTEXT_BEFORE_DEFAULT_MS: u32 = 10_000;
pub const CONTEXT_BEFORE_MAX_MS: u32 = 30_000;

/// A trigger the endpoint listens for: every trigger word reachable from it
/// (§ The rolling buffer). `id` is what a hit names; `contextBeforeMs` is how
/// far before the hit its excerpt may start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListenTrigger {
    pub id: String,
    pub word: String,
    pub context_before_ms: u32,
}

impl ListenTrigger {
    /// A trigger, with `context_before` clamped to its most (the default
    /// when the app left it out).
    pub fn new(
        id: impl Into<String>,
        word: impl Into<String>,
        context_before_ms: Option<u32>,
    ) -> Self {
        Self {
            id: id.into(),
            word: word.into(),
            context_before_ms: context_before_ms
                .unwrap_or(CONTEXT_BEFORE_DEFAULT_MS)
                .min(CONTEXT_BEFORE_MAX_MS),
        }
    }

    /// Whether the trigger is well formed: a non-empty id and word, and
    /// `contextBeforeMs` within its most.
    pub fn check(&self) -> Result<(), ConfigError> {
        if self.id.is_empty() || self.word.trim().is_empty() {
            return Err(ConfigError("a trigger needs an id and a word".into()));
        }
        if self.context_before_ms > CONTEXT_BEFORE_MAX_MS {
            return Err(ConfigError(format!(
                "trigger {}: contextBeforeMs is at most {CONTEXT_BEFORE_MAX_MS}",
                self.id
            )));
        }
        Ok(())
    }
}

/// The answer to `GET .../{endpointId}/config`: the endpoint's entry and the
/// triggers it listens for. `configVersion` covers both, so a changed trigger
/// list makes the endpoint read its answer again, as a changed entry does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfigAnswer {
    pub config_version: String,
    pub entry: EndpointEntry,
    pub triggers: Vec<ListenTrigger>,
}

/// The `configVersion` of an entry and its triggers: a short hash of their
/// canonical JSON. The triggers are in the order the hub lists them.
pub fn answer_version(entry: &EndpointEntry, triggers: &[ListenTrigger]) -> String {
    let canonical =
        serde_json::to_vec(&serde_json::json!({ "entry": entry, "triggers": triggers }))
            .unwrap_or_default();
    hex::encode(&Sha256::digest(&canonical)[..8])
}

impl ConfigAnswer {
    pub fn new(entry: EndpointEntry, triggers: Vec<ListenTrigger>) -> Self {
        Self {
            config_version: answer_version(&entry, &triggers),
            entry,
            triggers,
        }
    }

    /// Every trigger well formed.
    pub fn check(&self) -> Result<(), ConfigError> {
        self.triggers.iter().try_for_each(ListenTrigger::check)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"
[rooms]
names = ["living room", "office"]

[endpoints."living-room-board"]
room        = "living room"
listening   = "vad-forward"
echo_cancel = "none"
takeover    = ["cec", "receiver"]
spoken_line = ["pause", "duck"]

[endpoints."living-room-board".receiver]
control = "eiscp"
host    = "receiver.example"

[endpoints."living-room-board".local_speaker]
device = "usb-headphone-out"

[endpoints."living-room-board".duck]
method      = "ramp"
ramp_db     = 15
ramp_secs   = 1.5
mute_level_db = -20
"#;

    #[test]
    fn the_spec_example_parses() {
        let file = VoiceEndpointsFile::parse(EXAMPLE).unwrap();
        let e = file.entry("living-room-board");
        assert_eq!(e.room.as_deref(), Some("living room"));
        assert_eq!(e.listening(), Listening::VadForward);
        assert_eq!(e.echo_cancel, Some(EchoCancel::None));
        assert_eq!(e.takeover, Some(vec![Takeover::Cec, Takeover::Receiver]));
        assert_eq!(
            e.spoken_line,
            Some(vec![SpokenLine::Pause, SpokenLine::Duck])
        );
        assert_eq!(e.receiver.as_ref().unwrap().control, "eiscp");
        assert_eq!(
            e.local_speaker.as_ref().unwrap().device,
            "usb-headphone-out"
        );
        let duck = e.duck.unwrap();
        assert_eq!(duck.method(), DuckMethod::Ramp);
        assert_eq!(duck.ramp_db(), 15.0);
        assert_eq!(duck.mute_level_db(), -20.0);
    }

    #[test]
    fn every_key_may_be_left_out() {
        let file = VoiceEndpointsFile::parse("[endpoints.kitchen]\n").unwrap();
        let e = file.entry("kitchen");
        assert_eq!(e, EndpointEntry::default());
        assert_eq!(e.listening(), Listening::Spotter);
        assert_eq!(Duck::default().ramp_secs(), 1.5);
        assert_eq!(file.entry("absent"), EndpointEntry::default());
        assert_eq!(
            VoiceEndpointsFile::parse("").unwrap(),
            VoiceEndpointsFile::default()
        );
    }

    #[test]
    fn unknown_keys_are_refused_at_every_level() {
        for text in [
            "colour = 1\n",
            "[rooms]\nnames = []\nextra = 1\n",
            "[endpoints.a]\nlistening = \"spotter\"\nmicrophone = \"x\"\n",
            "[endpoints.a.duck]\nramp_db = 3\nramp = 1\n",
            "[endpoints.a.receiver]\ncontrol = \"eiscp\"\nhost = \"h\"\nport = 1\n",
            "[endpoints.a]\nlistening = \"always\"\n",
            "[endpoints.a]\ntakeover = [\"hdmi\"]\n",
        ] {
            assert!(VoiceEndpointsFile::parse(text).is_err(), "accepted: {text}");
        }
    }

    #[test]
    fn the_version_follows_the_entry() {
        let a = EndpointEntry::default();
        let mut b = a.clone();
        b.listening = Some(Listening::VadForward);
        assert_eq!(a.version(), EndpointEntry::default().version());
        assert_ne!(a.version(), b.version());
        assert_eq!(a.version().len(), 16);
        let answer = ConfigAnswer::new(b.clone(), vec![]);
        let json = serde_json::to_value(&answer).unwrap();
        assert_eq!(json["entry"]["listening"], "vad-forward");
        assert_eq!(json["triggers"], serde_json::json!([]));
        let back: ConfigAnswer = serde_json::from_value(json).unwrap();
        assert_eq!(back, answer);
    }

    #[test]
    fn the_version_covers_the_triggers() {
        let entry = EndpointEntry::default();
        let none = ConfigAnswer::new(entry.clone(), vec![]);
        let one = ConfigAnswer::new(
            entry.clone(),
            vec![ListenTrigger::new("app-a/0", "wake", None)],
        );
        let longer = ConfigAnswer::new(
            entry.clone(),
            vec![ListenTrigger::new("app-a/0", "wake", Some(30_000))],
        );
        assert_ne!(none.config_version, one.config_version, "a trigger added");
        assert_ne!(
            one.config_version, longer.config_version,
            "a context changed"
        );
        assert_eq!(
            one.config_version,
            ConfigAnswer::new(
                entry,
                vec![ListenTrigger::new("app-a/0", "wake", Some(10_000))]
            )
            .config_version
        );
        assert_eq!(one.config_version.len(), 16);
        let json = serde_json::to_value(&one).unwrap();
        assert_eq!(
            json["triggers"][0],
            serde_json::json!({"id": "app-a/0", "word": "wake", "contextBeforeMs": 10_000})
        );
        assert_eq!(
            ListenTrigger::new("x", "w", Some(60_000)).context_before_ms,
            CONTEXT_BEFORE_MAX_MS
        );
        // A trigger with an unknown field, or an answer without triggers, is refused.
        let mut bad = json.clone();
        bad["triggers"][0]["kind"] = "phrase".into();
        assert!(serde_json::from_value::<ConfigAnswer>(bad).is_err());
        let mut bad = json;
        bad.as_object_mut().unwrap().remove("triggers");
        assert!(serde_json::from_value::<ConfigAnswer>(bad).is_err());
        let over = ConfigAnswer {
            triggers: vec![ListenTrigger {
                id: "x".into(),
                word: "w".into(),
                context_before_ms: 30_001,
            }],
            ..none
        };
        assert!(over.check().is_err());
    }
}
