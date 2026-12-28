// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the board can honour of its entry's `takeover` and `spoken_line`
//! (`specs/Voice-Apps.md` § Device classes, § Endpoint configuration).
//!
//! The ordered lists are filtered to what this board has. Each method or
//! strategy the entry names but the board cannot use is skipped, so the next
//! one in the list is used, and it is reported as a registry note
//! `{ key, reason }` in the heartbeat. Keys left out take the spec's defaults
//! (`takeover`: `["cec"]` with a CEC adapter, otherwise `[]`; `spoken_line`:
//! `["pause", "local", "screen"]` filtered to what the board has) and are
//! never reported: a default filtered down is not a key the user set.
//!
//! The network controls (`receiver`, `tv`) and the board's own media player
//! are facts this service does not have yet: until the hub's downlink and
//! the controls land, a `receiver` or `tv` takeover and a `pause` or `duck`
//! say so in a note instead of being tried.

use std::path::{Path, PathBuf};

use ah_voice_endpoint::config::{EndpointEntry, SpokenLine, Takeover};
use ah_voice_endpoint::heartbeat::RegistryNote;

/// The board's answer to a `reboot` message (`skipped`, with this reason):
/// its footprint grants no right to reboot the device, and adding one would
/// be system-wide, which is the operator's decision.
pub const NO_REBOOT_PERMISSION: &str = "no permission to reboot this device";

/// Network-control protocols this service can drive. None yet: the controls
/// come with the downlink.
pub const SUPPORTED_CONTROLS: &[&str] = &[];

/// What the board has, as far as `takeover` and `spoken_line` need it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// An HDMI-CEC adapter (`/dev/cec*`).
    pub cec_adapter: bool,
    /// The board's own media player, which `pause` pauses.
    pub own_player: bool,
    /// A screen of its own, or a toast it can show.
    pub screen: bool,
    /// The board's audio outputs, by ALSA card id.
    pub outputs: Vec<String>,
}

impl Capabilities {
    /// Nothing: the facts of a fixture run.
    pub fn none() -> Self {
        Self::default()
    }

    /// Read from a Linux root (`/` on the board; a fixture tree in tests).
    pub fn probe(root: &Path) -> Self {
        let cec_adapter = std::fs::read_dir(root.join("dev"))
            .map(|d| {
                d.flatten().any(|e| {
                    let n = e.file_name();
                    let n = n.to_string_lossy();
                    n.strip_prefix("cec")
                        .is_some_and(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()))
                })
            })
            .unwrap_or(false);
        let outputs = std::fs::read_to_string(root.join("proc/asound/cards"))
            .map(|t| alsa_card_ids(&t))
            .unwrap_or_default();
        Self {
            cec_adapter,
            own_player: false,
            screen: false,
            outputs,
        }
    }

    /// Whether `device` names one of the board's outputs: a card id, or an
    /// ALSA device string naming one (`hw:CARD=<id>`, `plughw:<id>`, …).
    pub fn has_output(&self, device: &str) -> bool {
        let card = device
            .split_once(':')
            .map(|(_, rest)| rest)
            .unwrap_or(device)
            .split(',')
            .next()
            .unwrap_or("");
        let card = card.strip_prefix("CARD=").unwrap_or(card);
        !card.is_empty() && self.outputs.iter().any(|o| o == card)
    }
}

/// The card ids in `/proc/asound/cards` (lines like ` 1 [Device ]: USB-Audio - …`).
pub fn alsa_card_ids(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim_start();
            let (num, rest) = l.split_once(' ')?;
            if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let rest = rest.trim_start().strip_prefix('[')?;
            let (id, _) = rest.split_once(']')?;
            let id = id.trim();
            (!id.is_empty()).then(|| id.to_string())
        })
        .collect()
}

/// The board's default root for [`Capabilities::probe`].
pub fn linux_root() -> PathBuf {
    PathBuf::from("/")
}

fn note(key: &str, reason: impl Into<String>) -> RegistryNote {
    RegistryNote {
        key: key.into(),
        reason: reason.into(),
    }
}

fn control_reason(which: &str, entry_control: Option<&str>) -> Option<String> {
    match entry_control {
        None => Some(format!("no `{which}` is configured")),
        Some(c) if !SUPPORTED_CONTROLS.contains(&c) => Some(format!(
            "`{which}.control = \"{c}\"` is not supported by this endpoint service yet"
        )),
        Some(_) => None,
    }
}

/// The takeover methods to try, in order, and the notes for those skipped.
pub fn takeover(entry: &EndpointEntry, caps: &Capabilities) -> (Vec<Takeover>, Vec<RegistryNote>) {
    let Some(listed) = &entry.takeover else {
        return (
            if caps.cec_adapter {
                vec![Takeover::Cec]
            } else {
                vec![]
            },
            vec![],
        );
    };
    let mut usable = Vec::new();
    let mut notes = Vec::new();
    for &m in listed {
        let why = match m {
            Takeover::Cec => {
                (!caps.cec_adapter).then(|| "no HDMI-CEC adapter on this board".to_string())
            }
            Takeover::Receiver => control_reason(
                "receiver",
                entry.receiver.as_ref().map(|d| d.control.as_str()),
            ),
            Takeover::Tv => control_reason("tv", entry.tv.as_ref().map(|d| d.control.as_str())),
        };
        match why {
            None => usable.push(m),
            Some(reason) => notes.push(note(&format!("takeover.{}", takeover_name(m)), reason)),
        }
    }
    (usable, notes)
}

/// The spoken-line strategies to try, in order, and the notes for those
/// skipped.
pub fn spoken_line(
    entry: &EndpointEntry,
    caps: &Capabilities,
) -> (Vec<SpokenLine>, Vec<RegistryNote>) {
    let speaker = entry.local_speaker.as_ref().map(|s| s.device.as_str());
    let speaker_reason = match speaker {
        None => Some("no `local_speaker.device` is configured".to_string()),
        Some(d) if !caps.has_output(d) => Some(format!(
            "`local_speaker.device = \"{d}\"` is not an output of this board"
        )),
        Some(_) => None,
    };
    let reason = |s: SpokenLine| -> Option<String> {
        match s {
            SpokenLine::Pause => (!caps.own_player)
                .then(|| "no media player of this board's own to pause".to_string()),
            SpokenLine::Duck => {
                let control = match (&entry.receiver, &entry.tv) {
                    (None, None) => Some("no `receiver` or `tv` to duck".to_string()),
                    (r, t) => {
                        let ok = [r, t].iter().any(|d| {
                            d.as_ref()
                                .is_some_and(|d| SUPPORTED_CONTROLS.contains(&d.control.as_str()))
                        });
                        (!ok).then(|| "the configured network control is not supported by this endpoint service yet".to_string())
                    }
                };
                control.or_else(|| speaker_reason.clone())
            }
            SpokenLine::Local => speaker_reason.clone(),
            SpokenLine::Screen => {
                (!caps.screen).then(|| "no screen or toast on this board".to_string())
            }
        }
    };
    match &entry.spoken_line {
        None => (
            [SpokenLine::Pause, SpokenLine::Local, SpokenLine::Screen]
                .into_iter()
                .filter(|&s| reason(s).is_none())
                .collect(),
            vec![],
        ),
        Some(listed) => {
            let mut usable = Vec::new();
            let mut notes = Vec::new();
            for &s in listed {
                match reason(s) {
                    None => usable.push(s),
                    Some(r) => notes.push(note(&format!("spoken_line.{}", spoken_name(s)), r)),
                }
            }
            (usable, notes)
        }
    }
}

fn takeover_name(m: Takeover) -> &'static str {
    match m {
        Takeover::Cec => "cec",
        Takeover::Receiver => "receiver",
        Takeover::Tv => "tv",
    }
}

fn spoken_name(s: SpokenLine) -> &'static str {
    match s {
        SpokenLine::Pause => "pause",
        SpokenLine::Duck => "duck",
        SpokenLine::Local => "local",
        SpokenLine::Screen => "screen",
    }
}

/// Every capability note for `entry` on a board with `caps`.
pub fn notes(entry: &EndpointEntry, caps: &Capabilities) -> Vec<RegistryNote> {
    let mut out = takeover(entry, caps).1;
    out.extend(spoken_line(entry, caps).1);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_voice_endpoint::config::{DeviceControl, LocalSpeaker};

    const CARDS: &str = " 0 [Headphones     ]: bcm2835_headpho - bcm2835 Headphones\n                      bcm2835 Headphones\n 1 [Device         ]: USB-Audio - USB PnP Sound Device\n                      C-Media USB PnP Sound Device at usb-3f980000.usb-1.3\n";

    #[test]
    fn the_probe_reads_cec_and_cards_from_a_root() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("proc/asound")).unwrap();
        std::fs::create_dir_all(root.path().join("dev")).unwrap();
        std::fs::write(root.path().join("proc/asound/cards"), CARDS).unwrap();
        std::fs::write(root.path().join("dev/cecx"), "").unwrap();
        let caps = Capabilities::probe(root.path());
        assert_eq!(caps.outputs, vec!["Headphones", "Device"]);
        assert!(!caps.cec_adapter, "cecx is not a CEC adapter");
        std::fs::write(root.path().join("dev/cec0"), "").unwrap();
        assert!(Capabilities::probe(root.path()).cec_adapter);
        assert!(caps.has_output("Device"));
        assert!(caps.has_output("plughw:CARD=Device,DEV=0"));
        assert!(caps.has_output("hw:Device"));
        assert!(!caps.has_output("hw:Other"));
        assert!(!caps.has_output(""));
    }

    #[test]
    fn defaults_are_filtered_without_notes() {
        let mut caps = Capabilities {
            outputs: vec!["Device".into()],
            ..Capabilities::none()
        };
        let entry = EndpointEntry::default();
        assert_eq!(takeover(&entry, &caps), (vec![], vec![]));
        assert_eq!(spoken_line(&entry, &caps), (vec![], vec![]));
        caps.cec_adapter = true;
        let entry = EndpointEntry {
            local_speaker: Some(LocalSpeaker {
                device: "Device".into(),
            }),
            ..EndpointEntry::default()
        };
        assert_eq!(takeover(&entry, &caps).0, vec![Takeover::Cec]);
        assert_eq!(
            spoken_line(&entry, &caps),
            (vec![SpokenLine::Local], vec![])
        );
    }

    #[test]
    fn a_listed_method_the_board_cannot_use_is_skipped_and_noted() {
        let caps = Capabilities {
            outputs: vec!["Device".into()],
            ..Capabilities::none()
        };
        let entry = EndpointEntry {
            takeover: Some(vec![Takeover::Cec, Takeover::Receiver, Takeover::Tv]),
            spoken_line: Some(vec![
                SpokenLine::Pause,
                SpokenLine::Duck,
                SpokenLine::Local,
                SpokenLine::Screen,
            ]),
            receiver: Some(DeviceControl {
                control: "eiscp".into(),
                host: "receiver.example".into(),
            }),
            local_speaker: Some(LocalSpeaker {
                device: "plughw:Device".into(),
            }),
            ..EndpointEntry::default()
        };
        let (usable, notes) = takeover(&entry, &caps);
        assert!(usable.is_empty());
        let keys: Vec<_> = notes.iter().map(|n| n.key.as_str()).collect();
        assert_eq!(keys, ["takeover.cec", "takeover.receiver", "takeover.tv"]);
        assert!(notes[1].reason.contains("eiscp"));
        assert!(notes[2].reason.contains("no `tv`"));
        let (usable, notes) = spoken_line(&entry, &caps);
        assert_eq!(
            usable,
            vec![SpokenLine::Local],
            "the next strategy in the list is used"
        );
        let keys: Vec<_> = notes.iter().map(|n| n.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "spoken_line.pause",
                "spoken_line.duck",
                "spoken_line.screen"
            ]
        );
        // Negative control: a CEC adapter makes `cec` usable and its note goes.
        let caps = Capabilities {
            cec_adapter: true,
            ..caps
        };
        let (usable, notes) = takeover(&entry, &caps);
        assert_eq!(usable, vec![Takeover::Cec]);
        assert_eq!(notes.len(), 2);
    }

    #[test]
    fn a_local_speaker_that_is_not_an_output_is_noted() {
        let caps = Capabilities {
            outputs: vec!["Device".into()],
            ..Capabilities::none()
        };
        let entry = EndpointEntry {
            spoken_line: Some(vec![SpokenLine::Local]),
            local_speaker: Some(LocalSpeaker {
                device: "usb-mic-headphone-out".into(),
            }),
            ..EndpointEntry::default()
        };
        let n = notes(&entry, &caps);
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].key, "spoken_line.local");
        assert!(n[0].reason.contains("not an output"));
    }
}
