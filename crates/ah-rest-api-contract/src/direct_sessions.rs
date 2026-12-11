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

/// The route under `/api/v1` a session's origin posts a relayed prompt's later
/// status change to ([`PromptStatusPush`]).
pub const DAEMON_CHANNEL_PROMPT_STATUS_PATH: &str = "/daemon-channel/prompt-status";

/// A relayed prompt's later status change, as its origin reports it to the
/// server that relayed it: the prompt the origin answered (or is still
/// delivering) got further into the agent since (`specs/REST-Service/API.md`
/// § Send Prompt to Existing Session, "A direct session"). The server
/// republishes it on the session's event stream as a `prompt_delivery`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PromptStatusPush {
    pub session_id: String,
    pub operation_id: String,
    /// `delivered` or `processed`.
    pub prompt_status: String,
}

/// The SSE event name of every reverse-stream request.
pub const DAEMON_CHANNEL_REQUEST_EVENT: &str = "request";

/// The SSE event name of the first event of every reverse stream: which hub
/// process the stream reached ([`DaemonChannelHello`]).
pub const DAEMON_CHANNEL_HELLO_EVENT: &str = "hello";

/// The data of the [`DAEMON_CHANNEL_HELLO_EVENT`] a hub sends first on every
/// reverse stream.
///
/// A hub keeps one reverse stream per machine. A daemon whose catalog reaches
/// one hub by two addresses (a LAN name and a VPN address) cannot tell from
/// the URLs that they are one hub; `hub_id` tells it, so it holds one stream
/// instead of two that evict each other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonChannelHello {
    /// Names the hub process for as long as it runs: every stream that reaches
    /// it carries the same id.
    pub hub_id: String,
    /// This stream's generation for the machine; a newer stream of the
    /// machine has a larger one.
    pub generation: u64,
}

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
/// The longest daemon version or instance a registration may carry, in bytes.
pub const MAX_DAEMON_DETAIL_LEN: usize = 128;
/// The shortest and longest daemon commit a registration may carry, in
/// hexadecimal characters: an abbreviated git object name to a full SHA-256.
pub const DAEMON_COMMIT_LEN: std::ops::RangeInclusive<usize> = 7..=64;
/// The instance of the user's primary daemon.
pub const DAEMON_INSTANCE_PRIMARY: &str = "primary";
/// The instance of a daemon whose state `AH_HOME` or `AH_SOCKET_DIR` sets
/// apart from the primary daemon's, without a worktree suffix.
pub const DAEMON_INSTANCE_ISOLATED: &str = "isolated";

/// The daemon that registers a session (`specs/Fleet-Observability.md` D6,
/// operator decision of 2026-11-04): which build records the session, and
/// whether it is the machine's primary daemon. A server shows it in the
/// session's `origin`, so a session recorded by an old or isolated daemon is
/// told apart from the server. Each field is sent only when the daemon knows
/// a value the server accepts ([`Self::sanitized`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DirectSessionDaemon {
    /// What `ah --version` prints for the daemon's binary.
    #[serde(
        rename = "daemonVersion",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub version: Option<String>,
    /// The commit the daemon's binary was built from, when the build embeds
    /// one: lowercase hexadecimal.
    #[serde(
        rename = "daemonCommit",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub commit: Option<String>,
    /// [`DAEMON_INSTANCE_PRIMARY`], [`DAEMON_INSTANCE_ISOLATED`], or the
    /// worktree suffix of a daemon a dev shell started ([`daemon_instance`]).
    #[serde(
        rename = "daemonInstance",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub instance: Option<String>,
}

impl DirectSessionDaemon {
    /// Whether the daemon named nothing: a daemon that predates these fields.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.version.is_none() && self.commit.is_none() && self.instance.is_none()
    }

    /// Why a server refuses these fields, if it does: the first that breaks
    /// its rule.
    pub fn validate(&self) -> Result<(), String> {
        if self.version.as_deref().is_some_and(|version| !valid_daemon_version(version)) {
            return Err(format!(
                "daemonVersion must be 1-{MAX_DAEMON_DETAIL_LEN} ASCII letters, digits, '.', '+', '-' or '_'"
            ));
        }
        if self.commit.as_deref().is_some_and(|commit| !valid_daemon_commit(commit)) {
            return Err(format!(
                "daemonCommit must be {}-{} lowercase hexadecimal characters",
                DAEMON_COMMIT_LEN.start(),
                DAEMON_COMMIT_LEN.end()
            ));
        }
        if self
            .instance
            .as_deref()
            .is_some_and(|instance| !valid_daemon_instance(instance))
        {
            return Err(format!(
                "daemonInstance must be 1-{MAX_DAEMON_DETAIL_LEN} ASCII letters, digits, '-', '_' \
                 or '.'"
            ));
        }
        Ok(())
    }

    /// These fields as a daemon sends them: a value that would not pass
    /// [`Self::validate`] is dropped, and a commit is lower-cased.
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            version: self
                .version
                .map(|version| version.trim().to_string())
                .filter(|version| valid_daemon_version(version)),
            commit: self
                .commit
                .map(|commit| commit.trim().to_ascii_lowercase())
                .filter(|commit| valid_daemon_commit(commit)),
            instance: self.instance.filter(|instance| valid_daemon_instance(instance)),
        }
    }
}

/// Whether `version` is a daemon version a registration may carry: 1 to
/// [`MAX_DAEMON_DETAIL_LEN`] ASCII letters, digits, `.`, `+`, `-` and `_` —
/// what `ah --version` prints (`0.6.16-dev+<sha>.<branch>`), and nothing a
/// log line could take for another field.
#[must_use]
pub fn valid_daemon_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= MAX_DAEMON_DETAIL_LEN
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-' | '_'))
}

/// The version a daemon names itself by: `ah --version`'s string
/// (`0.6.16-dev+<sha>.<branch>`, the branch name included) with every
/// character a registration may not carry sent as `-`, cut to
/// [`MAX_DAEMON_DETAIL_LEN`] from its start, where the version number is.
/// An odd branch name thus costs a character, never the whole version.
#[must_use]
pub fn daemon_version(version: &str) -> String {
    version
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .take(MAX_DAEMON_DETAIL_LEN)
        .collect()
}

/// Whether `commit` is a daemon commit a registration may carry:
/// [`DAEMON_COMMIT_LEN`] lowercase hexadecimal characters.
#[must_use]
pub fn valid_daemon_commit(commit: &str) -> bool {
    DAEMON_COMMIT_LEN.contains(&commit.len())
        && commit.chars().all(|c| c.is_ascii_digit() || matches!(c, 'a'..='f'))
}

/// Whether `instance` is a daemon instance a registration may carry: 1 to
/// [`MAX_DAEMON_DETAIL_LEN`] ASCII letters, digits, `-`, `_` and `.`, so it
/// is never a path and never forges a log line.
#[must_use]
pub fn valid_daemon_instance(instance: &str) -> bool {
    !instance.is_empty()
        && instance.len() <= MAX_DAEMON_DETAIL_LEN
        && instance
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The instance a daemon names itself by: the worktree suffix a dev shell
/// gives it (`<dirname>-<hash>`,
/// `ah_domain_types::workspace::workspace_identifier`) when it has one,
/// otherwise [`DAEMON_INSTANCE_ISOLATED`] when `isolated`, otherwise
/// [`DAEMON_INSTANCE_PRIMARY`].
///
/// A character of the suffix a registration may not carry is sent as `_`,
/// and an over-long suffix keeps its end, where the hash that tells checkouts
/// apart is. The suffix holds a directory name, never a path.
#[must_use]
pub fn daemon_instance(worktree_suffix: Option<&str>, isolated: bool) -> String {
    match worktree_suffix.filter(|suffix| !suffix.is_empty()) {
        Some(suffix) => {
            let safe: Vec<char> = suffix
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let start = safe.len().saturating_sub(MAX_DAEMON_DETAIL_LEN);
            safe[start..].iter().collect()
        }
        None if isolated => DAEMON_INSTANCE_ISOLATED.to_string(),
        None => DAEMON_INSTANCE_PRIMARY.to_string(),
    }
}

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
    /// The session's name on its machine (`--name`, or the name its daemon
    /// generated), a slug of `specs/Session-Handles.md` SH-AREQ2. The server
    /// claims it in the registration's host scope; when a live session there
    /// holds it and [`Self::replace`] is not set, it gives the session a
    /// generated name instead and answers with that one (SH-AREQ5). Only the
    /// first registration claims a name. A re-registration carrying another
    /// name than the one the session holds on the server says the session
    /// was renamed on its machine (SH-AREQ8): the server moves the session's
    /// handle to it when no live session of the scope holds it, and otherwise
    /// keeps the name it gave. A superseded session's name is never moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The launch passed `--replace`: take the name over from the live
    /// session holding it in the server's scope (SH-AREQ5).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace: bool,
    /// The session's status on its machine.
    pub status: SessionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    /// Set once `status` is terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    /// The daemon that sends this registration (`daemonVersion`,
    /// `daemonCommit`, `daemonInstance`, inline).
    #[serde(flatten)]
    pub daemon: DirectSessionDaemon,
    /// The session's runner is on an older Agent Harbor build than the one
    /// installed on its machine, as the session's daemon judges it
    /// ([`crate::types::SessionActivity::runner_behind`]). Sent only when
    /// true, and only for a running session.
    // specs/Live-Upgrades.md § Display.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub runner_behind: bool,
    /// A new launch of the session's agent would run another executable, as
    /// the session's daemon judges it
    /// ([`crate::types::SessionActivity::agent_upgrade_pending`]). Sent only
    /// when true, and only for a running session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_upgrade_pending: bool,
    /// The session's consent to the Manager, as its launch recorded it
    /// (`ah <agent> --auto-answer`): the block a task and `POST
    /// /api/v1/sessions` carry, stored with the session and enforced the same
    /// way (`specs/Manager-Agent.md` FM-AREQ8), so a Manager on another
    /// machine may answer what this one consented to. Sent only when the
    /// session has one; a re-registration without it withdraws it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager: Option<crate::types::ManagerRequest>,
    /// The front-end the session was started from on its machine (`cli` for
    /// `ah <agent>`, `ah-lite` for `ai --ah-lite`, `manager` for a Manager's
    /// launch, ...: `specs/Session-Lifecycle.md` FES-AREQ10). Only the first
    /// registration's is recorded; the session's origin never changes. Absent
    /// from a daemon that predates it, which the server records as `unknown`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_front_end: Option<ah_domain_types::OriginFrontEnd>,
}

/// What the server answers `400` to a `PUT /api/v1/sessions/{id}/direct`
/// whose path names no safe session id.
pub const INVALID_DIRECT_SESSION_ID: &str = "invalid session id";

/// How every `400` a server gives a direct session's registration for one of
/// its own rules begins ([`DirectSessionRegistration::validate`],
/// [`DirectSessionDaemon::validate`], [`INVALID_DIRECT_SESSION_ID`]): the
/// problem's `detail`. A daemon tells such a refusal (a rule it and the
/// server disagree on: permanent) from any other `400` (a JSON or proxy
/// rejection, a server of another version: retried a bounded number of
/// times) by these, so both sides read them from here
/// (`crates/ah-server` `direct_upstream`, (b) B3).
pub const DIRECT_REGISTRATION_REFUSALS: &[&str] = &[
    INVALID_DIRECT_SESSION_ID,
    "agent must be ",
    "agentVersion must be ",
    "model must be ",
    "host must be ",
    "description must be one trimmed line",
    "name is not a session name",
    "daemonVersion must be ",
    "daemonCommit must be ",
    "daemonInstance must be ",
];

/// Whether `detail`, a `400`'s problem detail, is one of a server's own rules
/// for a direct session's registration ([`DIRECT_REGISTRATION_REFUSALS`]).
#[must_use]
pub fn is_direct_registration_refusal(detail: &str) -> bool {
    DIRECT_REGISTRATION_REFUSALS.iter().any(|rule| detail.starts_with(rule))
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
            name: None,
            replace: false,
            status,
            started_at: None,
            ended_at: None,
            daemon: DirectSessionDaemon::default(),
            runner_behind: false,
            agent_upgrade_pending: false,
            manager: None,
            origin_front_end: None,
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
        if let Some(name) = self.name.as_deref() {
            // The rule broken, never the value sent (it is logged).
            if let Err(error) = ah_domain_types::session_handle::SessionName::parse(name) {
                return Err(format!("name is not a session name: {error}"));
            }
        }
        self.daemon.validate()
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
        // A name that is not a slug is never rewritten (SH-AREQ2): it is
        // dropped, and the server gives the session a generated name.
        self.name = self
            .name
            .filter(|name| ah_domain_types::session_handle::SessionName::parse(name).is_ok());
        self.daemon = self.daemon.sanitized();
        self.without_marks_unless_running()
    }

    /// This registration without the upgrade marks unless its status is
    /// `running`: a session that is not running has no runner to be behind
    /// and no agent to upgrade.
    #[must_use]
    pub fn without_marks_unless_running(mut self) -> Self {
        if self.status != SessionStatus::Running {
            self.runner_behind = false;
            self.agent_upgrade_pending = false;
        }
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
            name: self.name.clone(),
            daemon: self.daemon.clone(),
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
    /// The session's name on its machine: a rename there registers the
    /// session again, which moves its name on the server (SH-AREQ8).
    pub name: Option<String>,
    pub daemon: DirectSessionDaemon,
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
    /// The handle the server gave the session (`specs/Session-Handles.md`
    /// SH-AREQ5): the registration's `name` when it was free or taken over
    /// with `replace`, else a generated one. A daemon adopts this name
    /// (SH-AREQ3). Absent from a server that predates handles, and on a
    /// server that does not claim them (a hosted store, until milestone M7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<crate::SessionHandleView>,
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

    /// (b) B3: every rule a server refuses a direct session's registration
    /// by gives a detail that starts with one of
    /// [`DIRECT_REGISTRATION_REFUSALS`], so a daemon tells it from any other
    /// `400`; an unknown detail (a JSON rejection) is not one of them.
    #[test]
    fn every_registration_rule_refusal_is_a_listed_one() {
        let base = || DirectSessionRegistration::bare(SessionStatus::Running);
        let cases: Vec<(&str, DirectSessionRegistration)> = vec![
            (
                "agent",
                DirectSessionRegistration {
                    agent: Some("bad agent!".into()),
                    ..base()
                },
            ),
            (
                "agentVersion",
                DirectSessionRegistration {
                    agent_version: Some(String::new()),
                    ..base()
                },
            ),
            (
                "model",
                DirectSessionRegistration {
                    model: Some(String::new()),
                    ..base()
                },
            ),
            (
                "host",
                DirectSessionRegistration {
                    host: Some("bad host!".into()),
                    ..base()
                },
            ),
            (
                "description",
                DirectSessionRegistration {
                    description: Some(" untrimmed".into()),
                    ..base()
                },
            ),
            (
                "name",
                DirectSessionRegistration {
                    name: Some("Not A Name!".into()),
                    ..base()
                },
            ),
            (
                "daemonVersion",
                DirectSessionRegistration {
                    daemon: DirectSessionDaemon {
                        version: Some("bad version!".into()),
                        ..DirectSessionDaemon::default()
                    },
                    ..base()
                },
            ),
            (
                "daemonCommit",
                DirectSessionRegistration {
                    daemon: DirectSessionDaemon {
                        commit: Some("XYZ".into()),
                        ..DirectSessionDaemon::default()
                    },
                    ..base()
                },
            ),
            (
                "daemonInstance",
                DirectSessionRegistration {
                    daemon: DirectSessionDaemon {
                        instance: Some("bad instance!".into()),
                        ..DirectSessionDaemon::default()
                    },
                    ..base()
                },
            ),
        ];
        for (field, registration) in cases {
            let detail = registration.validate().expect_err(field);
            assert!(
                is_direct_registration_refusal(&detail),
                "{field}: the server's refusal {detail:?} is not a listed registration refusal"
            );
        }
        assert!(is_direct_registration_refusal(INVALID_DIRECT_SESSION_ID));
        assert!(!is_direct_registration_refusal(
            "Failed to deserialize the JSON body into the target type"
        ));
        assert!(!is_direct_registration_refusal(""));
    }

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

    fn daemon_named() -> DirectSessionDaemon {
        DirectSessionDaemon {
            version: Some("0.6.16".to_string()),
            commit: Some("3c6591578f8a0e2b9d1c4f7a6e5b3d2c1a0f9e8d".to_string()),
            instance: Some(DAEMON_INSTANCE_PRIMARY.to_string()),
        }
    }

    /// The daemon that registers a session is named under the spec's wire
    /// names, beside the identity, and a daemon that predates them still
    /// registers (Fleet-Observability.md D6).
    #[test]
    fn direct_registration_names_the_daemon_that_sends_it() {
        let log = write_test_log(
            "direct-registration-daemon",
            "verifies daemonVersion, daemonCommit and daemonInstance serialize flat in the \
             registration, are absent when unknown, and read back\n",
        );
        let sent = DirectSessionRegistration {
            daemon: daemon_named(),
            ..identified()
        };
        let json = serde_json::to_value(&sent).expect("serialize");
        assert_eq!(json["daemonVersion"], "0.6.16", "{json}; {}", hint(&log));
        assert_eq!(
            json["daemonCommit"],
            "3c6591578f8a0e2b9d1c4f7a6e5b3d2c1a0f9e8d",
            "{json}; {}",
            hint(&log)
        );
        assert_eq!(json["daemonInstance"], "primary", "{json}; {}", hint(&log));
        let read: DirectSessionRegistration =
            serde_json::from_value(json.clone()).expect("read back");
        assert_eq!(read, sent, "{}", hint(&log));
        // A daemon that names none of them sends none of them.
        let old: DirectSessionRegistration =
            serde_json::from_value(serde_json::json!({"status": "running"})).expect("read");
        assert_eq!(old.daemon, DirectSessionDaemon::default(), "{}", hint(&log));
        assert!(old.daemon.is_empty(), "{}", hint(&log));
        assert_eq!(
            serde_json::to_value(DirectSessionRegistration::bare(SessionStatus::Running))
                .expect("serialize"),
            serde_json::json!({"status": "running"}),
            "{}",
            hint(&log)
        );
        // A different daemon is a different identity: the session is
        // registered again when its daemon changes.
        assert_ne!(sent.identity(), identified().identity(), "{}", hint(&log));
    }

    /// What breaks a daemon field's rule is dropped by the daemon and
    /// refused by the server, naming the field.
    #[test]
    fn direct_registration_daemon_fields_are_bounded() {
        let log = write_test_log(
            "direct-registration-daemon-bounded",
            "verifies invalid daemon version, commit and instance values are dropped by \
             sanitized() and refused by validate()\n",
        );
        let cases = [
            (
                DirectSessionDaemon {
                    version: Some("0.6\u{7}".into()),
                    ..daemon_named()
                },
                "daemonVersion",
            ),
            (
                DirectSessionDaemon {
                    version: Some("0.6.16 status=failed".into()),
                    ..daemon_named()
                },
                "daemonVersion",
            ),
            (
                DirectSessionDaemon {
                    commit: Some("abc12".into()),
                    ..daemon_named()
                },
                "daemonCommit",
            ),
            (
                DirectSessionDaemon {
                    commit: Some("g".repeat(40)),
                    ..daemon_named()
                },
                "daemonCommit",
            ),
            (
                DirectSessionDaemon {
                    commit: Some("a".repeat(65)),
                    ..daemon_named()
                },
                "daemonCommit",
            ),
            (
                DirectSessionDaemon {
                    instance: Some("/home/me/agent-harbor".into()),
                    ..daemon_named()
                },
                "daemonInstance",
            ),
            (
                DirectSessionDaemon {
                    instance: Some("x".repeat(MAX_DAEMON_DETAIL_LEN + 1)),
                    ..daemon_named()
                },
                "daemonInstance",
            ),
        ];
        for (daemon, field) in cases {
            let registration = DirectSessionRegistration {
                daemon: daemon.clone(),
                ..identified()
            };
            let refused = registration.validate().expect_err(field);
            assert!(refused.starts_with(field), "{refused}; {}", hint(&log));
            let sanitized = registration.sanitized();
            assert_eq!(sanitized.validate(), Ok(()), "{field}; {}", hint(&log));
            let kept = sanitized.daemon;
            let dropped = match field {
                "daemonVersion" => kept.version.is_none(),
                "daemonCommit" => kept.commit.is_none(),
                _ => kept.instance.is_none(),
            };
            assert!(dropped, "{field} kept as {kept:?}; {}", hint(&log));
        }
        // An upper-case commit is the same commit.
        let upper = DirectSessionRegistration {
            daemon: DirectSessionDaemon {
                commit: Some("3C6591578F".into()),
                ..daemon_named()
            },
            ..identified()
        }
        .sanitized();
        assert_eq!(
            upper.daemon.commit.as_deref(),
            Some("3c6591578f"),
            "{}",
            hint(&log)
        );
        let named = DirectSessionRegistration {
            daemon: daemon_named(),
            ..identified()
        };
        assert_eq!(named.validate(), Ok(()), "{}", hint(&log));
        assert_eq!(named.clone().sanitized(), named, "{}", hint(&log));
    }

    /// The instance names the primary daemon, an isolated one, or the
    /// worktree suffix of a dev shell's daemon, which never carries a path
    /// separator or a character the server would refuse.
    /// A version with a character a registration may not carry keeps the
    /// rest of itself rather than being dropped.
    #[test]
    fn a_daemon_version_keeps_what_a_registration_can_carry() {
        assert_eq!(daemon_version("0.6.16"), "0.6.16");
        assert_eq!(
            daemon_version("0.6.16-dev+3c6591578f.fix#12@home"),
            "0.6.16-dev+3c6591578f.fix-12-home"
        );
        let long = daemon_version(&format!("0.6.16-dev+{}", "b".repeat(300)));
        assert_eq!(long.len(), MAX_DAEMON_DETAIL_LEN);
        assert!(long.starts_with("0.6.16-dev+"), "{long}");
        assert!(valid_daemon_version(&long), "{long}");
    }

    #[test]
    fn a_daemon_instance_is_primary_isolated_or_its_worktree_suffix() {
        let log = write_test_log(
            "daemon-instance",
            "verifies daemon_instance() for the primary daemon, an isolated one and worktree \
             suffixes, including unusual directory names and over-long ones\n",
        );
        assert_eq!(daemon_instance(None, false), "primary", "{}", hint(&log));
        assert_eq!(daemon_instance(None, true), "isolated", "{}", hint(&log));
        assert_eq!(
            daemon_instance(Some("agent-harbor-db613607"), true),
            "agent-harbor-db613607",
            "{}",
            hint(&log)
        );
        assert_eq!(
            daemon_instance(Some("my wörk tree-5a3c"), true),
            "my_w_rk_tree-5a3c",
            "{}",
            hint(&log)
        );
        let long = format!("{}-583df8bb", "d".repeat(300));
        let instance = daemon_instance(Some(&long), true);
        assert!(
            instance.len() <= MAX_DAEMON_DETAIL_LEN,
            "{instance}; {}",
            hint(&log)
        );
        assert!(
            instance.ends_with("-583df8bb"),
            "{instance}; {}",
            hint(&log)
        );
        for instance in [
            daemon_instance(None, false),
            daemon_instance(Some("my wörk tree-5a3c"), true),
            instance,
        ] {
            assert!(
                valid_daemon_instance(&instance),
                "{instance}; {}",
                hint(&log)
            );
        }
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

    /// SH-AREQ2, SH-AREQ5: a registration's name is a slug; the refusal
    /// names the rule, never the name sent, and a daemon drops a name that
    /// would be refused rather than rewriting it. `replace` is on the wire
    /// only when set.
    #[test]
    fn sh_areq5_registration_name_is_validated_and_replace_is_omitted_when_false() {
        let log = write_test_log(
            "direct-registration-name",
            "verifies a registration's name is checked against the slug grammar without echoing \
             it, dropped by sanitized() when invalid, and replace serializes only when true\n",
        );
        let named = |name: &str| DirectSessionRegistration {
            name: Some(name.to_string()),
            ..DirectSessionRegistration::bare(SessionStatus::Running)
        };
        assert_eq!(
            named("webui-term-links@agent-upgrades").validate(),
            Ok(()),
            "{}",
            hint(&log)
        );
        let refusal = named("Secret Name").validate().expect_err("an invalid name is refused");
        assert!(refusal.starts_with("name "), "{refusal}; {}", hint(&log));
        assert!(!refusal.contains("Secret"), "{refusal}; {}", hint(&log));
        assert_eq!(
            named("Secret Name").sanitized().name,
            None,
            "{}",
            hint(&log)
        );
        let wire = serde_json::to_value(named("review-2")).unwrap();
        assert_eq!(wire["name"], "review-2", "{}", hint(&log));
        assert!(wire.get("replace").is_none(), "{wire}; {}", hint(&log));
        let replacing = DirectSessionRegistration {
            replace: true,
            ..named("review-2")
        };
        assert_eq!(
            serde_json::to_value(replacing).unwrap()["replace"],
            true,
            "{}",
            hint(&log)
        );
    }
}
