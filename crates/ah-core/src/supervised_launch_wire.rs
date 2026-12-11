// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The payload of the daemon's supervised-launch request
//! (`ControlRequest::LaunchSupervisedSession`; Agent Session Supervision §3.2,
//! operator decision 2026-11-26; Daemon-Hot-Upgrades.md § Control RPC).
//!
//! A front-end asks the daemon to launch a session; it does not launch one.
//! The request carries:
//!
//! - `control_command_id`: the caller's stable identity of this launch, the
//!   same across every retry and reconnect ([`validate_control_command_id`]);
//! - `payload_hash`: [`payload_hash`] of `request_json`, so a retry under the
//!   same id with a different payload is refused rather than executed;
//! - `request_json`: a JSON [`SupervisedLaunchRequest`], the task as
//!   `POST /api/v1/tasks` takes it.
//!
//! The reply's `result_json` is a JSON
//! `Result<SupervisedLaunchReply, SupervisedLaunchRefusal>`. The reply comes
//! once the agent has a verified process identity (§3.2 rule 4); it carries
//! the session id and an attachable handle ([`SupervisedSessionHandle`]).

use ah_rest_api_contract::CreateTaskRequest;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The daemon refused a launch whose request is malformed (an id or payload
/// that does not validate). Nothing was started.
pub const CODE_INVALID_REQUEST: &str = "invalid-request";
/// The caller may not launch: a sandboxed process that is not inside a live
/// supervised session's tree, or one that asks to widen its parent's sandbox.
/// Nothing was started.
pub const CODE_UNAUTHORIZED: &str = "unauthorized";
/// A retry under a `control_command_id` already used with another payload.
/// Nothing was started for this request.
pub const CODE_PAYLOAD_MISMATCH: &str = "payload-mismatch";
/// The launch was refused before its launch fence was consumed (admission,
/// capsule, placement). Nothing was started.
pub const CODE_REFUSED: &str = "refused";
/// The launch fence was consumed, but the daemon has no verified identity of
/// the agent: whether it runs is for reconciliation to decide (§3.1 rule 4).
/// The caller must not launch the session again.
pub const CODE_AMBIGUOUS: &str = "ambiguous";
/// This daemon cannot verify a launched agent's process identity on this
/// platform (macOS and Windows until M4m and M4w; §3.1 rule 5). Nothing was
/// started. Open question 1 of the plan (M4 BLOCKED).
pub const CODE_IDENTITY_UNVERIFIABLE: &str = "identity-unverifiable";
/// This daemon serves no supervised launch (no launcher is installed on its
/// control socket, as in a daemon run without its REST stack).
pub const CODE_UNCONFIGURED: &str = "unconfigured";

/// The longest `control_command_id` accepted.
pub const MAX_CONTROL_COMMAND_ID_LEN: usize = 128;

/// What a front-end asks the daemon to launch.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SupervisedLaunchRequest {
    /// The task, as `POST /api/v1/tasks` takes it. It must run on this host:
    /// a task whose labels name a connected server is refused.
    pub task: CreateTaskRequest,
}

/// The daemon's answer to a launch it accepted: the agent has a verified
/// process identity and its obligation is `live`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupervisedLaunchReply {
    /// The task the session belongs to.
    pub task_id: String,
    /// The launched session.
    pub session_id: String,
    /// The execution epoch the runner was launched under, and reports under.
    pub execution_epoch: u64,
    /// The session under whose authority a sub-session was launched (its
    /// caller was an agent of that session); `None` for a launch under the
    /// user's own authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// How to attach to the session.
    pub handle: SupervisedSessionHandle,
}

/// How a viewer attaches to a supervised session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupervisedSessionHandle {
    /// The session.
    pub session_id: String,
    /// The `ah` arguments that attach a terminal viewer to it
    /// (`session attach --launched <id>`, Live-Upgrades.md § Who starts the
    /// runner).
    pub attach_args: Vec<String>,
    /// The daemon's REST path of the session's event stream.
    pub events_path: String,
}

impl SupervisedSessionHandle {
    /// The handle of `session_id`.
    #[must_use]
    pub fn for_session(session_id: &str) -> Self {
        Self {
            session_id: session_id.to_string(),
            attach_args: vec![
                "session".to_string(),
                "attach".to_string(),
                "--launched".to_string(),
                session_id.to_string(),
            ],
            events_path: format!("/api/v1/sessions/{session_id}/events"),
        }
    }
}

/// Why the daemon did not launch, or could not confirm, a session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupervisedLaunchRefusal {
    /// One of the `CODE_*` constants.
    pub code: String,
    /// What happened, for a person.
    pub message: String,
    /// The session the refusal concerns, when one was created (always for
    /// [`CODE_AMBIGUOUS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl SupervisedLaunchRefusal {
    /// A refusal `code` saying `message`.
    #[must_use]
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            session_id: None,
        }
    }

    /// The same refusal, about `session_id`.
    #[must_use]
    pub fn for_session(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// Whether a front-end may say for certain that nothing was started: only
    /// for a code this build knows to mean it. [`CODE_AMBIGUOUS`], and a code
    /// this build does not know (a newer daemon's), may have started
    /// something, so the front-end must not launch again.
    #[must_use]
    pub fn started_nothing(&self) -> bool {
        matches!(
            self.code.as_str(),
            CODE_INVALID_REQUEST
                | CODE_UNAUTHORIZED
                | CODE_PAYLOAD_MISMATCH
                | CODE_REFUSED
                | CODE_IDENTITY_UNVERIFIABLE
                | CODE_UNCONFIGURED
        )
    }
}

impl std::fmt::Display for SupervisedLaunchRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

/// The answer the reply's `result_json` carries.
pub type SupervisedLaunchResult = Result<SupervisedLaunchReply, SupervisedLaunchRefusal>;

/// The `payload_hash` of a request whose `request_json` is `payload`:
/// `sha256:<hex>`.
#[must_use]
pub fn payload_hash(payload: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(payload)))
}

/// Check a caller's `control_command_id`: 1 to
/// [`MAX_CONTROL_COMMAND_ID_LEN`] bytes of ASCII letters, digits, `-`, `_`,
/// `.` and `:`. It names the launch in the daemon's dedupe table and the
/// task's idempotency key, so nothing else is accepted.
///
/// # Errors
///
/// Why the id is not accepted.
pub fn validate_control_command_id(id: &[u8]) -> Result<&str, String> {
    if id.is_empty() || id.len() > MAX_CONTROL_COMMAND_ID_LEN {
        return Err(format!(
            "a control_command_id has 1 to {MAX_CONTROL_COMMAND_ID_LEN} bytes"
        ));
    }
    if !id
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
    {
        return Err(
            "a control_command_id holds only ASCII letters, digits, '-', '_', '.' and ':'"
                .to_string(),
        );
    }
    // Checked as ASCII above.
    std::str::from_utf8(id).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_payload_hash_is_a_sha256_of_the_bytes() {
        assert_eq!(
            payload_hash(b""),
            "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_ne!(payload_hash(b"a"), payload_hash(b"b"));
    }

    #[test]
    fn a_control_command_id_is_short_and_plain() {
        assert_eq!(
            validate_control_command_id(b"cli:0193-ab_c.d"),
            Ok("cli:0193-ab_c.d")
        );
        assert!(validate_control_command_id(b"").is_err());
        assert!(validate_control_command_id(b"a/b").is_err());
        assert!(validate_control_command_id(b"a b").is_err());
        assert!(validate_control_command_id(&[b'a'; MAX_CONTROL_COMMAND_ID_LEN + 1]).is_err());
    }

    #[test]
    fn the_handle_names_the_session_and_how_to_attach() {
        let handle = SupervisedSessionHandle::for_session("s-1");
        assert_eq!(
            handle.attach_args,
            ["session", "attach", "--launched", "s-1"]
        );
        assert_eq!(handle.events_path, "/api/v1/sessions/s-1/events");
    }

    #[test]
    fn only_an_ambiguous_refusal_may_have_started_something() {
        assert!(SupervisedLaunchRefusal::new(CODE_REFUSED, "no").started_nothing());
        assert!(!SupervisedLaunchRefusal::new(CODE_AMBIGUOUS, "?").started_nothing());
        // A code from a newer daemon is not known to have started nothing.
        assert!(!SupervisedLaunchRefusal::new("a-later-code", "?").started_nothing());
        let result: SupervisedLaunchResult =
            Err(SupervisedLaunchRefusal::new(CODE_AMBIGUOUS, "?").for_session("s"));
        let json = serde_json::to_string(&result).unwrap();
        let back: SupervisedLaunchResult = serde_json::from_str(&json).unwrap();
        assert_eq!(back, result);
    }

    /// "Check a caller's `control_command_id`: 1 to [`MAX_CONTROL_COMMAND_ID_LEN`] bytes": both
    /// bounds are accepted and returned as the id, and one byte past either is refused.
    #[test]
    #[serial_test::parallel(env)]
    fn a_control_command_id_has_one_to_the_maximum_bytes() {
        for (len, accepted) in [
            (0, false),
            (1, true),
            (MAX_CONTROL_COMMAND_ID_LEN - 1, true),
            (MAX_CONTROL_COMMAND_ID_LEN, true),
            (MAX_CONTROL_COMMAND_ID_LEN + 1, false),
        ] {
            let id = "a".repeat(len);
            let checked = validate_control_command_id(id.as_bytes());
            if accepted {
                assert_eq!(checked, Ok(id.as_str()), "{len} bytes");
            } else {
                assert!(checked.is_err(), "{len} bytes: {checked:?}");
            }
        }
    }

    /// A refusal shows a person what happened ("What happened, for a person.") and which
    /// refusal it is (its `code`), as the CLI prints it ("the daemon refused the supervised
    /// launch: {refusal}").
    #[test]
    #[serial_test::parallel(env)]
    fn a_refusal_shows_a_person_what_happened_and_its_code() {
        for (code, message) in [
            (CODE_REFUSED, "the host has no free agent slot"),
            (CODE_AMBIGUOUS, "the agent's identity was never verified"),
        ] {
            let shown = SupervisedLaunchRefusal::new(code, message).to_string();
            assert!(
                shown.contains(message),
                "{shown:?} does not say what happened"
            );
            assert!(
                shown.contains(code),
                "{shown:?} does not name the code {code:?}"
            );
        }
    }
}
