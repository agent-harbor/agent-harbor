// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The front-end a session was started from (`specs/Session-Lifecycle.md`
//! § Every Session on the Lifecycle Feed, FES-AREQ10).
//!
//! A session records it once, when it is created, and never changes it. It is
//! carried by the session row in the local database, by every row of
//! `GET /api/v1/sessions` and by every `lifecycle` frame of
//! `GET /api/v1/session-lifecycle/events` (`originFrontEnd`), and it is named
//! by the request that creates a session (`POST /api/v1/tasks`,
//! `POST /api/v1/sessions`, `PUT /api/v1/sessions/{id}/direct`) and by the
//! `AH_ORIGIN_FRONT_END` variable the `ah` launchers read
//! ([`ORIGIN_FRONT_END_ENV`]).
//! Every one of them spells it the same way, as [`OriginFrontEnd::as_str`]
//! does.
//!
//! The built-in values are closed. An extension contributes front-ends of its
//! own, each with an id ([`is_valid_front_end_id`]), so the set as a whole is
//! open: a reader must accept an id it does not know and show it as it is.
//! A session recorded before the field existed reads [`OriginFrontEnd::Unknown`],
//! which a front-end shows no label for rather than guessing.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The longest front-end id accepted.
pub const MAX_FRONT_END_ID_LEN: usize = 64;

/// The environment variable an `ah` launcher reads its origin from (`cli`
/// when it is unset). A program that runs `ah` on the operator's behalf sets
/// it (`ai --ah-lite` sets `ah-lite`). The launcher takes it out of its
/// agent's environment, so a session the agent starts records `cli`, except
/// `manager`, which stays: the server and the Manager's own launchers put it
/// in a Manager agent's environment, so every worker a Manager starts records
/// `manager`.
pub const ORIGIN_FRONT_END_ENV: &str = "AH_ORIGIN_FRONT_END";

/// The front-end a session was started from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum OriginFrontEnd {
    /// An `ah` launcher in a terminal (`ah claude`, `ah task`, `ah session
    /// new`), unless something below applies.
    Cli,
    /// `ai --ah-lite`, the operator's wrapper that runs agents through `ah`.
    AhLite,
    /// The WebUI.
    WebUi,
    /// The TUI dashboard (`ah tui`).
    Tui,
    /// A Manager agent, whatever launcher it used.
    Manager,
    /// A front-end an extension contributes, by its id.
    Extension(String),
    /// Not recorded: the session predates the field, or the client that
    /// created it did not say.
    #[default]
    Unknown,
}

impl OriginFrontEnd {
    /// Every built-in value, in the order the spec lists them.
    pub const BUILT_IN: [OriginFrontEnd; 6] = [
        OriginFrontEnd::Cli,
        OriginFrontEnd::AhLite,
        OriginFrontEnd::WebUi,
        OriginFrontEnd::Tui,
        OriginFrontEnd::Manager,
        OriginFrontEnd::Unknown,
    ];

    /// The wire spelling (`cli`, `ah-lite`, `webui`, `tui`, `manager`, the
    /// extension's id, `unknown`).
    pub fn as_str(&self) -> &str {
        match self {
            OriginFrontEnd::Cli => "cli",
            OriginFrontEnd::AhLite => "ah-lite",
            OriginFrontEnd::WebUi => "webui",
            OriginFrontEnd::Tui => "tui",
            OriginFrontEnd::Manager => "manager",
            OriginFrontEnd::Extension(id) => id,
            OriginFrontEnd::Unknown => "unknown",
        }
    }

    /// Whether the origin was recorded (anything but [`Self::Unknown`]).
    pub fn is_known(&self) -> bool {
        !matches!(self, OriginFrontEnd::Unknown)
    }

    /// Read a stored value (a database column, a persisted journal): a value
    /// that does not parse reads [`Self::Unknown`] rather than failing the
    /// whole row, because a reader cannot repair it and a front-end shows no
    /// label for it either way.
    pub fn from_stored(value: &str) -> Self {
        value.parse().unwrap_or_default()
    }

    /// The front-end descriptor id (FES-M0 front-end descriptors: `ah-webui`,
    /// `ah-tui`, `ah-gui`, `telegram`, or an extension's id) of the front-end
    /// this origin names, the id presence and attention reports carry; `None`
    /// for an origin kind that is not a front-end with presence (`cli`,
    /// `ah-lite`, `manager`) and for `unknown`. An extension's origin is its
    /// descriptor id, unchanged (`specs/Session-Lifecycle.md` § Every Session
    /// on the Lifecycle Feed, "Origins and front-end descriptors").
    pub fn descriptor_id(&self) -> Option<&str> {
        match self {
            OriginFrontEnd::WebUi => Some(WEBUI_DESCRIPTOR_ID),
            OriginFrontEnd::Tui => Some(TUI_DESCRIPTOR_ID),
            OriginFrontEnd::Extension(id) => Some(id),
            OriginFrontEnd::Cli
            | OriginFrontEnd::AhLite
            | OriginFrontEnd::Manager
            | OriginFrontEnd::Unknown => None,
        }
    }
}

/// The WebUI's front-end descriptor id, which names the origin `webui`.
pub const WEBUI_DESCRIPTOR_ID: &str = "ah-webui";
/// The TUI's front-end descriptor id, which names the origin `tui`.
pub const TUI_DESCRIPTOR_ID: &str = "ah-tui";

/// Whether `id` may name a front-end: 1 to [`MAX_FRONT_END_ID_LEN`] lower-case
/// ASCII letters, digits, `-`, `_` or `.`, starting with a letter or a digit.
/// Kept narrow so an id is safe in a log line, a URL and a file name, which
/// is where front-ends and their skill files use it.
pub fn is_valid_front_end_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_FRONT_END_ID_LEN
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
}

impl fmt::Display for OriginFrontEnd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A string that cannot name a front-end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseOriginFrontEndError {
    /// The rejected input, verbatim.
    pub input: String,
}

impl fmt::Display for ParseOriginFrontEndError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid front-end '{}': expected cli, ah-lite, webui, tui, manager, unknown, or an \
             extension's front-end id (1-{MAX_FRONT_END_ID_LEN} lower-case letters, digits, '-', \
             '_' or '.', starting with a letter or digit)",
            self.input.escape_debug()
        )
    }
}

impl std::error::Error for ParseOriginFrontEndError {}

impl FromStr for OriginFrontEnd {
    type Err = ParseOriginFrontEndError;

    /// Parse the exact spelling. A built-in name is always its built-in
    /// value, so an extension cannot claim `cli`. The descriptor ids of the
    /// built-in front-ends with an origin kind of their own (`ah-webui`,
    /// `ah-tui`) read as that kind, so a front-end that knows only its
    /// descriptor id still records the right origin, and no extension can
    /// claim them.
    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Ok(match input {
            "cli" => OriginFrontEnd::Cli,
            "ah-lite" => OriginFrontEnd::AhLite,
            "webui" | WEBUI_DESCRIPTOR_ID => OriginFrontEnd::WebUi,
            "tui" | TUI_DESCRIPTOR_ID => OriginFrontEnd::Tui,
            "manager" => OriginFrontEnd::Manager,
            "unknown" => OriginFrontEnd::Unknown,
            id if is_valid_front_end_id(id) => OriginFrontEnd::Extension(id.to_string()),
            _ => {
                return Err(ParseOriginFrontEndError {
                    input: input.to_string(),
                });
            }
        })
    }
}

impl Serialize for OriginFrontEnd {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// Strict, as [`FromStr`]: a request naming a malformed front-end is refused,
/// and a server never sends one.
impl<'de> Deserialize<'de> for OriginFrontEnd {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each built-in value round-trips through its spelling; an extension id
    /// reads as that extension; a built-in name never reads as an extension;
    /// a malformed id is refused by the deserializer and reads `unknown` from
    /// storage.
    ///
    /// @tag front-end-surfaces
    /// @spec specs/Session-Lifecycle.md#every-session-on-the-lifecycle-feed-fes-m0
    #[test]
    fn test_origin_front_end_spellings() {
        let expected = [
            (OriginFrontEnd::Cli, "cli"),
            (OriginFrontEnd::AhLite, "ah-lite"),
            (OriginFrontEnd::WebUi, "webui"),
            (OriginFrontEnd::Tui, "tui"),
            (OriginFrontEnd::Manager, "manager"),
            (OriginFrontEnd::Unknown, "unknown"),
        ];
        assert_eq!(expected.len(), OriginFrontEnd::BUILT_IN.len());
        for (value, spelling) in expected {
            let json = serde_json::to_value(&value).expect("serialize");
            assert_eq!(json, serde_json::Value::String(spelling.to_string()));
            let back: OriginFrontEnd = serde_json::from_value(json).expect("deserialize");
            assert_eq!(back, value);
            assert_eq!(spelling.parse::<OriginFrontEnd>(), Ok(value.clone()));
            assert_eq!(OriginFrontEnd::from_stored(spelling), value);
        }

        let extension: OriginFrontEnd = serde_json::from_str("\"code.tracer-1\"").expect("id");
        assert_eq!(
            extension,
            OriginFrontEnd::Extension("code.tracer-1".to_string())
        );
        assert_eq!(
            serde_json::to_string(&extension).expect("ser"),
            "\"code.tracer-1\""
        );

        for malformed in ["", "CLI", "-x", "a b", "x\ny", "é", &"a".repeat(65)] {
            assert!(
                serde_json::from_value::<OriginFrontEnd>(serde_json::Value::String(
                    malformed.to_string()
                ))
                .is_err(),
                "{malformed:?} accepted"
            );
            assert_eq!(
                OriginFrontEnd::from_stored(malformed),
                OriginFrontEnd::Unknown
            );
        }
        assert!(is_valid_front_end_id(&"a".repeat(64)));
        assert_eq!(OriginFrontEnd::default(), OriginFrontEnd::Unknown);
    }

    /// Origins map to front-end descriptor ids one way and descriptor ids
    /// read back as origins: `webui` and `tui` are `ah-webui` and `ah-tui`,
    /// and those ids read as `webui` and `tui` (so they are spelled the
    /// origin's way on the wire); an extension's origin is its descriptor id;
    /// `cli`, `ah-lite`, `manager` and `unknown` name no front-end with
    /// presence. Negative control: another built-in descriptor id
    /// (`telegram`, `ah-gui`) is that front-end's own origin, unchanged.
    ///
    /// @tag front-end-surfaces
    /// @spec specs/Session-Lifecycle.md#every-session-on-the-lifecycle-feed-fes-m0
    #[test]
    fn test_origin_front_end_descriptor_mapping() {
        assert_eq!(OriginFrontEnd::WebUi.descriptor_id(), Some("ah-webui"));
        assert_eq!(OriginFrontEnd::Tui.descriptor_id(), Some("ah-tui"));
        for kind in [
            OriginFrontEnd::Cli,
            OriginFrontEnd::AhLite,
            OriginFrontEnd::Manager,
            OriginFrontEnd::Unknown,
        ] {
            assert_eq!(kind.descriptor_id(), None, "{kind}");
        }
        assert_eq!(
            "ah-webui".parse::<OriginFrontEnd>(),
            Ok(OriginFrontEnd::WebUi)
        );
        assert_eq!("ah-tui".parse::<OriginFrontEnd>(), Ok(OriginFrontEnd::Tui));
        assert_eq!(
            serde_json::to_string(&"ah-webui".parse::<OriginFrontEnd>().unwrap()).unwrap(),
            "\"webui\""
        );
        for descriptor in ["telegram", "ah-gui", "ah-background"] {
            let origin: OriginFrontEnd = descriptor.parse().expect(descriptor);
            assert_eq!(origin, OriginFrontEnd::Extension(descriptor.to_string()));
            assert_eq!(origin.descriptor_id(), Some(descriptor));
        }
    }
}
