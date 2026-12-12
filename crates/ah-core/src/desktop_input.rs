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

pub mod scope;

/// The caller is not one the daemon will act for (another user, an unattested
/// peer, a sandboxed caller without a capability for this session, a caller
/// whose consent was declined, or a verb its capability does not allow).
pub const CODE_NOT_AUTHORIZED: &str = "not-authorized";
/// The daemon holds no grant the request needs. The refusal names it in
/// `grant`, and the message gives the one-step fix.
pub const CODE_GRANT_MISSING: &str = "grant-missing";
/// The retry hint of the hand-over before a desktop request (DMI-AREQ1
/// decision D6): this daemon was not started by launchd and has asked launchd
/// for a successor. The client waits for the successor and sends the request
/// again; the code never reaches the user.
pub const CODE_HANDING_OVER: &str = "handing-over";
/// The hand-over before a desktop request failed (launchd refused the start).
/// The message names launchd's answer and what to check; nothing was done.
pub const CODE_HANDOVER_FAILED: &str = "hand-over-failed";
/// The daemon runs a build that is not the Agent Harbor app bundle's daemon
/// binary (a Nix-store or activation-store build on a Mac where the app is
/// not installed), so it cannot hold the macOS grants, which follow the code
/// identity of the signed app bundle. The message names the operator's
/// action: install the Agent Harbor app bundle (the operator's decision of
/// 2026-11-21, `specs/Computer-Use/Computer-Use.md` beside decision D6).
/// Nothing was performed and no prompt was raised.
pub const CODE_APP_BUNDLE_REQUIRED: &str = "app-bundle-required";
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
/// The MCP server was asked for a desktop verb it would run in its own
/// process. That process holds no grant and no capability, so the verb must
/// go through the daemon (the matching `ah desktop` verb). Raised by the MCP
/// server; the daemon never answers with it.
pub const CODE_ROUTE_THROUGH_DAEMON_REQUIRED: &str = "route-through-daemon-required";

/// The umbrella read capability of the approved wording (DMI-AREQ1: "read
/// only, or input"): it admits both the observation and the capture classes.
pub const CAPABILITY_READ: &str = "read";
/// A capability that may read the accessibility tree and the window list
/// (`tree`, `find`, `element`, `text`, `wait`, `windows`, `list-apps`), and no
/// pixels. Added by GA7's second slice; see the milestone's spec-gap list.
pub const CAPABILITY_OBSERVE: &str = "observe";
/// A capability that may capture the screen (`screenshot`, `record`, `ocr`).
/// Added by GA7's second slice; see the milestone's spec-gap list.
pub const CAPABILITY_CAPTURE: &str = "capture";
/// A capability that may also send input (click, type, key, scroll, drag,
/// action, focus). It admits the observation and capture classes too: an agent
/// that may act must be able to see what it acts on.
pub const CAPABILITY_INPUT: &str = "input";

/// Every capability verb a mint may name.
pub const CAPABILITY_VERBS: [&str; 4] = [
    CAPABILITY_READ,
    CAPABILITY_OBSERVE,
    CAPABILITY_CAPTURE,
    CAPABILITY_INPUT,
];

/// What a desktop operation does to the desktop, and so which capability it
/// needs. The classes are the wire vocabulary's authorization unit: a
/// capability admits a class, never a single verb by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DesktopClass {
    /// Reads the accessibility tree or the window and application lists.
    /// Reveals UI text and structure, but no pixels.
    Observe,
    /// Reads pixels: a screenshot, a recording, or OCR of either.
    Capture,
    /// Drives the desktop: pointer, keyboard, accessibility actions, focus.
    Input,
    /// The user's kill switch (`stop-all`, `resume`). Never a capability.
    KillSwitch,
}

/// Whether a capability with `verbs` admits an operation of `class`.
///
/// `input` contains the other two observation classes, and `read` (the
/// approved umbrella) contains both of them; neither admits the kill switch.
/// This table is the single place the class-to-capability rule is written.
pub fn capability_admits(verbs: &[String], class: DesktopClass) -> bool {
    let has = |verb: &str| verbs.iter().any(|candidate| candidate == verb);
    match class {
        DesktopClass::Observe => {
            has(CAPABILITY_OBSERVE) || has(CAPABILITY_READ) || has(CAPABILITY_INPUT)
        }
        DesktopClass::Capture => {
            has(CAPABILITY_CAPTURE) || has(CAPABILITY_READ) || has(CAPABILITY_INPUT)
        }
        DesktopClass::Input => has(CAPABILITY_INPUT),
        DesktopClass::KillSwitch => false,
    }
}

/// One macOS privacy grant the daemon's identity needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

    /// The inverse of [`Grant::as_str`]; `None` for any other name.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "accessibility" => Some(Grant::Accessibility),
            "screen-recording" => Some(Grant::ScreenRecording),
            _ => None,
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

/// What the daemon did when asked to raise a grant prompt (GA8,
/// `ah health fix-accessibility`). The OS does not say whether it showed the
/// dialog, so `OsSuppressed` is the daemon's own inference: it already asked
/// for this grant in its lifetime and the grant is still missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RequestOutcome {
    /// The prompt was raised for the first time in this daemon's lifetime.
    PromptRaised,
    /// The grant is already given, so nothing was raised.
    AlreadyGranted,
    /// The grant is still missing after an earlier request, so the OS will not
    /// show the prompt again; the user must use System Settings.
    OsSuppressed,
    /// This daemon's platform has no such grant.
    NotApplicable,
    /// The OS call failed; the reason travels in the reply's `error`.
    Failed,
}

impl RequestOutcome {
    /// The name the CLI and the JSON use.
    pub fn as_str(self) -> &'static str {
        match self {
            RequestOutcome::PromptRaised => "prompt-raised",
            RequestOutcome::AlreadyGranted => "already-granted",
            RequestOutcome::OsSuppressed => "os-suppressed",
            RequestOutcome::NotApplicable => "not-applicable",
            RequestOutcome::Failed => "failed",
        }
    }

    /// The inverse of [`RequestOutcome::as_str`].
    pub fn parse(name: &str) -> Option<Self> {
        [
            RequestOutcome::PromptRaised,
            RequestOutcome::AlreadyGranted,
            RequestOutcome::OsSuppressed,
            RequestOutcome::NotApplicable,
            RequestOutcome::Failed,
        ]
        .into_iter()
        .find(|outcome| outcome.as_str() == name)
    }
}

/// The grant status the health check reads (GA8) and the CLI prints.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantSnapshot {
    pub accessibility: GrantState,
    pub screen_recording: GrantState,
    /// The identity the grants belong to, for the message to the user.
    pub holder: String,
    /// Whether a desktop session is automating now (a live consent).
    pub automating: bool,
    /// Set when this daemon cannot hold the grants at all because it does not
    /// run the app bundle's daemon binary ([`CODE_APP_BUNDLE_REQUIRED`]): the
    /// message, which names the operator's action. Absent from older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_bundle_required: Option<String>,
}

/// Which Appium-style session an accessibility read or action targets: the
/// `--session`, `--new` and `--endpoint` flags of the verbs that use the
/// accessibility tree. The daemon resolves the session with the same code the
/// CLI would have used.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// A desktop session name or ID; `None` for the default.
    #[serde(default)]
    pub session: Option<String>,
    /// `--new`: start a fresh session rather than reuse one.
    #[serde(default)]
    pub force_new: bool,
    /// The WebDriver endpoint the accessibility provider talks to.
    pub endpoint: String,
}

/// The accessibility-tree verbs. All five read the same tree through the same
/// provider call; they differ only in how the CLI filters and prints it, so the
/// daemon serves them as one read and records which verb asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TreeVerb {
    Tree,
    Find,
    Element,
    Text,
    Wait,
}

impl TreeVerb {
    /// The `ah desktop` verb name, for the audit log.
    pub fn name(self) -> &'static str {
        match self {
            TreeVerb::Tree => "tree",
            TreeVerb::Find => "find",
            TreeVerb::Element => "element",
            TreeVerb::Text => "text",
            TreeVerb::Wait => "wait",
        }
    }
}

/// One desktop request, as the daemon performs it.
///
/// The variants are the desktop verbs that act on the desktop through the OS
/// accessibility, input or capture APIs on macOS. Each names its own fields,
/// so a caller cannot send an argument the daemon does not understand, and
/// [`DesktopOp::class`] says which capability it needs. `StopAll` and `Resume`
/// are the kill switch, which only the user may send. The CLI-only verbs
/// (`doctor`, `session`, `snapshot`, and the rest of the set listed in the
/// milestone's report) do not appear here.
///
/// The tag is `op`, not `verb`, because the tree variant carries the verb name
/// as a field of its own.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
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
    /// `ah desktop action PATH ACTION [--value V]`: an accessibility action
    /// (press, set_value, ...) on the element at `path`. Input class. The value
    /// is typed text as far as the audit log is concerned: only its length is
    /// ever recorded.
    Action {
        target: Target,
        #[serde(default)]
        app: Option<String>,
        path: String,
        action: String,
        #[serde(default)]
        value: Option<String>,
    },
    /// `ah desktop focus PATH`: keyboard focus on the element at `path`. Input.
    Focus {
        target: Target,
        #[serde(default)]
        app: Option<String>,
        path: String,
    },
    /// `ah desktop focus-window <WINDOW_ID>`: bring a window to the front by
    /// the id `windows` reports (M11, the dashboard's host window). Input class:
    /// it changes what the user sees, so an agent needs input rights for it.
    FocusWindow {
        /// The window id the window listing reports (`windowId`).
        window_id: String,
        #[serde(default)]
        app: Option<String>,
    },
    /// `ah desktop tree`, and the tree that `find`, `element`, `text` and
    /// `wait` filter. Observe class.
    Tree {
        verb: TreeVerb,
        target: Target,
        #[serde(default)]
        app: Option<String>,
        max_depth: u32,
    },
    /// `ah desktop windows [--app] [--focused] [--workspace]`. Observe class.
    Windows {
        #[serde(default)]
        app: Option<String>,
        #[serde(default)]
        focused: bool,
        #[serde(default)]
        workspace: Option<String>,
    },
    /// `ah desktop list-apps`: the running applications. Observe class.
    ListApps,
    /// `ah desktop screenshot [--region] [--output]`. Capture class. `output`
    /// is an absolute path: the daemon's working directory is not the caller's.
    Screenshot {
        #[serde(default)]
        region: Option<String>,
        #[serde(default)]
        output: Option<String>,
    },
    /// `ah desktop record --duration S [--output]`. Capture class. `output` is
    /// absolute, for the same reason as `Screenshot`.
    Record {
        duration_secs: f64,
        #[serde(default)]
        output: Option<String>,
    },
    /// `ah desktop ocr`. Capture class. No macOS backend exists yet; the daemon
    /// answers `backend-unavailable`, and the CLI does not route it.
    Ocr {
        #[serde(default)]
        region: Option<String>,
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
            DesktopOp::Action { .. } => "action",
            DesktopOp::Focus { .. } => "focus",
            DesktopOp::FocusWindow { .. } => "focus-window",
            DesktopOp::Tree { verb, .. } => verb.name(),
            DesktopOp::Windows { .. } => "windows",
            DesktopOp::ListApps => "list-apps",
            DesktopOp::Screenshot { .. } => "screenshot",
            DesktopOp::Record { .. } => "record",
            DesktopOp::Ocr { .. } => "ocr",
            DesktopOp::StopAll => "stop-all",
            DesktopOp::Resume => "resume",
        }
    }

    /// The class of the operation, which decides the capability it needs.
    pub fn class(&self) -> DesktopClass {
        match self {
            DesktopOp::Click { .. }
            | DesktopOp::Type { .. }
            | DesktopOp::Key { .. }
            | DesktopOp::Scroll { .. }
            | DesktopOp::Drag { .. }
            | DesktopOp::Action { .. }
            | DesktopOp::Focus { .. }
            | DesktopOp::FocusWindow { .. } => DesktopClass::Input,
            DesktopOp::Tree { .. } | DesktopOp::Windows { .. } | DesktopOp::ListApps => {
                DesktopClass::Observe
            }
            DesktopOp::Screenshot { .. } | DesktopOp::Record { .. } | DesktopOp::Ocr { .. } => {
                DesktopClass::Capture
            }
            DesktopOp::StopAll | DesktopOp::Resume => DesktopClass::KillSwitch,
        }
    }

    /// Whether the verb sends input (and so needs input rights). The
    /// kill-switch verbs and the observation and capture verbs are not input.
    pub fn is_input(&self) -> bool {
        self.class() == DesktopClass::Input
    }

    /// The accessibility session an accessibility verb names (`action`,
    /// `focus` and the tree verbs), with the WebDriver endpoint it asks for.
    /// Under a capability the endpoint is bound at the mint
    /// ([`scope::CapabilityScope`]); the request's string is checked against
    /// it and never used in its place.
    pub fn target(&self) -> Option<&Target> {
        match self {
            DesktopOp::Action { target, .. }
            | DesktopOp::Focus { target, .. }
            | DesktopOp::Tree { target, .. } => Some(target),
            DesktopOp::Click { .. }
            | DesktopOp::Type { .. }
            | DesktopOp::Key { .. }
            | DesktopOp::Scroll { .. }
            | DesktopOp::Drag { .. }
            | DesktopOp::FocusWindow { .. }
            | DesktopOp::Windows { .. }
            | DesktopOp::ListApps
            | DesktopOp::Screenshot { .. }
            | DesktopOp::Record { .. }
            | DesktopOp::Ocr { .. }
            | DesktopOp::StopAll
            | DesktopOp::Resume => None,
        }
    }

    /// The application the request *says* the verb targets, when it names one.
    ///
    /// This is the caller's claim, not a fact about the desktop, and the daemon
    /// must not authorize on it: a capability's application scope is decided
    /// on the application the OS reports for the target
    /// ([`scope::CapabilityScope::admit`]), which refuses a claim the OS
    /// contradicts.
    pub fn app(&self) -> Option<&str> {
        match self {
            DesktopOp::Click { app, .. }
            | DesktopOp::Type { app, .. }
            | DesktopOp::Key { app, .. }
            | DesktopOp::Scroll { app, .. }
            | DesktopOp::Drag { app, .. }
            | DesktopOp::Action { app, .. }
            | DesktopOp::Focus { app, .. }
            | DesktopOp::FocusWindow { app, .. }
            | DesktopOp::Tree { app, .. }
            | DesktopOp::Windows { app, .. } => app.as_deref(),
            DesktopOp::ListApps
            | DesktopOp::Screenshot { .. }
            | DesktopOp::Record { .. }
            | DesktopOp::Ocr { .. }
            | DesktopOp::StopAll
            | DesktopOp::Resume => None,
        }
    }

    /// The length of the text the verb carries, for the audit log: the typed
    /// text of `type`, or the value an accessibility action sets. The text
    /// itself is never recorded.
    pub fn text_len(&self) -> Option<usize> {
        match self {
            DesktopOp::Type { text, .. } => Some(text.chars().count()),
            DesktopOp::Action {
                value: Some(value), ..
            } => Some(value.chars().count()),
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

/// Rendered by verb, application and text length only. The typed text and an
/// action's value are secrets as far as a log is concerned (DMI-AREQ1: no typed
/// text in logs), so the derived `Debug` is not used.
impl std::fmt::Debug for DesktopOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut shown = f.debug_struct("DesktopOp");
        shown.field("verb", &self.verb());
        if let Some(app) = self.app() {
            shown.field("app", &app);
        }
        if let Some(len) = self.text_len() {
            shown.field("text", &format_args!("[REDACTED; {len} chars]"));
        }
        shown.finish()
    }
}

/// What a performed operation answers: the human line the CLI prints and, for
/// the verbs that return data (the tree, the window and application lists, the
/// capture manifests), that data as JSON. The daemon sends `data` as the
/// response's `result_json`.
#[derive(Clone, Debug, PartialEq)]
pub struct DesktopOutput {
    pub message: String,
    pub data: Option<serde_json::Value>,
}

impl DesktopOutput {
    /// An answer that is a line of text and no data.
    pub fn message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            data: None,
        }
    }

    /// An answer with a data payload and the line that goes with it.
    pub fn with_data(message: impl Into<String>, data: serde_json::Value) -> Self {
        Self {
            message: message.into(),
            data: Some(data),
        }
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

    fn target() -> Target {
        Target {
            session: None,
            force_new: false,
            endpoint: "http://127.0.0.1:4723".to_string(),
        }
    }

    /// One op of every class, so the round trip and the class table cover the
    /// whole vocabulary rather than the verbs a test happens to name.
    fn every_op() -> Vec<(DesktopOp, DesktopClass)> {
        vec![
            (
                DesktopOp::Tree {
                    verb: TreeVerb::Find,
                    target: target(),
                    app: Some("Notes".into()),
                    max_depth: 6,
                },
                DesktopClass::Observe,
            ),
            (
                DesktopOp::Windows {
                    app: None,
                    focused: true,
                    workspace: Some("branch-a".into()),
                },
                DesktopClass::Observe,
            ),
            (
                DesktopOp::FocusWindow {
                    window_id: "w-42".into(),
                    app: None,
                },
                DesktopClass::Input,
            ),
            (DesktopOp::ListApps, DesktopClass::Observe),
            (
                DesktopOp::Action {
                    target: target(),
                    app: None,
                    path: "0/1".into(),
                    action: "set_value".into(),
                    value: Some("naïve".into()),
                },
                DesktopClass::Input,
            ),
            (
                DesktopOp::Focus {
                    target: target(),
                    app: None,
                    path: "0".into(),
                },
                DesktopClass::Input,
            ),
            (
                DesktopOp::Screenshot {
                    region: Some("0,0,10,10".into()),
                    output: Some("/invented/shot.png".into()),
                },
                DesktopClass::Capture,
            ),
            (
                DesktopOp::Record {
                    duration_secs: 1.5,
                    output: None,
                },
                DesktopClass::Capture,
            ),
            (DesktopOp::Ocr { region: None }, DesktopClass::Capture),
        ]
    }

    #[test]
    fn every_new_variant_round_trips_through_its_json() {
        for (op, _) in every_op() {
            let decoded = DesktopOp::from_json(&op.to_json()).expect("decodes");
            assert_eq!(decoded, op);
        }
    }

    /// The class decides the capability. A change of class is a change of
    /// what an agent may do, so every verb's class is pinned here.
    #[test]
    fn every_verb_has_the_class_its_capability_needs() {
        for (op, class) in every_op() {
            assert_eq!(op.class(), class, "class of {}", op.verb());
            assert_eq!(op.is_input(), class == DesktopClass::Input, "{}", op.verb());
        }
        assert_eq!(DesktopOp::StopAll.class(), DesktopClass::KillSwitch);
        assert_eq!(DesktopOp::Resume.class(), DesktopClass::KillSwitch);
        assert_eq!(
            DesktopOp::Click {
                x: 0.0,
                y: 0.0,
                button: "left".into(),
                app: None
            }
            .class(),
            DesktopClass::Input
        );
    }

    #[test]
    fn the_tree_verbs_are_named_for_the_audit_log() {
        let names: Vec<&str> = [
            TreeVerb::Tree,
            TreeVerb::Find,
            TreeVerb::Element,
            TreeVerb::Text,
            TreeVerb::Wait,
        ]
        .into_iter()
        .map(|verb| {
            DesktopOp::Tree {
                verb,
                target: target(),
                app: None,
                max_depth: 1,
            }
            .verb()
        })
        .collect();
        assert_eq!(names, ["tree", "find", "element", "text", "wait"]);
    }

    /// The admission table, written out. Each row is one capability and the
    /// classes it admits; `read` is the approved umbrella and `input` contains
    /// the observation and capture classes.
    #[test]
    fn a_capability_admits_exactly_the_classes_its_verbs_name() {
        let admitted = |verbs: &[&str], class: DesktopClass| {
            let verbs: Vec<String> = verbs.iter().map(|v| v.to_string()).collect();
            capability_admits(&verbs, class)
        };
        use DesktopClass::*;
        assert!(admitted(&["observe"], Observe));
        assert!(!admitted(&["observe"], Capture));
        assert!(!admitted(&["observe"], Input));
        assert!(admitted(&["capture"], Capture));
        assert!(!admitted(&["capture"], Observe));
        assert!(!admitted(&["capture"], Input));
        assert!(admitted(&["read"], Observe));
        assert!(admitted(&["read"], Capture));
        assert!(!admitted(&["read"], Input));
        assert!(admitted(&["input"], Observe));
        assert!(admitted(&["input"], Capture));
        assert!(admitted(&["input"], Input));
        assert!(!admitted(&["observe", "capture"], Input));
        for verbs in [&["observe"][..], &["read"], &["input"], &["capture"]] {
            assert!(
                !admitted(verbs, KillSwitch),
                "the kill switch is never a capability"
            );
        }
    }

    #[test]
    fn the_debug_rendering_never_shows_typed_text_or_an_action_value() {
        let typed = DesktopOp::Type {
            text: "invented-secret-phrase".into(),
            app: Some("Notes".into()),
        };
        let rendered = format!("{typed:?}");
        assert!(!rendered.contains("invented-secret-phrase"), "{rendered}");
        assert!(rendered.contains("[REDACTED; 22 chars]"), "{rendered}");

        let action = DesktopOp::Action {
            target: target(),
            app: None,
            path: "0".into(),
            action: "set_value".into(),
            value: Some("invented-value".into()),
        };
        let rendered = format!("{action:?}");
        assert!(!rendered.contains("invented-value"), "{rendered}");
        assert!(
            rendered.contains("\"action\""),
            "the verb is shown: {rendered}"
        );
    }

    /// An action's value is text as far as the audit log goes: its length is
    /// recorded, the value is not.
    #[test]
    fn an_action_value_is_measured_like_typed_text() {
        let with_value = DesktopOp::Action {
            target: target(),
            app: None,
            path: "0".into(),
            action: "set_value".into(),
            value: Some("naïve".into()),
        };
        assert_eq!(with_value.text_len(), Some(5));
        let press = DesktopOp::Action {
            target: target(),
            app: None,
            path: "0".into(),
            action: "press".into(),
            value: None,
        };
        assert_eq!(press.text_len(), None);
    }
}

#[cfg(test)]
mod grant_request_tests {
    use super::*;

    /// The grant names are the wire and CLI spelling (`accessibility`,
    /// `screen-recording`), and each parses back to the same grant.
    #[test]
    fn grant_names_parse_back_to_the_grant() {
        for grant in [Grant::Accessibility, Grant::ScreenRecording] {
            assert_eq!(Grant::parse(grant.as_str()), Some(grant));
        }
        assert_eq!(Grant::parse("screenRecording"), None);
        assert_eq!(Grant::parse("terminal"), None);
    }

    /// The request outcomes travel as kebab-case names the health fix prints.
    #[test]
    fn request_outcomes_are_kebab_case() {
        assert_eq!(RequestOutcome::PromptRaised.as_str(), "prompt-raised");
        assert_eq!(RequestOutcome::AlreadyGranted.as_str(), "already-granted");
        assert_eq!(RequestOutcome::OsSuppressed.as_str(), "os-suppressed");
        assert_eq!(RequestOutcome::NotApplicable.as_str(), "not-applicable");
        assert_eq!(RequestOutcome::Failed.as_str(), "failed");
    }

    /// The wire shape of `focus-window` (M11): the window id travels in the
    /// request, the verb is `focus-window`, and the class is input, because
    /// raising a window changes what is on the user's screen.
    #[test]
    fn focus_window_has_the_wire_shape_and_the_input_class() {
        let op = DesktopOp::FocusWindow {
            window_id: "w-42".into(),
            app: Some("Terminal".into()),
        };
        assert_eq!(op.verb(), "focus-window");
        assert_eq!(op.class(), DesktopClass::Input);
        assert!(op.is_input());
        let json: serde_json::Value = serde_json::from_slice(&op.to_json()).expect("json");
        assert_eq!(json["op"], "focus-window");
        assert_eq!(json["window_id"], "w-42");
        assert_eq!(json["app"], "Terminal");
        // The app is optional on the wire, as on the other input verbs.
        let bare = DesktopOp::from_json(br#"{"op":"focus-window","window_id":"w-7"}"#)
            .expect("decodes without an app");
        assert_eq!(
            bare,
            DesktopOp::FocusWindow {
                window_id: "w-7".into(),
                app: None
            }
        );
    }
}
