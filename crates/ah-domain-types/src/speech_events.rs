// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Normalized speech events from screen readers (Orca, VoiceOver, NVDA).
//!
//! These types are shared between the speech-dispatcher output module,
//! the CLI `desktop sr-*` commands, and the MCP tool layer.

use serde::{Deserialize, Serialize};

/// A normalized speech event from the screen reader.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SpeechEvent {
    /// Normalized text of the utterance.
    pub text: String,
    /// Kind of speech event (announcement, navigation, alert, etc.).
    pub kind: SpeechEventKind,
    /// Source screen reader (orca, voiceover, nvda).
    pub source: String,
    /// Timestamp (ISO 8601).
    pub timestamp: String,
    /// Sequence number for ordering.
    pub seq: u64,
}

/// Discriminator for the kind of speech produced by the screen reader.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SpeechEventKind {
    /// Focus moved to a new element.
    Navigation,
    /// General announcement (e.g., typed text echo).
    Announcement,
    /// Alert / live-region update.
    Alert,
    /// Continuous "read all" output.
    ReadAll,
    /// Widget label readout.
    Label,
    /// State change announcement (e.g., "checked", "expanded").
    State,
}

/// Orca navigation direction used by `desktop sr-navigate`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NavigationDirection {
    /// Move to next focusable element.
    Next,
    /// Move to previous focusable element.
    Previous,
    /// Read all content from current position.
    ReadAll,
}

impl std::fmt::Display for NavigationDirection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Next => write!(f, "next"),
            Self::Previous => write!(f, "previous"),
            Self::ReadAll => write!(f, "read_all"),
        }
    }
}

impl std::str::FromStr for NavigationDirection {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "next" => Ok(Self::Next),
            "previous" | "prev" => Ok(Self::Previous),
            "read_all" | "readall" | "read-all" => Ok(Self::ReadAll),
            other => Err(format!(
                "unknown navigation direction '{other}'; expected next, previous, or read_all"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_event_roundtrip_json() {
        let event = SpeechEvent {
            text: "Login button".into(),
            kind: SpeechEventKind::Navigation,
            source: "orca".into(),
            timestamp: "2025-06-01T12:00:00Z".into(),
            seq: 1,
        };
        let json = serde_json::to_string(&event).unwrap();
        let parsed: SpeechEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(event, parsed);
    }

    #[test]
    fn speech_event_kind_serde() {
        let kinds = vec![
            (SpeechEventKind::Navigation, "\"navigation\""),
            (SpeechEventKind::Announcement, "\"announcement\""),
            (SpeechEventKind::Alert, "\"alert\""),
            (SpeechEventKind::ReadAll, "\"read_all\""),
            (SpeechEventKind::Label, "\"label\""),
            (SpeechEventKind::State, "\"state\""),
        ];
        for (kind, expected_json) in kinds {
            let json = serde_json::to_string(&kind).unwrap();
            assert_eq!(json, expected_json);
            let parsed: SpeechEventKind = serde_json::from_str(&json).unwrap();
            assert_eq!(kind, parsed);
        }
    }

    #[test]
    fn navigation_direction_from_str() {
        assert_eq!(
            "next".parse::<NavigationDirection>().unwrap(),
            NavigationDirection::Next
        );
        assert_eq!(
            "prev".parse::<NavigationDirection>().unwrap(),
            NavigationDirection::Previous
        );
        assert_eq!(
            "read_all".parse::<NavigationDirection>().unwrap(),
            NavigationDirection::ReadAll
        );
        assert_eq!(
            "read-all".parse::<NavigationDirection>().unwrap(),
            NavigationDirection::ReadAll
        );
        assert!("invalid".parse::<NavigationDirection>().is_err());
    }

    #[test]
    fn ndjson_parse_multiple_events() {
        let ndjson = r#"{"text":"Username","kind":"label","source":"orca","timestamp":"2025-06-01T12:00:00Z","seq":1}
{"text":"text field","kind":"navigation","source":"orca","timestamp":"2025-06-01T12:00:01Z","seq":2}
{"text":"Login","kind":"navigation","source":"orca","timestamp":"2025-06-01T12:00:02Z","seq":3}
"#;
        let events: Vec<SpeechEvent> = ndjson
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].text, "Username");
        assert_eq!(events[1].kind, SpeechEventKind::Navigation);
        assert_eq!(events[2].seq, 3);
    }
}
