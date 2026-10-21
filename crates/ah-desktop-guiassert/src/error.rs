// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The typed Agent Harbor errors a GuiAssert outcome maps to.
//!
//! The table this module implements is
//! `specs/Computer-Use/GuiAssert-Substrate.md` § "Error mapping". It branches on
//! the frozen **exit code** (GuiAssert spec §7.3) and, where the table says
//! so, on the machine-readable `reason`. It **never** reads `message`: the
//! message and the remedy are carried to the user unchanged, but no decision
//! depends on their text, so a reworded GuiAssert diagnostic cannot change
//! what Agent Harbor does.

use ah_domain_types::desktop_protocol::DesktopError;

use crate::contract::{REQUIRED_CONTRACT_MAJOR, WireError};

/// The object a `not-found` (exit 3) answer says did not resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotFoundObject {
    /// The desktop session is gone.
    Session,
    Display,
    Window,
    App,
    /// No element at that path.
    Element,
    Recording,
    File,
    /// A serve `cancel` target.
    Request,
    /// A reason this binding does not know (a later minor), or none.
    Other(Option<String>),
}

impl NotFoundObject {
    fn from_reason(reason: Option<&str>) -> Self {
        match reason {
            Some("session") => Self::Session,
            Some("display") => Self::Display,
            Some("window") => Self::Window,
            Some("app") => Self::App,
            Some("element") => Self::Element,
            Some("recording") => Self::Recording,
            Some("file") => Self::File,
            Some("request") => Self::Request,
            other => Self::Other(other.map(str::to_string)),
        }
    }

    fn describe(&self) -> &str {
        match self {
            Self::Session => "desktop session",
            Self::Display => "display",
            Self::Window => "window",
            Self::App => "application",
            Self::Element => "element",
            Self::Recording => "recording",
            Self::File => "file",
            Self::Request => "request",
            Self::Other(_) => "object",
        }
    }
}

/// Why a `timeout` (exit 7) answer expired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimeoutCause {
    /// The wait condition never held within `--wait-ms`.
    ConditionNotMet,
    /// The verb ran out of its overall `--timeout-ms` deadline.
    Deadline,
    /// A reason this binding does not know, or none.
    Other(Option<String>),
}

/// An Agent Harbor desktop error produced by the GuiAssert substrate.
///
/// Every variant except [`GuiAssertError::Configuration`] corresponds to one
/// row of the spec's error-mapping table. `verb` is the GuiAssert verb that
/// produced the outcome.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum GuiAssertError {
    /// An `AH_GUIASSERT_*` variable holds a value the binding cannot use.
    #[error("invalid {variable}: {message}")]
    Configuration { variable: String, message: String },

    /// Exit 1, a child killed by a signal, an envelope that is not one line of
    /// contract JSON, an exit code outside 0–8, or an exit code that disagrees
    /// with its envelope: a GuiAssert defect or a broken binary.
    #[error("GuiAssert internal error in `{verb}`: {message}")]
    Internal { verb: String, message: String },

    /// Exit 2, except `contract-unsupported`: the request was malformed.
    #[error("invalid GuiAssert request `{verb}`{}: {message}", reason_suffix(.reason))]
    InvalidRequest {
        verb: String,
        reason: Option<String>,
        message: String,
    },

    /// Exit 2 / `contract-unsupported`, a serve `hello` answered
    /// `accepted: false`, or a `ready` line whose major is not the required
    /// one. Nothing ran, and nothing falls back to the native substrate.
    #[error(
        "the GuiAssert binary `{binary}` does not implement contract \
         guiassert-desktop major {required_major}{}: {message}; install a matching \
         `guiassert` (the Nix-pinned one matches) or select `--substrate native`",
        offered_suffix(.offered)
    )]
    ContractMismatch {
        required_major: u32,
        binary: String,
        /// What the binary said it implements, when it said.
        offered: Option<String>,
        message: String,
    },

    /// Exit 3: a named object did not resolve.
    #[error("GuiAssert `{verb}`: {} not found: {message}", .object.describe())]
    NotFound {
        verb: String,
        object: NotFoundObject,
        message: String,
    },

    /// Exit 4 (except `session-not-running`), a missing `guiassert` binary, or a
    /// serve daemon that cannot be started or reached. `feature` names the
    /// missing capability (`details.feature`, or `guiassert` /
    /// `guiassert serve` for the transport cases).
    #[error(
        "desktop capability unavailable{}: {message}{}",
        feature_suffix(.feature),
        remedy_suffix(.remedy)
    )]
    CapabilityUnavailable {
        verb: String,
        feature: Option<String>,
        reason: Option<String>,
        message: String,
        /// Boxed to keep the error small enough to return by value.
        remedy: Option<Box<str>>,
    },

    /// Exit 4 / `session-not-running`: the session's host died or it is not
    /// ready. The session is reported dead, never running.
    #[error("GuiAssert `{verb}`: the desktop session is not running: {message}")]
    SessionNotRunning { verb: String, message: String },

    /// Exit 5 (except `stale-path`), including `busy` after the one retry.
    #[error("GuiAssert `{verb}` failed{}: {message}", reason_suffix(.reason))]
    OperationFailed {
        verb: String,
        reason: Option<String>,
        message: String,
    },

    /// Exit 5 / `stale-path`: the element changed since it was read; re-read
    /// the tree.
    #[error(
        "GuiAssert `{verb}`: the element changed since the tree was read (re-read it): {message}"
    )]
    StalePath { verb: String, message: String },

    /// Exit 6: the OS refused for lack of a permission. `remedy` names the
    /// permission, the identity that needs it and the settings path.
    #[error(
        "permission missing{}: {message}{}",
        feature_suffix(.feature),
        remedy_suffix(.remedy)
    )]
    PermissionDenied {
        verb: String,
        feature: Option<String>,
        reason: Option<String>,
        message: String,
        /// Boxed to keep the error small enough to return by value.
        remedy: Option<Box<str>>,
    },

    /// Exit 7.
    #[error("GuiAssert `{verb}` timed out: {message}")]
    TimedOut {
        verb: String,
        cause: TimeoutCause,
        message: String,
    },

    /// Exit 8: cancelled by Agent Harbor's own cancel, a signal or a daemon
    /// shutdown.
    #[error("GuiAssert `{verb}` was cancelled: {message}")]
    Cancelled {
        verb: String,
        reason: Option<String>,
        message: String,
    },

    /// serve: a `protocol-error`, a daemon that exited, or a stream that ended
    /// before the request's `result`. The verb may or may not have run; an
    /// input verb is never retried on it.
    #[error("GuiAssert `{verb}`: outcome unknown (the verb may or may not have run): {message}")]
    StateUnknown { verb: String, message: String },
}

fn reason_suffix(reason: &Option<String>) -> String {
    reason.as_ref().map(|r| format!(" ({r})")).unwrap_or_default()
}

fn feature_suffix(feature: &Option<String>) -> String {
    feature.as_ref().map(|f| format!(" ({f})")).unwrap_or_default()
}

fn remedy_suffix(remedy: &Option<Box<str>>) -> String {
    remedy.as_ref().map(|r| format!("; remedy: {r}")).unwrap_or_default()
}

fn offered_suffix(offered: &Option<String>) -> String {
    offered.as_ref().map(|o| format!(" (it offers {o})")).unwrap_or_default()
}

impl GuiAssertError {
    /// Map a failure envelope and its exit code to the typed error.
    ///
    /// `exit` is the process exit code (CLI) or `result.exit` (serve); it is
    /// the authority. `binary` names the GuiAssert binary for a contract
    /// mismatch. An exit code that disagrees with `error.code`, or one outside
    /// 1–8, is an internal error: the binding does not guess which of the two
    /// is right.
    pub fn from_failure(exit: i64, verb: &str, error: &WireError, binary: &str) -> Self {
        let verb = verb.to_string();
        let message = error.message.clone();
        let reason = error.reason.clone();
        if error.code != exit {
            return Self::Internal {
                verb,
                message: format!(
                    "exit code {exit} disagrees with the envelope's error.code {}",
                    error.code
                ),
            };
        }
        match exit {
            1 => Self::Internal { verb, message },
            2 if reason.as_deref() == Some("contract-unsupported") => Self::ContractMismatch {
                required_major: REQUIRED_CONTRACT_MAJOR,
                binary: binary.to_string(),
                offered: implemented_majors(error),
                message,
            },
            2 => Self::InvalidRequest {
                verb,
                reason,
                message,
            },
            3 => Self::NotFound {
                verb,
                object: NotFoundObject::from_reason(reason.as_deref()),
                message,
            },
            4 if reason.as_deref() == Some("session-not-running") => {
                Self::SessionNotRunning { verb, message }
            }
            4 => Self::CapabilityUnavailable {
                verb,
                feature: error.feature().map(str::to_string),
                reason,
                message,
                remedy: error.remedy.clone().map(Into::into),
            },
            5 if reason.as_deref() == Some("stale-path") => Self::StalePath { verb, message },
            5 => Self::OperationFailed {
                verb,
                reason,
                message,
            },
            6 => Self::PermissionDenied {
                verb,
                feature: error.feature().map(str::to_string),
                reason,
                message,
                remedy: error.remedy.clone().map(Into::into),
            },
            7 => Self::TimedOut {
                verb,
                cause: match reason.as_deref() {
                    Some("condition-not-met") => TimeoutCause::ConditionNotMet,
                    Some("deadline") => TimeoutCause::Deadline,
                    other => TimeoutCause::Other(other.map(str::to_string)),
                },
                message,
            },
            8 => Self::Cancelled {
                verb,
                reason,
                message,
            },
            other => Self::Internal {
                verb,
                message: format!("exit code {other} is outside the contract's 0-8: {message}"),
            },
        }
    }

    /// Whether this is exit 5 / `busy`: GuiAssert refused to *start* the verb
    /// because its per-session lock was held, so the verb did not run and one
    /// retry is safe even for input.
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::OperationFailed { reason: Some(r), .. } if r.as_str() == "busy")
    }

    /// A stable, machine-readable code for [`DesktopError::code`].
    pub fn code(&self) -> &'static str {
        match self {
            Self::Configuration { .. } => "invalid-configuration",
            Self::Internal { .. } => "internal",
            Self::InvalidRequest { .. } => "invalid-request",
            Self::ContractMismatch { .. } => "contract-mismatch",
            Self::NotFound {
                object: NotFoundObject::Session,
                ..
            } => "session-gone",
            Self::NotFound { .. } => "not-found",
            Self::CapabilityUnavailable { .. } => "capability-unavailable",
            Self::SessionNotRunning { .. } => "session-dead",
            Self::OperationFailed { .. } => "operation-failed",
            Self::StalePath { .. } => "stale-path",
            Self::PermissionDenied { .. } => "permission-denied",
            Self::TimedOut { .. } => "timed-out",
            Self::Cancelled { .. } => "cancelled",
            Self::StateUnknown { .. } => "state-unknown",
        }
    }

    /// The capability the error is about, when it names one.
    pub fn feature(&self) -> Option<&str> {
        match self {
            Self::CapabilityUnavailable { feature, .. }
            | Self::PermissionDenied { feature, .. } => feature.as_deref(),
            _ => None,
        }
    }

    /// Render as Agent Harbor's machine-readable desktop error payload.
    pub fn to_desktop_error(&self, session_id: &str) -> DesktopError {
        let remedy = match self {
            Self::CapabilityUnavailable { remedy, .. } | Self::PermissionDenied { remedy, .. } => {
                remedy.as_deref().map(str::to_string)
            }
            _ => None,
        };
        let hint = remedy.unwrap_or_else(|| {
            match self {
                Self::ContractMismatch { .. } => {
                    "install the Nix-pinned guiassert, or select --substrate native"
                }
                Self::StalePath { .. } => "re-read the accessibility tree and retry",
                Self::SessionNotRunning { .. }
                | Self::NotFound {
                    object: NotFoundObject::Session,
                    ..
                } => "start a new desktop session",
                Self::StateUnknown { .. } => {
                    "reconcile the session state before retrying; the verb may have run"
                }
                _ => "",
            }
            .to_string()
        });
        DesktopError {
            session_id: session_id.to_string(),
            source: "guiassert".to_string(),
            capability: self.feature().unwrap_or_default().to_string(),
            code: self.code().to_string(),
            message: self.to_string(),
            recovery_hint: hint,
        }
    }
}

/// What a `contract-unsupported` answer says the binary implements, as text:
/// the CLI's `details.implemented` list, or a serve `hello` answer's
/// `details.contract.major`.
fn implemented_majors(error: &WireError) -> Option<String> {
    let details = error.details.as_ref()?;
    if let Some(implemented) = details.get("implemented").and_then(|v| v.as_array()) {
        let majors: Vec<String> = implemented.iter().map(|m| m.to_string()).collect();
        return Some(format!("major {}", majors.join(", ")));
    }
    let major = details.pointer("/contract/major")?;
    Some(format!("major {major}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(code: i64, kind: &str, reason: Option<&str>, details: serde_json::Value) -> WireError {
        WireError {
            code,
            kind: kind.to_string(),
            // A message deliberately unrelated to the code: the mapping must
            // not read it.
            message: "the quick brown fox".to_string(),
            reason: reason.map(str::to_string),
            remedy: Some("do the thing".to_string()),
            details: if details.is_null() {
                None
            } else {
                Some(details)
            },
        }
    }

    #[test]
    fn every_exit_code_maps_by_code_and_reason_only() {
        let null = serde_json::Value::Null;
        let cases: Vec<(i64, &str, Option<&str>, serde_json::Value, &str)> = vec![
            (1, "internal", Some("exception"), null.clone(), "internal"),
            (
                2,
                "bad-args",
                Some("unknown-flag"),
                null.clone(),
                "invalid-request",
            ),
            (
                2,
                "bad-args",
                Some("contract-unsupported"),
                null.clone(),
                "contract-mismatch",
            ),
            (
                3,
                "not-found",
                Some("session"),
                null.clone(),
                "session-gone",
            ),
            (3, "not-found", Some("element"), null.clone(), "not-found"),
            (
                4,
                "backend-unavailable",
                Some("missing-tool"),
                serde_json::json!({"feature": "ocr"}),
                "capability-unavailable",
            ),
            (
                4,
                "backend-unavailable",
                Some("session-not-running"),
                null.clone(),
                "session-dead",
            ),
            (
                5,
                "backend-error",
                Some("input-failed"),
                null.clone(),
                "operation-failed",
            ),
            (
                5,
                "backend-error",
                Some("stale-path"),
                null.clone(),
                "stale-path",
            ),
            (
                5,
                "backend-error",
                Some("busy"),
                null.clone(),
                "operation-failed",
            ),
            (
                6,
                "permission-denied",
                Some("tcc-accessibility"),
                serde_json::json!({"feature": "tree-read"}),
                "permission-denied",
            ),
            (7, "timeout", Some("deadline"), null.clone(), "timed-out"),
            (8, "cancelled", Some("request"), null.clone(), "cancelled"),
        ];
        for (code, kind, reason, details, expected) in cases {
            let err =
                GuiAssertError::from_failure(code, "verb", &wire(code, kind, reason, details), "g");
            assert_eq!(err.code(), expected, "exit {code} reason {reason:?}");
        }
    }

    #[test]
    fn a_kind_that_contradicts_the_code_does_not_change_the_mapping() {
        // The exit code is the authority; a kind string is not consulted.
        let err = GuiAssertError::from_failure(
            3,
            "element",
            &wire(
                3,
                "permission-denied",
                Some("element"),
                serde_json::Value::Null,
            ),
            "g",
        );
        assert_eq!(err.code(), "not-found");
    }

    #[test]
    fn disagreeing_or_out_of_range_codes_are_internal() {
        let err = GuiAssertError::from_failure(
            4,
            "click",
            &wire(5, "backend-error", None, serde_json::Value::Null),
            "g",
        );
        assert_eq!(err.code(), "internal");
        let err = GuiAssertError::from_failure(
            9,
            "click",
            &wire(9, "mystery", None, serde_json::Value::Null),
            "g",
        );
        assert_eq!(err.code(), "internal");
    }

    #[test]
    fn capability_errors_name_the_feature_and_keep_the_remedy() {
        let err = GuiAssertError::from_failure(
            4,
            "ocr",
            &wire(
                4,
                "backend-unavailable",
                Some("missing-tool"),
                serde_json::json!({"feature": "ocr"}),
            ),
            "g",
        );
        assert_eq!(err.feature(), Some("ocr"));
        let payload = err.to_desktop_error("s1");
        assert_eq!(payload.capability, "ocr");
        assert_eq!(payload.recovery_hint, "do the thing");
        assert_eq!(payload.source, "guiassert");
        assert!(err.to_string().contains("the quick brown fox"));
    }

    #[test]
    fn contract_mismatch_names_the_required_major_and_the_binary() {
        let err = GuiAssertError::from_failure(
            2,
            "version",
            &wire(
                2,
                "bad-args",
                Some("contract-unsupported"),
                serde_json::json!({"implemented": [2]}),
            ),
            "/opt/guiassert",
        );
        let GuiAssertError::ContractMismatch {
            required_major,
            ref binary,
            ref offered,
            ..
        } = err
        else {
            panic!("expected a contract mismatch, got {err:?}");
        };
        assert_eq!(required_major, 1);
        assert_eq!(binary, "/opt/guiassert");
        assert_eq!(offered.as_deref(), Some("major 2"));
        assert!(err.to_string().contains("major 1"));
    }

    #[test]
    fn busy_is_recognised_only_by_reason() {
        let busy = GuiAssertError::from_failure(
            5,
            "click",
            &wire(5, "backend-error", Some("busy"), serde_json::Value::Null),
            "g",
        );
        assert!(busy.is_busy());
        let other = GuiAssertError::from_failure(
            5,
            "click",
            &wire(
                5,
                "backend-error",
                Some("input-failed"),
                serde_json::Value::Null,
            ),
            "g",
        );
        assert!(!other.is_busy());
    }
}
