// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device relay's tunnel log (`specs/Remote-LLM-Proxy-Launch.md`
//! § The relay's tunnel log; decision Q104).
//!
//! The relay answers an agent's `CONNECT` itself whenever it cannot open the
//! tunnel: a target it cannot dial from the device (`remote_relay_tunnel_failed`,
//! which is every non-provider host under the default Linux sandbox, whose
//! egress admits only the proxy), a remote proxy it cannot reach, or a refusal
//! it relays from the proxy. Before Q104 none of these left a trace the
//! operator could find: the relay's log went to its stderr, which in an
//! interactive session is the agent's terminal, redrawn over by the agent's
//! own screen, and most of the refusals were not logged at all. Claude Code
//! reports every one of them only as `ERR_PROXY_TUNNEL` ("the proxy refused
//! the tunnel"), naming neither the host nor the hop.
//!
//! So every request the relay answers is recorded, once, on the hop that
//! answers it:
//!
//! - as a `tracing` event (`warn` for a refusal, `debug` for an opened
//!   tunnel) with the method, the target, the route and the reason code;
//! - as one JSON line in [`TUNNEL_LOG_FILE_NAME`] in the launch's directory,
//!   when the relay was given one ([`TunnelLog::open_file`]), refusals and
//!   opened tunnels alike, so the log also says which hosts an agent
//!   reached and how;
//! - in a per-session tally that the relay prints as one line on its stderr
//!   once the agent has exited ([`TunnelLog::summary_line`]), when the
//!   terminal is the operator's again.
//!
//! Nothing recorded is secret: a `CONNECT` target is a host and a port, a
//! non-`CONNECT` request by its scheme and authority only (no user information,
//! path or query), and a refusal relayed from the remote proxy is recorded
//! by its status and JSON error code (the proxy never echoes the device
//! token). The relay sees no path inside a tunnel; the remote proxy logs the
//! paths it refuses ([`super::path_policy::PATH_REFUSED`]).

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// The tunnel log's file name in the launch's directory.
pub const TUNNEL_LOG_FILE_NAME: &str = "relay-tunnels.jsonl";

/// The most distinct refusals the end-of-session line names; the rest are
/// counted.
const SUMMARY_NAMED_REFUSALS: usize = 8;

/// The size past which the file no longer records opened tunnels, only
/// refusals. A long session opens a tunnel per connection, so without a
/// bound the file would grow for as long as the agent runs.
pub const TUNNEL_LOG_SOFT_LIMIT_BYTES: u64 = 4 * 1024 * 1024;

/// The size past which the file records nothing more, after one line saying
/// so (`"outcome": "log_full"`). The `tracing` log and the end-of-session
/// tally still see every request.
pub const TUNNEL_LOG_HARD_LIMIT_BYTES: u64 = 8 * 1024 * 1024;

/// The most distinct `(host, code)` pairs the tally keeps; further refusals
/// are counted under one [`OTHER_REFUSALS`] entry, so an agent that asks for
/// many hosts cannot grow the relay's memory without bound.
const MAX_TALLIED_REFUSALS: usize = 256;

/// The tally entry of refusals past [`MAX_TALLIED_REFUSALS`].
const OTHER_REFUSALS: (&str, &str) = ("other hosts", "various");

/// The longest field (target, host, code, detail) the log records.
const MAX_FIELD_CHARS: usize = 256;

/// `text` as the log records it: at most [`MAX_FIELD_CHARS`] characters, every
/// control or non-ASCII character replaced by `?`. The fields come from the
/// agent's request (its target) or from the remote proxy (its error code), and
/// both the `tracing` log and the end-of-session line are written to a
/// terminal, where an escape sequence would be interpreted.
fn loggable(text: &str) -> String {
    text.chars()
        .take(MAX_FIELD_CHARS)
        .map(|ch| {
            if ch.is_ascii_graphic() || ch == ' ' {
                ch
            } else {
                '?'
            }
        })
        .collect()
}

/// The part of a request target the log records: no user information, path,
/// query or fragment. A `CONNECT` target (`host:port`) is kept whole; an
/// absolute-form target (`http://user:secret@host/path?q`) is reduced to its
/// scheme and authority without the user information (`http://host`); an
/// origin-form target (`/path`) to `/`. Only the host and the port say which
/// tunnel was refused, and the rest of a target can carry a credential.
fn loggable_target(method: &str, target: &str) -> String {
    let target = target.split(['?', '#']).next().unwrap_or_default();
    let without_userinfo = |authority: &str| -> String {
        authority.rsplit_once('@').map_or(authority, |(_, host)| host).to_string()
    };
    let reduced = if method.eq_ignore_ascii_case("CONNECT") {
        without_userinfo(target)
    } else if let Some((scheme, rest)) = target.split_once("://") {
        let authority = rest.split('/').next().unwrap_or_default();
        format!("{scheme}://{}", without_userinfo(authority))
    } else if target.starts_with('/') {
        "/".to_string()
    } else {
        without_userinfo(target.split('/').next().unwrap_or_default())
    };
    loggable(&reduced)
}

/// The tunnel log's file and how much of it is written
/// ([`TUNNEL_LOG_SOFT_LIMIT_BYTES`], [`TUNNEL_LOG_HARD_LIMIT_BYTES`]).
struct LogFile {
    file: std::fs::File,
    written: u64,
    full: bool,
}

/// Where the relay sent, or would have sent, a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TunnelRoute {
    /// To the remote LLM proxy (a provider host).
    RemoteProxy,
    /// From this device directly (any other host, decision Q8).
    Device,
    /// Nowhere: refused before a route was chosen (not `CONNECT`, a
    /// malformed target, a guest without its key).
    None,
}

impl TunnelRoute {
    /// The log spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RemoteProxy => "remote_proxy",
            Self::Device => "device",
            Self::None => "none",
        }
    }
}

/// One request the relay answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelEvent {
    /// The request's method (`CONNECT` for every tunnel).
    pub method: String,
    /// Its target: `host:port` for `CONNECT`, otherwise the request target
    /// reduced to its scheme and authority ([`loggable_target`]).
    pub target: String,
    /// The target's host, when the target names one.
    pub host: Option<String>,
    /// The route.
    pub route: TunnelRoute,
    /// The status the agent was answered (`200` for an opened tunnel).
    pub status: u16,
    /// The refusal's error code (the relay's own, or the remote proxy's).
    pub code: Option<String>,
    /// What went wrong, in more detail than the code (a dial error), never a
    /// secret.
    pub detail: Option<String>,
    /// The refusal's cause in a few words: the step that failed and the OS
    /// error class (`No route to host (EHOSTUNREACH)`), without addresses
    /// (decision Q115). The detail can be cut at [`MAX_FIELD_CHARS`] before
    /// its last failure; the cause cannot. It is what the end-of-session
    /// line counts refusals by, beside the host and the code.
    pub cause: Option<String>,
}

impl TunnelEvent {
    /// An event for `method` to `target` (only the target's host and port
    /// are kept, [`loggable_target`]).
    pub fn new(method: &str, target: &str, route: TunnelRoute, status: u16) -> Self {
        Self {
            method: loggable(&method.to_ascii_uppercase()),
            target: loggable_target(method, target),
            host: None,
            route,
            status,
            code: None,
            detail: None,
            cause: None,
        }
    }

    /// This event with a cause ([`TunnelEvent::cause`]).
    pub fn cause(mut self, cause: impl Into<String>) -> Self {
        self.cause = Some(loggable(&cause.into()));
        self
    }

    /// This event with the target's host.
    pub fn host(mut self, host: &str) -> Self {
        self.host = Some(loggable(host));
        self
    }

    /// This event with the refusal's code.
    pub fn code(mut self, code: &str) -> Self {
        self.code = Some(loggable(code));
        self
    }

    /// This event with a detail.
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(loggable(&detail.into()));
        self
    }

    /// Whether the agent was refused (anything but an opened tunnel).
    pub fn refused(&self) -> bool {
        self.status != 200
    }

    /// The JSON line of this event.
    pub fn json_line(&self) -> String {
        serde_json::json!({
            "time": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "method": self.method,
            "target": self.target,
            "host": self.host,
            "route": self.route.as_str(),
            "outcome": if self.refused() { "refused" } else { "tunnelled" },
            "status": self.status,
            "code": self.code,
            "cause": self.cause,
            "detail": self.detail,
        })
        .to_string()
    }
}

/// One capture-session re-registration of the relay (LRC-AREQ5 of
/// `specs/LLM-Request-Capture.md`): the remote proxy refused a tunnel
/// because it closed (or does not know) the session the relay presented,
/// and the relay asked it for a new one. Capture session ids are not
/// credentials (the proxy binds each to the device and its token), so the
/// line names them, which correlates it with the proxy's own log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureSessionReopen {
    /// The remote proxy's `host:port`, the request's target.
    pub target: String,
    /// When the relay sent the request. The line's own `time` is when the
    /// answer came back; the relay's back-off (decision Q118) counts from
    /// this instant, so the spacing of `sent` is the spacing the relay
    /// keeps, whatever the proxy's answer took.
    pub sent: chrono::DateTime<chrono::Utc>,
    /// The proxy's answer to the capture-session request (`201` when a
    /// session was opened); `0` when it gave none.
    pub status: u16,
    /// The refusal code that triggered the request.
    pub trigger_code: String,
    /// The session the proxy closed.
    pub previous_capture_session_id: String,
    /// The new session, when one was opened.
    pub capture_session_id: Option<String>,
    /// The account the new session is bound to.
    pub account: Option<String>,
    /// Why the proxy bound it to that account.
    pub selection_reason: Option<String>,
    /// What went wrong, when no session was opened. Never a secret.
    pub detail: Option<String>,
}

impl CaptureSessionReopen {
    /// Whether a new session was opened.
    pub fn reopened(&self) -> bool {
        self.capture_session_id.is_some()
    }

    /// The JSON line of this record.
    pub fn json_line(&self) -> String {
        let field = |value: &Option<String>| value.as_deref().map(loggable);
        serde_json::json!({
            "time": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "method": "POST",
            "target": loggable(&self.target),
            "sent": self.sent.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "route": TunnelRoute::RemoteProxy.as_str(),
            "outcome": if self.reopened() {
                "capture_session_reopened"
            } else {
                "capture_session_reopen_failed"
            },
            "status": self.status,
            "code": loggable(&self.trigger_code),
            "previous_capture_session_id": loggable(&self.previous_capture_session_id),
            "capture_session_id": field(&self.capture_session_id),
            "account": field(&self.account),
            "selection_reason": field(&self.selection_reason),
            "detail": field(&self.detail),
        })
        .to_string()
    }
}

/// The relay's tunnel log: `tracing`, the optional file, and the tally of
/// refusals (module documentation).
#[derive(Default)]
pub struct TunnelLog {
    file: OnceLock<(PathBuf, Mutex<LogFile>)>,
    /// Refusals by `(host or target, code, cause)`.
    refusals: Mutex<BTreeMap<RefusalKey, usize>>,
    /// The records not yet handed to the session's recorder
    /// ([`TunnelLog::drain_reported`]).
    reported: Mutex<ReportedTunnels>,
}

/// The most opened tunnels reported to the recorder; past it only refusals
/// are, as the file keeps only refusals past its soft limit. A long session
/// opens a tunnel per connection.
pub const MAX_REPORTED_OPENED_TUNNELS: u64 = 2_000;

/// The most records reported to the recorder over a session; past it none
/// are (the file and the end-of-session tally still see every request).
pub const MAX_REPORTED_TUNNELS: u64 = 10_000;

/// The tunnel records awaiting the recorder, and the bounds' counters.
#[derive(Default)]
struct ReportedTunnels {
    /// The last record's number (1-based, in the order recorded).
    seq: u64,
    /// Opened tunnels reported so far.
    opened: u64,
    /// Records awaiting [`TunnelLog::drain_reported`].
    pending: Vec<ah_rest_api_contract::llm_traffic_sources::RelayTunnelRecord>,
}

/// What the tally counts refusals by: the host (or target), the code and the
/// cause (empty when the event has none).
type RefusalKey = (String, String, String);

/// One entry of the tally ([`TunnelLog::refusals`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusalCount {
    /// The host, or the target when the request named no host.
    pub host: String,
    /// The refusal's code.
    pub code: String,
    /// Its cause, when it had one ([`TunnelEvent::cause`]).
    pub cause: Option<String>,
    /// How many refusals.
    pub count: usize,
}

impl std::fmt::Debug for TunnelLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TunnelLog").field("path", &self.path()).finish_non_exhaustive()
    }
}

impl TunnelLog {
    /// Also write every event to `path`, appended to. A log can have one
    /// file; a second call fails.
    ///
    /// On Unix the file is opened without following a symbolic link
    /// (`O_NOFOLLOW`), must be a regular file of this user with one link, and
    /// is made owner-only (`0600`); its directory must be this user's and is
    /// made owner-only (`0700`) too, since the launch's directory defaults to
    /// one under the shared temporary directory.
    pub fn open_file(&self, path: &Path) -> std::io::Result<()> {
        let file = open_private_append(path)?;
        let written = file.metadata()?.len();
        let state = LogFile {
            file,
            written,
            full: written >= TUNNEL_LOG_HARD_LIMIT_BYTES,
        };
        self.file.set((path.to_path_buf(), Mutex::new(state))).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "the relay's tunnel log already has a file",
            )
        })
    }

    /// The file events are written to, if any.
    pub fn path(&self) -> Option<&Path> {
        self.file.get().map(|(path, _)| path.as_path())
    }

    /// The records logged since the last call, for the session's recorder
    /// (`specs/LLM-Traffic-Sources.md` § "Relay tunnel records"), numbered
    /// in the order they were recorded.
    pub fn drain_reported(
        &self,
    ) -> Vec<ah_rest_api_contract::llm_traffic_sources::RelayTunnelRecord> {
        let mut reported = self.reported.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut reported.pending)
    }

    /// Keep `event` for the recorder, within the bounds
    /// ([`MAX_REPORTED_OPENED_TUNNELS`], [`MAX_REPORTED_TUNNELS`]).
    fn keep_for_report(&self, event: &TunnelEvent) {
        let mut reported = self.reported.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if reported.seq >= MAX_REPORTED_TUNNELS
            || (!event.refused() && reported.opened >= MAX_REPORTED_OPENED_TUNNELS)
        {
            return;
        }
        reported.seq += 1;
        if !event.refused() {
            reported.opened += 1;
        }
        let seq = reported.seq;
        reported.pending.push(
            ah_rest_api_contract::llm_traffic_sources::RelayTunnelRecord {
                seq,
                time: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                method: event.method.clone(),
                target: event.target.clone(),
                host: event.host.clone(),
                route: event.route.as_str().to_string(),
                outcome: if event.refused() {
                    "refused"
                } else {
                    "tunnelled"
                }
                .to_string(),
                status: event.status,
                code: event.code.clone(),
                cause: event.cause.clone(),
                detail: event.detail.clone(),
            },
        );
    }

    /// Record `event` (module documentation). A failed file write is logged
    /// and does not fail the request.
    pub fn record(&self, event: &TunnelEvent) {
        self.keep_for_report(event);
        let host = event.host.as_deref().unwrap_or("");
        let code = event.code.as_deref().unwrap_or("");
        let detail = event.detail.as_deref().unwrap_or("");
        if event.refused() {
            tracing::warn!(
                method = %event.method,
                target = %event.target,
                host = %host,
                route = event.route.as_str(),
                status = event.status,
                code = %code,
                cause = %event.cause.as_deref().unwrap_or(""),
                detail = %detail,
                "device relay: refused a request"
            );
            let key = (
                event.host.clone().unwrap_or_else(|| event.target.clone()),
                event.code.clone().unwrap_or_else(|| format!("status {}", event.status)),
                event.cause.clone().unwrap_or_default(),
            );
            let mut refusals =
                self.refusals.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let key = if refusals.contains_key(&key) || refusals.len() < MAX_TALLIED_REFUSALS {
                key
            } else {
                (
                    OTHER_REFUSALS.0.to_string(),
                    OTHER_REFUSALS.1.to_string(),
                    String::new(),
                )
            };
            *refusals.entry(key).or_default() += 1;
        } else {
            tracing::debug!(
                method = %event.method,
                target = %event.target,
                route = event.route.as_str(),
                "device relay: tunnel opened"
            );
        }
        self.write_line(event.refused(), || event.json_line());
    }

    /// Record a capture-session re-registration (LRC-AREQ5 of
    /// `specs/LLM-Request-Capture.md`): a `tracing` event and one line of the
    /// file, kept past the soft limit as a refusal is. It is not a request
    /// the agent made, so it is neither tallied nor reported to the recorder.
    pub fn record_reopen(&self, reopen: &CaptureSessionReopen) {
        // Every field but the status came from the proxy: made safe for a
        // terminal, as the JSON line's are.
        let field = |value: &Option<String>| loggable(value.as_deref().unwrap_or(""));
        if reopen.reopened() {
            tracing::info!(
                previous = %loggable(&reopen.previous_capture_session_id),
                capture_session_id = %field(&reopen.capture_session_id),
                trigger = %loggable(&reopen.trigger_code),
                account = %field(&reopen.account),
                "device relay: the remote proxy closed the capture session; opened a new one"
            );
        } else {
            tracing::warn!(
                previous = %loggable(&reopen.previous_capture_session_id),
                trigger = %loggable(&reopen.trigger_code),
                status = reopen.status,
                detail = %field(&reopen.detail),
                "device relay: the remote proxy closed the capture session; could not open a \
                 new one"
            );
        }
        self.write_line(true, || reopen.json_line());
    }

    /// Append `line()` to the file, within its bounds. `kept` lines (refusals)
    /// are written past the soft limit.
    fn write_line(&self, kept: bool, line: impl FnOnce() -> String) {
        if let Some((path, file)) = self.file.get() {
            let mut state = file.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            // The bounds (`TUNNEL_LOG_SOFT_LIMIT_BYTES`,
            // `TUNNEL_LOG_HARD_LIMIT_BYTES`): opened tunnels stop first,
            // refusals last, and the file says that it stopped.
            let line = if state.full || (!kept && state.written >= TUNNEL_LOG_SOFT_LIMIT_BYTES) {
                None
            } else if state.written >= TUNNEL_LOG_HARD_LIMIT_BYTES {
                state.full = true;
                Some(
                    serde_json::json!({
                        "time": chrono::Utc::now()
                            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                        "outcome": "log_full",
                        "detail": format!(
                            "the tunnel log reached {TUNNEL_LOG_HARD_LIMIT_BYTES} bytes and \
                             records nothing more; the relay's tracing log and its \
                             end-of-session line still count every refusal"
                        ),
                    })
                    .to_string(),
                )
            } else {
                Some(line())
            };
            if let Some(line) = line {
                match writeln!(state.file, "{line}") {
                    Ok(()) => state.written += line.len() as u64 + 1,
                    Err(error) => {
                        tracing::warn!(path = %path.display(), %error, "device relay: cannot write the tunnel log");
                    }
                }
            }
        }
    }

    /// The refusals recorded so far, most frequent first: hosts by their
    /// total, and within a host its `(code, cause)` pairs by their count
    /// (ties by name, so the order is stable).
    pub fn refusals(&self) -> Vec<RefusalCount> {
        let tally = self.refusals.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut host_totals: BTreeMap<&str, usize> = BTreeMap::new();
        for ((host, _, _), count) in tally.iter() {
            *host_totals.entry(host.as_str()).or_default() += count;
        }
        let mut entries: Vec<(&RefusalKey, usize)> =
            tally.iter().map(|(key, count)| (key, *count)).collect();
        entries.sort_by(|(a, a_count), (b, b_count)| {
            host_totals[b.0.as_str()]
                .cmp(&host_totals[a.0.as_str()])
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| b_count.cmp(a_count))
                .then_with(|| a.cmp(b))
        });
        entries
            .into_iter()
            .map(|((host, code, cause), count)| RefusalCount {
                host: host.clone(),
                code: code.clone(),
                cause: (!cause.is_empty()).then(|| cause.clone()),
                count,
            })
            .collect()
    }

    /// The line the relay prints once the agent has exited, when it refused
    /// anything: how many requests, which hosts and why, and where the log
    /// is. `None` when nothing was refused.
    ///
    /// Each host is named once, followed by its refusals counted by code and
    /// cause, most frequent first (decision Q115), for example
    /// `api.anthropic.com: 254 remote_relay_proxy_unreachable (No route to
    /// host (EHOSTUNREACH)), 1 remote_relay_proxy_lookup_failed (…)`. Before
    /// Q115 the entries were in the order of their codes' names, so a single
    /// lookup failure was named before 254 unreachable dials and read as the
    /// cause of all of them.
    pub fn summary_line(&self) -> Option<String> {
        let refusals = self.refusals();
        if refusals.is_empty() {
            return None;
        }
        let total: usize = refusals.iter().map(|refusal| refusal.count).sum();
        let named_count = refusals.len().min(SUMMARY_NAMED_REFUSALS);
        let mut hosts: Vec<(String, Vec<String>)> = Vec::new();
        for refusal in &refusals[..named_count] {
            let entry = match &refusal.cause {
                Some(cause) => format!("{} {} ({cause})", refusal.count, refusal.code),
                None => format!("{} {}", refusal.count, refusal.code),
            };
            match hosts.last_mut() {
                Some((host, entries)) if *host == refusal.host => entries.push(entry),
                _ => hosts.push((refusal.host.clone(), vec![entry])),
            }
        }
        let mut named: Vec<String> = hosts
            .into_iter()
            .map(|(host, entries)| format!("{host}: {}", entries.join(", ")))
            .collect();
        if refusals.len() > SUMMARY_NAMED_REFUSALS {
            named.push(format!(
                "and {} more",
                refusals.len() - SUMMARY_NAMED_REFUSALS
            ));
        }
        let mut line = format!(
            "[llm-api-proxy] device relay: refused {total} request(s) the agent made: {}",
            named.join("; ")
        );
        if let Some(path) = self.path() {
            line.push_str(&format!("; every tunnel is logged in {}", path.display()));
        }
        Some(line)
    }
}

/// Open `path` for appending as the tunnel log ([`TunnelLog::open_file`]).
#[cfg(unix)]
fn open_private_append(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
    let refuse = |why: &str| {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("the tunnel log {} {why}", path.display()),
        )
    };
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        let meta = std::fs::symlink_metadata(dir)?;
        if !meta.is_dir() || meta.uid() != uid {
            return Err(refuse("is not in a directory of this user"));
        }
        if meta.mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != uid || meta.nlink() != 1 {
        return Err(refuse("is not a regular file of this user with one link"));
    }
    if meta.mode() & 0o777 != 0o600 {
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

/// Open `path` for appending as the tunnel log ([`TunnelLog::open_file`]).
#[cfg(not(unix))]
fn open_private_append(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().create(true).append(true).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `specs/LLM-Traffic-Sources.md` § "Relay tunnel records": every record
    /// is kept for the recorder, numbered in order, and drained once; past
    /// [`MAX_REPORTED_OPENED_TUNNELS`] only refusals are, and past
    /// [`MAX_REPORTED_TUNNELS`] nothing is, while the tally still counts.
    #[test]
    fn tunnel_records_are_kept_for_the_recorder_within_bounds() {
        let log = TunnelLog::default();
        let opened =
            TunnelEvent::new("CONNECT", "a.test:443", TunnelRoute::RemoteProxy, 200).host("a.test");
        let refused = TunnelEvent::new("CONNECT", "b.test:443", TunnelRoute::Device, 502)
            .host("b.test")
            .code("remote_relay_tunnel_failed")
            .cause("No route to host (EHOSTUNREACH)");
        log.record(&opened);
        log.record(&refused);
        let drained = log.drain_reported();
        assert_eq!(
            drained.iter().map(|record| record.seq).collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(drained[0].outcome, "tunnelled");
        assert_eq!(drained[0].route, "remote_proxy");
        assert_eq!(drained[1].outcome, "refused");
        assert_eq!(
            drained[1].code.as_deref(),
            Some("remote_relay_tunnel_failed")
        );
        assert_eq!(
            drained[1].cause.as_deref(),
            Some("No route to host (EHOSTUNREACH)")
        );
        assert!(log.drain_reported().is_empty(), "drained once");

        // Past the opened bound only refusals are kept, still numbered on.
        for _ in 0..MAX_REPORTED_OPENED_TUNNELS {
            log.record(&opened);
        }
        let _ = log.drain_reported();
        log.record(&opened);
        log.record(&refused);
        let past = log.drain_reported();
        assert_eq!(past.len(), 1, "an opened tunnel past the bound is not kept");
        assert_eq!(past[0].outcome, "refused");
        // Numbers count kept records only: the first opened tunnel plus
        // the 1,999 the loop could still add make 2,000 opened, then the
        // first refusal, so this refusal is the 2,002nd.
        assert_eq!(past[0].seq, MAX_REPORTED_OPENED_TUNNELS + 2);

        // Past the total bound nothing is; the tally still counts.
        for _ in 0..MAX_REPORTED_TUNNELS {
            log.record(&refused);
        }
        let _ = log.drain_reported();
        log.record(&refused);
        assert!(log.drain_reported().is_empty());
        assert!(log.summary_line().is_some_and(|line| line.contains("b.test")));
    }

    /// Nothing of a target but its host and port is recorded: no user
    /// information, path, query or fragment, and no control character
    /// reaches a terminal through the summary line.
    #[test]
    fn targets_keep_only_their_host_and_port() {
        for (method, target, expected) in [
            ("CONNECT", "api.anthropic.com:443", "api.anthropic.com:443"),
            ("CONNECT", "user:secret@127.0.0.1:443", "127.0.0.1:443"),
            (
                "GET",
                "http://user:secret@[::1]:8080/p/tok?key=v#f",
                "http://[::1]:8080",
            ),
            ("POST", "/v1/messages?beta=true", "/"),
            ("CONNECT", "evil\u{1b}[2J.test:443", "evil?[2J.test:443"),
        ] {
            let event = TunnelEvent::new(method, target, TunnelRoute::None, 400);
            assert_eq!(event.target, expected, "{target}");
            let line = event.json_line();
            assert!(!line.contains("secret") && !line.contains("tok") && !line.contains("key="));
        }
        let event = TunnelEvent::new("CONNECT", "x.test:443", TunnelRoute::Device, 502)
            .host("x.test")
            .code("bad\u{7}code")
            .detail("line\nbreak");
        assert_eq!(event.code.as_deref(), Some("bad?code"));
        assert_eq!(event.detail.as_deref(), Some("line?break"));
        let long = "a".repeat(10_000);
        assert_eq!(
            TunnelEvent::new("CONNECT", &long, TunnelRoute::None, 400).target.len(),
            MAX_FIELD_CHARS
        );
    }

    /// The file is bounded: past the soft limit only refusals are written,
    /// and past the hard limit one `log_full` line and nothing more; the
    /// tally keeps counting, with a bounded number of entries.
    #[test]
    fn the_file_and_the_tally_are_bounded() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join(TUNNEL_LOG_FILE_NAME);
        // Start the file just under the soft limit.
        std::fs::write(&path, vec![b'\n'; TUNNEL_LOG_SOFT_LIMIT_BYTES as usize - 1])
            .expect("prefill");
        let log = TunnelLog::default();
        log.open_file(&path).expect("open");
        let opened = TunnelEvent::new("CONNECT", "a.test:443", TunnelRoute::Device, 200);
        let refused = TunnelEvent::new("CONNECT", "b.test:443", TunnelRoute::Device, 502)
            .host("b.test")
            .code("remote_relay_tunnel_failed");
        log.record(&opened); // written: the file was under the soft limit
        let after_first = std::fs::metadata(&path).expect("meta").len();
        log.record(&opened); // dropped: past the soft limit
        assert_eq!(std::fs::metadata(&path).expect("meta").len(), after_first);
        log.record(&refused); // still written
        assert!(std::fs::metadata(&path).expect("meta").len() > after_first);
        // Past the hard limit: one log_full line, then nothing.
        let padding = TunnelEvent::new("CONNECT", &"p".repeat(200), TunnelRoute::Device, 502);
        while std::fs::metadata(&path).expect("meta").len() < TUNNEL_LOG_HARD_LIMIT_BYTES {
            log.record(&padding);
        }
        log.record(&refused);
        let full = std::fs::metadata(&path).expect("meta").len();
        log.record(&refused);
        log.record(&opened);
        assert_eq!(std::fs::metadata(&path).expect("meta").len(), full);
        assert!(full < TUNNEL_LOG_HARD_LIMIT_BYTES + 1024, "{full}");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.trim_end().ends_with('}'));
        let last: serde_json::Value =
            serde_json::from_str(text.lines().last().expect("a line")).expect("json");
        assert_eq!(last["outcome"], "log_full");

        let log = TunnelLog::default();
        for index in 0..(MAX_TALLIED_REFUSALS + 50) {
            log.record(
                &TunnelEvent::new("CONNECT", "h.test:443", TunnelRoute::Device, 502)
                    .host(&format!("h{index}.test"))
                    .code("remote_relay_tunnel_failed"),
            );
        }
        let refusals = log.refusals();
        assert_eq!(refusals.len(), MAX_TALLIED_REFUSALS + 1);
        assert!(refusals.contains(&RefusalCount {
            host: OTHER_REFUSALS.0.to_string(),
            code: OTHER_REFUSALS.1.to_string(),
            cause: None,
            count: 50
        }));
    }

    /// The file is not opened through a symbolic link, is made owner-only in
    /// an owner-only directory, and a file of more than one link is refused.
    #[cfg(unix)]
    #[test]
    fn the_file_is_private_and_never_a_link() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("dir");
        let out = dir.path().join("out");
        std::fs::create_dir(&out).expect("out");
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let victim = dir.path().join("victim");
        std::fs::write(&victim, b"untouched").expect("victim");
        let path = out.join(TUNNEL_LOG_FILE_NAME);
        std::os::unix::fs::symlink(&victim, &path).expect("symlink");
        assert!(
            TunnelLog::default().open_file(&path).is_err(),
            "a link is not followed"
        );
        std::fs::remove_file(&path).expect("unlink");
        std::fs::hard_link(&victim, &path).expect("hard link");
        assert!(
            TunnelLog::default().open_file(&path).is_err(),
            "a second link is refused"
        );
        assert_eq!(std::fs::read(&victim).expect("victim"), b"untouched");
        std::fs::remove_file(&path).expect("unlink");
        std::fs::write(&path, b"").expect("precreate");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        TunnelLog::default().open_file(&path).expect("open");
        let mode =
            |path: &Path| std::fs::metadata(path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&out), 0o700);
    }

    #[test]
    fn events_drop_the_query_and_say_whether_they_refused() {
        let event = TunnelEvent::new(
            "get",
            "http://example.test/a?token=x#f",
            TunnelRoute::None,
            405,
        )
        .code("remote_relay_connect_only");
        assert_eq!(event.method, "GET");
        assert_eq!(event.target, "http://example.test");
        assert!(event.refused());
        let line: serde_json::Value = serde_json::from_str(&event.json_line()).expect("json");
        assert_eq!(line["outcome"], "refused");
        assert_eq!(line["route"], "none");
        assert_eq!(line["code"], "remote_relay_connect_only");
        assert!(!event.json_line().contains("token=x"));
        let opened = TunnelEvent::new(
            "CONNECT",
            "api.anthropic.com:443",
            TunnelRoute::RemoteProxy,
            200,
        );
        assert!(!opened.refused());
        let line: serde_json::Value = serde_json::from_str(&opened.json_line()).expect("json");
        assert_eq!(line["outcome"], "tunnelled");
    }

    #[test]
    fn the_file_holds_every_event_and_the_summary_only_refusals() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join(TUNNEL_LOG_FILE_NAME);
        let log = TunnelLog::default();
        assert_eq!(log.summary_line(), None);
        log.open_file(&path).expect("open");
        assert!(log.open_file(&path).is_err(), "one file per log");
        log.record(
            &TunnelEvent::new(
                "CONNECT",
                "api.anthropic.com:443",
                TunnelRoute::RemoteProxy,
                200,
            )
            .host("api.anthropic.com"),
        );
        for _ in 0..2 {
            log.record(
                &TunnelEvent::new(
                    "CONNECT",
                    "statsig.example.test:443",
                    TunnelRoute::Device,
                    502,
                )
                .host("statsig.example.test")
                .code("remote_relay_tunnel_failed")
                .detail("connection refused"),
            );
        }
        let lines: Vec<serde_json::Value> = std::fs::read_to_string(&path)
            .expect("read")
            .lines()
            .map(|line| serde_json::from_str(line).expect("json line"))
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1]["host"], "statsig.example.test");
        assert_eq!(lines[1]["detail"], "connection refused");
        assert_eq!(
            log.refusals(),
            vec![RefusalCount {
                host: "statsig.example.test".to_string(),
                code: "remote_relay_tunnel_failed".to_string(),
                cause: None,
                count: 2
            }]
        );
        let summary = log.summary_line().expect("a refusal was recorded");
        assert!(summary.contains("refused 2 request(s)"), "{summary}");
        assert!(
            summary.contains("statsig.example.test: 2 remote_relay_tunnel_failed;"),
            "{summary}"
        );
        assert!(summary.contains(&path.display().to_string()), "{summary}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    /// Decision Q115: the end-of-session line counts each host's refusals by
    /// code and cause, most frequent first. The fleet's line for one session
    /// held 1 `remote_relay_proxy_lookup_failed` and 254
    /// `remote_relay_proxy_unreachable` for the same host; before Q115 the
    /// single lookup failure came first (the codes' alphabetical order) and
    /// was read as the cause of all 255.
    #[test]
    fn the_summary_puts_the_most_frequent_cause_first() {
        let log = TunnelLog::default();
        let refuse = |host: &str, code: &str, cause: &str| {
            log.record(
                &TunnelEvent::new(
                    "CONNECT",
                    &format!("{host}:443"),
                    TunnelRoute::RemoteProxy,
                    502,
                )
                .host(host)
                .code(code)
                .cause(cause),
            );
        };
        refuse(
            "api.anthropic.com",
            "remote_relay_proxy_lookup_failed",
            "proxy lookup failed: Too many open files in system (ENFILE)",
        );
        for _ in 0..254 {
            refuse(
                "api.anthropic.com",
                "remote_relay_proxy_unreachable",
                "No route to host (EHOSTUNREACH)",
            );
        }
        for _ in 0..3 {
            refuse(
                "a-first-by-name.example.com",
                "remote_relay_proxy_unreachable",
                "No route to host (EHOSTUNREACH)",
            );
        }
        let summary = log.summary_line().expect("summary");
        assert!(
            summary.ends_with(
                "refused 258 request(s) the agent made: api.anthropic.com: 254 \
                 remote_relay_proxy_unreachable (No route to host (EHOSTUNREACH)), 1 \
                 remote_relay_proxy_lookup_failed (proxy lookup failed: Too many open files in \
                 system (ENFILE)); a-first-by-name.example.com: 3 remote_relay_proxy_unreachable \
                 (No route to host (EHOSTUNREACH))"
            ),
            "{summary}"
        );
        let refusals = log.refusals();
        assert_eq!(refusals[0].count, 254);
        assert_eq!(
            refusals[0].cause.as_deref(),
            Some("No route to host (EHOSTUNREACH)")
        );
    }

    /// The cause is a field of the file's line too, so a detail cut at
    /// [`MAX_FIELD_CHARS`] does not lose the error class.
    #[test]
    fn the_file_records_the_cause_beside_a_long_detail() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join(TUNNEL_LOG_FILE_NAME);
        let log = TunnelLog::default();
        log.open_file(&path).expect("open");
        log.record(
            &TunnelEvent::new(
                "CONNECT",
                "api.anthropic.com:443",
                TunnelRoute::RemoteProxy,
                502,
            )
            .host("api.anthropic.com")
            .code("remote_relay_proxy_lookup_failed")
            .cause("proxy lookup failed: x; last working address: Too many open files (EMFILE)")
            .detail("d".repeat(1000)),
        );
        let line: serde_json::Value = serde_json::from_str(
            std::fs::read_to_string(&path).expect("read").lines().next().expect("a line"),
        )
        .expect("json");
        assert_eq!(line["detail"].as_str().map(str::len), Some(MAX_FIELD_CHARS));
        assert!(
            line["cause"].as_str().is_some_and(|cause| cause.ends_with("(EMFILE)")),
            "{line}"
        );
    }

    #[test]
    fn the_summary_names_a_bounded_number_of_refusals() {
        let log = TunnelLog::default();
        for index in 0..(SUMMARY_NAMED_REFUSALS + 3) {
            log.record(
                &TunnelEvent::new(
                    "CONNECT",
                    &format!("h{index:02}.test:443"),
                    TunnelRoute::Device,
                    502,
                )
                .host(&format!("h{index:02}.test"))
                .code("remote_relay_tunnel_failed"),
            );
        }
        let summary = log.summary_line().expect("summary");
        assert!(summary.ends_with("and 3 more"), "{summary}");
        assert!(
            !summary.contains("every tunnel is logged"),
            "no file: {summary}"
        );
    }
}
