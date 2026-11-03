// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Direct sessions and the local daemon's reverse stream
//! (`specs/REST-Service/API.md` `PUT /api/v1/sessions/{id}/direct`,
//! `GET /api/v1/daemon-channel`, `POST /api/v1/daemon-channel/{requestId}`;
//! `specs/Auto-Daemonization.md` § Daemon as local proxy items 5 and 6,
//! § AHR streaming upstream, AD-AREQ1 and AD-AREQ6).
//!
//! A machine's local daemon registers each session that runs on it with every
//! server it is connected to, uploads the session's events there, and keeps a
//! reverse stream open on which the server asks it to attach to such a
//! session, diff it or read its files. The registration carries only what a
//! server needs to list and identify the session: the agent with its version
//! and model, the machine's name, the operator's description, the status and
//! the times — never a working directory, a prompt or a repository.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::SessionStatus;

/// Request header naming the calling machine's device id: the origin of a
/// direct session, on its registration, its recording uploads and the reverse
/// stream. The same header the account-limits sync uses.
pub const DIRECT_SESSION_ORIGIN_HEADER: &str = "x-ah-device-id";

/// Path of the reverse stream, under `/api/v1`.
pub const DAEMON_CHANNEL_PATH: &str = "/daemon-channel";

/// The SSE event name of every reverse-stream request.
pub const DAEMON_CHANNEL_REQUEST_EVENT: &str = "request";

/// The content type of a daemon's attach answer: one length-prefixed JSON
/// `AttachOk`/`AttachErr`, then follower-protocol frames.
pub const DAEMON_ATTACH_STREAM_CONTENT_TYPE: &str = "application/vnd.ah.attach-stream";

/// The longest agent name a registration may carry.
pub const MAX_DIRECT_AGENT_LEN: usize = 64;
/// The longest agent version or model a registration may carry, in bytes.
pub const MAX_DIRECT_AGENT_DETAIL_LEN: usize = 128;
/// The longest host name a registration may carry (the DNS name limit).
pub const MAX_DIRECT_HOST_LEN: usize = 253;
/// The longest session description, in characters.
pub const MAX_SESSION_DESCRIPTION_CHARS: usize = 200;

/// The body of `PUT /api/v1/sessions/{id}/direct`.
///
/// Every registration carries the session's whole identity as its machine
/// knows it; a re-registration replaces what the server stored. An optional
/// field is sent only when the machine knows a real value for it
/// ([`reported_agent_detail`]); [`Self::sanitized`] is what a daemon sends,
/// [`Self::validate`] what a server accepts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectSessionRegistration {
    /// The agent's name (`claude-code`, `codex`, …), when the daemon knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The agent's version, as its `--version` reported it, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    /// The model the session runs, when the launch named one or the agent
    /// reported its selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The name of the machine the session runs on (its device name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The operator's one-line label for the session (`--description`): what
    /// identifies it on the server in place of the withheld working directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The session's status on its machine.
    pub status: SessionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    /// Set once `status` is terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
}

impl DirectSessionRegistration {
    /// A registration of `status` that names nothing else.
    #[must_use]
    pub fn bare(status: SessionStatus) -> Self {
        Self {
            agent: None,
            agent_version: None,
            model: None,
            host: None,
            description: None,
            status,
            started_at: None,
            ended_at: None,
        }
    }

    /// Why a server refuses this registration, if it does: the first field
    /// that breaks its rule (`specs/REST-Service/API.md`
    /// `PUT /api/v1/sessions/{id}/direct`).
    pub fn validate(&self) -> Result<(), String> {
        if self.agent.as_deref().is_some_and(|agent| !valid_direct_agent_name(agent)) {
            return Err(format!(
                "agent must be 1-{MAX_DIRECT_AGENT_LEN} ASCII letters, digits, '-', '_' or '.'"
            ));
        }
        for (field, value) in [
            ("agentVersion", &self.agent_version),
            ("model", &self.model),
        ] {
            if value.as_deref().is_some_and(|value| !valid_agent_detail(value)) {
                return Err(format!(
                    "{field} must be 1-{MAX_DIRECT_AGENT_DETAIL_LEN} printable ASCII characters"
                ));
            }
        }
        if self.host.as_deref().is_some_and(|host| !valid_host_name(host)) {
            return Err(format!(
                "host must be 1-{MAX_DIRECT_HOST_LEN} ASCII letters, digits, '-', '_' or '.'"
            ));
        }
        if let Some(description) = self.description.as_deref() {
            if normalize_session_description(description).as_deref() != Ok(description) {
                return Err(format!(
                    "description must be one trimmed line of 1-{MAX_SESSION_DESCRIPTION_CHARS} \
                     characters without control characters"
                ));
            }
        }
        Ok(())
    }

    /// This registration as a daemon sends it: every optional field that
    /// would not pass [`Self::validate`], or that holds a launch-time
    /// stand-in rather than a value ([`reported_agent_detail`]), is dropped,
    /// and the description is trimmed. A machine with an odd host name keeps
    /// its sessions on the server rather than having them refused.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        self.agent = self.agent.filter(|agent| valid_direct_agent_name(agent));
        let detail = |value: Option<String>| {
            value
                .as_deref()
                .and_then(reported_agent_detail)
                .filter(|value| valid_agent_detail(value))
                .map(str::to_string)
        };
        self.agent_version = detail(self.agent_version);
        self.model = detail(self.model);
        self.host = self
            .host
            .map(|host| host.trim().to_string())
            .filter(|host| valid_host_name(host));
        self.description =
            self.description.and_then(|text| normalize_session_description(&text).ok());
        self
    }

    /// What a server stores of this registration besides its status and
    /// times. A daemon registers a session again when it changes.
    #[must_use]
    pub fn identity(&self) -> DirectSessionIdentity {
        DirectSessionIdentity {
            agent: self.agent.clone(),
            agent_version: self.agent_version.clone(),
            model: self.model.clone(),
            host: self.host.clone(),
            description: self.description.clone(),
        }
    }
}

/// The identifying fields of a [`DirectSessionRegistration`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct DirectSessionIdentity {
    pub agent: Option<String>,
    pub agent_version: Option<String>,
    pub model: Option<String>,
    pub host: Option<String>,
    pub description: Option<String>,
}

/// Whether `agent` is an agent name a registration may carry.
#[must_use]
pub fn valid_direct_agent_name(agent: &str) -> bool {
    !agent.is_empty()
        && agent.len() <= MAX_DIRECT_AGENT_LEN
        && agent.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Whether `value` is an agent version or model a registration may carry:
/// 1 to [`MAX_DIRECT_AGENT_DETAIL_LEN`] printable ASCII characters (spaces
/// inside), with no surrounding whitespace.
#[must_use]
pub fn valid_agent_detail(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_DIRECT_AGENT_DETAIL_LEN
        && value.trim() == value
        && value.chars().all(|c| c.is_ascii_graphic() || c == ' ')
}

/// Whether `host` is a host name a registration may carry: 1 to
/// [`MAX_DIRECT_HOST_LEN`] ASCII letters, digits, `-`, `_` and `.`.
#[must_use]
pub fn valid_host_name(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= MAX_DIRECT_HOST_LEN
        && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The stand-ins a launch records for an agent version or model it does not
/// know: `latest` and `default` ask for whatever the agent picks, `unknown`
/// is what a server wrote before it was told. None of them is a value.
pub const AGENT_DETAIL_PLACEHOLDERS: [&str; 3] = ["latest", "default", "unknown"];

/// `value` trimmed, when it is a real agent version or model: `None` for an
/// empty one and for an [`AGENT_DETAIL_PLACEHOLDERS`] stand-in.
#[must_use]
pub fn reported_agent_detail(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()
        && !AGENT_DETAIL_PLACEHOLDERS
            .iter()
            .any(|placeholder| value.eq_ignore_ascii_case(placeholder)))
    .then_some(value)
}

/// Why a session description is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionDescriptionError {
    #[error("the description is empty")]
    Empty,
    #[error("the description is longer than {MAX_SESSION_DESCRIPTION_CHARS} characters")]
    TooLong,
    #[error("the description must be one line without control characters")]
    ControlCharacter,
}

/// A session description (`--description`) as it is stored: trimmed, one
/// line of 1 to [`MAX_SESSION_DESCRIPTION_CHARS`] characters, with no control
/// characters (a line break among them), so it renders as one cell of a list
/// and cannot drive a terminal.
pub fn normalize_session_description(text: &str) -> Result<String, SessionDescriptionError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(SessionDescriptionError::Empty);
    }
    if text.chars().any(char::is_control) {
        return Err(SessionDescriptionError::ControlCharacter);
    }
    if text.chars().count() > MAX_SESSION_DESCRIPTION_CHARS {
        return Err(SessionDescriptionError::TooLong);
    }
    Ok(text.to_string())
}

/// The answer of `PUT /api/v1/sessions/{id}/direct`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectSessionRegistered {
    pub session_id: String,
    /// The device id the session is registered from.
    pub origin: String,
}

/// The answer of a reverse-stream `diff`, `logs`, `files`, `fileMetadata`,
/// `fileContent` or `fileDiff` request
/// (`POST /api/v1/daemon-channel/{requestId}`): the status and body the
/// daemon's own `GET /api/v1/sessions/{id}/diff`, `…/logs`, `…/files`,
/// `…/files/{path}`, `…/files/content/{path}` or `…/diff/{path}` answered
/// (for `fileContent`, a success body is a [`DaemonFileContent`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonDiffAnswer {
    pub status: u16,
    pub body: serde_json::Value,
}

/// The largest JSON answer (`POST /api/v1/daemon-channel/{requestId}`) a
/// server accepts from a daemon.
pub const DAEMON_ANSWER_MAX_BYTES: usize = 16 * 1024 * 1024;

/// The largest file a reverse-stream `fileContent` answer carries, in bytes
/// before base64 encoding. The encoded answer has to fit
/// [`DAEMON_ANSWER_MAX_BYTES`]; a larger file is answered `413` with code
/// `file_too_large_for_relay` instead.
pub const DAEMON_FILE_CONTENT_MAX_BYTES: usize = 11 * 1024 * 1024;

/// The `body` of a successful reverse-stream `fileContent` answer: the file
/// the daemon's own `GET /api/v1/sessions/{id}/files/content/{path}` served.
/// The bytes are base64 (standard alphabet, padded) because the answer is
/// JSON and a file may be binary; the server decodes them and serves the raw
/// bytes, `Range` requests included, itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonFileContent {
    /// The file's path in the session's workspace (`x-ah-file-path`).
    pub path: String,
    /// The snapshot the content was read from (`x-ah-snapshot-id`).
    pub snapshot_id: String,
    pub content_type: String,
    pub bytes_b64: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_test_log(test_name: &str, contents: &str) -> std::path::PathBuf {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after epoch")
            .as_nanos();
        let dir = std::path::PathBuf::from("target/test-logs/ah-rest-api-contract");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!("{test_name}-{}-{now}.log", std::process::id()));
        std::fs::write(&path, contents).expect("write test log");
        path
    }

    fn hint(path: &std::path::Path) -> String {
        let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("test log: {} ({size} bytes)", path.display())
    }

    fn identified() -> DirectSessionRegistration {
        DirectSessionRegistration {
            agent: Some("claude".to_string()),
            agent_version: Some("2.0.15".to_string()),
            model: Some("opus".to_string()),
            host: Some("build-07".to_string()),
            description: Some("nightly flaky-test triage".to_string()),
            ..DirectSessionRegistration::bare(SessionStatus::Running)
        }
    }

    /// The wire names are the spec's, and an omitted field stays omitted.
    #[test]
    fn direct_registration_carries_the_identity_under_its_wire_names() {
        let log = write_test_log(
            "direct-registration-wire-names",
            "verifies the registration's identity fields serialize as agentVersion, model, host \
             and description, and are absent when unknown\n",
        );
        let json = serde_json::to_value(identified()).expect("serialize");
        assert_eq!(json["agentVersion"], "2.0.15", "{json}; {}", hint(&log));
        assert_eq!(json["model"], "opus", "{json}; {}", hint(&log));
        assert_eq!(json["host"], "build-07", "{json}; {}", hint(&log));
        assert_eq!(
            json["description"],
            "nightly flaky-test triage",
            "{json}; {}",
            hint(&log)
        );
        let bare = serde_json::to_value(DirectSessionRegistration::bare(SessionStatus::Running))
            .expect("serialize");
        assert_eq!(
            bare,
            serde_json::json!({"status": "running"}),
            "{}",
            hint(&log)
        );
        // A registration from a daemon that predates the identity still reads.
        let old: DirectSessionRegistration =
            serde_json::from_value(serde_json::json!({"agent": "codex", "status": "running"}))
                .expect("an older registration reads");
        assert_eq!(
            old.identity().agent.as_deref(),
            Some("codex"),
            "{}",
            hint(&log)
        );
    }

    /// What a daemon sends never holds a stand-in, an invalid host or an
    /// untrimmed description, and passes the server's validation.
    #[test]
    fn direct_registration_sanitized_drops_placeholders_and_invalid_fields() {
        let log = write_test_log(
            "direct-registration-sanitized",
            "verifies a daemon drops placeholder versions/models, invalid host names and invalid \
             descriptions before registering, and that the result validates\n",
        );
        for placeholder in ["latest", "default", "unknown", "  ", "", "DEFAULT"] {
            let sent = DirectSessionRegistration {
                agent_version: Some(placeholder.to_string()),
                model: Some(placeholder.to_string()),
                ..identified()
            }
            .sanitized();
            assert_eq!(sent.agent_version, None, "{placeholder:?}; {}", hint(&log));
            assert_eq!(sent.model, None, "{placeholder:?}; {}", hint(&log));
        }
        let sent = DirectSessionRegistration {
            host: Some("bad host/name".to_string()),
            description: Some("  two\nlines  ".to_string()),
            ..identified()
        }
        .sanitized();
        assert_eq!(sent.host, None, "{}", hint(&log));
        assert_eq!(sent.description, None, "{}", hint(&log));
        let sent = DirectSessionRegistration {
            description: Some("  padded label  ".to_string()),
            ..identified()
        }
        .sanitized();
        assert_eq!(
            sent.description.as_deref(),
            Some("padded label"),
            "{}",
            hint(&log)
        );
        assert_eq!(sent.validate(), Ok(()), "{}", hint(&log));
        assert_eq!(identified().sanitized(), identified(), "{}", hint(&log));
    }

    /// The server refuses what breaks the rules, naming the field.
    #[test]
    fn direct_registration_validate_names_the_refused_field() {
        let log = write_test_log(
            "direct-registration-validate",
            "verifies the server-side validation of every identity field\n",
        );
        let cases = [
            (
                DirectSessionRegistration {
                    agent: Some("a b".into()),
                    ..identified()
                },
                "agent",
            ),
            (
                DirectSessionRegistration {
                    agent_version: Some("1.0\u{7}".into()),
                    ..identified()
                },
                "agentVersion",
            ),
            (
                DirectSessionRegistration {
                    model: Some("x".repeat(129)),
                    ..identified()
                },
                "model",
            ),
            (
                DirectSessionRegistration {
                    host: Some("a/b".into()),
                    ..identified()
                },
                "host",
            ),
            (
                DirectSessionRegistration {
                    host: Some("h".repeat(254)),
                    ..identified()
                },
                "host",
            ),
            (
                DirectSessionRegistration {
                    description: Some("a\u{1b}[2J".into()),
                    ..identified()
                },
                "description",
            ),
            (
                DirectSessionRegistration {
                    description: Some(" untrimmed".into()),
                    ..identified()
                },
                "description",
            ),
            (
                DirectSessionRegistration {
                    description: Some("é".repeat(201)),
                    ..identified()
                },
                "description",
            ),
        ];
        for (registration, field) in cases {
            let refused = registration.validate().expect_err(field);
            assert!(refused.starts_with(field), "{refused}; {}", hint(&log));
        }
        assert_eq!(identified().validate(), Ok(()), "{}", hint(&log));
        let longest = DirectSessionRegistration {
            description: Some("é".repeat(MAX_SESSION_DESCRIPTION_CHARS)),
            ..identified()
        };
        assert_eq!(longest.validate(), Ok(()), "{}", hint(&log));
    }

    #[test]
    fn session_description_is_one_bounded_line() {
        let log = write_test_log(
            "session-description-normalize",
            "verifies --description text is trimmed and refused when empty, multi-line, \
             control-bearing or too long\n",
        );
        assert_eq!(
            normalize_session_description("  label "),
            Ok("label".to_string()),
            "{}",
            hint(&log)
        );
        assert_eq!(
            normalize_session_description(" \t "),
            Err(SessionDescriptionError::Empty)
        );
        assert_eq!(
            normalize_session_description("a\nb"),
            Err(SessionDescriptionError::ControlCharacter),
            "{}",
            hint(&log)
        );
        assert_eq!(
            normalize_session_description(&"x".repeat(201)),
            Err(SessionDescriptionError::TooLong),
            "{}",
            hint(&log)
        );
        assert_eq!(
            reported_agent_detail(" 1.2.3 "),
            Some("1.2.3"),
            "{}",
            hint(&log)
        );
        assert_eq!(reported_agent_detail("Latest"), None, "{}", hint(&log));
    }
}
