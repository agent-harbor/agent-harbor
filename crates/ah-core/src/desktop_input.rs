// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The vocabulary of daemon-mediated desktop input (GA7, DMI-AREQ1).
//!
//! `specs/Computer-Use/Computer-Use.md` § "Daemon-mediated desktop input
//! (DMI-AREQ1)" has the daemon, not the `ah` process, perform desktop input
//! under the one Accessibility and Screen Recording grant given to Agent
//! Harbor. The CLI sends a [`DesktopOp`] inside a `ControlRequest::Desktop`
//! and prints the daemon's answer. This module holds what both sides name:
//! the operations, the grants and their states, and the stable refusal codes.
//! The authorization and the backends live in `ah-server` and the daemon.
//!
//! The operation travels as JSON (`op_json`) rather than as one SSZ struct per
//! verb, so the closed set can grow without a wire-format change for each verb.

use serde::{Deserialize, Serialize};

/// The caller is not one the daemon will act for (another user, an unattested
/// peer, a sandboxed caller without a capability for this session, a caller
/// whose consent was declined, or a verb its capability does not allow).
pub const CODE_NOT_AUTHORIZED: &str = "not-authorized";
/// The daemon holds no grant the request needs. The refusal names it in
/// `grant`, and the message gives the one-step fix.
pub const CODE_GRANT_MISSING: &str = "grant-missing";
/// The daemon cannot act for desktop requests (it is not the process the
/// grant belongs to; see DMI-AREQ1 § "Which process holds the grant").
pub const CODE_DAEMON_NOT_ELIGIBLE: &str = "daemon-not-eligible";
/// The per-session input budget is spent. A later request is admitted once
/// time has refilled the budget.
pub const CODE_RATE_LIMITED: &str = "rate-limited";
/// `ah desktop stop-all` is in effect; input is refused until
/// `ah desktop resume`.
pub const CODE_KILL_SWITCH: &str = "kill-switch";
/// This daemon has no desktop backend (it was started without one, or on a
/// platform that has none).
pub const CODE_BACKEND_UNAVAILABLE: &str = "backend-unavailable";
/// The request could not be decoded or names an unknown verb.
pub const CODE_BAD_REQUEST: &str = "bad-request";
/// The backend failed for a reason the caller cannot fix.
pub const CODE_INTERNAL: &str = "internal";

/// A capability that may read the accessibility tree and capture the screen.
pub const CAPABILITY_READ: &str = "read";
/// A capability that may also send input (click, type, key, scroll, drag).
pub const CAPABILITY_INPUT: &str = "input";

/// One macOS privacy grant the daemon's identity needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Grant {
    /// `AXIsProcessTrusted`: the grant that lets input and the tree work.
    Accessibility,
    /// The grant that lets screenshots and recordings see window content.
    ScreenRecording,
}

impl Grant {
    /// The name the CLI, the health check and the JSON use.
    pub fn as_str(self) -> &'static str {
        match self {
            Grant::Accessibility => "accessibility",
            Grant::ScreenRecording => "screen-recording",
        }
    }

    /// The name of the `ah health` fix for this grant (GA8 adds the command).
    pub fn fix_command(self) -> &'static str {
        match self {
            Grant::Accessibility => "ah health fix-accessibility",
            Grant::ScreenRecording => "ah health fix-screen-recording",
        }
    }
}

/// The message a `grant-missing` refusal carries: the instruction names
/// Agent Harbor, never a terminal or `tmux`, because the grant belongs to the
/// daemon and the terminal's own grant does not reach it.
pub fn grant_missing_message(grant: Grant) -> String {
    let pane = match grant {
        Grant::Accessibility => "Accessibility",
        Grant::ScreenRecording => "Screen Recording",
    };
    format!(
        "Grant Agent Harbor in System Settings → Privacy & Security → {pane} \
         (or run `{}`)",
        grant.fix_command()
    )
}

/// What the OS says about one grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GrantState {
    /// The grant is given to the daemon's identity.
    Granted,
    /// The grant is refused, or was revoked while the daemon runs.
    Denied,
    /// The user has not been asked yet.
    NotDetermined,
    /// This platform has no such grant (Linux and Windows keep their own
    /// path; DMI-AREQ1 § "Other platforms").
    NotApplicable,
}

/// The grant status the health check reads (GA8) and the CLI prints.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantSnapshot {
    pub accessibility: GrantState,
    pub screen_recording: GrantState,
    /// The identity the grants belong to, for the message to the user.
    pub holder: String,
    /// Whether this daemon is one that may serve desktop requests.
    pub eligible: bool,
    /// Whether a desktop session is automating now (a live consent).
    pub automating: bool,
}

/// One desktop request, as the daemon performs it.
///
/// The verbs are the ones that send input. Tree, element, capture and the
/// other read verbs are not routed through the daemon yet (GA7 gap; see the
/// milestone's report). `StopAll` and `Resume` are the kill switch, which only
/// the user may send.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "kebab-case")]
pub enum DesktopOp {
    /// `ah desktop click X Y`.
    Click {
        x: f64,
        y: f64,
        /// `left` or `right`.
        button: String,
        #[serde(default)]
        app: Option<String>,
    },
    /// `ah desktop type TEXT`. The text is never logged; only its length is.
    Type {
        text: String,
        #[serde(default)]
        app: Option<String>,
    },
    /// `ah desktop key COMBO`.
    Key {
        combo: String,
        #[serde(default)]
        app: Option<String>,
    },
    /// `ah desktop scroll`.
    Scroll {
        x: f64,
        y: f64,
        delta_y: i32,
        #[serde(default)]
        app: Option<String>,
    },
    /// `ah desktop drag --from --to`.
    Drag {
        from: (f64, f64),
        to: (f64, f64),
        #[serde(default)]
        app: Option<String>,
    },
    /// `ah desktop stop-all`: revoke every capability and refuse input.
    StopAll,
    /// `ah desktop resume`: admit input again after `stop-all`.
    Resume,
}

impl DesktopOp {
    /// The verb's name, for the audit log and the refusal messages.
    pub fn verb(&self) -> &'static str {
        match self {
            DesktopOp::Click { .. } => "click",
            DesktopOp::Type { .. } => "type",
            DesktopOp::Key { .. } => "key",
            DesktopOp::Scroll { .. } => "scroll",
            DesktopOp::Drag { .. } => "drag",
            DesktopOp::StopAll => "stop-all",
            DesktopOp::Resume => "resume",
        }
    }

    /// Whether the verb sends input (and so needs input rights and counts
    /// against the rate limit). The kill-switch verbs do not.
    pub fn is_input(&self) -> bool {
        !matches!(self, DesktopOp::StopAll | DesktopOp::Resume)
    }

    /// The application the verb targets, when it names one.
    pub fn app(&self) -> Option<&str> {
        match self {
            DesktopOp::Click { app, .. }
            | DesktopOp::Type { app, .. }
            | DesktopOp::Key { app, .. }
            | DesktopOp::Scroll { app, .. }
            | DesktopOp::Drag { app, .. } => app.as_deref(),
            DesktopOp::StopAll | DesktopOp::Resume => None,
        }
    }

    /// The length of the text a `type` verb carries, for the audit log.
    pub fn text_len(&self) -> Option<usize> {
        match self {
            DesktopOp::Type { text, .. } => Some(text.chars().count()),
            _ => None,
        }
    }

    /// The operation as the JSON that `ControlRequest::Desktop` carries.
    pub fn to_json(&self) -> Vec<u8> {
        // Every field is a plain value that serializes, so this cannot fail;
        // an empty payload would be refused as `bad-request` regardless.
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// Decode the JSON a request carries.
    pub fn from_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_op_round_trips_through_its_json() {
        let ops = [
            DesktopOp::Click {
                x: 1.5,
                y: 2.0,
                button: "right".into(),
                app: Some("Notes".into()),
            },
            DesktopOp::Type {
                text: "naïve".into(),
                app: None,
            },
            DesktopOp::Key {
                combo: "ctrl+s".into(),
                app: None,
            },
            DesktopOp::Scroll {
                x: 0.0,
                y: 0.0,
                delta_y: -3,
                app: None,
            },
            DesktopOp::Drag {
                from: (1.0, 2.0),
                to: (3.0, 4.0),
                app: None,
            },
            DesktopOp::StopAll,
            DesktopOp::Resume,
        ];
        for op in ops {
            let decoded = DesktopOp::from_json(&op.to_json()).expect("decodes");
            assert_eq!(decoded, op);
        }
    }

    /// A `type` op is measured in characters, not bytes, so the audit log's
    /// length is what a reader would count.
    #[test]
    fn typed_text_is_measured_in_characters() {
        let op = DesktopOp::Type {
            text: "naïve".into(),
            app: None,
        };
        assert_eq!(op.text_len(), Some(5));
        assert_eq!(DesktopOp::StopAll.text_len(), None);
    }

    #[test]
    fn only_the_kill_switch_verbs_are_not_input() {
        assert!(!DesktopOp::StopAll.is_input());
        assert!(!DesktopOp::Resume.is_input());
        assert!(
            DesktopOp::Key {
                combo: "a".into(),
                app: None
            }
            .is_input()
        );
    }

    #[test]
    fn the_grant_message_names_agent_harbor_and_the_fix() {
        let message = grant_missing_message(Grant::Accessibility);
        assert!(message.contains("Grant Agent Harbor in System Settings"));
        assert!(message.contains("ah health fix-accessibility"));
        assert!(!message.contains("tmux"));
    }
}
