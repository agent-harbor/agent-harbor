// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capture sessions on the remote proxy (decision Q15 of the remote-proxy
//! milestones; `specs/Remote-LLM-Proxy-Launch.md` § Client side, step 4).
//!
//! A device opens a capture session before it launches an agent:
//!
//! ```text
//! POST /.well-known/agent-harbor/capture-sessions
//! Proxy-Authorization: Bearer <device token>
//! {"ah_session_id": "...", "agent": "claude", "account": "work"}
//!
//! 201 {"capture_session_id": "<UUIDv7>", ...}
//! ```
//!
//! and then sends every proxied request with
//! `Proxy-Authorization: Basic base64(<capture_session_id>:<token>)`. The
//! session does two things:
//!
//! - **It is bound to one of the proxy host's accounts**, the one named
//!   (`account`) or the one the proxy selected for it
//!   (`specs/Remote-LLM-Proxy-Account-Selection.md`, [`super::selection`]),
//!   under the session's repository LLM policy (`llm_policy`). The binding is
//!   durable: `session.json` records it, a runtime switch rewrites it, and a
//!   per-AH-session affinity record (`session-affinity/`) carries it to the
//!   next capture session of the same AH session.
//! - **It attributes traffic**: every request served on a connection that
//!   presented the session is appended to that session's log, and the id is
//!   recorded in the device's AHR session record, so the proxy's capture can
//!   be correlated with the local recording.
//!
//! A session is bound to the device **and** the token it was issued under:
//! another device's valid token presenting the id is refused before any
//! upstream connection, as is an unknown id. Both are answered with the same
//! code, so a device cannot probe for other devices' session ids.
//!
//! # Logs
//!
//! Under the proxy's state directory (already `0700` and owned by the proxy
//! user, see [`super::state`]):
//!
//! ```text
//! capture-sessions/<id>/session.json    the session record (0600)
//! capture-sessions/<id>/requests.jsonl  one line per served request (0600)
//! capture-sessions/<id>/events.jsonl    account selection, switches, waits (0600)
//! session-affinity/<sha256(agent:ah_session_id)>.json  the AH session's account (0600)
//! native-session-affinity/<sha256(agent:conversation id)>.json
//!                                       the account an agent conversation was
//!                                       last served on (0600, decision Q119;
//!                                       pruned after NATIVE_AFFINITY_RETENTION)
//! ```
//!
//! `session.json` holds the device id, the SHA-256 of the token (the form the
//! token file and the server store, never the token), the AHR session id, the
//! agent, the bound account and why, and the session's portable repository
//! LLM policy. A request line holds the time, method,
//! host, path **without its query** (a query can carry a credential),
//! status, byte counts, latency and the account presented. No request or
//! response body and no header value is written. Sessions are reloaded from
//! `session.json` after a proxy restart, so an agent outliving the proxy
//! process keeps its session.
//!
//! # Bounds
//!
//! The session table is bounded ([`CaptureSessionLimits`]), so a device
//! holding a valid token cannot grow the proxy's memory without limit:
//!
//! - **Idle TTL.** A session not used for `idle_ttl` expires. "Used" means
//!   bound by a `CONNECT` / base-URL request, or carrying a request inside a
//!   tunnel (every HTTP/1.1 request, HTTP/2 stream and WebSocket upgrade).
//! - **Maximum age (opt-in).** By default a session has no maximum age: a
//!   busy session never expires for being old (operator decision
//!   2026-11-14, `specs/LLM-Request-Capture.md` § Capture-session bounds).
//!   The idle TTL, the per-device cap and a relay that opens a new session
//!   itself when its own is closed (LRC-AREQ5) already bound the table.
//!   Only when `max_age` is configured (`--capture-session-max-age`) does a
//!   session expire `max_age` after it was issued, however busy it is.
//! - **Per-device cap.** A device holds at most `max_per_device` sessions.
//!   Issuing one more first drops every expired session (of any device), then
//!   evicts the device's **least recently used** sessions (ties: the older,
//!   then the smaller id) until the new one fits. Other devices' sessions are
//!   never evicted for it.
//!
//! An expired or evicted session is **closed**: it leaves the table, its
//! `session.json` is renamed `session.closed.json` (so a restarted proxy does
//! not reload it; the log is kept) and, best effort, gets `closed_at` and
//! `close_reason` (expired, evicted, or why its device token was refused),
//! and a request already inside a tunnel opened under it is refused before
//! anything is sent upstream. Its owner (same device and token) gets `403`
//! `remote_proxy_capture_session_expired` and opens a new session; anyone
//! else still gets `remote_proxy_capture_session_rejected`, so closing
//! leaks nothing about other devices' ids. Expiry uses the wall clock; after a restart, a reloaded
//! session's last use is the later of its creation and the last write to its
//! `requests.jsonl`. With the table bounded per device, the memory held is at
//! most `max_per_device` sessions per known device, with no background task.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_credentials::remote_policy::PortableRepoLlmPolicy;
use ah_domain_types::AgentSoftware;
use ah_domain_types::manager_feed::ManagerFeedSpec;
use ah_domain_types::prefix_normalization::PrefixNormalizationSpec;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::auth::AuthenticatedDevice;
use super::injection::AccountSelection;
use super::selection::SelectionReason;
use crate::mitm::MitmCapture;

/// Path of the capture-session endpoint.
pub const WELL_KNOWN_CAPTURE_SESSIONS: &str = "/.well-known/agent-harbor/capture-sessions";
/// Largest capture-session request body the proxy accepts (room for a
/// session's portable repository LLM policy).
pub const MAX_CAPTURE_SESSION_REQUEST_BYTES: usize = 64 * 1024;
/// Directory under the state directory that holds the session logs.
pub const CAPTURE_SESSIONS_DIR: &str = "capture-sessions";
/// Directory under the state directory that holds the per-AH-session
/// affinity records.
pub const SESSION_AFFINITY_DIR: &str = "session-affinity";

/// Directory, under the state directory, of the per-conversation affinity
/// records (`specs/Remote-LLM-Proxy-Account-Selection.md` § Affinity,
/// decision Q119): the account that last served a request naming an agent's
/// own conversation id.
pub const NATIVE_SESSION_AFFINITY_DIR: &str = "native-session-affinity";

/// Directory, under the state directory, of the Manager feed stage's
/// per-baseline cache records (`specs/Active-Proxy.md` § "Journal-feed turns
/// (Manager proxy-fed baseline)"), one subdirectory per device. The device's
/// own `state_dir` names a path on the device and is never used here.
pub const MANAGER_FEED_DIR: &str = "manager-feed";

/// How many conversations one capture session records
/// ([`CaptureSession::conversations`]). A Claude Code session names one
/// conversation (its sub-agents share it); a Codex session names its thread
/// and the threads of its sub-agents. The id comes from a header the agent
/// controls, so past the bound a session records no new conversation: a
/// sandboxed agent that invents an id per request cannot make the proxy
/// write a file per request.
const MAX_CONVERSATIONS_PER_SESSION: usize = 64;

/// How long a conversation record is kept after its last write. A provider
/// prompt cache lives minutes to an hour after its last use (Anthropic: 5
/// minutes or 1 hour, `specs/3rd-Party-Agents/Prompt-Caching.md`), so a day
/// keeps every conversation that still has a cache to reuse; an older record
/// is removed when the proxy opens its state and, at most once per
/// [`NATIVE_AFFINITY_PRUNE_INTERVAL`], when a new record is written. A
/// continuation of a pruned conversation is selected for like any session.
const NATIVE_AFFINITY_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// The shortest interval between two prunings of the conversation records.
const NATIVE_AFFINITY_PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// The per-session account event log.
const EVENTS_FILE: &str = "events.jsonl";
/// Longest accepted `ah_session_id`.
const MAX_AH_SESSION_ID_LEN: usize = 128;
/// The record of an open session.
const SESSION_FILE: &str = "session.json";
/// The file beside `session.json` holding the session's last answered
/// inference (EWS14, MAS-AREQ10). It is a file of its own, not a member of
/// `session.json`, so a proxy rolled back to a version that knows nothing of
/// it still loads every `session.json` (`CaptureSessionRecord` denies
/// unknown fields); a missing or unreadable file means no inference yet.
const INFERENCE_FILE: &str = "last-inference.json";

/// How often a session's [`INFERENCE_FILE`] is rewritten at most: the first
/// inference is written at once, later ones once this much newer than the
/// written one. The 3-hour live window needs no finer time across a restart,
/// and a write per inference request would cost a file sync each.
const INFERENCE_PERSIST_INTERVAL: chrono::Duration = chrono::Duration::minutes(1);

/// The content of [`INFERENCE_FILE`].
#[derive(Debug, Serialize, Deserialize)]
struct InferenceFile {
    last_inference_at: DateTime<Utc>,
}

/// A session's last answered inference, and the one its file holds.
#[derive(Debug, Default)]
struct InferenceClock {
    at: Option<DateTime<Utc>>,
    persisted: Option<DateTime<Utc>>,
}
/// The record of a closed session (expired, evicted, or its device token
/// refused): the record, with `closed_at` and `close_reason` when they could
/// be written.
const CLOSED_SESSION_FILE: &str = "session.closed.json";
/// The close marker's field for when the session was closed. A marker
/// written before closes were recorded has neither field.
const CLOSED_AT_FIELD: &str = "closed_at";
/// The close marker's field for why the session was closed.
const CLOSE_REASON_FIELD: &str = "close_reason";
/// The per-session request log.
const REQUESTS_FILE: &str = "requests.jsonl";

/// Bounds of the capture-session table (see the module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureSessionLimits {
    /// A session unused this long expires.
    pub idle_ttl: Duration,
    /// A session this old expires, however busy it is. `None` (the default)
    /// sets no maximum age: only the idle TTL and the per-device cap end a
    /// session.
    pub max_age: Option<Duration>,
    /// Most sessions one device holds at a time (at least 1).
    pub max_per_device: usize,
}

impl CaptureSessionLimits {
    /// Default idle TTL: a day, longer than an agent session normally idles.
    pub const DEFAULT_IDLE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
    /// Default per-device cap: room for many concurrent agent launches on
    /// one device, with one small entry each.
    pub const DEFAULT_MAX_PER_DEVICE: usize = 64;
}

impl Default for CaptureSessionLimits {
    fn default() -> Self {
        Self {
            idle_ttl: Self::DEFAULT_IDLE_TTL,
            max_age: None,
            max_per_device: Self::DEFAULT_MAX_PER_DEVICE,
        }
    }
}

/// `duration` as a `chrono` duration, saturating (a limit too large to
/// represent never expires anything).
fn chrono_duration(duration: Duration) -> chrono::Duration {
    chrono::Duration::from_std(duration).unwrap_or(chrono::Duration::MAX)
}

/// The body of a capture-session request.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureSessionRequest {
    /// The device's AHR session id the capture belongs to.
    pub ah_session_id: String,
    /// The agent the session runs (`claude`, `codex`, …).
    pub agent: String,
    /// The proxy-host account to present (`--account`); omitted lets the
    /// proxy host select one.
    #[serde(default)]
    pub account: Option<String>,
    /// The session's persisted `associated_account` on the device (a fork
    /// child's inherited one, a resumed or migrated session's): a hint the
    /// proxy honours while the account is still permitted and servable.
    #[serde(default)]
    pub associated_account: Option<String>,
    /// The session's effective repository LLM policy in portable form;
    /// absent means no policy.
    #[serde(default)]
    pub llm_policy: Option<PortableRepoLlmPolicy>,
    /// The agent's own conversation id the launch continues (`--resume
    /// <id>`, `--resume <id> --fork-session`, `codex exec resume|fork <id>`),
    /// as the device read it from the operator's passthrough arguments: the
    /// key of the proxy's conversation record (decision Q119). A UUID;
    /// [`CaptureSessions::parse_request`] refuses anything else and stores
    /// it in its canonical spelling ([`native_conversation_id`]).
    #[serde(default)]
    pub continues_native_session: Option<String>,
    /// The parent's AH session id when the session is a fork child (a
    /// process fork, an in-place `--btw` fork, an ACP `session/fork`): the
    /// proxy answers the opening from the parent's affinity record, so the
    /// child starts on the account the parent holds now, after any runtime
    /// switch (`specs/Remote-LLM-Proxy-Account-Selection.md` step 2, ABG-M1).
    /// Validated like `ah_session_id`.
    #[serde(default)]
    pub forked_from: Option<String>,
    /// The Manager proxy-fed baseline's feed stage for this session
    /// (`specs/Active-Proxy.md` § "Journal-feed turns (Manager proxy-fed
    /// baseline)"): in fleet mode this proxy's interception answers the
    /// baseline's feed turns. Its `state_dir` is the device's and is
    /// replaced by this proxy's own ([`MANAGER_FEED_DIR`]).
    #[serde(default)]
    pub manager_feed: Option<ManagerFeedSpec>,
    /// The Manager forks' prefix-normalization stage for this session
    /// (`specs/Active-Proxy.md` § "Prefix normalization (Manager forks)"):
    /// in fleet mode this proxy's interception rewrites the rules' details
    /// before forwarding, each rewrite recorded in the session's ledger.
    #[serde(default)]
    pub prefix_normalization: Option<PrefixNormalizationSpec>,
    /// The launch's class (`interactive`, `scheduled` or `automated`;
    /// interactive when absent): a non-interactive opening that no account
    /// admits is answered `409 remote_proxy_admission_deferred`
    /// (`specs/Remote-LLM-Proxy-Account-Selection.md` step 4,
    /// `specs/Credentials-Management.md` § Placement, "Opening protocol").
    /// Any other value refuses the request as invalid.
    #[serde(default)]
    pub launch_class: Option<ah_credentials::LaunchClass>,
    /// How long the launch has waited so far, in milliseconds (a retried
    /// deferral). Accepted and not read yet: the queue order it serves is the
    /// scheduler's (`MAS-AREQ4`).
    #[serde(default)]
    pub deferral_age_ms: Option<u64>,
    /// The strategy that orders the scored selection of an unnamed choice
    /// (`specs/Remote-LLM-Proxy-Account-Selection.md` ASTR-AREQ1): `balanced`
    /// (the default, which an absent field and `auto` mean), `highest-limit`
    /// or `round-robin`. A name this host does not serve is refused
    /// ([`CaptureSessionError::UnknownStrategy`]). Steps 1 to 3 (a named
    /// account, the affinity record, the device's hint) come before any
    /// strategy and ignore it.
    #[serde(default)]
    pub selection_strategy: Option<String>,
}

impl CaptureSessionRequest {
    /// The strategy this request names, `balanced` when it names none.
    /// Validated by [`CaptureSessions::parse_request`], so a request that got
    /// past it never fails here; an unknown name reads as the default for a
    /// request built without it.
    pub fn strategy(&self) -> ah_domain_types::AccountStrategy {
        self.selection_strategy
            .as_deref()
            .and_then(|name| ah_domain_types::AccountStrategy::parse(name).ok())
            .unwrap_or(ah_domain_types::AccountStrategy::Balanced)
    }
}

/// An agent conversation id in its canonical spelling (a lowercase,
/// hyphenated UUID), or `None` when `text` is not a UUID. Claude Code's
/// session ids and Codex's thread ids are UUIDs; the canonical spelling makes
/// the id the device read from the operator's arguments and the one a
/// request's header carries the same key.
pub fn native_conversation_id(text: &str) -> Option<String> {
    uuid::Uuid::parse_str(text.trim()).ok().map(|id| id.hyphenated().to_string())
}

/// A capture session as stored in `session.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureSessionRecord {
    /// The session id (UUIDv7).
    pub capture_session_id: String,
    /// The device the session is bound to.
    pub device_id: String,
    /// SHA-256 (lowercase hex) of the token the session is bound to.
    pub token_sha256: String,
    /// The device's AHR session id.
    pub ah_session_id: String,
    /// The agent (its CLI name).
    pub agent: String,
    /// The account the session is bound to. A record written before the
    /// proxy selected accounts may hold `None` (the host's default at the
    /// time); such a session is bound on its next use.
    pub account: Option<String>,
    /// Why it is bound to it ([`SelectionReason`]'s wire spelling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_source: Option<String>,
    /// The session's portable repository LLM policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_policy: Option<PortableRepoLlmPolicy>,
    /// The session's Manager feed spec, its `state_dir` this proxy's own, so
    /// a session reloaded after a restart keeps its feed stage: a baseline
    /// that lost it would forward its feed turns to the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager_feed: Option<ManagerFeedSpec>,
    /// The session's prefix-normalization spec, so a session reloaded after
    /// a restart keeps its stage (its rules' memory starts afresh).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_normalization: Option<PrefixNormalizationSpec>,
    /// When the session was issued.
    pub created_at: DateTime<Utc>,
}

/// The capture-session endpoint's success response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureSessionIssued {
    /// The new session id, to send as the `Basic` user name.
    pub capture_session_id: String,
    /// Echo of the request's AHR session id.
    pub ah_session_id: String,
    /// The agent (its CLI name).
    pub agent: String,
    /// The account the session is bound to.
    pub account: Option<String>,
    /// Why it is bound to it (`named`, `session_affinity`,
    /// `associated_account`, `only_account`, `policy`, `load_fallback`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_reason: Option<String>,
    /// When the session was issued.
    pub created_at: DateTime<Utc>,
    /// For an account whose login this host holds, the login's non-secret
    /// shape, from which the device writes the placeholder login
    /// (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What the device's agent sees). Absent
    /// for every other account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<ah_credentials::held_placeholder::PlaceholderDescriptor>,
}

/// Check an AHR session id: 1 to [`MAX_AH_SESSION_ID_LEN`] characters of
/// `[A-Za-z0-9-_.:]`.
fn check_ah_session_id(ah_session_id: &str) -> Result<(), CaptureSessionError> {
    if ah_session_id.is_empty()
        || ah_session_id.len() > MAX_AH_SESSION_ID_LEN
        || !ah_session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte))
    {
        return Err(CaptureSessionError::InvalidRequest(
            "ah_session_id must be 1-128 characters of [A-Za-z0-9-_.:]",
        ));
    }
    Ok(())
}

/// Why a capture session cannot be issued or used.
#[derive(Debug, thiserror::Error)]
pub enum CaptureSessionError {
    /// The request body is not a valid capture-session request.
    #[error("invalid capture-session request: {0}")]
    InvalidRequest(&'static str),
    /// The id is unknown or bound to another device or token.
    #[error("capture session is unknown or not bound to this device token")]
    Rejected,
    /// The caller's own session expired or was evicted; open a new one.
    #[error("capture session expired or was evicted; open a new capture session")]
    Expired,
    /// The request names a selection strategy this host does not serve
    /// (`specs/Remote-LLM-Proxy-Account-Selection.md` ASTR-AREQ1); the
    /// message lists the names it serves.
    #[error(
        "unknown selection strategy {0:?}; this proxy host serves: balanced, highest-limit, \
         round-robin (auto is the alias of balanced)"
    )]
    UnknownStrategy(String),
    /// The session log cannot be written or read.
    #[error("capture-session log is unavailable")]
    Storage(#[source] std::io::Error),
}

impl CaptureSessionError {
    /// The stable, machine-readable code of the error.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "remote_proxy_invalid_capture_session_request",
            Self::UnknownStrategy(_) => "remote_proxy_unknown_strategy",
            Self::Rejected => "remote_proxy_capture_session_rejected",
            Self::Expired => "remote_proxy_capture_session_expired",
            Self::Storage(_) => "remote_proxy_capture_log_unavailable",
        }
    }
}

/// What is told, by capture-session id, when a session closes (expired,
/// evicted or its token revoked): the context breakdown's body store drops the
/// session's bodies (LRC-AREQ4).
pub type ClosedObserver = Arc<dyn Fn(&str) + Send + Sync>;

/// The observer of the sessions of one [`CaptureSessions`], set once.
#[derive(Default)]
pub struct ClosedObserverSlot(std::sync::OnceLock<ClosedObserver>);

impl std::fmt::Debug for ClosedObserverSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClosedObserverSlot")
    }
}

/// One issued capture session.
#[derive(Debug)]
pub struct CaptureSession {
    /// The record as issued (the binding lives in `binding`).
    record: CaptureSessionRecord,
    agent: AgentSoftware,
    /// The bound account and why; changed by a runtime switch.
    binding: Mutex<Binding>,
    dir: PathBuf,
    limits: CaptureSessionLimits,
    /// When the session was last bound or carried a request.
    last_used: Mutex<DateTime<Utc>>,
    /// When an inference request of the session was last answered
    /// (MAS-AREQ10): what its live load counts by.
    last_inference: Mutex<InferenceClock>,
    /// Set once the session expired or was evicted; never cleared.
    closed: AtomicBool,
    /// Serialises appends from the connections sharing the session.
    append: Mutex<()>,
    /// The agent conversations this session recorded in the proxy's
    /// conversation records, each with the account recorded for it, so a
    /// record is rewritten only when the session's account changes
    /// ([`CaptureSessions::note_conversation`]).
    conversations: Mutex<HashMap<String, String>>,
    /// Told when the session closes.
    observer: Arc<ClosedObserverSlot>,
    /// The Manager stages the session was issued with
    /// ([`Self::manager_feed`], [`Self::prefix_normalization`]).
    stages: SessionStages,
}

/// The Manager request stages a capture session was issued with, built by
/// [`CaptureSessions`] from the session's request (or its stored record).
#[derive(Debug, Default, Clone)]
struct SessionStages {
    manager_feed: Option<Arc<crate::manager_feed::FeedStage>>,
    prefix_normalization: Option<Arc<crate::prefix_normalization::PrefixNormalizer>>,
}

/// One line of `requests.jsonl`.
#[derive(Debug, Serialize, Deserialize)]
pub struct CaptureLogEntry {
    /// When the exchange finished.
    pub at: DateTime<Utc>,
    /// Request method.
    pub method: String,
    /// Provider host.
    pub host: String,
    /// Request path without its query.
    pub path: String,
    /// Upstream status.
    pub status: u16,
    /// Request body size.
    pub request_bytes: usize,
    /// Response body size.
    pub response_bytes: usize,
    /// Upstream latency.
    pub latency_ms: u64,
    /// The proxy-host account the request was presented as.
    pub account: String,
    /// The answer passed on to the agent was the provider refusing its login
    /// (NI-AREQ3, `specs/Session-Activity-States.md` § An expired login).
    /// Absent (false) on every other line, and on lines written before it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub login_rejected: bool,
}

/// The account a session is bound to, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    /// The account (`None` only for a record from before proxy-side
    /// selection, until its next use binds it).
    pub account: Option<String>,
    /// Why.
    pub reason: Option<SelectionReason>,
}

/// One line of `events.jsonl`: an account event of the session
/// (`specs/Remote-LLM-Proxy-Account-Selection.md` § Affinity). Names and
/// times only, never a credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountEventLine {
    /// When.
    pub at: DateTime<Utc>,
    /// `account_selected`, `account_switched`, `waiting_for_limit_reset` or
    /// `limit_wait_completed`; for a switched session with a credential
    /// shim (`specs/3rd-Party-Agents/Credential-Switching-Shim.md`),
    /// `switch_ordered` (the shim wrote the new login, the request got the
    /// agent's retryable answer), `switch_substituted` (the request was
    /// substituted; the reason says why), `switch_adopted` and
    /// `switch_not_adopted`.
    pub event: String,
    /// The account the session is (now) bound to.
    pub account: String,
    /// For a switch, the account it left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_account: Option<String>,
    /// Why (a [`SelectionReason`] spelling, `rate_limit`, `auth_failure`,
    /// `known_limited`, `within_threshold`, `no_permitted_alternate`, `named`,
    /// `resumed_same_account`).
    pub reason: String,
    /// The limit's reset, Unix ms, for a wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at_ms: Option<u64>,
    /// The wait, in seconds, for a wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_seconds: Option<u64>,
}

/// The per-conversation affinity record
/// (`native-session-affinity/<sha256(agent:conversation id)>.json`,
/// decision Q119).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeAffinityRecord {
    native_session_id: String,
    agent: String,
    account: String,
    updated_at: DateTime<Utc>,
}

/// The per-AH-session affinity record
/// (`session-affinity/<sha256(agent:ah_session_id)>.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AffinityRecord {
    ah_session_id: String,
    agent: String,
    account: String,
    updated_at: DateTime<Utc>,
}

impl CaptureSession {
    fn new(
        record: CaptureSessionRecord,
        agent: AgentSoftware,
        dir: PathBuf,
        limits: CaptureSessionLimits,
        last_used: DateTime<Utc>,
        observer: Arc<ClosedObserverSlot>,
        stages: SessionStages,
    ) -> Self {
        let binding = Binding {
            account: record.account.clone(),
            reason: record.account_source.as_deref().and_then(SelectionReason::parse),
        };
        // A session issued now has no file yet; a reloaded one gets its
        // persisted time back (MAS-AREQ10).
        let last_inference_at = read_last_inference(&dir);
        Self {
            record,
            agent,
            binding: Mutex::new(binding),
            dir,
            limits,
            last_used: Mutex::new(last_used),
            last_inference: Mutex::new(InferenceClock {
                at: last_inference_at,
                persisted: last_inference_at,
            }),
            closed: AtomicBool::new(false),
            append: Mutex::new(()),
            conversations: Mutex::new(HashMap::new()),
            observer,
            stages,
        }
    }

    /// The session's Manager feed stage (`specs/Active-Proxy.md` §
    /// "Journal-feed turns (Manager proxy-fed baseline)"), when its
    /// capture-session request enabled one: the interception of every
    /// connection of the session applies it.
    pub fn manager_feed(&self) -> Option<Arc<crate::manager_feed::FeedStage>> {
        self.stages.manager_feed.clone()
    }

    /// The session's prefix-normalization stage (`specs/Active-Proxy.md` §
    /// "Prefix normalization (Manager forks)"), when its capture-session
    /// request enabled one: the interception of every connection of the
    /// session applies it, so one stage sees a baseline and its forks.
    pub fn prefix_normalization(
        &self,
    ) -> Option<Arc<crate::prefix_normalization::PrefixNormalizer>> {
        self.stages.prefix_normalization.clone()
    }

    /// The session id.
    pub fn id(&self) -> &str {
        &self.record.capture_session_id
    }

    /// The stored record, with the current binding.
    pub fn record(&self) -> CaptureSessionRecord {
        let binding = self.binding();
        CaptureSessionRecord {
            account: binding.account,
            account_source: binding.reason.map(|reason| reason.as_str().to_string()),
            ..self.record.clone()
        }
    }

    /// The agent.
    pub fn agent(&self) -> AgentSoftware {
        self.agent
    }

    /// The device's AH session id.
    pub fn ah_session_id(&self) -> &str {
        &self.record.ah_session_id
    }

    /// The session's portable repository LLM policy.
    pub fn llm_policy(&self) -> Option<&PortableRepoLlmPolicy> {
        self.record.llm_policy.as_ref()
    }

    /// The current binding.
    pub fn binding(&self) -> Binding {
        self.binding.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// The device the session is bound to.
    pub fn device_id(&self) -> &str {
        &self.record.device_id
    }

    /// Whether the device named the account (`--account`): such a session
    /// is never switched (decision Q37).
    pub fn is_named(&self) -> bool {
        self.binding().reason == Some(SelectionReason::Named)
    }

    /// The account the session presents now: its agent and bound account.
    pub fn selection(&self) -> AccountSelection {
        AccountSelection {
            agent: self.agent,
            account: self.binding().account,
        }
    }

    /// The account the session counts toward as live load at `now`
    /// (MAS-AREQ10): open, bound, and its last inference less than
    /// [`super::selection::LIVE_INFERENCE_WINDOW`] old, or, with none yet,
    /// issued less than [`super::selection::LIVE_GRACE_WITHOUT_INFERENCE`]
    /// ago. A use that is no inference (a bind, a reload, an auth answer)
    /// does not count.
    pub fn live_account_at(&self, now: DateTime<Utc>) -> Option<String> {
        if self.is_closed() {
            return None;
        }
        super::selection::is_live_load(self.last_inference_at(), self.record.created_at, now)
            .then(|| self.binding().account)
            .flatten()
    }

    /// The account the session is bound to when it is open and was used
    /// within `window` of `now`: the continuing affinity's rule
    /// (`specs/Remote-LLM-Proxy-Account-Selection.md` step 3), unchanged by
    /// MAS-AREQ10.
    fn used_account_within(
        &self,
        now: DateTime<Utc>,
        window: std::time::Duration,
    ) -> Option<String> {
        if self.is_closed() {
            return None;
        }
        let idle = now.signed_duration_since(self.last_used());
        (idle < chrono_duration(window)).then(|| self.binding().account).flatten()
    }

    /// Re-bind the session to `account` (a runtime switch, or the first
    /// binding of a record from before proxy-side selection) and rewrite
    /// `session.json` so a restarted proxy reloads the new binding. The
    /// in-memory binding changes even when the rewrite fails (logged).
    pub fn rebind(&self, account: &str, reason: SelectionReason) {
        {
            let mut binding = self.binding.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            binding.account = Some(account.to_string());
            binding.reason = Some(reason);
        }
        if self.is_closed() || !simulated_crash::binding_write_survives() {
            return;
        }
        if let Err(error) = self.persist() {
            tracing::warn!(
                capture_session_id = %self.record.capture_session_id,
                %error,
                "cannot rewrite the capture session record after a re-binding"
            );
        }
    }

    /// Write the record with the current binding: to a temporary file, then
    /// renamed over `session.json`, so a crash leaves the old or the new
    /// record, never a torn one. The temporary file's name is unique per
    /// write, so two connections of the session re-binding at once never
    /// rename each other's half-written file into place; the last rename
    /// wins, and each write reads the binding current at that time.
    fn persist(&self) -> std::io::Result<()> {
        let json = serde_json::to_vec_pretty(&self.record()).map_err(std::io::Error::other)?;
        let temporary = self.dir.join(format!("{SESSION_FILE}.{}.tmp", uuid::Uuid::now_v7()));
        let result = open_private(&temporary, OpenMode::CreateNew).and_then(|mut file| {
            file.write_all(&json)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&temporary, self.dir.join(SESSION_FILE))
        });
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }

    /// Append an account event to `events.jsonl`. A write failure is logged
    /// and changes nothing else.
    pub fn record_event(&self, event: &AccountEventLine) {
        tracing::info!(
            device_id = %self.record.device_id,
            ah_session_id = %self.record.ah_session_id,
            capture_session_id = %self.record.capture_session_id,
            event = %event.event,
            account = %event.account,
            from_account = event.from_account.as_deref().unwrap_or(""),
            reason = %event.reason,
            "capture session account event"
        );
        self.append_line(EVENTS_FILE, event);
    }

    fn is_bound_to(&self, device: &AuthenticatedDevice) -> bool {
        record_is_bound_to(&self.record, device)
    }

    /// Note an answered inference request of the session at `now`
    /// (MAS-AREQ10): its live load runs from here. Never moves backwards. The
    /// time is written to [`INFERENCE_FILE`] at once the first time, then at
    /// most every [`INFERENCE_PERSIST_INTERVAL`]; a write failure is logged
    /// and changes nothing else.
    pub fn note_inference_at(&self, now: DateTime<Utc>) {
        let mut clock = self.last_inference.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if clock.at.is_some_and(|at| at >= now) {
            return;
        }
        clock.at = Some(now);
        let due = clock
            .persisted
            .is_none_or(|written| now.signed_duration_since(written) >= INFERENCE_PERSIST_INTERVAL);
        if !due || self.is_closed() {
            return;
        }
        match write_last_inference(&self.dir, now) {
            Ok(()) => clock.persisted = Some(now),
            Err(error) => tracing::warn!(
                capture_session_id = %self.record.capture_session_id,
                %error,
                "cannot write the capture session's last inference time"
            ),
        }
    }

    /// When an inference request of the session was last answered; `None`
    /// before the first (or when its file could not be read on reload).
    pub fn last_inference_at(&self) -> Option<DateTime<Utc>> {
        self.last_inference.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).at
    }

    fn last_used(&self) -> DateTime<Utc> {
        *self.last_used.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether the session is past its idle TTL, or its maximum age when one
    /// is configured, at `now`.
    fn is_expired_at(&self, now: DateTime<Utc>) -> bool {
        is_expired(&self.record, self.last_used(), &self.limits, now)
    }

    /// Whether the session was closed (expired or evicted).
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Mark one use of the session at `now`: refused (and the session
    /// closed) when it is closed or expired, else its idle clock restarts.
    /// Called for every request a tunnel carries, so a session that expires
    /// while its tunnel is open stops carrying requests at once.
    pub fn touch_at(&self, now: DateTime<Utc>) -> Result<(), CaptureSessionError> {
        if self.is_closed() {
            return Err(CaptureSessionError::Expired);
        }
        let mut last_used = self.last_used.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if is_expired(&self.record, *last_used, &self.limits, now) {
            drop(last_used);
            self.close("expired", now);
            return Err(CaptureSessionError::Expired);
        }
        *last_used = now.max(*last_used);
        Ok(())
    }

    /// [`Self::touch_at`] the current time.
    pub fn touch(&self) -> Result<(), CaptureSessionError> {
        self.touch_at(Utc::now())
    }

    /// Close the session at `at`: no further request is carried under it,
    /// and its record is renamed so a restarted proxy does not reload it.
    /// The renamed record (the close marker) then gets `closed_at` and
    /// `close_reason` ([`Self::record_close`]). Idempotent.
    fn close(&self, reason: &'static str, at: DateTime<Utc>) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(observer) = self.observer.0.get() {
            observer(&self.record.capture_session_id);
        }
        let renamed = std::fs::rename(
            self.dir.join(SESSION_FILE),
            self.dir.join(CLOSED_SESSION_FILE),
        );
        match renamed {
            Ok(()) => {
                tracing::info!(
                    capture_session_id = %self.record.capture_session_id,
                    device_id = %self.record.device_id,
                    reason,
                    "closed capture session"
                );
                if let Err(error) = self.record_close(reason, at) {
                    tracing::warn!(
                        capture_session_id = %self.record.capture_session_id,
                        reason,
                        %error,
                        "closed capture session, but cannot record why in its close marker"
                    );
                }
            }
            // The in-memory flag still refuses the session in this process;
            // a restart would reload it only until its own expiry check.
            Err(error) => tracing::warn!(
                capture_session_id = %self.record.capture_session_id,
                reason,
                %error,
                "closed capture session, but cannot rename its record"
            ),
        }
    }

    /// Rewrite the close marker as the record with `closed_at` and
    /// `close_reason` added, through a temporary file renamed over it: a
    /// crash or a failed write leaves the plain marker, which still reads as
    /// closed. Not synced to disk: it runs under the sessions lock, and losing
    /// it loses only the two fields.
    fn record_close(&self, reason: &'static str, at: DateTime<Utc>) -> std::io::Result<()> {
        let mut marker = serde_json::to_value(self.record()).map_err(std::io::Error::other)?;
        if let Some(fields) = marker.as_object_mut() {
            fields.insert(CLOSED_AT_FIELD.into(), serde_json::json!(at));
            fields.insert(CLOSE_REASON_FIELD.into(), reason.into());
        }
        let json = serde_json::to_vec_pretty(&marker).map_err(std::io::Error::other)?;
        let temporary = self.dir.join(format!(
            "{CLOSED_SESSION_FILE}.{}.tmp",
            uuid::Uuid::now_v7()
        ));
        let result = open_private(&temporary, OpenMode::CreateNew).and_then(|mut file| {
            file.write_all(&json)?;
            drop(file);
            std::fs::rename(&temporary, self.dir.join(CLOSED_SESSION_FILE))
        });
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }

    /// Append one finished exchange, presented as `account`, to the session
    /// log; `login_rejected` when its answer was the provider refusing the
    /// agent's login. A write failure is logged and does not affect the
    /// exchange.
    pub fn record_exchange(&self, capture: &MitmCapture, account: &str, login_rejected: bool) {
        let path = capture.path.split(['?', '#']).next().unwrap_or("").to_string();
        self.append_entry(&CaptureLogEntry {
            at: Utc::now(),
            method: capture.method.clone(),
            host: capture.origin_host.clone(),
            path,
            status: capture.status,
            request_bytes: capture.request_body_bytes,
            response_bytes: capture.response_body_bytes,
            latency_ms: capture.timing.latency_ms,
            account: account.to_string(),
            login_rejected,
        });
    }

    /// Append one request the proxy answered itself (on an auth host;
    /// `super::auth_host`) to the session log, with a latency of 0.
    #[allow(clippy::too_many_arguments)]
    pub fn record_local_answer(
        &self,
        method: &str,
        host: &str,
        target: &str,
        status: u16,
        request_bytes: usize,
        response_bytes: usize,
        account: &str,
    ) {
        self.append_entry(&CaptureLogEntry {
            at: Utc::now(),
            method: method.to_string(),
            host: host.to_string(),
            path: target.split(['?', '#']).next().unwrap_or("").to_string(),
            status,
            request_bytes,
            response_bytes,
            latency_ms: 0,
            account: account.to_string(),
            // The proxy's own answer is never the provider's refusal.
            login_rejected: false,
        });
    }

    /// Append `entry` to `requests.jsonl`. A write failure is logged and
    /// does not affect the exchange.
    fn append_entry(&self, entry: &CaptureLogEntry) {
        self.append_line(REQUESTS_FILE, entry);
    }

    /// Append one JSON line to the session's `file`. A write failure is
    /// logged and does not affect the exchange.
    fn append_line(&self, file: &str, entry: &impl Serialize) {
        let result =
            serde_json::to_vec(entry).map_err(std::io::Error::other).and_then(|mut line| {
                line.push(b'\n');
                let _guard = self.append.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let mut file = open_private(&self.dir.join(file), OpenMode::Append)?;
                file.write_all(&line)
            });
        if let Err(error) = result {
            tracing::warn!(
                capture_session_id = %self.record.capture_session_id,
                file,
                %error,
                "cannot append to the capture-session log"
            );
        }
    }
}

/// Most records [`CaptureSessions::read_requests`] returns per call.
pub const MAX_REQUEST_RECORDS_PER_PAGE: usize = 1000;

/// Longest `requests.jsonl` line the read route parses.
const MAX_REQUEST_LINE_BYTES: usize = 64 * 1024;

/// Read the next line into `line` (without its newline), keeping at most
/// `cap` bytes: `None` at the end of the input, `Some(true)` for a line that
/// fits, `Some(false)` for one that did not (its bytes past `cap` are read
/// and dropped).
fn read_capped_line(
    reader: &mut impl std::io::BufRead,
    line: &mut Vec<u8>,
    cap: usize,
) -> std::io::Result<Option<bool>> {
    line.clear();
    let mut seen_any = false;
    let mut fits = true;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(seen_any.then_some(fits));
        }
        seen_any = true;
        let (chunk, done) = match available.iter().position(|byte| *byte == b'\n') {
            Some(end) => (&available[..end], Some(end + 1)),
            None => (available, None),
        };
        if fits && line.len() + chunk.len() <= cap {
            line.extend_from_slice(chunk);
        } else {
            fits = false;
            line.clear();
        }
        let consumed = done.unwrap_or(available.len());
        reader.consume(consumed);
        if done.is_some() {
            return Ok(Some(fits));
        }
    }
}

/// The answer of `GET .../capture-sessions/{id}/requests`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureRequestsPage {
    /// The capture session.
    pub capture_session_id: String,
    /// The records after `after`, in order.
    pub records: Vec<ah_rest_api_contract::llm_traffic_sources::ProxyRequestRecord>,
    /// The `seq` to pass as `after` next (the last record's, or `after`).
    pub next: u64,
    /// Whether the session is closed (expired or evicted); its log is kept.
    pub closed: bool,
}

/// The records of a `requests.jsonl` after line `after`, numbered from 1.
/// A line that does not parse keeps its number and is skipped, so `seq`
/// always names the same line. Each path is served without its query,
/// whatever an older line kept (the log rule, re-applied at serve time).
///
/// A line longer than [`MAX_REQUEST_LINE_BYTES`] (the proxy writes a few
/// hundred bytes per line) is skipped without being held in memory, so a
/// damaged log cannot make one read allocate without bound.
fn read_request_records(
    mut reader: impl std::io::BufRead,
    after: u64,
    limit: usize,
) -> std::io::Result<Vec<ah_rest_api_contract::llm_traffic_sources::ProxyRequestRecord>> {
    let mut records = Vec::new();
    let mut line = Vec::new();
    let mut seq = 0_u64;
    while records.len() < limit {
        let Some(complete) = read_capped_line(&mut reader, &mut line, MAX_REQUEST_LINE_BYTES)?
        else {
            break;
        };
        seq += 1;
        if seq <= after || !complete {
            continue;
        }
        let Ok(entry) = serde_json::from_slice::<CaptureLogEntry>(&line) else {
            continue;
        };
        records.push(
            ah_rest_api_contract::llm_traffic_sources::ProxyRequestRecord {
                seq,
                at: entry.at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                method: entry.method,
                host: entry.host,
                path: entry.path.split(['?', '#']).next().unwrap_or_default().to_string(),
                status: entry.status,
                request_bytes: entry.request_bytes as u64,
                response_bytes: entry.response_bytes as u64,
                latency_ms: entry.latency_ms,
                account: entry.account,
                login_rejected: entry.login_rejected,
            },
        );
    }
    Ok(records)
}

fn record_is_bound_to(record: &CaptureSessionRecord, device: &AuthenticatedDevice) -> bool {
    record.device_id == device.identity.device_id && record.token_sha256 == device.token_sha256
}

/// The expiry rule: idle for `idle_ttl`, or `max_age` old when a maximum
/// age is configured. With no maximum age (the default) a session's age
/// never expires it, including a session reloaded after a restart, which is
/// then judged by its idle time only.
fn is_expired(
    record: &CaptureSessionRecord,
    last_used: DateTime<Utc>,
    limits: &CaptureSessionLimits,
    now: DateTime<Utc>,
) -> bool {
    let idle = now.signed_duration_since(last_used) >= chrono_duration(limits.idle_ttl);
    let too_old = limits.max_age.is_some_and(|max_age| {
        now.signed_duration_since(record.created_at) >= chrono_duration(max_age)
    });
    idle || too_old
}

/// What the state directory holds for a session id.
enum StoredSession {
    /// An open session's record and the time of its last log write.
    Open(CaptureSessionRecord, Option<DateTime<Utc>>),
    /// A closed session's record.
    Closed(CaptureSessionRecord),
    /// Nothing usable.
    Missing,
}

/// The capture sessions of one remote proxy.
#[derive(Debug)]
pub struct CaptureSessions {
    root: PathBuf,
    affinity_root: PathBuf,
    native_affinity_root: PathBuf,
    /// The Manager feed stage's records ([`MANAGER_FEED_DIR`]).
    manager_feed_root: PathBuf,
    /// When the conversation records were last pruned.
    native_pruned_at: Mutex<std::time::Instant>,
    limits: CaptureSessionLimits,
    sessions: Mutex<HashMap<String, Arc<CaptureSession>>>,
    /// Shared with every session: told when one closes.
    observer: Arc<ClosedObserverSlot>,
}

impl CaptureSessions {
    /// Sessions logged under `<state_dir>/capture-sessions`, created `0700`
    /// when missing, bounded by `limits` (a `max_per_device` of 0 counts
    /// as 1). The affinity records live in `<state_dir>/session-affinity`,
    /// the conversation records in `<state_dir>/native-session-affinity`.
    pub fn open(state_dir: &Path, limits: CaptureSessionLimits) -> std::io::Result<Self> {
        let root = state_dir.join(CAPTURE_SESSIONS_DIR);
        create_private_dir(&root)?;
        let affinity_root = state_dir.join(SESSION_AFFINITY_DIR);
        create_private_dir(&affinity_root)?;
        let native_affinity_root = state_dir.join(NATIVE_SESSION_AFFINITY_DIR);
        create_private_dir(&native_affinity_root)?;
        prune_records_older_than(&native_affinity_root, NATIVE_AFFINITY_RETENTION);
        // Absolute, because the feed stage requires an absolute record
        // directory and a relative proxy state directory is the proxy's own
        // configuration, never a fault of the device's request.
        let manager_feed_root = manager_feed_root(state_dir)?;
        prune_manager_feed_records(&manager_feed_root);
        Ok(Self {
            root,
            affinity_root,
            native_affinity_root,
            manager_feed_root,
            native_pruned_at: Mutex::new(std::time::Instant::now()),
            limits: CaptureSessionLimits {
                max_per_device: limits.max_per_device.max(1),
                ..limits
            },
            sessions: Mutex::new(HashMap::new()),
            observer: Arc::default(),
        })
    }

    /// Tell `observer`, by capture-session id, whenever a session closes
    /// (expired, evicted, token revoked). Set once; a second call is ignored
    /// and returns `false`.
    pub fn set_closed_observer(&self, observer: ClosedObserver) -> bool {
        self.observer.0.set(observer).is_ok()
    }

    /// Whether capture session `id`, which this proxy holds in memory, is
    /// closed or past its idle TTL or (when one is configured) its maximum
    /// age at `now`. A session this proxy does not hold in memory (never
    /// issued here, or issued before a restart) is not known to have ended.
    pub fn is_ended_at(&self, id: &str, now: DateTime<Utc>) -> bool {
        self.lock()
            .get(id)
            .is_some_and(|session| session.is_closed() || session.is_expired_at(now))
    }

    /// How many sessions are open at `now`: in memory, not closed and not
    /// expired (an expired session is swept on the next issue or bind).
    /// Sessions only on disk (issued before a restart and not bound since)
    /// are not counted.
    pub fn active_count(&self, now: DateTime<Utc>) -> usize {
        self.lock()
            .values()
            .filter(|session| !session.is_closed() && !session.is_expired_at(now))
            .count()
    }

    /// The live sessions at `now` of every agent, per session agent and
    /// bound account name ([`Self::live_counts`] for all agents at once): an
    /// account of a login family is bound by sessions of more than one agent
    /// (decision Q39), so selection counts its load across them.
    pub fn live_bindings(&self, now: DateTime<Utc>) -> super::selection::LiveBindings {
        let agents: std::collections::HashSet<AgentSoftware> =
            self.lock().values().map(|session| session.agent).collect();
        let mut bindings = super::selection::LiveBindings::new();
        for agent in agents {
            for (account, count) in self.live_counts(agent, now) {
                bindings.insert((agent, account), count);
            }
        }
        bindings
    }

    /// The open bound sessions at `now` per session agent and bound account,
    /// counted in each cumulative idle bucket they are in
    /// ([`super::selection::IdleBucket`], EWS14 D4): the split of
    /// [`Self::live_bindings`] by the time since the last answered inference.
    /// A session live only by the grace (no inference yet) is in no bucket; a
    /// pair with no session in any bucket is absent.
    pub fn live_idle_bindings(
        &self,
        now: DateTime<Utc>,
    ) -> HashMap<(AgentSoftware, String), super::selection::IdleCounts> {
        use super::selection::IdleBucket;
        let mut split: HashMap<(AgentSoftware, String), super::selection::IdleCounts> =
            HashMap::new();
        for session in self.lock().values().filter(|session| !session.is_closed()) {
            let Some(account) = session.binding().account else {
                continue;
            };
            let last_inference_at = session.last_inference_at();
            let mut counts = [0; 3];
            for (count, bucket) in counts.iter_mut().zip(IdleBucket::ALL) {
                *count = u32::from(bucket.contains(last_inference_at, now));
            }
            if counts.iter().any(|count| *count > 0) {
                let entry = split.entry((session.agent, account)).or_default();
                for (total, count) in entry.iter_mut().zip(counts) {
                    *total += count;
                }
            }
        }
        split
    }

    /// Every live session at `now` as ((its agent, its bound account), the
    /// reason it was bound for): what the limit-event cause reads at the
    /// instant an account enters a limit (OBS-AREQ17). `None` for a session
    /// whose record carries no reason.
    pub fn live_reasons(
        &self,
        now: DateTime<Utc>,
    ) -> Vec<(
        (AgentSoftware, String),
        Option<super::selection::SelectionReason>,
    )> {
        self.lock()
            .values()
            .filter_map(|session| {
                let account = session.live_account_at(now)?;
                Some(((session.agent, account), session.binding().reason))
            })
            .collect()
    }

    /// When each account was last used by a session of this proxy host: the
    /// latest `last_used` of the open sessions bound to it (the
    /// `round-robin` strategy's "least recently used first",
    /// `specs/Remote-LLM-Proxy-Account-Selection.md` ASTR-AREQ1). An account
    /// no open session is bound to is absent.
    pub fn last_used_by_account(&self) -> HashMap<String, DateTime<Utc>> {
        let mut used: HashMap<String, DateTime<Utc>> = HashMap::new();
        for session in self.lock().values().filter(|session| !session.is_closed()) {
            let Some(account) = session.binding().account else {
                continue;
            };
            let at = session.last_used();
            used.entry(account)
                .and_modify(|latest| *latest = (*latest).max(at))
                .or_insert(at);
        }
        used
    }

    /// The open capture session `id`, by the id alone: for the operator's
    /// account switch, which the hub forwards (the device is not the caller,
    /// so [`Self::bind`]'s device check does not apply; the hub authorized the
    /// caller). Only a session this process holds in memory is found: one
    /// issued before a restart is reloaded when its device's next request
    /// binds it. `None` for an unknown, closed or expired session.
    pub fn open_session(&self, id: &str) -> Option<Arc<CaptureSession>> {
        let id = uuid::Uuid::parse_str(id).ok()?.hyphenated().to_string();
        let session = self.lock().get(&id).cloned()?;
        (!session.is_closed() && !session.is_expired_at(Utc::now())).then_some(session)
    }

    /// The live load of `agent`'s accounts at `now`: the open sessions of
    /// every device bound to each account that count as live load
    /// ([`CaptureSession::live_account_at`], MAS-AREQ10). A session reloaded
    /// after a restart is seen once its next request binds it, and counts by
    /// its persisted last inference, not by that request.
    pub fn live_counts(
        &self,
        agent: AgentSoftware,
        now: DateTime<Utc>,
    ) -> ah_credentials::LiveSessionCounts {
        let sessions = self.lock();
        let bound: Vec<(String, Option<DateTime<Utc>>, DateTime<Utc>)> = sessions
            .values()
            .filter(|session| session.agent == agent && !session.is_closed())
            .filter_map(|session| {
                let account = session.binding().account?;
                Some((
                    account,
                    session.last_inference_at(),
                    session.record.created_at,
                ))
            })
            .collect();
        drop(sessions);
        super::selection::live_counts(
            bound
                .iter()
                .map(|(account, inference, issued)| (account.as_str(), *inference, *issued)),
            now,
        )
    }

    /// Whether `agent`'s AH session `ah_session_id` has a capture session
    /// live on `account` at `now` (open, bound to it and used within
    /// [`super::selection::CONTINUING_SESSION_WINDOW`]): a reopening of that AH
    /// session continues a session already counted in the account's live
    /// load, so it is no new binding. Only sessions this process holds in
    /// memory are seen, as for [`Self::live_counts`].
    pub fn is_live_on(
        &self,
        agent: AgentSoftware,
        ah_session_id: &str,
        account: &str,
        now: DateTime<Utc>,
    ) -> bool {
        self.lock().values().any(|session| {
            session.agent == agent
                && session.ah_session_id() == ah_session_id
                && session
                    .used_account_within(now, super::selection::CONTINUING_SESSION_WINDOW)
                    .is_some_and(|live| live == account)
        })
    }

    /// Re-bind `session` to `account` durably, the affinity record first:
    /// the AH session's affinity record is the binding's authority and
    /// `session.json` follows it (`specs/Remote-LLM-Proxy-Account-Selection.md`
    /// § Affinity, ABG-M1). A crash between the two writes leaves the affinity
    /// record on the new account, and the reload ([`Self::bind`]) follows it;
    /// the other order would reload the capture session on the new account
    /// while a reopening of its AH session got the old one.
    pub fn rebind_session(&self, session: &CaptureSession, account: &str, reason: SelectionReason) {
        self.record_affinity(session.agent(), session.ah_session_id(), account);
        session.rebind(account, reason);
    }

    /// The account the proxy last bound `agent`'s AH session `ah_session_id`
    /// to, across its capture sessions and devices (decision Q34).
    pub fn affinity(&self, agent: AgentSoftware, ah_session_id: &str) -> Option<String> {
        let path = self.affinity_path(agent, ah_session_id);
        let mut text = String::new();
        let mut file = open_private(&path, OpenMode::Read).ok()?;
        std::io::Read::read_to_string(&mut file, &mut text).ok()?;
        let record: AffinityRecord = serde_json::from_str(&text).ok()?;
        (record.ah_session_id == ah_session_id && record.agent == agent.cli_arg())
            .then_some(record.account)
    }

    /// Record that `agent`'s AH session `ah_session_id` is bound to
    /// `account` (written to a temporary file and renamed into place). A
    /// write failure is logged: the capture session's own record still
    /// holds the binding.
    pub fn record_affinity(&self, agent: AgentSoftware, ah_session_id: &str, account: &str) {
        let record = AffinityRecord {
            ah_session_id: ah_session_id.to_string(),
            agent: agent.cli_arg().to_string(),
            account: account.to_string(),
            updated_at: Utc::now(),
        };
        if !simulated_crash::binding_write_survives() {
            return;
        }
        if let Err(error) =
            write_record_atomically(&self.affinity_path(agent, ah_session_id), &record)
        {
            tracing::warn!(%error, "cannot write the session affinity record");
        }
    }

    /// The account that last served a request of `agent`'s conversation
    /// `native_session_id` through any capture session of this proxy
    /// (decision Q119); `None` for a conversation it never served or an id
    /// that is not a conversation id.
    pub fn native_affinity(&self, agent: AgentSoftware, native_session_id: &str) -> Option<String> {
        let id = native_conversation_id(native_session_id)?;
        let path = self.native_affinity_path(agent, &id);
        let mut text = String::new();
        let mut file = open_private(&path, OpenMode::Read).ok()?;
        std::io::Read::read_to_string(&mut file, &mut text).ok()?;
        let record: NativeAffinityRecord = serde_json::from_str(&text).ok()?;
        (record.native_session_id == id && record.agent == agent.cli_arg())
            .then_some(record.account)
    }

    /// Record that `session` served a request naming `agent`'s conversation
    /// `native_session_id` on `account`. Written when the session first
    /// serves the conversation and again when its account changed since (a
    /// runtime switch), so the record follows the conversation's prompt
    /// cache. An id that is not a conversation id records nothing; a write
    /// failure is logged and retried on the conversation's next request.
    pub fn note_conversation(
        &self,
        session: &CaptureSession,
        native_session_id: &str,
        account: &str,
    ) {
        let Some(id) = native_conversation_id(native_session_id) else {
            return;
        };
        let mut seen =
            session.conversations.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match seen.get(&id) {
            Some(recorded) if recorded == account => return,
            // A new conversation past the per-session bound is not recorded.
            None if seen.len() >= MAX_CONVERSATIONS_PER_SESSION => return,
            _ => {}
        }
        let new_conversation = !seen.contains_key(&id);
        let agent = session.agent();
        let record = NativeAffinityRecord {
            native_session_id: id.clone(),
            agent: agent.cli_arg().to_string(),
            account: account.to_string(),
            updated_at: Utc::now(),
        };
        match write_record_atomically(&self.native_affinity_path(agent, &id), &record) {
            Ok(()) => {
                seen.insert(id, account.to_string());
                drop(seen);
                if new_conversation {
                    self.prune_native_affinity_if_due();
                }
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    capture_session_id = %session.id(),
                    "cannot write the conversation affinity record"
                );
            }
        }
    }

    /// Prune the conversation records older than
    /// [`NATIVE_AFFINITY_RETENTION`], unless that was done within the last
    /// [`NATIVE_AFFINITY_PRUNE_INTERVAL`].
    fn prune_native_affinity_if_due(&self) {
        {
            let mut pruned_at =
                self.native_pruned_at.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if pruned_at.elapsed() < NATIVE_AFFINITY_PRUNE_INTERVAL {
                return;
            }
            *pruned_at = std::time::Instant::now();
        }
        prune_records_older_than(&self.native_affinity_root, NATIVE_AFFINITY_RETENTION);
        prune_manager_feed_records(&self.manager_feed_root);
    }

    /// `native-session-affinity/<sha256("<agent>:<conversation id>")>.json`.
    fn native_affinity_path(&self, agent: AgentSoftware, native_session_id: &str) -> PathBuf {
        use sha2::Digest as _;
        let digest = sha2::Sha256::digest(format!("{}:{native_session_id}", agent.cli_arg()));
        self.native_affinity_root.join(format!("{}.json", hex::encode(digest)))
    }

    /// `session-affinity/<sha256("<agent>:<ah_session_id>")>.json`: a fixed
    /// single path component whatever the id spells.
    fn affinity_path(&self, agent: AgentSoftware, ah_session_id: &str) -> PathBuf {
        use sha2::Digest as _;
        let digest = sha2::Sha256::digest(format!("{}:{ah_session_id}", agent.cli_arg()));
        self.affinity_root.join(format!("{}.json", hex::encode(digest)))
    }

    /// The directory holding the session logs.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The bounds in force.
    pub fn limits(&self) -> CaptureSessionLimits {
        self.limits
    }

    /// Parse and validate a capture-session request body.
    pub fn parse_request(body: &[u8]) -> Result<CaptureSessionRequest, CaptureSessionError> {
        if body.len() > MAX_CAPTURE_SESSION_REQUEST_BYTES {
            return Err(CaptureSessionError::InvalidRequest("body too large"));
        }
        let request: CaptureSessionRequest = serde_json::from_slice(body).map_err(|_| {
            CaptureSessionError::InvalidRequest("body is not a capture-session request")
        })?;
        check_ah_session_id(&request.ah_session_id)?;
        if let Some(parent) = &request.forked_from {
            check_ah_session_id(parent).map_err(|_| {
                CaptureSessionError::InvalidRequest(
                    "forked_from must be the parent's AH session id: 1-128 characters of \
                     [A-Za-z0-9-_.:]",
                )
            })?;
        }
        if request.agent.parse::<AgentSoftware>().is_err() {
            return Err(CaptureSessionError::InvalidRequest("unknown agent"));
        }
        // ASTR-AREQ1: a strategy is named from the set this host serves
        // (`auto` is the default's alias); anything else is refused with the
        // served names, before any account is chosen.
        if let Some(name) = &request.selection_strategy {
            ah_domain_types::AccountStrategy::parse(name).map_err(|unknown| {
                // The name is the caller's bytes: bounded before it is
                // echoed in the refusal.
                CaptureSessionError::UnknownStrategy(unknown.name.chars().take(64).collect())
            })?;
        }
        // Each refusal names its field and the form it takes: the message
        // reaches the operator whose launch was refused (the client repeats
        // it after the code), and "invalid" alone does not say what to send
        // instead. An `<agent>:<name>` label (what `ah accounts list` prints)
        // is the usual mistake; the client reduces it to the name first.
        for (account, refusal) in [
            (
                &request.account,
                "invalid account: an account name is 1-64 letters and digits, with single `-` \
                 or `_` between them, and has no `<agent>:` prefix (send the bare account name)",
            ),
            (
                &request.associated_account,
                "invalid associated_account: an account name is 1-64 letters and digits, with \
                 single `-` or `_` between them, and has no `<agent>:` prefix (send the bare \
                 account name)",
            ),
        ] {
            if let Some(account) = account {
                ah_credentials::validation::validate_account_name(account)
                    .map_err(|_| CaptureSessionError::InvalidRequest(refusal))?;
            }
        }
        let mut request = request;
        if let Some(conversation) = request.continues_native_session.take() {
            request.continues_native_session = Some(native_conversation_id(&conversation).ok_or(
                CaptureSessionError::InvalidRequest("invalid native session id"),
            )?);
        }
        if let Some(policy) = &request.llm_policy {
            policy.validate().map_err(CaptureSessionError::InvalidRequest)?;
        }
        if let Some(spec) = request.manager_feed.take() {
            // A host's sessions are registered as files on its device, which
            // a fleet proxy cannot read.
            if spec.role == ah_domain_types::manager_feed::ManagerFeedRole::Host {
                return Err(CaptureSessionError::InvalidRequest(
                    "manager_feed role host runs only in the local wrapper",
                ));
            }
            request.manager_feed = Some(spec.validated().map_err(|_| {
                CaptureSessionError::InvalidRequest(
                    "invalid manager_feed: baseline_conversation is a UUID, state_dir an \
                     absolute path without `.` or `..`, and fork_margin_blocks below 20",
                )
            })?);
        }
        if let Some(spec) = request.prefix_normalization.take() {
            request.prefix_normalization = Some(spec.validated().map_err(|_| {
                CaptureSessionError::InvalidRequest(
                    "invalid prefix_normalization: name at least one rule, each once",
                )
            })?);
        }
        Ok(request)
    }

    /// The prefix-normalization stage of a session whose spec is `spec`,
    /// recording in the session's own ledger
    /// (`<session dir>/synthesized-turns.jsonl`).
    fn prefix_normalization_stage(
        spec: &PrefixNormalizationSpec,
        session_dir: &Path,
    ) -> Result<Arc<crate::prefix_normalization::PrefixNormalizer>, CaptureSessionError> {
        let ledger = crate::monitor_bootstrap::SynthesizedTurnLedger::open(
            &session_dir.join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE),
        )
        .map_err(|error| CaptureSessionError::Storage(std::io::Error::other(error)))?;
        // The spec was validated by `parse_request` (or when the session was
        // first issued), so a failure here is this proxy's storage.
        crate::prefix_normalization::PrefixNormalizer::new(spec.clone(), Arc::new(ledger))
            .map(Arc::new)
            .map_err(|error| {
                CaptureSessionError::Storage(std::io::Error::other(format!("{error:#}")))
            })
    }

    /// The Manager feed stage of a session of `device_id` whose spec is
    /// `spec`, with this proxy's own record directory (one per device, named
    /// by a digest of the device id) and the session's own ledger
    /// (`<session dir>/synthesized-turns.jsonl`). Returns the spec as stored
    /// with the stage.
    fn manager_feed_stage(
        &self,
        device_id: &str,
        spec: &ManagerFeedSpec,
        session_dir: &Path,
    ) -> Result<(ManagerFeedSpec, Arc<crate::manager_feed::FeedStage>), CaptureSessionError> {
        use sha2::Digest as _;
        create_private_dir(&self.manager_feed_root).map_err(CaptureSessionError::Storage)?;
        let device_dir = self
            .manager_feed_root
            .join(hex::encode(sha2::Sha256::digest(device_id.as_bytes())));
        create_private_dir(&device_dir).map_err(CaptureSessionError::Storage)?;
        let spec = ManagerFeedSpec {
            state_dir: device_dir,
            ..spec.clone()
        };
        let ledger = crate::monitor_bootstrap::SynthesizedTurnLedger::open(
            &session_dir.join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE),
        )
        .map_err(|error| CaptureSessionError::Storage(std::io::Error::other(error)))?;
        // The device's part of the spec was validated by `parse_request`
        // (or when the session was first issued), so a failure here is this
        // proxy's: its state directory or the session directory.
        let storage = |error: anyhow::Error| {
            CaptureSessionError::Storage(std::io::Error::other(format!("{error:#}")))
        };
        let stage = crate::manager_feed::FeedStage::new(spec.clone(), Some(Arc::new(ledger)))
            .and_then(|stage| {
                // A fork keeps its launch snapshot and first-turn state with
                // the session, so a reload after a restart keeps both.
                stage.with_fork_state_file(session_dir.join(crate::manager_feed::FORK_STATE_FILE))
            })
            .map_err(storage)?;
        Ok((spec, Arc::new(stage)))
    }

    /// The account selection `request` names.
    pub fn selection_of(
        request: &CaptureSessionRequest,
    ) -> Result<AccountSelection, CaptureSessionError> {
        Ok(AccountSelection {
            agent: request
                .agent
                .parse()
                .map_err(|_| CaptureSessionError::InvalidRequest("unknown agent"))?,
            account: request.account.clone(),
        })
    }

    /// Issue a session for `device`, bound to `account` for `reason`, and
    /// write its record.
    pub fn issue(
        &self,
        device: &AuthenticatedDevice,
        request: &CaptureSessionRequest,
        account: &str,
        reason: SelectionReason,
    ) -> Result<Arc<CaptureSession>, CaptureSessionError> {
        self.issue_at(device, request, account, reason, Utc::now())
    }

    /// [`Self::issue`] at `now`: drops expired sessions and makes room under
    /// the device's cap (module documentation, "Bounds") before inserting.
    pub fn issue_at(
        &self,
        device: &AuthenticatedDevice,
        request: &CaptureSessionRequest,
        account: &str,
        reason: SelectionReason,
        now: DateTime<Utc>,
    ) -> Result<Arc<CaptureSession>, CaptureSessionError> {
        let selection = Self::selection_of(request)?;
        // A request built without `parse_request` is held to the same format.
        // (Another device may name the same Agent Harbor session, as a
        // `switch-os` move does; the hub binds the session's usage records to
        // its owner, `ah_rest_server::proxy_usage`.)
        check_ah_session_id(&request.ah_session_id)?;
        let id = uuid::Uuid::now_v7().to_string();
        let record = CaptureSessionRecord {
            capture_session_id: id.clone(),
            device_id: device.identity.device_id.clone(),
            token_sha256: device.token_sha256.clone(),
            ah_session_id: request.ah_session_id.clone(),
            // The canonical spelling, so a reload parses it the same way.
            agent: selection.agent.cli_arg().to_string(),
            account: Some(account.to_string()),
            account_source: Some(reason.as_str().to_string()),
            llm_policy: request.llm_policy.clone().filter(PortableRepoLlmPolicy::restricts),
            manager_feed: None,
            prefix_normalization: request.prefix_normalization.clone(),
            created_at: now,
        };
        let dir = self.root.join(&id);
        create_private_dir(&dir).map_err(CaptureSessionError::Storage)?;
        // The feed stage is built before the record is written: a baseline
        // whose stage cannot be built is not issued, since its feed turns
        // would otherwise reach the model.
        let prefix_normalization = request
            .prefix_normalization
            .as_ref()
            .map(|spec| Self::prefix_normalization_stage(spec, &dir))
            .transpose()?;
        let (record, manager_feed) = match &request.manager_feed {
            Some(spec) => {
                let (stored, stage) = self.manager_feed_stage(&record.device_id, spec, &dir)?;
                (
                    CaptureSessionRecord {
                        manager_feed: Some(stored),
                        ..record
                    },
                    Some(stage),
                )
            }
            None => (record, None),
        };
        let json = serde_json::to_vec_pretty(&record)
            .map_err(|error| CaptureSessionError::Storage(std::io::Error::other(error)))?;
        open_private(&dir.join(SESSION_FILE), OpenMode::CreateNew)
            .and_then(|mut file| file.write_all(&json).and_then(|()| file.sync_all()))
            .map_err(CaptureSessionError::Storage)?;
        let session = Arc::new(CaptureSession::new(
            record,
            selection.agent,
            dir,
            self.limits,
            now,
            Arc::clone(&self.observer),
            SessionStages {
                manager_feed,
                prefix_normalization,
            },
        ));
        let mut sessions = self.lock();
        self.sweep_expired(&mut sessions, now);
        self.make_room(&mut sessions, &device.identity.device_id, now);
        sessions.insert(id, session.clone());
        Ok(session)
    }

    /// The session `id` if it is bound to `device` (its device id and
    /// token) and still open. Unknown and foreign ids are refused alike
    /// ([`CaptureSessionError::Rejected`]); the owner of an expired or
    /// evicted session gets [`CaptureSessionError::Expired`].
    pub fn bind(
        &self,
        id: &str,
        device: &AuthenticatedDevice,
    ) -> Result<Arc<CaptureSession>, CaptureSessionError> {
        self.bind_at(id, device, Utc::now())
    }

    /// [`Self::bind`] at `now`.
    pub fn bind_at(
        &self,
        id: &str,
        device: &AuthenticatedDevice,
        now: DateTime<Utc>,
    ) -> Result<Arc<CaptureSession>, CaptureSessionError> {
        // Only a canonical UUID names a session; this also keeps the id a
        // single path component.
        let parsed = uuid::Uuid::parse_str(id).map_err(|_| CaptureSessionError::Rejected)?;
        let id = parsed.hyphenated().to_string();
        let mut sessions = self.lock();
        if let Some(session) = sessions.get(&id).cloned() {
            if !session.is_bound_to(device) {
                return Err(CaptureSessionError::Rejected);
            }
            if let Err(error) = session.touch_at(now) {
                sessions.remove(&id);
                return Err(error);
            }
            return Ok(session);
        }
        // Not in the table: issued before a restart, or closed.
        match self.load(&id) {
            StoredSession::Open(record, last_logged) => {
                if !record_is_bound_to(&record, device) {
                    return Err(CaptureSessionError::Rejected);
                }
                let dir = self.root.join(&id);
                let last_used =
                    last_logged.map_or(record.created_at, |at| at.max(record.created_at));
                let Ok(agent) = record.agent.parse::<AgentSoftware>() else {
                    return Err(CaptureSessionError::Rejected);
                };
                // A session issued with a feed stage gets it back; one whose
                // stage cannot be rebuilt is not served.
                let manager_feed = match &record.manager_feed {
                    Some(spec) => Some(self.manager_feed_stage(&record.device_id, spec, &dir)?.1),
                    None => None,
                };
                let prefix_normalization = record
                    .prefix_normalization
                    .as_ref()
                    .map(|spec| Self::prefix_normalization_stage(spec, &dir))
                    .transpose()?;
                let session = Arc::new(CaptureSession::new(
                    record,
                    agent,
                    dir,
                    self.limits,
                    last_used,
                    Arc::clone(&self.observer),
                    SessionStages {
                        manager_feed,
                        prefix_normalization,
                    },
                ));
                session.touch_at(now)?;
                self.follow_affinity_record(&session);
                self.make_room(&mut sessions, &device.identity.device_id, now);
                sessions.insert(id, session.clone());
                Ok(session)
            }
            StoredSession::Closed(record) if record_is_bound_to(&record, device) => {
                Err(CaptureSessionError::Expired)
            }
            StoredSession::Closed(_) | StoredSession::Missing => Err(CaptureSessionError::Rejected),
        }
    }

    /// The request records of capture session `id` after line `after`, at
    /// most `limit` of them, for its owner only
    /// (`specs/LLM-Traffic-Sources.md` § "Proxy capture records").
    ///
    /// The owner is the device and token the session was issued under, as
    /// for [`Self::bind`]. Anyone else, and an unknown id, gets
    /// [`CaptureSessionError::Rejected`], which is the same answer a use of
    /// the id gets, so the route reveals no other device's sessions. A closed
    /// session is still served to its owner: its log is kept. Reading does
    /// not count as a use, so it neither keeps a session alive nor reloads
    /// one into the table.
    pub fn read_requests(
        &self,
        id: &str,
        device: &AuthenticatedDevice,
        after: u64,
        limit: usize,
    ) -> Result<CaptureRequestsPage, CaptureSessionError> {
        let parsed = uuid::Uuid::parse_str(id).map_err(|_| CaptureSessionError::Rejected)?;
        let id = parsed.hyphenated().to_string();
        let in_table = self.lock().get(&id).map(|session| session.is_bound_to(device));
        let (owned, closed) = match in_table {
            Some(owned) => (owned, false),
            None => match self.load(&id) {
                StoredSession::Open(record, _) => (record_is_bound_to(&record, device), false),
                StoredSession::Closed(record) => (record_is_bound_to(&record, device), true),
                StoredSession::Missing => (false, false),
            },
        };
        if !owned {
            return Err(CaptureSessionError::Rejected);
        }
        let records = match open_private(&self.root.join(&id).join(REQUESTS_FILE), OpenMode::Read) {
            Ok(file) => read_request_records(std::io::BufReader::new(file), after, limit)
                .map_err(CaptureSessionError::Storage)?,
            // Issued, and nothing served yet.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(CaptureSessionError::Storage(error)),
        };
        let next = records.last().map_or(after, |record| record.seq);
        Ok(CaptureRequestsPage {
            capture_session_id: id,
            records,
            next,
            closed,
        })
    }

    /// Close every open session issued under the token whose SHA-256 is
    /// `token_sha256`: the device token was revoked, expired or became
    /// unknown (the verifier rejected it), so nothing more may be carried
    /// under it, including requests inside tunnels opened before. Sessions
    /// of the same device under another token are untouched. Returns how many
    /// were closed. Sessions only on disk (issued before a restart) are not
    /// reloaded and stay unusable: binding one needs the token to
    /// authenticate first.
    pub fn close_bound_to_token(&self, token_sha256: &str, reason: &'static str) -> usize {
        let now = Utc::now();
        let mut sessions = self.lock();
        let mut closed = 0;
        sessions.retain(|_, session| {
            if session.record.token_sha256 == token_sha256 {
                session.close(reason, now);
                closed += 1;
                false
            } else {
                true
            }
        });
        closed
    }

    /// Close and drop every session expired at `now` (any device).
    fn sweep_expired(
        &self,
        sessions: &mut HashMap<String, Arc<CaptureSession>>,
        now: DateTime<Utc>,
    ) {
        sessions.retain(|_, session| {
            let expired = session.is_closed() || session.is_expired_at(now);
            if expired {
                session.close("expired", now);
            }
            !expired
        });
    }

    /// Evict `device_id`'s least recently used sessions until one more fits
    /// under the cap at `now`. The caller inserts the new session afterwards.
    fn make_room(
        &self,
        sessions: &mut HashMap<String, Arc<CaptureSession>>,
        device_id: &str,
        now: DateTime<Utc>,
    ) {
        loop {
            let owned: Vec<&Arc<CaptureSession>> = sessions
                .values()
                .filter(|session| session.record.device_id == device_id)
                .collect();
            if owned.len() < self.limits.max_per_device {
                return;
            }
            let Some(victim) = owned
                .into_iter()
                .min_by(|a, b| {
                    (a.last_used(), a.record.created_at, a.id()).cmp(&(
                        b.last_used(),
                        b.record.created_at,
                        b.id(),
                    ))
                })
                .cloned()
            else {
                return;
            };
            victim.close("evicted: per-device capture-session cap", now);
            sessions.remove(victim.id());
        }
    }

    /// A reloaded capture session whose `session.json` names another account
    /// than its AH session's affinity record is bound to the record's
    /// account, and `session.json` is rewritten to it: the record is the
    /// binding's authority, written first by every switch, so a difference
    /// is a switch interrupted between its two writes
    /// (`specs/Remote-LLM-Proxy-Account-Selection.md` § Affinity, ABG-M1).
    /// A named session (`--account`) is never switched (decision Q37), and a
    /// record from before proxy-side selection, bound to no account yet, is
    /// bound on its next use; both keep what `session.json` says.
    fn follow_affinity_record(&self, session: &CaptureSession) {
        let binding = session.binding();
        let Some(bound) = binding.account.as_deref() else {
            return;
        };
        if binding.reason == Some(SelectionReason::Named) {
            return;
        }
        let Some(authority) = self.affinity(session.agent(), session.ah_session_id()) else {
            return;
        };
        if authority != bound {
            tracing::info!(
                capture_session_id = %session.id(),
                ah_session_id = %session.ah_session_id(),
                account = %authority,
                from_account = %bound,
                "a reloaded capture session follows its AH session's affinity record: a switch \
                 was interrupted before it rewrote session.json"
            );
            session.rebind(&authority, SelectionReason::Switched);
        }
    }

    /// What the state directory holds for `id`.
    fn load(&self, id: &str) -> StoredSession {
        let dir = self.root.join(id);
        let read = |name: &str| -> Option<CaptureSessionRecord> {
            let mut text = String::new();
            let mut file = open_private(&dir.join(name), OpenMode::Read).ok()?;
            std::io::Read::read_to_string(&mut file, &mut text).ok()?;
            let mut value: serde_json::Value = serde_json::from_str(&text).ok()?;
            // A close marker is the record plus when and why it was closed
            // ([`CaptureSession::record_close`]); `session.json` has neither.
            if name == CLOSED_SESSION_FILE {
                if let Some(fields) = value.as_object_mut() {
                    fields.remove(CLOSED_AT_FIELD);
                    fields.remove(CLOSE_REASON_FIELD);
                }
            }
            let record: CaptureSessionRecord = serde_json::from_value(value).ok()?;
            (record.capture_session_id == id).then_some(record)
        };
        if let Some(record) = read(SESSION_FILE) {
            let last_logged = std::fs::symlink_metadata(dir.join(REQUESTS_FILE))
                .and_then(|metadata| metadata.modified())
                .ok()
                .map(DateTime::<Utc>::from);
            return StoredSession::Open(record, last_logged);
        }
        match read(CLOSED_SESSION_FILE) {
            Some(record) => StoredSession::Closed(record),
            None => StoredSession::Missing,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<CaptureSession>>> {
        self.sessions.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Clone, Copy)]
enum OpenMode {
    Read,
    CreateNew,
    Append,
}

/// Open a session file: never through a symlink, created `0600`.
/// The last inference time in `dir`'s [`INFERENCE_FILE`]; `None` when the
/// file is missing or unreadable (logged), which is "no inference yet" and
/// never a reason to drop the session.
fn read_last_inference(dir: &Path) -> Option<DateTime<Utc>> {
    let path = dir.join(INFERENCE_FILE);
    let mut text = String::new();
    let mut file = match open_private(&path, OpenMode::Read) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "cannot read a capture session's last inference time");
            return None;
        }
    };
    if let Err(error) = std::io::Read::read_to_string(&mut file, &mut text) {
        tracing::warn!(path = %path.display(), %error, "cannot read a capture session's last inference time");
        return None;
    }
    match serde_json::from_str::<InferenceFile>(&text) {
        Ok(stored) => Some(stored.last_inference_at),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "ignoring an unreadable last inference time");
            None
        }
    }
}

/// Write `at` to `dir`'s [`INFERENCE_FILE`]: to a temporary file of a unique
/// name, then renamed over it, so a crash leaves the old or the new time.
fn write_last_inference(dir: &Path, at: DateTime<Utc>) -> std::io::Result<()> {
    let json = serde_json::to_vec(&InferenceFile {
        last_inference_at: at,
    })
    .map_err(std::io::Error::other)?;
    let temporary = dir.join(format!("{INFERENCE_FILE}.{}.tmp", uuid::Uuid::now_v7()));
    let result = open_private(&temporary, OpenMode::CreateNew).and_then(|mut file| {
        file.write_all(&json)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, dir.join(INFERENCE_FILE))
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

fn open_private(path: &Path, mode: OpenMode) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    match mode {
        OpenMode::Read => {
            options.read(true);
        }
        OpenMode::CreateNew => {
            options.write(true).create_new(true);
        }
        OpenMode::Append => {
            options.append(true).create(true);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    options.open(path)
}

/// A crash of the proxy between the durable writes of one binding change,
/// for the tests of their order (`specs/Remote-LLM-Proxy-Account-Selection.md`
/// § Affinity): once armed, the binding writes after the allowed number are
/// lost, as they are when the process dies. Per thread, so a test on the
/// current-thread runtime arms only its own writes. Outside tests every
/// write is made.
#[cfg(test)]
pub(crate) mod simulated_crash {
    use std::cell::Cell;

    thread_local! {
        static WRITES_LEFT: Cell<Option<usize>> = const { Cell::new(None) };
    }

    /// Let `writes` more binding writes through, and lose every one after.
    pub(crate) fn after_binding_writes(writes: usize) {
        WRITES_LEFT.with(|left| left.set(Some(writes)));
    }

    /// Make every binding write again (the restarted process).
    pub(crate) fn restart() {
        WRITES_LEFT.with(|left| left.set(None));
    }

    /// Whether the next binding write reaches the disk.
    pub(super) fn binding_write_survives() -> bool {
        WRITES_LEFT.with(|left| match left.get() {
            None => true,
            Some(0) => false,
            Some(n) => {
                left.set(Some(n - 1));
                true
            }
        })
    }
}

#[cfg(not(test))]
mod simulated_crash {
    #[inline(always)]
    pub(super) fn binding_write_survives() -> bool {
        true
    }
}

/// Write `record` as pretty JSON to `path` (`0600`): to a fresh temporary
/// file beside it, synced, then renamed into place, so a reader sees the old
/// record or the new one, never a torn one. The temporary file is removed on
/// failure.
fn write_record_atomically(path: &Path, record: &impl Serialize) -> std::io::Result<()> {
    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::now_v7()));
    let result =
        serde_json::to_vec_pretty(record)
            .map_err(std::io::Error::other)
            .and_then(|json| {
                let mut file = open_private(&temporary, OpenMode::CreateNew)?;
                file.write_all(&json)?;
                file.sync_all()?;
                drop(file);
                std::fs::rename(&temporary, path)
            });
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Remove the regular files in `dir` last modified more than `retention`
/// ago (records, and the temporary file of a write that died). Best effort:
/// a file that cannot be read or removed is left for the next pass.
fn prune_records_older_than(dir: &Path, retention: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let stale = metadata.is_file()
            && metadata
                .modified()
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > retention);
        if stale {
            if let Err(error) = std::fs::remove_file(entry.path()) {
                tracing::debug!(%error, "cannot prune a stale conversation affinity record");
            }
        }
    }
}

/// `<state_dir>/manager-feed` as an absolute path (relative to the working
/// directory when `state_dir` is relative); nothing is created.
fn manager_feed_root(state_dir: &Path) -> std::io::Result<PathBuf> {
    std::path::absolute(state_dir.join(MANAGER_FEED_DIR))
}

/// Prune the Manager feed stage's per-baseline records
/// (`manager-feed/<device>/<record>.json`) not written for
/// [`NATIVE_AFFINITY_RETENTION`]: a baseline idle that long has no provider
/// cache left to keep warm (`specs/3rd-Party-Agents/Prompt-Caching.md`), and
/// its record would only make its next warm call later than needed.
fn prune_manager_feed_records(root: &Path) {
    let Ok(devices) = std::fs::read_dir(root) else {
        return;
    };
    for device in devices.flatten() {
        if device.file_type().is_ok_and(|kind| kind.is_dir()) {
            prune_records_older_than(&device.path(), NATIVE_AFFINITY_RETENTION);
        }
    }
}

/// Create `dir` (`0700`) unless it exists as a real directory.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(dir) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("{} exists and is not a directory", dir.display()),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // Only the Unix arm below sets a mode.
            #[cfg_attr(not(unix), allow(unused_mut))]
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                builder.mode(0o700);
            }
            builder.create(dir)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::auth::DeviceIdentity;

    fn device(id: &str, token_sha256: &str) -> AuthenticatedDevice {
        AuthenticatedDevice {
            identity: DeviceIdentity {
                device_id: id.to_string(),
            },
            token_sha256: token_sha256.to_string(),
            capture_session_id: None,
        }
    }

    fn request(account: Option<&str>) -> CaptureSessionRequest {
        CaptureSessions::parse_request(
            serde_json::json!({"ah_session_id": "01J-test", "agent": "claude", "account": account})
                .to_string()
                .as_bytes(),
        )
        .expect("request")
    }

    /// Decision Q119: the conversation record is keyed by agent and the
    /// conversation id in its canonical spelling, follows the account that
    /// last served the conversation, survives a reopen, is private, and is
    /// never written for an id that is not a conversation id. A request's
    /// `continues_native_session` is canonicalized or refused.
    #[test]
    fn a_conversation_record_follows_the_account_that_served_it() {
        const CONVERSATION: &str = "4F1C2D8E-0B7A-4C55-9A39-1F0E6D2B7C11";
        let state = tempfile::tempdir().expect("tempdir");
        let sessions =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("open");
        let owner = device("device-a", "aa");
        let session = sessions
            .issue(&owner, &request(None), "alpha", SelectionReason::Policy)
            .expect("issue");
        assert_eq!(
            sessions.native_affinity(AgentSoftware::Claude, CONVERSATION),
            None
        );

        sessions.note_conversation(&session, CONVERSATION, "alpha");
        let canonical = CONVERSATION.to_ascii_lowercase();
        assert_eq!(
            sessions.native_affinity(AgentSoftware::Claude, &canonical).as_deref(),
            Some("alpha"),
            "the id is matched in its canonical spelling"
        );
        assert_eq!(
            sessions.native_affinity(AgentSoftware::Codex, &canonical),
            None
        );

        // A switch moves the record with the conversation, through the same
        // session's cache.
        session.rebind("beta", SelectionReason::Switched);
        sessions.note_conversation(&session, &canonical, "beta");
        let reopened =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("reopen");
        assert_eq!(
            reopened.native_affinity(AgentSoftware::Claude, CONVERSATION).as_deref(),
            Some("beta")
        );

        // Not a conversation id: nothing recorded, nothing found.
        sessions.note_conversation(&session, "../etc/passwd", "alpha");
        assert_eq!(
            sessions.native_affinity(AgentSoftware::Claude, "../etc/passwd"),
            None
        );
        let native_dir = state.path().join(NATIVE_SESSION_AFFINITY_DIR);
        assert_eq!(std::fs::read_dir(&native_dir).expect("list").count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&native_dir).expect("stat").permissions().mode() & 0o777,
                0o700
            );
            for entry in std::fs::read_dir(&native_dir).expect("list") {
                let entry = entry.expect("entry");
                assert_eq!(
                    entry.metadata().expect("stat").permissions().mode() & 0o777,
                    0o600,
                    "{}",
                    entry.path().display()
                );
            }
        }

        let parse = |conversation: &str| {
            CaptureSessions::parse_request(
                serde_json::json!({
                    "ah_session_id": "01J-test", "agent": "claude",
                    "continues_native_session": conversation
                })
                .to_string()
                .as_bytes(),
            )
        };
        assert_eq!(
            parse(CONVERSATION).expect("valid").continues_native_session.as_deref(),
            Some(canonical.as_str())
        );
        assert!(parse("not-a-session").is_err());

        // A session records at most MAX_CONVERSATIONS_PER_SESSION
        // conversations: an agent inventing an id per request writes no file
        // past the bound, while the ones it recorded still follow switches.
        let flood = sessions
            .issue(&owner, &request(None), "alpha", SelectionReason::Policy)
            .expect("issue");
        let ids: Vec<String> = (0..=MAX_CONVERSATIONS_PER_SESSION)
            .map(|_| uuid::Uuid::new_v4().to_string())
            .collect();
        for id in &ids {
            sessions.note_conversation(&flood, id, "alpha");
        }
        assert_eq!(
            std::fs::read_dir(&native_dir).expect("list").count(),
            1 + MAX_CONVERSATIONS_PER_SESSION
        );
        assert_eq!(
            sessions.native_affinity(AgentSoftware::Claude, &ids[MAX_CONVERSATIONS_PER_SESSION]),
            None
        );
        sessions.note_conversation(&flood, &ids[0], "beta");
        assert_eq!(
            sessions.native_affinity(AgentSoftware::Claude, &ids[0]).as_deref(),
            Some("beta")
        );

        // A record not written for longer than the retention is pruned when
        // the proxy opens its state; a fresh one is kept.
        let stale = native_dir.join(format!("{}.json", {
            use sha2::Digest as _;
            hex::encode(sha2::Sha256::digest(format!("claude:{canonical}")))
        }));
        let old =
            std::time::SystemTime::now() - (NATIVE_AFFINITY_RETENTION + Duration::from_secs(60));
        std::fs::File::options()
            .write(true)
            .open(&stale)
            .expect("open the record")
            .set_modified(old)
            .expect("age the record");
        let reopened =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("reopen");
        assert_eq!(
            reopened.native_affinity(AgentSoftware::Claude, &canonical),
            None
        );
        assert_eq!(
            reopened.native_affinity(AgentSoftware::Claude, &ids[0]).as_deref(),
            Some("beta")
        );
    }

    /// `specs/Active-Proxy.md` § "Journal-feed turns": a capture session
    /// issued with `manager_feed` carries the feed stage, with this proxy's
    /// own record directory (never the device's `state_dir`) and the
    /// session's own ledger, and keeps it across a reload; a malformed spec
    /// is refused naming the field.
    #[test]
    fn a_manager_feed_session_carries_its_stage_in_the_proxys_own_state() {
        const CONVERSATION: &str = "6F9A1C2E-1111-4222-8333-944455556666";
        let state = tempfile::tempdir().expect("tempdir");
        let body = serde_json::json!({
            "ah_session_id": "feed-baseline", "agent": "claude",
            "manager_feed": {"role": "baseline", "baseline_conversation": CONVERSATION,
                             "state_dir": "/on/the/device"}
        });
        let request = CaptureSessions::parse_request(body.to_string().as_bytes()).expect("parses");
        let owner = device("device-a", "aa");
        let sessions =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("open");
        let session = sessions
            .issue(&owner, &request, "alpha", SelectionReason::Policy)
            .expect("issue");
        let stage = session.manager_feed().expect("a feed stage");
        assert_eq!(
            stage.spec().baseline_conversation,
            CONVERSATION.to_ascii_lowercase()
        );
        assert!(stage.spec().state_dir.starts_with(state.path().join(MANAGER_FEED_DIR)));
        assert!(!Path::new("/on/the/device").exists());
        let id = session.id().to_string();
        drop(sessions);
        let reopened =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("reopen");
        let reloaded = reopened.bind(&id, &owner).expect("bind after reopen");
        assert_eq!(
            reloaded.manager_feed().map(|stage| stage.spec().clone()),
            Some(stage.spec().clone()),
            "the stage survives a reload"
        );
        // A session without one has none.
        let plain = reopened
            .issue(
                &owner,
                &request_with_no_feed(),
                "alpha",
                SelectionReason::Policy,
            )
            .expect("issue");
        assert!(plain.manager_feed().is_none());

        let malformed = serde_json::json!({
            "ah_session_id": "feed-bad", "agent": "claude",
            "manager_feed": {"role": "baseline", "baseline_conversation": "baseline",
                             "state_dir": "/on/the/device"}
        });
        let error = CaptureSessions::parse_request(malformed.to_string().as_bytes())
            .unwrap_err()
            .to_string();
        assert!(error.contains("invalid manager_feed"), "{error}");
    }

    /// A host's sessions are registered as files on its device, so a fleet
    /// capture session refuses role `host`.
    #[test]
    fn a_host_manager_feed_is_refused_in_fleet_mode() {
        let request = serde_json::json!({
            "ah_session_id": "s", "agent": "claude",
            "manager_feed": {"role": "host", "state_dir": "/var/lib/ah/feed"}
        });
        let error = CaptureSessions::parse_request(request.to_string().as_bytes())
            .unwrap_err()
            .to_string();
        assert!(error.contains("role host"), "{error}");
    }

    /// `specs/Active-Proxy.md` § "Prefix normalization": a capture session
    /// issued with `prefix_normalization` carries the stage, recording in the
    /// session's own ledger, and keeps it across a reload; a session without
    /// one has none; a spec without rules, or naming an unknown rule, is
    /// refused naming the field.
    #[test]
    fn a_prefix_normalization_session_carries_its_stage_across_a_reload() {
        use ah_domain_types::prefix_normalization::PrefixRule;
        let state = tempfile::tempdir().expect("tempdir");
        let body = serde_json::json!({
            "ah_session_id": "agy-manager", "agent": "agy",
            "prefix_normalization": {"rules": ["agy_conversation_id", "agy_fork_notice"]}
        });
        let request = CaptureSessions::parse_request(body.to_string().as_bytes()).expect("parses");
        let owner = device("device-a", "aa");
        let sessions =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("open");
        let session = sessions
            .issue(&owner, &request, "alpha", SelectionReason::Policy)
            .expect("issue");
        let stage = session.prefix_normalization().expect("a prefix-normalization stage");
        assert_eq!(
            stage.spec(),
            &PrefixNormalizationSpec::agy_in_process_fork(),
        );
        assert!(
            session.manager_feed().is_none(),
            "the two stages are independent"
        );
        // The stage records in the session's own ledger.
        let mut notice = serde_json::json!({"request": {"contents": [
            {"role": "user", "parts": [{"text": "q"}]},
            {"role": "user", "parts": [{"text": "<SYSTEM_MESSAGE><fork_notice>x</fork_notice></SYSTEM_MESSAGE>"}]}
        ]}});
        let outcome = stage.normalize(&mut notice);
        assert_eq!(outcome.rewrote, [PrefixRule::AgyForkNotice]);
        stage.record("/v1internal:streamGenerateContent", &outcome).expect("recorded");
        let ledger = std::fs::read_to_string(
            state
                .path()
                .join(CAPTURE_SESSIONS_DIR)
                .join(session.id())
                .join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE),
        );
        assert!(
            ledger.as_deref().is_ok_and(|text| text.contains("agy_fork_notice")),
            "{ledger:?}"
        );
        let id = session.id().to_string();
        drop(sessions);
        let reopened =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("reopen");
        let reloaded = reopened.bind(&id, &owner).expect("bind after reopen");
        assert_eq!(
            reloaded.prefix_normalization().map(|stage| stage.spec().clone()),
            Some(PrefixNormalizationSpec::agy_in_process_fork()),
            "the stage survives a reload"
        );
        let plain = reopened
            .issue(
                &owner,
                &request_with_no_feed(),
                "alpha",
                SelectionReason::Policy,
            )
            .expect("issue");
        assert!(plain.prefix_normalization().is_none());

        let parse = |rules: serde_json::Value| {
            let body = serde_json::json!({
                "ah_session_id": "agy-bad", "agent": "agy",
                "prefix_normalization": {"rules": rules}
            });
            CaptureSessions::parse_request(body.to_string().as_bytes()).map(|_| ())
        };
        let error = parse(serde_json::json!([])).unwrap_err().to_string();
        assert!(error.contains("prefix_normalization"), "{error}");
        // A rule this proxy does not know is refused as a malformed request.
        assert!(parse(serde_json::json!(["codex_item_id"])).is_err());
    }

    /// A fork's capture session that the proxy reloads after a restart
    /// keeps its "first turn observed" state: a later request of the fork,
    /// which carries the fork's own work, is not read as its first turn.
    #[test]
    fn a_reloaded_fork_session_stays_observed() {
        const CONVERSATION: &str = "6f9a1c2e-1111-4222-8333-944455556666";
        let state = tempfile::tempdir().expect("tempdir");
        let body = serde_json::json!({
            "ah_session_id": "feed-fork", "agent": "claude",
            "manager_feed": {"role": "fork", "baseline_conversation": CONVERSATION,
                             "state_dir": "/on/the/device"}
        });
        let request = CaptureSessions::parse_request(body.to_string().as_bytes()).expect("parses");
        let owner = device("device-a", "aa");
        let sessions =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("open");
        let session = sessions
            .issue(&owner, &request, "alpha", SelectionReason::Policy)
            .expect("issue");
        let stage = session.manager_feed().expect("a feed stage");
        let first_turn = serde_json::json!({"messages": [
            {"role": "user", "content": "entry"}, {"role": "assistant", "content": "Noted."},
            {"role": "user", "content": "question"}
        ]});
        let own = vec![(
            "x-claude-code-session-id".to_string(),
            "0e9d7c6b-5a49-4382-a170-ffeeddccbbaa".to_string(),
        )];
        stage.observe_forwarded("POST", "/v1/messages", &own, &first_turn);
        assert!(!stage.reads_forwarded_bodies());
        let id = session.id().to_string();
        drop((stage, session, sessions));
        let reopened =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("reopen");
        let reloaded = reopened.bind(&id, &owner).expect("bind after reopen");
        assert!(
            !reloaded.manager_feed().expect("the stage").reads_forwarded_bodies(),
            "the reloaded fork is still observed"
        );
    }

    /// The feed stage's records are pruned like the conversation records.
    #[test]
    fn manager_feed_records_are_pruned() {
        let state = tempfile::tempdir().expect("tempdir");
        let device_dir = state.path().join(MANAGER_FEED_DIR).join("device");
        std::fs::create_dir_all(&device_dir).expect("record directory");
        let stale = device_dir.join("stale.json");
        let fresh = device_dir.join("fresh.json");
        for path in [&stale, &fresh] {
            std::fs::write(path, b"{}").expect("record");
        }
        let old =
            std::time::SystemTime::now() - NATIVE_AFFINITY_RETENTION - Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&stale)
            .and_then(|file| file.set_modified(old))
            .expect("age the record");
        let _sessions =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("open");
        assert!(!stale.exists(), "a stale record is pruned");
        assert!(fresh.exists(), "a fresh record is kept");
    }

    /// A proxy state directory given as a relative path yields an absolute
    /// feed record directory, which the feed stage requires: a relative
    /// proxy configuration must never surface as the device's "invalid
    /// manager_feed". Pure path arithmetic: nothing is created.
    #[test]
    fn a_relative_proxy_state_dir_gives_an_absolute_feed_root() {
        let root = manager_feed_root(Path::new("relative-proxy-state")).expect("absolute");
        assert!(root.is_absolute(), "{}", root.display());
        assert!(root.ends_with(Path::new("relative-proxy-state").join(MANAGER_FEED_DIR)));
        assert!(
            !Path::new("relative-proxy-state").exists(),
            "nothing is created"
        );
    }

    fn request_with_no_feed() -> CaptureSessionRequest {
        request(None)
    }

    #[test]
    fn parse_request_validates_fields() {
        for body in [
            r#"{"ah_session_id": "", "agent": "claude"}"#,
            r#"{"ah_session_id": "a/b", "agent": "claude"}"#,
            r#"{"ah_session_id": "s", "agent": "no-such-agent"}"#,
            r#"{"ah_session_id": "s", "agent": "claude", "account": "../x"}"#,
            r#"{"ah_session_id": "s", "agent": "claude", "forked_from": "../parent"}"#,
            r#"{"ah_session_id": "s", "agent": "claude", "forked_from": ""}"#,
            r#"{"ah_session_id": "s", "agent": "claude", "extra": 1}"#,
            "not json",
        ] {
            assert!(
                CaptureSessions::parse_request(body.as_bytes()).is_err(),
                "{body}"
            );
        }
        let oversized = vec![b' '; MAX_CAPTURE_SESSION_REQUEST_BYTES + 1];
        assert!(CaptureSessions::parse_request(&oversized).is_err());
        assert_eq!(request(Some("work")).account.as_deref(), Some("work"));
    }

    /// A refused account names its field and the form to send instead: the
    /// message is what the refused launch shows its operator, and an
    /// `<agent>:<name>` label is the mistake it has to explain.
    #[test]
    fn an_invalid_account_refusal_names_the_field_and_the_form() {
        for (field, body) in [
            (
                "invalid account:",
                r#"{"ah_session_id": "s", "agent": "agy", "account": "agy:agy-20261020173213"}"#,
            ),
            (
                "invalid associated_account:",
                r#"{"ah_session_id": "s", "agent": "agy", "associated_account": "agy:a"}"#,
            ),
        ] {
            let error = CaptureSessions::parse_request(body.as_bytes()).unwrap_err().to_string();
            assert!(
                error.contains(field) && error.contains("bare account name"),
                "{body}: {error}"
            );
        }
    }

    #[test]
    fn sessions_are_bound_to_device_and_token_and_survive_reload() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("open");
        let owner = device("device-a", "aa");
        let session = sessions
            .issue(
                &owner,
                &request(Some("work")),
                "work",
                SelectionReason::Named,
            )
            .expect("issue");
        let id = session.id().to_string();
        assert_eq!(
            uuid::Uuid::parse_str(&id).expect("uuid").get_version_num(),
            7
        );

        assert!(sessions.bind(&id, &owner).is_ok());
        assert!(matches!(
            sessions.bind(&id, &device("device-b", "bb")),
            Err(CaptureSessionError::Rejected)
        ));
        // Same device, another token: refused too.
        assert!(sessions.bind(&id, &device("device-a", "cc")).is_err());
        assert!(sessions.bind("not-a-uuid", &owner).is_err());
        assert!(sessions.bind(&uuid::Uuid::now_v7().to_string(), &owner).is_err());

        // A fresh instance (a restarted proxy) reloads the record.
        let reopened =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("reopen");
        let reloaded = reopened.bind(&id, &owner).expect("reloaded");
        assert_eq!(reloaded.selection().account.as_deref(), Some("work"));
        assert_eq!(reloaded.selection().agent, AgentSoftware::Claude);
        assert!(reopened.bind(&id, &device("device-b", "bb")).is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode =
                |path: &Path| std::fs::metadata(path).expect("stat").permissions().mode() & 0o777;
            assert_eq!(mode(&sessions.root().join(&id)), 0o700);
            assert_eq!(mode(&sessions.root().join(&id).join("session.json")), 0o600);
        }
    }

    /// NI-AREQ3: an exchange whose answer was the provider refusing the
    /// agent's login is logged with `login_rejected`, and served with it;
    /// every other line, and a line an older proxy wrote, is served without.
    #[test]
    fn a_login_refusal_is_logged_and_served_with_its_record() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("open");
        let owner = device("device-a", "aa");
        let session = sessions
            .issue(
                &owner,
                &request(Some("work")),
                "work",
                SelectionReason::Named,
            )
            .expect("issue");
        let id = session.id().to_string();
        let capture = |status: u16| MitmCapture {
            origin_host: "api.anthropic.com".to_string(),
            upstream_url: "https://api.anthropic.com/v1/messages".to_string(),
            method: "POST".to_string(),
            path: "/v1/messages".to_string(),
            status,
            request_body_bytes: 10,
            response_body_bytes: 20,
            timing: crate::mitm::RequestTiming::default(),
            usage_headers: crate::mitm::UsageHeaders::default(),
            local_answer: false,
        };
        session.record_exchange(&capture(200), "work", false);
        session.record_exchange(&capture(401), "work", true);
        let log = std::fs::read_to_string(sessions.root().join(&id).join(REQUESTS_FILE))
            .expect("the log");
        let lines: Vec<&str> = log.lines().collect();
        assert!(
            !lines[0].contains("login_rejected"),
            "omitted when false: {}",
            lines[0]
        );
        assert!(
            lines[1].contains(r#""login_rejected":true"#),
            "{}",
            lines[1]
        );

        let served = sessions.read_requests(&id, &owner, 0, 10).expect("read");
        assert_eq!(
            served.records.iter().map(|r| (r.status, r.login_rejected)).collect::<Vec<_>>(),
            [(200, false), (401, true)]
        );
    }

    /// `specs/LLM-Traffic-Sources.md` § "Proxy capture records": the owner
    /// pages through its records with `after`; another device or token gets
    /// the use refusal; a closed session is still served to its owner; and a
    /// query an older line kept is not served.
    #[test]
    fn capture_session_requests_route_pages_for_its_owner_only() {
        let state = tempfile::tempdir().expect("tempdir");
        let limits = CaptureSessionLimits {
            max_per_device: 1,
            ..CaptureSessionLimits::default()
        };
        let sessions = CaptureSessions::open(state.path(), limits).expect("open");
        let owner = device("device-a", "aa");
        let session = sessions
            .issue(
                &owner,
                &request(Some("work")),
                "work",
                SelectionReason::Named,
            )
            .expect("issue");
        let id = session.id().to_string();

        // Issued, nothing served yet.
        let empty = sessions.read_requests(&id, &owner, 0, 10).expect("read");
        assert!(empty.records.is_empty());
        assert_eq!(empty.next, 0);

        let entry = |path: &str, status: u16| CaptureLogEntry {
            at: Utc::now(),
            method: "POST".to_string(),
            host: "api.anthropic.com".to_string(),
            path: path.to_string(),
            status,
            request_bytes: 10,
            response_bytes: 20,
            latency_ms: 30,
            account: "work".to_string(),
            login_rejected: status == 401,
        };
        session.append_entry(&entry("/v1/messages", 200));
        // As an older proxy could have written it.
        session.append_entry(&entry("/v1/models?key=sk-ant-not-a-real-key", 200));
        session.append_entry(&entry("/v1/messages", 429));

        let first = sessions.read_requests(&id, &owner, 0, 2).expect("first page");
        assert_eq!(first.capture_session_id, id);
        assert_eq!(
            first.records.iter().map(|r| r.seq).collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(
            first.records[1].path, "/v1/models",
            "the query is never served"
        );
        assert_eq!(first.next, 2);
        let rest = sessions.read_requests(&id, &owner, first.next, 2).expect("next page");
        assert_eq!(rest.records.iter().map(|r| r.seq).collect::<Vec<_>>(), [3]);
        assert_eq!(rest.records[0].status, 429);
        assert!(!rest.closed);

        // A damaged, over-long line keeps its number and is skipped.
        {
            let mut log = std::fs::OpenOptions::new()
                .append(true)
                .open(sessions.root().join(&id).join(REQUESTS_FILE))
                .expect("open the log");
            log.write_all(&vec![b'x'; MAX_REQUEST_LINE_BYTES + 10]).expect("write");
            log.write_all(b"\n").expect("write");
        }
        session.append_entry(&entry("/v1/messages", 201));
        let after_damage = sessions.read_requests(&id, &owner, 3, 10).expect("read");
        assert_eq!(
            after_damage.records.iter().map(|r| r.seq).collect::<Vec<_>>(),
            [5]
        );
        assert_eq!(after_damage.records[0].status, 201);

        for stranger in [device("device-b", "bb"), device("device-a", "cc")] {
            assert!(matches!(
                sessions.read_requests(&id, &stranger, 0, 10),
                Err(CaptureSessionError::Rejected)
            ));
        }
        assert!(matches!(
            sessions.read_requests(&uuid::Uuid::now_v7().to_string(), &owner, 0, 10),
            Err(CaptureSessionError::Rejected)
        ));
        assert!(matches!(
            sessions.read_requests("../escape", &owner, 0, 10),
            Err(CaptureSessionError::Rejected)
        ));

        // Issuing a second session evicts the first (cap 1): still readable
        // by its owner, and marked closed.
        sessions
            .issue(
                &owner,
                &request(Some("work")),
                "work",
                SelectionReason::Named,
            )
            .expect("second issue");
        let closed = sessions.read_requests(&id, &owner, 0, 10).expect("closed session");
        assert!(closed.closed);
        assert_eq!(closed.records.len(), 4);
        assert!(sessions.read_requests(&id, &device("device-b", "bb"), 0, 10).is_err());
    }

    #[test]
    fn closing_by_token_closes_only_that_tokens_sessions() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("open");
        let revoked = device("device-a", "aa");
        let same_device_other_token = device("device-a", "a2");
        let other_device = device("device-b", "bb");
        let first = sessions
            .issue(&revoked, &request(None), "work", SelectionReason::Named)
            .expect("issue");
        let second = sessions
            .issue(&revoked, &request(None), "work", SelectionReason::Named)
            .expect("issue");
        let kept = sessions
            .issue(
                &same_device_other_token,
                &request(None),
                "work",
                SelectionReason::Named,
            )
            .expect("issue");
        let other = sessions
            .issue(
                &other_device,
                &request(None),
                "work",
                SelectionReason::Named,
            )
            .expect("issue");

        assert_eq!(
            sessions.close_bound_to_token("aa", "device token revoked"),
            2
        );
        for session in [&first, &second] {
            assert!(session.is_closed(), "an in-flight tunnel sees the close");
            assert!(matches!(session.touch(), Err(CaptureSessionError::Expired)));
            assert!(matches!(
                sessions.bind(session.id(), &revoked),
                Err(CaptureSessionError::Expired)
            ));
            assert!(sessions.root().join(session.id()).join(CLOSED_SESSION_FILE).exists());
        }
        assert!(sessions.bind(kept.id(), &same_device_other_token).is_ok());
        assert!(sessions.bind(other.id(), &other_device).is_ok());
        assert_eq!(
            sessions.close_bound_to_token("aa", "again"),
            0,
            "idempotent"
        );
    }

    #[test]
    fn a_closed_session_records_why_and_when_it_was_closed() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions = CaptureSessions::open(state.path(), limits(10, 100, 8)).expect("open");
        let idle = device("device-a", "aa");
        let revoked = device("device-b", "bb");
        let issue = |owner: &AuthenticatedDevice| {
            sessions
                .issue_at(
                    owner,
                    &request(None),
                    "work",
                    SelectionReason::Policy,
                    at(0),
                )
                .expect("issue")
                .id()
                .to_string()
        };
        let expired = issue(&idle);
        let closed_by_token = issue(&revoked);
        let marker = |id: &str| -> serde_json::Value {
            let text = std::fs::read_to_string(sessions.root().join(id).join(CLOSED_SESSION_FILE))
                .expect("close marker");
            serde_json::from_str(&text).expect("close marker JSON")
        };
        let closed_at = |marker: &serde_json::Value| {
            serde_json::from_value::<DateTime<Utc>>(marker["closed_at"].clone()).expect("closed_at")
        };

        assert!(matches!(
            sessions.bind_at(&expired, &idle, at(20)),
            Err(CaptureSessionError::Expired)
        ));
        let before = Utc::now();
        assert_eq!(
            sessions.close_bound_to_token("bb", "device token revoked"),
            1
        );

        let marker_of_expired = marker(&expired);
        assert_eq!(marker_of_expired["close_reason"], "expired");
        assert_eq!(closed_at(&marker_of_expired), at(20));
        let marker_of_revoked = marker(&closed_by_token);
        assert_eq!(marker_of_revoked["close_reason"], "device token revoked");
        assert!(closed_at(&marker_of_revoked) >= before);
        assert_eq!(
            marker_of_revoked["capture_session_id"],
            closed_by_token.as_str()
        );

        // The marker still names its owner after a restart: the owner learns
        // the session is closed, another device learns nothing.
        let reopened = CaptureSessions::open(state.path(), limits(10, 100, 8)).expect("reopen");
        assert!(matches!(
            reopened.bind_at(&closed_by_token, &revoked, at(21)),
            Err(CaptureSessionError::Expired)
        ));
        assert!(matches!(
            reopened.bind_at(&closed_by_token, &idle, at(21)),
            Err(CaptureSessionError::Rejected)
        ));

        // A marker written before closes were recorded (a plain copy of
        // `session.json`) still reads as closed.
        let legacy = issue(&idle);
        let dir = sessions.root().join(&legacy);
        std::fs::rename(dir.join(SESSION_FILE), dir.join(CLOSED_SESSION_FILE)).expect("rename");
        assert!(matches!(
            reopened.bind_at(&legacy, &idle, at(1)),
            Err(CaptureSessionError::Expired)
        ));
    }

    fn limits(idle_secs: u64, max_age_secs: u64, max_per_device: usize) -> CaptureSessionLimits {
        CaptureSessionLimits {
            idle_ttl: Duration::from_secs(idle_secs),
            max_age: Some(Duration::from_secs(max_age_secs)),
            max_per_device,
        }
    }

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_800_000_000 + seconds, 0).expect("timestamp")
    }

    #[test]
    fn sessions_expire_after_idle_ttl_and_max_age() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions = CaptureSessions::open(state.path(), limits(10, 100, 8)).expect("open");
        let owner = device("device-a", "aa");
        let id = sessions
            .issue_at(
                &owner,
                &request(None),
                "work",
                SelectionReason::Policy,
                at(0),
            )
            .expect("issue")
            .id()
            .to_string();

        // Used every 9 s it stays alive past the idle TTL...
        for second in [9, 18, 27, 36, 45, 54, 63, 72, 81, 90, 99] {
            assert!(
                sessions.bind_at(&id, &owner, at(second)).is_ok(),
                "{second}"
            );
        }
        // ...but not past the maximum age, however busy.
        assert!(matches!(
            sessions.bind_at(&id, &owner, at(100)),
            Err(CaptureSessionError::Expired)
        ));
        let dir = sessions.root().join(&id);
        assert!(!dir.join(SESSION_FILE).exists());
        assert!(dir.join(CLOSED_SESSION_FILE).exists());
        // Closed stays closed, also for a restarted proxy; another device
        // still learns nothing.
        assert!(matches!(
            sessions.bind_at(&id, &owner, at(101)),
            Err(CaptureSessionError::Expired)
        ));
        let reopened = CaptureSessions::open(state.path(), limits(10, 100, 8)).expect("reopen");
        assert!(matches!(
            reopened.bind_at(&id, &owner, at(101)),
            Err(CaptureSessionError::Expired)
        ));
        assert!(matches!(
            reopened.bind_at(&id, &device("device-b", "bb"), at(101)),
            Err(CaptureSessionError::Rejected)
        ));

        // Idle expiry: exactly idle_ttl after the last use.
        let idle = sessions
            .issue_at(
                &owner,
                &request(None),
                "work",
                SelectionReason::Policy,
                at(200),
            )
            .expect("issue");
        assert!(idle.touch_at(at(209)).is_ok());
        assert!(matches!(
            idle.touch_at(at(219)),
            Err(CaptureSessionError::Expired)
        ));
        assert!(idle.is_closed());
        // A tunnel holding the session cannot revive it.
        assert!(matches!(
            idle.touch_at(at(220)),
            Err(CaptureSessionError::Expired)
        ));
        assert!(matches!(
            sessions.bind_at(idle.id(), &owner, at(220)),
            Err(CaptureSessionError::Expired)
        ));
        // A foreign device presenting an expired id is told nothing more.
        assert!(matches!(
            sessions.bind_at(idle.id(), &device("device-b", "bb"), at(220)),
            Err(CaptureSessionError::Rejected)
        ));
    }

    /// Operator decision 2026-11-14 (`specs/LLM-Request-Capture.md` §
    /// Capture-session bounds): with the default limits a busy session never
    /// expires for being old. A configured maximum age still ends it, and the
    /// idle TTL ends an unused session either way.
    #[test]
    fn busy_session_outlives_seven_days_without_a_configured_max_age() {
        const DAY: i64 = 24 * 60 * 60;
        let defaults = CaptureSessionLimits::default();
        let seven_days = CaptureSessionLimits {
            max_age: Some(Duration::from_secs(7 * 24 * 60 * 60)),
            ..defaults
        };
        let state = tempfile::tempdir().expect("tempdir");
        let sessions = CaptureSessions::open(state.path(), defaults).expect("open");
        let record = sessions
            .issue_at(
                &device("device-a", "aa"),
                &request(None),
                "work",
                SelectionReason::Policy,
                at(0),
            )
            .expect("issue")
            .record();
        assert_eq!(record.created_at, at(0), "the session was issued at at(0)");
        let now = at(8 * DAY);
        let idle_ttl = i64::try_from(defaults.idle_ttl.as_secs()).expect("idle TTL fits");

        // Vacuity guard: a session unused for longer than the idle TTL is
        // expired under both limits, so a rule that never expires anything
        // fails here.
        let long_unused = at(8 * DAY - idle_ttl - 1);
        assert!(
            is_expired(&record, long_unused, &defaults, now),
            "idle past the TTL, default limits"
        );
        assert!(
            is_expired(&record, long_unused, &seven_days, now),
            "idle past the TTL, seven-day maximum age"
        );

        // Eight days old and used a minute ago: alive by default...
        let busy = at(8 * DAY - 60);
        assert!(
            !is_expired(&record, busy, &defaults, now),
            "a busy eight-day-old session is not expired without a configured maximum age"
        );
        // ...and expired once a seven-day maximum age is configured.
        assert!(
            is_expired(&record, busy, &seven_days, now),
            "a busy eight-day-old session is expired under a seven-day maximum age"
        );
    }

    #[test]
    fn per_device_cap_evicts_least_recently_used_and_spares_other_devices() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions = CaptureSessions::open(state.path(), limits(1000, 10_000, 2)).expect("open");
        let a = device("device-a", "aa");
        let b = device("device-b", "bb");
        let a1 = sessions
            .issue_at(&a, &request(None), "work", SelectionReason::Policy, at(0))
            .expect("a1");
        let a2 = sessions
            .issue_at(&a, &request(None), "work", SelectionReason::Policy, at(1))
            .expect("a2");
        let b1 = sessions
            .issue_at(&b, &request(None), "work", SelectionReason::Policy, at(2))
            .expect("b1");
        // a1 used after a2 was issued: a2 is now A's least recently used.
        assert!(sessions.bind_at(a1.id(), &a, at(3)).is_ok());
        let a3 = sessions
            .issue_at(&a, &request(None), "work", SelectionReason::Policy, at(4))
            .expect("a3");
        assert!(a2.is_closed());
        assert!(matches!(
            sessions.bind_at(a2.id(), &a, at(5)),
            Err(CaptureSessionError::Expired)
        ));
        assert!(sessions.bind_at(a1.id(), &a, at(5)).is_ok());
        assert!(sessions.bind_at(a3.id(), &a, at(5)).is_ok());
        // B was never touched by A's cap.
        assert!(sessions.bind_at(b1.id(), &b, at(5)).is_ok());
        assert_eq!(sessions.lock().len(), 3);

        // Ties on last use fall to the older session.
        let c = device("device-c", "cc");
        let c1 = sessions
            .issue_at(&c, &request(None), "work", SelectionReason::Policy, at(10))
            .expect("c1");
        let c2 = sessions
            .issue_at(&c, &request(None), "work", SelectionReason::Policy, at(10))
            .expect("c2");
        let _c3 = sessions
            .issue_at(&c, &request(None), "work", SelectionReason::Policy, at(10))
            .expect("c3");
        let (smaller, larger) = if c1.id() < c2.id() {
            (&c1, &c2)
        } else {
            (&c2, &c1)
        };
        assert!(smaller.is_closed() && !larger.is_closed());

        // Issuing sweeps every device's expired sessions out of the table.
        let later = at(10 + 1000);
        let _ = sessions
            .issue_at(&a, &request(None), "work", SelectionReason::Policy, later)
            .expect("a4");
        assert_eq!(sessions.lock().len(), 1);
        assert!(b1.is_closed());
    }

    #[test]
    fn reloaded_sessions_count_against_the_cap_and_keep_their_idle_clock() {
        let state = tempfile::tempdir().expect("tempdir");
        let owner = device("device-a", "aa");
        let (first, second) = {
            let sessions =
                CaptureSessions::open(state.path(), limits(1000, 10_000, 1)).expect("open");
            let first = sessions
                .issue_at(
                    &owner,
                    &request(None),
                    "work",
                    SelectionReason::Policy,
                    at(0),
                )
                .expect("first");
            let id = first.id().to_string();
            drop(first);
            // `second` is issued by a fresh table that does not know `first`,
            // so both are open on disk.
            let reopened =
                CaptureSessions::open(state.path(), limits(1000, 10_000, 1)).expect("reopen");
            let second = reopened
                .issue_at(
                    &owner,
                    &request(None),
                    "work",
                    SelectionReason::Policy,
                    at(1),
                )
                .expect("second");
            (id, second.id().to_string())
        };
        // A restarted proxy: reloading `first` evicts nothing yet, then
        // reloading `second` evicts `first` (the cap is 1).
        let restarted =
            CaptureSessions::open(state.path(), limits(1000, 10_000, 1)).expect("restart");
        assert!(restarted.bind_at(&first, &owner, at(2)).is_ok());
        assert!(restarted.bind_at(&second, &owner, at(3)).is_ok());
        assert!(matches!(
            restarted.bind_at(&first, &owner, at(4)),
            Err(CaptureSessionError::Expired)
        ));

        // The idle clock survives a restart: a session last used long ago is
        // expired on reload, not revived.
        let idle_state = tempfile::tempdir().expect("tempdir");
        let id = {
            let sessions =
                CaptureSessions::open(idle_state.path(), limits(10, 10_000, 4)).expect("open");
            sessions
                .issue_at(
                    &owner,
                    &request(None),
                    "work",
                    SelectionReason::Policy,
                    at(0),
                )
                .expect("issue")
                .id()
                .to_string()
        };
        let restarted =
            CaptureSessions::open(idle_state.path(), limits(10, 10_000, 4)).expect("restart");
        assert!(matches!(
            restarted.bind_at(&id, &owner, at(11)),
            Err(CaptureSessionError::Expired)
        ));
    }

    /// Decision Q34: a re-binding survives a restart, the per-AH-session
    /// affinity record follows the latest binding, events are logged, and
    /// the live load counts only recently used sessions of the agent.
    #[test]
    fn bindings_are_durable_and_counted_as_live_load() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("open");
        let owner = device("device-a", "aa");
        let now = Utc::now();
        let first = sessions
            .issue_at(
                &owner,
                &request(None),
                "alpha",
                SelectionReason::Policy,
                now,
            )
            .expect("issue");
        let second = sessions
            .issue_at(
                &owner,
                &request(None),
                "alpha",
                SelectionReason::Policy,
                now,
            )
            .expect("issue");
        let counts = sessions.live_counts(AgentSoftware::Claude, now);
        assert_eq!(counts.get("alpha"), Some(&2));
        assert!(sessions.live_counts(AgentSoftware::Codex, now).is_empty());
        // Idle past the live window: no longer load.
        let later = now + chrono::Duration::minutes(31);
        assert!(sessions.live_counts(AgentSoftware::Claude, later).is_empty());

        second.rebind("beta", SelectionReason::Switched);
        let counts = sessions.live_counts(AgentSoftware::Claude, now);
        assert_eq!(
            (counts.get("alpha"), counts.get("beta")),
            (Some(&1), Some(&1))
        );
        second.record_event(&AccountEventLine {
            at: now,
            event: "account_switched".into(),
            account: "beta".into(),
            from_account: Some("alpha".into()),
            reason: "rate_limit".into(),
            reset_at_ms: None,
            wait_seconds: None,
        });
        let events = std::fs::read_to_string(sessions.root().join(second.id()).join(EVENTS_FILE))
            .expect("events");
        assert!(events.contains("\"account_switched\"") && events.contains("\"beta\""));

        // A restarted proxy reloads the switched binding.
        let reopened =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("reopen");
        let reloaded = reopened.bind(second.id(), &owner).expect("reload");
        assert_eq!(reloaded.binding().account.as_deref(), Some("beta"));
        assert_eq!(reloaded.binding().reason, Some(SelectionReason::Switched));
        assert!(!reloaded.is_named());
        assert_eq!(
            reopened
                .bind(first.id(), &owner)
                .expect("reload")
                .selection()
                .account
                .as_deref(),
            Some("alpha")
        );

        // The affinity record is per agent and AH session id.
        assert_eq!(sessions.affinity(AgentSoftware::Claude, "01J-test"), None);
        sessions.record_affinity(AgentSoftware::Claude, "01J-test", "alpha");
        sessions.record_affinity(AgentSoftware::Claude, "01J-test", "beta");
        assert_eq!(
            reopened.affinity(AgentSoftware::Claude, "01J-test").as_deref(),
            Some("beta")
        );
        assert_eq!(sessions.affinity(AgentSoftware::Codex, "01J-test"), None);
        assert_eq!(
            sessions.affinity(AgentSoftware::Claude, "../01J-test"),
            None
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let affinity_dir = state.path().join(SESSION_AFFINITY_DIR);
            assert_eq!(
                std::fs::metadata(&affinity_dir).expect("stat").permissions().mode() & 0o777,
                0o700
            );
            for entry in std::fs::read_dir(&affinity_dir).expect("list") {
                let entry = entry.expect("entry");
                assert_eq!(
                    entry.metadata().expect("stat").permissions().mode() & 0o777,
                    0o600,
                    "{}",
                    entry.path().display()
                );
            }
        }

        // A policy too large or malformed is refused on the wire.
        let bad = serde_json::json!({
            "ah_session_id": "s", "agent": "claude",
            "llm_policy": {"repositories": [{"id": ""}]}
        });
        assert!(CaptureSessions::parse_request(bad.to_string().as_bytes()).is_err());
        let hint = serde_json::json!({
            "ah_session_id": "s", "agent": "claude", "associated_account": "../x"
        });
        assert!(CaptureSessions::parse_request(hint.to_string().as_bytes()).is_err());
    }

    /// EWS9 (`#mas-admission` § Every binding path): the continuing affinity
    /// that `rank_candidates` honours above the fail-safe cap is decided by
    /// [`CaptureSessions::is_live_on`], so it holds only for a capture session
    /// of the same agent and AH session id that is open, bound to that
    /// account and used within the live window. Anything wider would let an
    /// opening start a new session above the cap as a "continuation".
    #[test]
    fn only_a_session_live_on_its_account_is_a_continuation() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("open");
        let owner = device("device-a", "aa");
        let now = Utc::now();
        // No capture session of the AH session yet: no continuation.
        assert!(!sessions.is_live_on(AgentSoftware::Claude, "01J-test", "alpha", now));
        let session = sessions
            .issue_at(
                &owner,
                &request(None),
                "alpha",
                SelectionReason::Policy,
                now,
            )
            .expect("issue");
        assert!(sessions.is_live_on(AgentSoftware::Claude, "01J-test", "alpha", now));
        // Another account, another AH session id, another agent: none.
        assert!(!sessions.is_live_on(AgentSoftware::Claude, "01J-test", "beta", now));
        assert!(!sessions.is_live_on(AgentSoftware::Claude, "01J-other", "alpha", now));
        assert!(!sessions.is_live_on(AgentSoftware::Codex, "01J-test", "alpha", now));
        // Idle past the live window, as for the live load: no longer live.
        let later = now + chrono::Duration::minutes(31);
        assert!(!sessions.is_live_on(AgentSoftware::Claude, "01J-test", "alpha", later));
        // Switched away: live on its new account only.
        session.rebind("beta", SelectionReason::Switched);
        assert!(!sessions.is_live_on(AgentSoftware::Claude, "01J-test", "alpha", now));
        assert!(sessions.is_live_on(AgentSoftware::Claude, "01J-test", "beta", now));
        // Closed: its slot is free, so a reopening is a new binding.
        session.close("test", now);
        assert!(!sessions.is_live_on(AgentSoftware::Claude, "01J-test", "beta", now));
    }
    // EWS14 (MAS-AREQ10): live load counts a session until 3 hours after its
    // last answered inference request, or for 30 minutes after issue while it
    // has had none; the continuing affinity keeps its 30-minute rule of use.

    /// An issued session of `sessions`, owned by device-a, bound to alpha at
    /// `now`.
    fn issued(sessions: &CaptureSessions, now: DateTime<Utc>) -> Arc<CaptureSession> {
        sessions
            .issue_at(
                &device("device-a", "aa"),
                &request(None),
                "alpha",
                SelectionReason::Policy,
                now,
            )
            .expect("issue")
    }

    fn live_on_alpha(sessions: &CaptureSessions, at: DateTime<Utc>) -> u32 {
        sessions
            .live_counts(AgentSoftware::Claude, at)
            .get("alpha")
            .copied()
            .unwrap_or(0)
    }

    /// EWS14 `test_last_inference_at_moves_only_on_inference` (unit half): a
    /// use of the tunnel, a re-bind and a reload leave `last_inference_at`
    /// where it was; an answered inference request moves it.
    #[test]
    fn test_last_inference_at_moves_only_on_inference() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("open");
        let owner = device("device-a", "aa");
        let now = Utc::now();
        let session = issued(&sessions, now);
        let minutes = |n| now + chrono::Duration::minutes(n);
        assert_eq!(
            session.last_inference_at(),
            None,
            "issued: no inference yet"
        );
        session.touch_at(minutes(1)).expect("touch");
        session.rebind("beta", SelectionReason::Switched);
        let bound = sessions.bind_at(session.id(), &owner, minutes(2)).expect("bind");
        assert_eq!(
            bound.last_inference_at(),
            None,
            "a use, a re-bind and a bind are no inference"
        );
        session.note_inference_at(minutes(3));
        assert_eq!(
            session.last_inference_at(),
            Some(minutes(3)),
            "an inference moves it"
        );
        session.touch_at(minutes(4)).expect("touch");
        session.rebind("alpha", SelectionReason::Switched);
        assert_eq!(
            session.last_inference_at(),
            Some(minutes(3)),
            "and only an inference"
        );
        // Never backwards: a late report of an earlier answer keeps the latest.
        session.note_inference_at(minutes(2));
        assert_eq!(session.last_inference_at(), Some(minutes(3)));
    }

    /// EWS14 `test_live_load_ends_three_hours_after_the_last_inference`.
    #[test]
    fn test_live_load_ends_three_hours_after_the_last_inference() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions = CaptureSessions::open(
            state.path(),
            CaptureSessionLimits {
                idle_ttl: std::time::Duration::from_secs(24 * 3600),
                ..CaptureSessionLimits::default()
            },
        )
        .expect("open");
        let t0 = Utc::now();
        let minutes = |n| t0 + chrono::Duration::minutes(n);
        let seconds = |n| t0 + chrono::Duration::seconds(n);
        let session = issued(&sessions, t0);
        // No inference yet: live for 30 minutes after issue, however used.
        session.touch_at(minutes(29)).expect("touch");
        assert_eq!(
            live_on_alpha(&sessions, seconds(30 * 60 - 1)),
            1,
            "within the grace"
        );
        assert_eq!(
            live_on_alpha(&sessions, minutes(30)),
            0,
            "the grace ends at 30 minutes"
        );
        // An inference at t0 + 10 min: live until 3 hours after it, past the
        // grace and however long the tunnel is quiet.
        session.note_inference_at(minutes(10));
        assert_eq!(
            live_on_alpha(&sessions, minutes(31)),
            1,
            "the grace is not for a session with inference"
        );
        assert_eq!(
            live_on_alpha(&sessions, minutes(10 + 179)),
            1,
            "2 h 59 min after the inference"
        );
        assert_eq!(
            live_on_alpha(&sessions, seconds(10 * 60 + 3 * 3600 - 1)),
            1,
            "one second before 3 hours"
        );
        assert_eq!(
            live_on_alpha(&sessions, minutes(10 + 180)),
            0,
            "3 hours after it: idle"
        );
        // Use without inference does not bring it back.
        session.touch_at(minutes(10 + 181)).expect("touch");
        assert_eq!(
            live_on_alpha(&sessions, minutes(10 + 181)),
            0,
            "a use is no inference"
        );
        // live_reasons, read by the limit-event cause, counts by the same rule.
        assert!(sessions.live_reasons(minutes(10 + 181)).is_empty());
        assert_eq!(sessions.live_reasons(minutes(31)).len(), 1);
    }

    /// EWS14 D4 `test_live_sessions_by_idle_buckets_are_cumulative` (fake
    /// clock): a session 4 minutes, 29 minutes and 2 h 59 min after its last
    /// inference is in the cumulative buckets that hold that age, in none at
    /// 3 hours; each bound is exclusive; sessions of several ages add up
    /// cumulatively; a session live only by the grace is in no bucket.
    #[test]
    fn test_live_sessions_by_idle_buckets_are_cumulative() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions = CaptureSessions::open(
            state.path(),
            CaptureSessionLimits {
                idle_ttl: std::time::Duration::from_secs(24 * 3600),
                ..CaptureSessionLimits::default()
            },
        )
        .expect("open");
        let t0 = Utc::now();
        let minutes = |n| t0 + chrono::Duration::minutes(n);
        let seconds = |n| t0 + chrono::Duration::seconds(n);
        let issue = |device_id: &str, token: &str, at| {
            sessions
                .issue_at(
                    &device(device_id, token),
                    &request(None),
                    "a-1",
                    SelectionReason::Policy,
                    at,
                )
                .expect("issue")
        };
        let idle_on = |at| {
            sessions
                .live_idle_bindings(at)
                .get(&(AgentSoftware::Claude, "a-1".to_string()))
                .copied()
        };
        let session = issue("device-1", "11", t0);
        session.note_inference_at(t0);
        // Vacuity guard: the session is live load at each instant asserted
        // below until 3 hours, so an empty split is a wrong answer.
        assert_eq!(
            sessions.live_counts(AgentSoftware::Claude, minutes(179)).get("a-1"),
            Some(&1)
        );
        for (at, expected, why) in [
            (minutes(4), [1, 1, 1], "4 minutes: every bucket"),
            (
                seconds(5 * 60 - 1),
                [1, 1, 1],
                "one second before 5 minutes",
            ),
            (minutes(5), [0, 1, 1], "at 5 minutes: out of lt_5m"),
            (minutes(29), [0, 1, 1], "29 minutes: lt_30m and lt_3h"),
            (
                seconds(30 * 60 - 1),
                [0, 1, 1],
                "one second before 30 minutes",
            ),
            (minutes(30), [0, 0, 1], "at 30 minutes: out of lt_30m"),
            (minutes(179), [0, 0, 1], "2 h 59 min: lt_3h only"),
            (
                seconds(3 * 3600 - 1),
                [0, 0, 1],
                "one second before 3 hours",
            ),
        ] {
            assert_eq!(idle_on(at), Some(expected), "{why}");
        }
        assert_eq!(idle_on(minutes(180)), None, "at 3 hours: in no bucket");
        assert_eq!(
            sessions.live_counts(AgentSoftware::Claude, minutes(180)).get("a-1"),
            None
        );

        // Three sessions at once, 4 min, 29 min and 2 h 59 min after their
        // inference: the buckets are cumulative, not disjoint.
        let now = minutes(600);
        for (n, age) in [(2, 4), (3, 29), (4, 179)] {
            let session = issue(
                &format!("device-{n}"),
                &format!("{n}{n}"),
                minutes(590 - age),
            );
            session.note_inference_at(now - chrono::Duration::minutes(age));
        }
        // And one live only by the grace: live load, in no bucket.
        issue("device-5", "55", minutes(599));
        assert_eq!(
            sessions.live_counts(AgentSoftware::Claude, now).get("a-1"),
            Some(&4)
        );
        assert_eq!(idle_on(now), Some([1, 2, 3]));
        assert_eq!(
            sessions.live_idle_bindings(now).len(),
            1,
            "only the pair with sessions"
        );
    }

    /// EWS14 D4: whatever a session's inference age (in the future after a
    /// clock step, at a bound, long past, none), the split names only the
    /// three closed buckets, each a subset of the next, and never counts more
    /// sessions than the live load.
    #[test]
    fn the_idle_split_names_only_the_closed_buckets() {
        use super::super::selection::IdleBucket;
        let state = tempfile::tempdir().expect("tempdir");
        let sessions = CaptureSessions::open(
            state.path(),
            CaptureSessionLimits {
                idle_ttl: std::time::Duration::from_secs(48 * 3600),
                ..CaptureSessionLimits::default()
            },
        )
        .expect("open");
        let now = Utc::now();
        let ages_secs: [Option<i64>; 12] = [
            Some(-3600),
            Some(-1),
            Some(0),
            Some(299),
            Some(300),
            Some(1799),
            Some(1800),
            Some(10_799),
            Some(10_800),
            Some(86_400),
            None,
            Some(i64::from(i32::MAX)),
        ];
        for (n, age) in ages_secs.iter().enumerate() {
            let session = sessions
                .issue_at(
                    &device(&format!("device-{n}"), &format!("{n:02}")),
                    &request(None),
                    &format!("a-{n}"),
                    SelectionReason::Policy,
                    now - chrono::Duration::minutes(1),
                )
                .expect("issue");
            if let Some(age) = age {
                session.note_inference_at(now - chrono::Duration::seconds(*age));
            }
        }
        let live = sessions.live_counts(AgentSoftware::Claude, now);
        let split = sessions.live_idle_bindings(now);
        assert!(!split.is_empty(), "vacuity: some session is in a bucket");
        for ((agent, account), counts) in &split {
            assert_eq!(*agent, AgentSoftware::Claude);
            assert!(
                counts[0] <= counts[1] && counts[1] <= counts[2],
                "{account}: {counts:?}"
            );
            assert!(
                counts[2] <= live.get(account).copied().unwrap_or(0),
                "{account}"
            );
        }
        // The in-bucket sessions: future, 0, 299 s in all three; 300 s and
        // 1799 s in two; 1800 s and 10799 s in lt_3h only.
        let total = split.values().fold([0; 3], |sum, counts| {
            [sum[0] + counts[0], sum[1] + counts[1], sum[2] + counts[2]]
        });
        assert_eq!(total, [4, 6, 8]);
        let labels: Vec<&str> = IdleBucket::ALL.iter().map(|bucket| bucket.label()).collect();
        assert_eq!(labels, ["lt_5m", "lt_30m", "lt_3h"]);
    }

    /// EWS14 `test_the_continuing_affinity_rule_is_unchanged`: a reopening
    /// continues a session open and used within 30 minutes, whatever its
    /// inference age; one unused for 30 minutes is no continuation even while
    /// its inference keeps it live load. (Decided by
    /// [`CaptureSessions::is_live_on`], hence here, not in `selection.rs`.)
    #[test]
    fn test_the_continuing_affinity_rule_is_unchanged() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions = CaptureSessions::open(
            state.path(),
            CaptureSessionLimits {
                idle_ttl: std::time::Duration::from_secs(24 * 3600),
                ..CaptureSessionLimits::default()
            },
        )
        .expect("open");
        let t0 = Utc::now();
        let minutes = |n| t0 + chrono::Duration::minutes(n);
        let session = issued(&sessions, t0);
        session.note_inference_at(t0);
        // Inference 0 min ago, used 0 min ago: both.
        assert!(sessions.is_live_on(AgentSoftware::Claude, "01J-test", "alpha", minutes(29)));
        // 31 minutes unused: live load (inference within 3 h), no continuation.
        assert_eq!(live_on_alpha(&sessions, minutes(31)), 1);
        assert!(!sessions.is_live_on(AgentSoftware::Claude, "01J-test", "alpha", minutes(31)));
        // Used at 3 h 30 min without inference: a continuation, not live load.
        session.touch_at(minutes(210)).expect("touch");
        assert_eq!(live_on_alpha(&sessions, minutes(215)), 0);
        assert!(sessions.is_live_on(AgentSoftware::Claude, "01J-test", "alpha", minutes(215)));
        // A session with no inference keeps the same 30-minute rule of use.
        let fresh = issued(&sessions, minutes(300));
        fresh.touch_at(minutes(320)).expect("touch");
        assert!(sessions.is_live_on(AgentSoftware::Claude, "01J-test", "alpha", minutes(349)));
    }

    /// EWS14, manager's decision (B) of 2026-12-05: `last_inference_at` lives
    /// in its own file beside `session.json`, so a `session.json` stays one
    /// that today's record (`deny_unknown_fields`, what an older proxy
    /// reads after a rollback) loads; the file survives a restart; a missing
    /// or corrupt file is "no inference yet", never a lost session.
    #[test]
    fn last_inference_at_is_a_file_beside_the_record_that_a_rollback_ignores() {
        let state = tempfile::tempdir().expect("tempdir");
        let limits = CaptureSessionLimits {
            idle_ttl: std::time::Duration::from_secs(24 * 3600),
            ..CaptureSessionLimits::default()
        };
        let owner = device("device-a", "aa");
        let t0 = Utc::now();
        let minutes = |n| t0 + chrono::Duration::minutes(n);
        let (kept, corrupt, missing) = {
            let sessions = CaptureSessions::open(state.path(), limits).expect("open");
            let ids: Vec<String> = (0..3)
                .map(|_| {
                    let session = issued(&sessions, t0);
                    session.note_inference_at(minutes(10));
                    session.id().to_string()
                })
                .collect();
            (ids[0].clone(), ids[1].clone(), ids[2].clone())
        };
        let dir = |id: &str| state.path().join(CAPTURE_SESSIONS_DIR).join(id);
        for id in [&kept, &corrupt, &missing] {
            let raw = std::fs::read(dir(id).join(SESSION_FILE)).expect("session.json");
            serde_json::from_slice::<CaptureSessionRecord>(&raw)
                .expect("session.json loads as today's record");
            let sidecar = dir(id).join(INFERENCE_FILE);
            assert!(
                sidecar.is_file(),
                "the inference time is persisted beside it"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::metadata(&sidecar).expect("meta").permissions().mode();
                assert_eq!(mode & 0o777, 0o600, "private, like session.json");
            }
        }
        std::fs::write(dir(&corrupt).join(INFERENCE_FILE), b"{not json").expect("corrupt");
        std::fs::remove_file(dir(&missing).join(INFERENCE_FILE)).expect("remove");

        // A restarted proxy reloads all three on their next request.
        let sessions = CaptureSessions::open(state.path(), limits).expect("reopen");
        for id in [&kept, &corrupt, &missing] {
            let session = sessions.bind_at(id, &owner, minutes(20)).expect("reloaded, not dropped");
            assert_eq!(
                session.last_inference_at(),
                (id == &kept).then(|| minutes(10)),
                "the persisted time, or none"
            );
        }
        // Within the grace all three count; past it only the one whose
        // inference time survived (the others count by the grace only).
        assert_eq!(live_on_alpha(&sessions, minutes(29)), 3);
        assert_eq!(live_on_alpha(&sessions, minutes(31)), 1);
        assert_eq!(live_on_alpha(&sessions, minutes(10 + 180)), 0);
    }
}
