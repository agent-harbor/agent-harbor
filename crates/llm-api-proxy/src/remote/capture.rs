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
//! - **It carries the device's account selection** (`agent`, optional
//!   `account`): that is how the proxy knows which of its host's accounts to
//!   inject ([`super::injection`]).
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
//! ```
//!
//! `session.json` holds the device id, the SHA-256 of the token (the form the
//! token file and the server store, never the token), the AHR session id, the
//! agent and the account selection. A request line holds the time, method,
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
//! - **Maximum age.** A session expires `max_age` after it was issued,
//!   however busy it is.
//! - **Per-device cap.** A device holds at most `max_per_device` sessions.
//!   Issuing one more first drops every expired session (of any device), then
//!   evicts the device's **least recently used** sessions (ties: the older,
//!   then the smaller id) until the new one fits. Other devices' sessions are
//!   never evicted for it.
//!
//! An expired or evicted session is **closed**: it leaves the table, its
//! `session.json` is renamed `session.closed.json` (so a restarted proxy does
//! not reload it; the log is kept), and a request already inside a tunnel
//! opened under it is refused before anything is sent upstream. Its owner
//! (same device and token) gets `403` `remote_proxy_capture_session_expired`
//! and opens a new session; anyone else still gets
//! `remote_proxy_capture_session_rejected`, so closing leaks nothing about
//! other devices' ids. Expiry uses the wall clock; after a restart, a reloaded
//! session's last use is the later of its creation and the last write to its
//! `requests.jsonl`. With the table bounded per device, the memory held is at
//! most `max_per_device` sessions per known device, with no background task.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::AgentSoftware;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::auth::AuthenticatedDevice;
use super::injection::AccountSelection;
use crate::mitm::MitmCapture;

/// Path of the capture-session endpoint.
pub const WELL_KNOWN_CAPTURE_SESSIONS: &str = "/.well-known/agent-harbor/capture-sessions";
/// Largest capture-session request body the proxy accepts.
pub const MAX_CAPTURE_SESSION_REQUEST_BYTES: usize = 4096;
/// Directory under the state directory that holds the session logs.
pub const CAPTURE_SESSIONS_DIR: &str = "capture-sessions";
/// Longest accepted `ah_session_id`.
const MAX_AH_SESSION_ID_LEN: usize = 128;
/// The record of an open session.
const SESSION_FILE: &str = "session.json";
/// The record of a closed (expired or evicted) session.
const CLOSED_SESSION_FILE: &str = "session.closed.json";
/// The per-session request log.
const REQUESTS_FILE: &str = "requests.jsonl";

/// Bounds of the capture-session table (see the module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureSessionLimits {
    /// A session unused this long expires.
    pub idle_ttl: Duration,
    /// A session this old expires.
    pub max_age: Duration,
    /// Most sessions one device holds at a time (at least 1).
    pub max_per_device: usize,
}

impl CaptureSessionLimits {
    /// Default idle TTL: a day, longer than an agent session normally idles.
    pub const DEFAULT_IDLE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
    /// Default maximum age: a week.
    pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
    /// Default per-device cap: room for many concurrent agent launches on
    /// one device, with one small entry each.
    pub const DEFAULT_MAX_PER_DEVICE: usize = 64;
}

impl Default for CaptureSessionLimits {
    fn default() -> Self {
        Self {
            idle_ttl: Self::DEFAULT_IDLE_TTL,
            max_age: Self::DEFAULT_MAX_AGE,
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
    /// The proxy-host account to present; omitted selects the host's
    /// default account for the agent.
    #[serde(default)]
    pub account: Option<String>,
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
    /// The selected account, if one was named.
    pub account: Option<String>,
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
    /// The account the session selects (`None`: the host default).
    pub account: Option<String>,
    /// When the session was issued.
    pub created_at: DateTime<Utc>,
    /// For an account whose login this host holds, the login's non-secret
    /// shape, from which the device writes the placeholder login
    /// (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What the device's agent sees). Absent
    /// for every other account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<ah_credentials::held_placeholder::PlaceholderDescriptor>,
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
    /// The session log cannot be written or read.
    #[error("capture-session log is unavailable")]
    Storage(#[source] std::io::Error),
}

impl CaptureSessionError {
    /// The stable, machine-readable code of the error.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "remote_proxy_invalid_capture_session_request",
            Self::Rejected => "remote_proxy_capture_session_rejected",
            Self::Expired => "remote_proxy_capture_session_expired",
            Self::Storage(_) => "remote_proxy_capture_log_unavailable",
        }
    }
}

/// One issued capture session.
#[derive(Debug)]
pub struct CaptureSession {
    record: CaptureSessionRecord,
    selection: AccountSelection,
    dir: PathBuf,
    limits: CaptureSessionLimits,
    /// When the session was last bound or carried a request.
    last_used: Mutex<DateTime<Utc>>,
    /// Set once the session expired or was evicted; never cleared.
    closed: AtomicBool,
    /// Serialises appends from the connections sharing the session.
    append: Mutex<()>,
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
}

impl CaptureSession {
    fn new(
        record: CaptureSessionRecord,
        selection: AccountSelection,
        dir: PathBuf,
        limits: CaptureSessionLimits,
        last_used: DateTime<Utc>,
    ) -> Self {
        Self {
            record,
            selection,
            dir,
            limits,
            last_used: Mutex::new(last_used),
            closed: AtomicBool::new(false),
            append: Mutex::new(()),
        }
    }

    /// The session id.
    pub fn id(&self) -> &str {
        &self.record.capture_session_id
    }

    /// The stored record.
    pub fn record(&self) -> &CaptureSessionRecord {
        &self.record
    }

    /// The account selection the session carries.
    pub fn selection(&self) -> &AccountSelection {
        &self.selection
    }

    fn is_bound_to(&self, device: &AuthenticatedDevice) -> bool {
        record_is_bound_to(&self.record, device)
    }

    fn last_used(&self) -> DateTime<Utc> {
        *self.last_used.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether the session is past its idle TTL or its maximum age at `now`.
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
            self.close("expired");
            return Err(CaptureSessionError::Expired);
        }
        *last_used = now.max(*last_used);
        Ok(())
    }

    /// [`Self::touch_at`] the current time.
    pub fn touch(&self) -> Result<(), CaptureSessionError> {
        self.touch_at(Utc::now())
    }

    /// Close the session: no further request is carried under it, and its
    /// record is renamed so a restarted proxy does not reload it. Idempotent.
    fn close(&self, reason: &'static str) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let renamed = std::fs::rename(
            self.dir.join(SESSION_FILE),
            self.dir.join(CLOSED_SESSION_FILE),
        );
        match renamed {
            Ok(()) => tracing::info!(
                capture_session_id = %self.record.capture_session_id,
                device_id = %self.record.device_id,
                reason,
                "closed capture session"
            ),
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

    /// Append one finished exchange, presented as `account`, to the session
    /// log. A write failure is logged and does not affect the exchange.
    pub fn record_exchange(&self, capture: &MitmCapture, account: &str) {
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
        });
    }

    /// Append `entry` to `requests.jsonl`. A write failure is logged and
    /// does not affect the exchange.
    fn append_entry(&self, entry: &CaptureLogEntry) {
        let result =
            serde_json::to_vec(&entry).map_err(std::io::Error::other).and_then(|mut line| {
                line.push(b'\n');
                let _guard = self.append.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let mut file = open_private(&self.dir.join(REQUESTS_FILE), OpenMode::Append)?;
                file.write_all(&line)
            });
        if let Err(error) = result {
            tracing::warn!(
                capture_session_id = %self.record.capture_session_id,
                %error,
                "cannot append to the capture-session log"
            );
        }
    }
}

fn record_is_bound_to(record: &CaptureSessionRecord, device: &AuthenticatedDevice) -> bool {
    record.device_id == device.identity.device_id && record.token_sha256 == device.token_sha256
}

/// The expiry rule: idle for `idle_ttl`, or `max_age` old.
fn is_expired(
    record: &CaptureSessionRecord,
    last_used: DateTime<Utc>,
    limits: &CaptureSessionLimits,
    now: DateTime<Utc>,
) -> bool {
    now.signed_duration_since(last_used) >= chrono_duration(limits.idle_ttl)
        || now.signed_duration_since(record.created_at) >= chrono_duration(limits.max_age)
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
    limits: CaptureSessionLimits,
    sessions: Mutex<HashMap<String, Arc<CaptureSession>>>,
}

impl CaptureSessions {
    /// Sessions logged under `<state_dir>/capture-sessions`, created `0700`
    /// when missing, bounded by `limits` (a `max_per_device` of 0 counts
    /// as 1).
    pub fn open(state_dir: &Path, limits: CaptureSessionLimits) -> std::io::Result<Self> {
        let root = state_dir.join(CAPTURE_SESSIONS_DIR);
        create_private_dir(&root)?;
        Ok(Self {
            root,
            limits: CaptureSessionLimits {
                max_per_device: limits.max_per_device.max(1),
                ..limits
            },
            sessions: Mutex::new(HashMap::new()),
        })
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
        let ah_session_id = request.ah_session_id.as_str();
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
        if request.agent.parse::<AgentSoftware>().is_err() {
            return Err(CaptureSessionError::InvalidRequest("unknown agent"));
        }
        if let Some(account) = &request.account {
            ah_credentials::validation::validate_account_name(account)
                .map_err(|_| CaptureSessionError::InvalidRequest("invalid account name"))?;
        }
        Ok(request)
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

    /// Issue a session for `device` and write its record.
    pub fn issue(
        &self,
        device: &AuthenticatedDevice,
        request: &CaptureSessionRequest,
    ) -> Result<Arc<CaptureSession>, CaptureSessionError> {
        self.issue_at(device, request, Utc::now())
    }

    /// [`Self::issue`] at `now`: drops expired sessions and makes room under
    /// the device's cap (module documentation, "Bounds") before inserting.
    pub fn issue_at(
        &self,
        device: &AuthenticatedDevice,
        request: &CaptureSessionRequest,
        now: DateTime<Utc>,
    ) -> Result<Arc<CaptureSession>, CaptureSessionError> {
        let selection = Self::selection_of(request)?;
        let id = uuid::Uuid::now_v7().to_string();
        let record = CaptureSessionRecord {
            capture_session_id: id.clone(),
            device_id: device.identity.device_id.clone(),
            token_sha256: device.token_sha256.clone(),
            ah_session_id: request.ah_session_id.clone(),
            // The canonical spelling, so a reload parses it the same way.
            agent: selection.agent.cli_arg().to_string(),
            account: selection.account.clone(),
            created_at: now,
        };
        let dir = self.root.join(&id);
        create_private_dir(&dir).map_err(CaptureSessionError::Storage)?;
        let json = serde_json::to_vec_pretty(&record)
            .map_err(|error| CaptureSessionError::Storage(std::io::Error::other(error)))?;
        open_private(&dir.join(SESSION_FILE), OpenMode::CreateNew)
            .and_then(|mut file| file.write_all(&json).and_then(|()| file.sync_all()))
            .map_err(CaptureSessionError::Storage)?;
        let session = Arc::new(CaptureSession::new(
            record,
            selection,
            dir,
            self.limits,
            now,
        ));
        let mut sessions = self.lock();
        self.sweep_expired(&mut sessions, now);
        self.make_room(&mut sessions, &device.identity.device_id);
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
                let selection = AccountSelection {
                    agent,
                    account: record.account.clone(),
                };
                let session = Arc::new(CaptureSession::new(
                    record,
                    selection,
                    dir,
                    self.limits,
                    last_used,
                ));
                session.touch_at(now)?;
                self.make_room(&mut sessions, &device.identity.device_id);
                sessions.insert(id, session.clone());
                Ok(session)
            }
            StoredSession::Closed(record) if record_is_bound_to(&record, device) => {
                Err(CaptureSessionError::Expired)
            }
            StoredSession::Closed(_) | StoredSession::Missing => Err(CaptureSessionError::Rejected),
        }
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
        let mut sessions = self.lock();
        let mut closed = 0;
        sessions.retain(|_, session| {
            if session.record.token_sha256 == token_sha256 {
                session.close(reason);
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
                session.close("expired");
            }
            !expired
        });
    }

    /// Evict `device_id`'s least recently used sessions until one more fits
    /// under the cap. The caller inserts the new session afterwards.
    fn make_room(&self, sessions: &mut HashMap<String, Arc<CaptureSession>>, device_id: &str) {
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
            victim.close("evicted: per-device capture-session cap");
            sessions.remove(victim.id());
        }
    }

    /// What the state directory holds for `id`.
    fn load(&self, id: &str) -> StoredSession {
        let dir = self.root.join(id);
        let read = |name: &str| -> Option<CaptureSessionRecord> {
            let mut text = String::new();
            let mut file = open_private(&dir.join(name), OpenMode::Read).ok()?;
            std::io::Read::read_to_string(&mut file, &mut text).ok()?;
            let record: CaptureSessionRecord = serde_json::from_str(&text).ok()?;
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

    #[test]
    fn parse_request_validates_fields() {
        for body in [
            r#"{"ah_session_id": "", "agent": "claude"}"#,
            r#"{"ah_session_id": "a/b", "agent": "claude"}"#,
            r#"{"ah_session_id": "s", "agent": "no-such-agent"}"#,
            r#"{"ah_session_id": "s", "agent": "claude", "account": "../x"}"#,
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

    #[test]
    fn sessions_are_bound_to_device_and_token_and_survive_reload() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("open");
        let owner = device("device-a", "aa");
        let session = sessions.issue(&owner, &request(Some("work"))).expect("issue");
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

    #[test]
    fn closing_by_token_closes_only_that_tokens_sessions() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions =
            CaptureSessions::open(state.path(), CaptureSessionLimits::default()).expect("open");
        let revoked = device("device-a", "aa");
        let same_device_other_token = device("device-a", "a2");
        let other_device = device("device-b", "bb");
        let first = sessions.issue(&revoked, &request(None)).expect("issue");
        let second = sessions.issue(&revoked, &request(None)).expect("issue");
        let kept = sessions.issue(&same_device_other_token, &request(None)).expect("issue");
        let other = sessions.issue(&other_device, &request(None)).expect("issue");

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

    fn limits(idle_secs: u64, max_age_secs: u64, max_per_device: usize) -> CaptureSessionLimits {
        CaptureSessionLimits {
            idle_ttl: Duration::from_secs(idle_secs),
            max_age: Duration::from_secs(max_age_secs),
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
            .issue_at(&owner, &request(None), at(0))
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
        let idle = sessions.issue_at(&owner, &request(None), at(200)).expect("issue");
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

    #[test]
    fn per_device_cap_evicts_least_recently_used_and_spares_other_devices() {
        let state = tempfile::tempdir().expect("tempdir");
        let sessions = CaptureSessions::open(state.path(), limits(1000, 10_000, 2)).expect("open");
        let a = device("device-a", "aa");
        let b = device("device-b", "bb");
        let a1 = sessions.issue_at(&a, &request(None), at(0)).expect("a1");
        let a2 = sessions.issue_at(&a, &request(None), at(1)).expect("a2");
        let b1 = sessions.issue_at(&b, &request(None), at(2)).expect("b1");
        // a1 used after a2 was issued: a2 is now A's least recently used.
        assert!(sessions.bind_at(a1.id(), &a, at(3)).is_ok());
        let a3 = sessions.issue_at(&a, &request(None), at(4)).expect("a3");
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
        let c1 = sessions.issue_at(&c, &request(None), at(10)).expect("c1");
        let c2 = sessions.issue_at(&c, &request(None), at(10)).expect("c2");
        let _c3 = sessions.issue_at(&c, &request(None), at(10)).expect("c3");
        let (smaller, larger) = if c1.id() < c2.id() {
            (&c1, &c2)
        } else {
            (&c2, &c1)
        };
        assert!(smaller.is_closed() && !larger.is_closed());

        // Issuing sweeps every device's expired sessions out of the table.
        let later = at(10 + 1000);
        let _ = sessions.issue_at(&a, &request(None), later).expect("a4");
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
            let first = sessions.issue_at(&owner, &request(None), at(0)).expect("first");
            let id = first.id().to_string();
            drop(first);
            // `second` is issued by a fresh table that does not know `first`,
            // so both are open on disk.
            let reopened =
                CaptureSessions::open(state.path(), limits(1000, 10_000, 1)).expect("reopen");
            let second = reopened.issue_at(&owner, &request(None), at(1)).expect("second");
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
                .issue_at(&owner, &request(None), at(0))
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
}
