// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy's usage records (`specs/LLM-Request-Capture.md`
//! LRC-AREQ1, "remote proxy").
//!
//! In remote mode the device's relay is a `CONNECT` tunnel: only this proxy
//! holds the plaintext of the session's requests. For every inference
//! request of a capture session it emits one usage record
//! ([`ah_rest_api_contract::SessionLlmUsageEvent`], no request or response
//! body) to the Agent Harbor server it verifies device tokens with (the
//! hub), which forwards it on the session's event stream; the device's
//! recorder reads it there. When a capture session is opened it also sends
//! an opening notice, so the hub serves the session's stream before its
//! first request completes.
//!
//! [`UsageForwarder`] is that sender: a bounded queue drained by one task
//! that posts what is queued to `POST /api/v1/llm-proxy/usage` with the
//! proxy's service token (which needs the `llm-usage:write` scope). It never
//! blocks or fails a request: a full queue drops the record and counts it.
//!
//! **The backlog.** The task moves every queued item into a backlog, in the
//! order the proxy produced them, and each post carries the oldest of them
//! (at most [`LLM_PROXY_USAGE_BATCH_MAX`] items and [`POST_BYTES_MAX`] of
//! JSON). A post that got no answer (a timeout, a refused or reset
//! connection) or a transient one (`408`, `429`, `5xx`) leaves its items at
//! the front of the backlog, and the front is posted again after a doubling
//! wait capped at [`RetryPolicy::max_backoff`]; once the hub takes a post the
//! next one goes at once. Nothing is given up for its number of posts or its
//! age: the backlog's bound is its size ([`BacklogBounds`]), and an item that
//! does not fit drops the oldest items first, which are counted and logged.
//! The task keeps taking items from the queue while it waits and while a
//! post is in flight, so the queue fills only when the task itself cannot
//! keep up, never because the hub is down.
//!
//! **Re-posts are safe.** The hub takes a re-post idempotently: a record whose
//! request id the session already holds is answered as taken and not
//! forwarded again (`specs/REST-Service/API.md` `POST /api/v1/llm-proxy/usage`,
//! "Re-posts"), so a re-post is safe whether or not the hub took the post that
//! got no answer. A refusal (`401`/`403`, the first logged at warn level naming
//! the scope) and any other answer are final and drop the post's items, counted
//! `refused`, with two exceptions ("A refused post" and "A hub that does not
//! take `seq` yet" in the spec's "Record numbers"): a `400` with the code
//! [`USAGE_ITEM_INVALID_CODE`] splits the batch in halves, each posted again,
//! until the refused item is alone and dropped; and a `400` with no `code` to
//! a batch carrying `seq` is posted once more without it, and once a hub takes
//! that, the feed sends no `seq` for the rest of its process lifetime. Every
//! answer other than `2xx` is logged with its status and the problem body's
//! code (else its `type`), title and detail, at most [`PROBLEM_LOG_BYTES`].
//!
//! **Record numbers.** [`UsageForwarder::emit`] numbers each record of a
//! capture session (`seq`, from 1) when the proxy produces it, before anything
//! can drop it, so every loss after that is a hole the reader sees; a re-post
//! and a split keep the numbers. With a state directory the next numbers are
//! kept in [`USAGE_SEQ_FILE`] (written like the backlog file, when they changed
//! and at most every [`SPILL_INTERVAL`], and at shutdown), so a restart goes
//! on from them. A session is forgotten [`SEQ_IDLE_LIMIT`] after its last
//! record, or, past [`SEQ_SESSIONS_MAX`] sessions, the least recently
//! numbered first; a forgotten session numbers from 1 again
//! (`specs/LLM-Request-Capture.md` LRC-AREQ1, "Record numbers (`seq`)").
//!
//! **Every drop is counted by its reason** ([`FeedDrops`], exported as
//! `ah_llm_proxy_usage_feed_dropped_total{reason}`): `queue_full`,
//! `backlog_full`, `refused`, and `backlog_file` (each malformed item of a
//! backlog file read at start, and one for a file that cannot be used).
//!
//! **Kept across a restart.** With a state directory
//! ([`UsageFeedConfig::state_dir`], `serve-remote --state-dir`) the backlog
//! is kept in [`USAGE_BACKLOG_FILE`] while the hub does not take posts: from
//! the first failed post until the backlog is empty again, rewritten at most
//! every [`SPILL_INTERVAL`] when it changed (atomically, mode `0600`,
//! [`super::state::write_atomic`]) and removed once the backlog is empty. A
//! feed that starts with the file posts its items first. A file that cannot
//! be used is logged and removed; it never stops the proxy ("Kept across a
//! restart" in the same section).
//!
//! Every failed post is logged with its whole error chain (`{error:#}`), so
//! the log says whether it timed out, was refused or was reset ("Diagnostics").
//! A record lost here is not lost to the session's figures for good: the
//! device falls back to the agent's transcript, marked partial.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_rest_api_contract::{
    LLM_PROXY_USAGE_BATCH_MAX, LlmProxyUsageBatch, LlmProxyUsageItem, SessionLlmUsageEvent,
};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::capture::CaptureSessionRecord;
pub use super::outbox_common::{FeedClock, RetryPolicy, SPILL_INTERVAL, TokioClock};
use super::outbox_common::{sleep_for, write_owner_only};
use super::state::{OwnerOnlyReadError, read_owner_only_bounded};

/// How many items wait for the forwarder's task at most; more are dropped
/// and counted. A record is a few hundred bytes. The task empties the queue
/// into its backlog whether or not the hub answers, so this bounds only a
/// burst the task has not yet run for.
pub const USAGE_QUEUE_CAPACITY: usize = 4096;

/// The most JSON one post carries, its items counted at their JSON size; a
/// single item larger than this is still posted, alone. The hub reads the
/// body with axum's default limit of 2 MiB
/// (<https://docs.rs/axum/latest/axum/extract/struct.DefaultBodyLimit.html>),
/// so a full backlog drained in 500-item posts stays well under it.
pub const POST_BYTES_MAX: usize = 1024 * 1024;

/// The backlog file's name in the state directory.
pub const USAGE_BACKLOG_FILE: &str = "usage-backlog.json";

/// The backlog file's `format`.
pub const USAGE_BACKLOG_FORMAT: &str = "ah-usage-backlog/v1";

/// The most session ids a drop log line names.
const DROPPED_SESSIONS_LOGGED: usize = 8;

/// The most distinct sessions a drop tally counts; its `sessions` field is
/// at least this many when it reads this.
const DROPPED_SESSIONS_COUNTED: usize = 1024;

/// The file in the state directory that keeps each capture session's next
/// record number across a restart (see the module documentation, "Record
/// numbers").
pub const USAGE_SEQ_FILE: &str = "usage-seq.json";

/// The format tag of [`USAGE_SEQ_FILE`].
pub const USAGE_SEQ_FORMAT: &str = "ah-usage-seq/v1";

/// How long after a session's last record its number is kept: the hub's
/// binding lifetime of a capture session's records.
pub const SEQ_IDLE_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);

/// The most capture sessions numbered at once; past it the least recently
/// numbered session is forgotten.
pub const SEQ_SESSIONS_MAX: usize = 4096;

/// The largest [`USAGE_SEQ_FILE`] read at start: [`SEQ_SESSIONS_MAX`] entries
/// of a few hundred bytes each fit many times over.
const SEQ_FILE_BYTES_MAX: u64 = 4 * 1024 * 1024;

/// The code of the hub's `400` for a batch with one malformed item
/// (`specs/REST-Service/API.md`, `POST /api/v1/llm-proxy/usage`): the batch is
/// split to isolate it.
pub const USAGE_ITEM_INVALID_CODE: &str = "llm_usage_item_invalid";

/// The most bytes of a problem body's fields one log line carries.
pub const PROBLEM_LOG_BYTES: usize = 512;

/// How much the backlog holds at most (see the module documentation, "The
/// backlog"). An item that does not fit drops the oldest items first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BacklogBounds {
    /// Items held at most, notices included.
    pub max_items: usize,
    /// Bytes held at most, each item counted at its JSON size.
    pub max_bytes: usize,
}

impl Default for BacklogBounds {
    /// 32,768 items and 32 MiB: eight times [`USAGE_QUEUE_CAPACITY`], and, at
    /// one proxy's rate during the hub outage of 2026-11-22 (395 records in
    /// under six minutes), about seven hours of records. The byte bound caps
    /// the memory, and the backlog file, when records are near the hub's
    /// 32 KiB bound for one record.
    fn default() -> Self {
        Self {
            max_items: 8 * USAGE_QUEUE_CAPACITY,
            max_bytes: 32 * 1024 * 1024,
        }
    }
}

/// `serve-remote --cutover-buffer`'s default: how long a hub stop the usage
/// backlog is sized to ride out. The quantity, grammar, range and default
/// of the daemon's `[hub] cutover-buffer` (`specs/Configuration.md`
/// § `[hub]`; `specs/LLM-Request-Capture.md` LRC-AREQ1, "Remote proxy").
pub const CUTOVER_BUFFER_DEFAULT: Duration = Duration::from_secs(30 * 60);

/// The shortest `--cutover-buffer` taken.
pub const CUTOVER_BUFFER_MIN: Duration = Duration::from_secs(60);

/// The longest `--cutover-buffer` taken.
pub const CUTOVER_BUFFER_MAX: Duration = Duration::from_secs(24 * 60 * 60);

/// The usage records one proxy is sized to produce in a minute: three times
/// the one measured peak, ~66 a minute during the hub outage of 2026-11-22
/// (395 records in under six minutes), for the account pool's growth. A
/// later measured peak revises this number, not the formula.
pub const USAGE_RECORDS_PER_MINUTE: u64 = 200;

/// The headroom over [`USAGE_RECORDS_PER_MINUTE`].
pub const USAGE_BACKLOG_HEADROOM: u64 = 2;

/// The bytes an item is sized at for the byte bound: the floor's own ratio
/// (32 MiB for 32,768 items).
pub const USAGE_BACKLOG_ITEM_BYTES: usize = 1024;

/// The most items the backlog is ever sized for, whatever the buffer.
pub const USAGE_BACKLOG_ITEMS_CAP: usize = 262_144;

/// The most bytes the backlog is ever sized for: the cap keeps the proxy's
/// memory, and the backlog file it reads at start (at most twice the byte
/// bound), known.
pub const USAGE_BACKLOG_BYTES_CAP: usize = 256 * 1024 * 1024;

/// The backlog's bounds for a `--cutover-buffer`, and what an uncapped bound
/// would have been.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BacklogSizing {
    /// The bounds the backlog is given.
    pub bounds: BacklogBounds,
    /// The bounds the buffer asks for, before the cap.
    pub needed: BacklogBounds,
}

impl BacklogSizing {
    /// Whether the cap cut the bounds the buffer asks for.
    pub fn capped(&self) -> bool {
        self.bounds != self.needed
    }
}

/// Read a `--cutover-buffer` value: a whole number followed by `s`, `m` or
/// `h`, from [`CUTOVER_BUFFER_MIN`] to [`CUTOVER_BUFFER_MAX`] (the grammar
/// of `[hub] cutover-buffer`).
///
/// # Errors
///
/// Why the value is refused.
pub fn parse_cutover_buffer(text: &str) -> Result<Duration, String> {
    let unit_at = text
        .char_indices()
        .last()
        .map(|(at, _)| at)
        .ok_or_else(|| "an empty value".to_string())?;
    let (number, unit) = text.split_at(unit_at);
    let seconds_per_unit = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 60 * 60,
        _ => return Err(format!("{text:?} does not end in s, m or h")),
    };
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("{text:?} is not a whole number of s, m or h"));
    }
    let value = number
        .parse::<u64>()
        .ok()
        .and_then(|count| count.checked_mul(seconds_per_unit))
        .map(Duration::from_secs)
        .ok_or_else(|| format!("{text:?} is too large"))?;
    if !(CUTOVER_BUFFER_MIN..=CUTOVER_BUFFER_MAX).contains(&value) {
        return Err(format!("{text:?} is outside 1 minute to 24 hours"));
    }
    Ok(value)
}

impl BacklogBounds {
    /// The bounds for a hub stop of `buffer`
    /// (`specs/LLM-Request-Capture.md` LRC-AREQ1, "Remote proxy"):
    /// `items = max(32,768, ceil(minutes x 200 x 2))`,
    /// `bytes = max(32 MiB, items x 1 KiB)`, each capped
    /// ([`USAGE_BACKLOG_ITEMS_CAP`], [`USAGE_BACKLOG_BYTES_CAP`]).
    pub fn for_cutover(buffer: Duration) -> BacklogSizing {
        let floor = Self::default();
        let per_minute = USAGE_RECORDS_PER_MINUTE.saturating_mul(USAGE_BACKLOG_HEADROOM);
        let at_rate = buffer.as_secs().saturating_mul(per_minute).div_ceil(60);
        let items = floor.max_items.max(usize::try_from(at_rate).unwrap_or(usize::MAX));
        let needed = Self {
            max_items: items,
            max_bytes: floor.max_bytes.max(items.saturating_mul(USAGE_BACKLOG_ITEM_BYTES)),
        };
        BacklogSizing {
            bounds: Self {
                max_items: needed.max_items.min(USAGE_BACKLOG_ITEMS_CAP),
                max_bytes: needed.max_bytes.min(USAGE_BACKLOG_BYTES_CAP),
            },
            needed,
        }
    }

    /// The largest backlog file read at start: twice the byte bound leaves
    /// room for the JSON around the items and a post's items over the bound
    /// while in flight, and a file larger than that is not one this proxy
    /// wrote, so it is not read past it.
    fn max_file_bytes(&self) -> u64 {
        u64::try_from(self.max_bytes.saturating_mul(2)).unwrap_or(u64::MAX)
    }
}

/// How a [`UsageForwarder`] runs.
#[derive(Debug, Clone)]
pub struct UsageFeedConfig {
    /// The queue's capacity ([`USAGE_QUEUE_CAPACITY`] in the proxy).
    pub capacity: usize,
    /// The waits between failed posts.
    pub retry: RetryPolicy,
    /// The backlog's bounds.
    pub bounds: BacklogBounds,
    /// Where the backlog is kept across a restart (`serve-remote
    /// --state-dir`); `None` keeps it in memory only.
    pub state_dir: Option<PathBuf>,
    /// The clock the waits run on.
    pub clock: Arc<dyn FeedClock>,
}

impl UsageFeedConfig {
    /// A queue of `capacity` items, the default waits and bounds, no state
    /// directory, and tokio's clock.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            retry: RetryPolicy::default(),
            bounds: BacklogBounds::default(),
            state_dir: None,
            clock: Arc::new(TokioClock::new()),
        }
    }
}

/// The server's answer to one post: its status and, for an answer other
/// than `2xx`, what its problem body says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostAnswer {
    /// The HTTP status.
    pub status: u16,
    /// The problem body's members the feed acts on and logs; `None` for a
    /// `2xx`, and for a body that is not a JSON object.
    pub problem: Option<ProblemSummary>,
}

impl From<u16> for PostAnswer {
    /// An answer with this status and no problem body.
    fn from(status: u16) -> Self {
        Self {
            status,
            problem: None,
        }
    }
}

/// The members of an RFC 9457 problem body
/// (<https://www.rfc-editor.org/rfc/rfc9457>) the feed reads: the hub's
/// extension member `code` (`specs/REST-Service/API.md`, `POST
/// /api/v1/llm-proxy/usage`) and the standard ones it logs. The hub's
/// `detail` names a field and a rule, never a record's content.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProblemSummary {
    /// The stable error code, when the hub sends one.
    pub code: Option<String>,
    /// The problem type URI.
    pub problem_type: Option<String>,
    /// The short summary.
    pub title: Option<String>,
    /// The explanation of this occurrence.
    pub detail: Option<String>,
}

impl ProblemSummary {
    /// The summary of a problem body; `None` when it is not a JSON object.
    /// Members that are not strings are left out.
    pub fn from_body(body: &[u8]) -> Option<Self> {
        let serde_json::Value::Object(members) = serde_json::from_slice(body).ok()? else {
            return None;
        };
        let text =
            |name: &str| members.get(name).and_then(|value| value.as_str()).map(str::to_string);
        Some(Self {
            code: text("code"),
            problem_type: text("type"),
            title: text("title"),
            detail: text("detail"),
        })
    }

    /// One log field: the code (else the type), title and detail, at most
    /// [`PROBLEM_LOG_BYTES`].
    fn log_text(&self) -> String {
        let kind = match (&self.code, &self.problem_type) {
            (Some(code), _) => Some(("code", code)),
            (None, Some(problem_type)) => Some(("type", problem_type)),
            (None, None) => None,
        };
        let members = [
            kind,
            self.title.as_ref().map(|title| ("title", title)),
            self.detail.as_ref().map(|detail| ("detail", detail)),
        ];
        let mut text = members
            .into_iter()
            .flatten()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ");
        truncate_at_char(&mut text, PROBLEM_LOG_BYTES);
        text
    }
}

/// Cut `text` to at most `max` bytes, at a character boundary.
fn truncate_at_char(text: &mut String, max: usize) {
    if text.len() <= max {
        return;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

/// The problem of a post's answer, for a log line (empty without one).
fn problem_text(result: &anyhow::Result<PostAnswer>) -> String {
    result
        .as_ref()
        .ok()
        .and_then(|answer| answer.problem.as_ref())
        .map(ProblemSummary::log_text)
        .unwrap_or_default()
}

/// What one post's outcome means for its items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PostOutcome {
    /// The server took it.
    Taken,
    /// The server refused this proxy's token or scope: final.
    Refused(u16),
    /// The server refused one malformed item of the batch
    /// ([`USAGE_ITEM_INVALID_CODE`]): split the batch to isolate it.
    ItemInvalid,
    /// The server answered something a re-post cannot change: final.
    Rejected(u16),
    /// The server answered a transient status: post again.
    Transient(u16),
    /// No answer came back (timeout, connection refused or reset): post
    /// again; the server may or may not have taken it.
    NoAnswer,
}

impl PostOutcome {
    fn of(result: &anyhow::Result<PostAnswer>) -> Self {
        let Ok(answer) = result else {
            return Self::NoAnswer;
        };
        match answer.status {
            status if (200..300).contains(&status) => Self::Taken,
            status @ (401 | 403) => Self::Refused(status),
            status @ (408 | 429 | 500..=599) => Self::Transient(status),
            400 if answer.code() == Some(USAGE_ITEM_INVALID_CODE) => Self::ItemInvalid,
            status => Self::Rejected(status),
        }
    }

    fn retryable(self) -> bool {
        matches!(self, Self::Transient(_) | Self::NoAnswer)
    }
}

impl PostAnswer {
    /// The problem body's `code`, if any.
    fn code(&self) -> Option<&str> {
        self.problem.as_ref()?.code.as_deref()
    }

    /// A `400` or `422` whose body has no `code`: what a hub built before
    /// `seq` answers to a batch carrying it. Production hub hff13 answers
    /// `422` with a plain-text body (axum's `Json` extractor refusing the
    /// unknown field), which has no `code` because it is not JSON
    /// (`specs/LLM-Request-Capture.md`, "A hub that does not take `seq` yet").
    fn is_codeless_refusal(&self) -> bool {
        matches!(self.status, 400 | 422) && self.code().is_none()
    }
}

/// Where a [`UsageForwarder`] posts its batches: the server, with the
/// proxy's service token (`super::ServerClient`), or a test's receiver.
pub trait UsagePoster: Send + Sync + fmt::Debug {
    /// Post one batch; what the server answered.
    fn post<'a>(
        &'a self,
        batch: &'a LlmProxyUsageBatch,
    ) -> BoxFuture<'a, anyhow::Result<PostAnswer>>;
}

/// What emits the usage records of the requests a proxy serves.
pub trait UsageSink: Send + Sync {
    /// Queue one item; never blocks.
    fn emit(&self, item: LlmProxyUsageItem);

    /// The items dropped so far, by reason; `None` for a sink that does not
    /// count them.
    fn drops(&self) -> Option<FeedDrops> {
        None
    }
}

/// The item of a capture session's record (`record: None`: the session's
/// opening notice).
pub fn usage_item(
    session: &CaptureSessionRecord,
    record: Option<SessionLlmUsageEvent>,
) -> LlmProxyUsageItem {
    LlmProxyUsageItem {
        capture_session_id: session.capture_session_id.clone(),
        ah_session_id: session.ah_session_id.clone(),
        device_id: session.device_id.clone(),
        // The identity the proxy authenticated: the hub binds the session's
        // records to the user who issued this token.
        token_sha256: session.token_sha256.clone(),
        seq: None,
        record,
    }
}

/// The counters a forwarder's task shares with its handle.
#[derive(Debug, Default)]
struct FeedCounters {
    /// Items dropped because the queue was full.
    queue_dropped: AtomicU64,
    /// Items the backlog dropped for room.
    backlog_dropped: AtomicU64,
    /// Items a final answer of the hub dropped.
    refused: AtomicU64,
    /// Malformed items of a backlog file read at start, and one per file
    /// that could not be used.
    backlog_file: AtomicU64,
    /// Items the backlog holds, a post in flight included.
    held: AtomicUsize,
}

/// The items a forwarder dropped, by reason (see the module documentation,
/// "Every drop is counted by its reason").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FeedDrops {
    /// Dropped because the queue was full.
    pub queue_full: u64,
    /// Dropped by the backlog for room (its oldest).
    pub backlog_full: u64,
    /// Dropped on a final answer of the hub.
    pub refused: u64,
    /// Malformed items of a backlog file read at start, plus one per file
    /// that could not be used (its item count is unknown).
    pub backlog_file: u64,
}

impl FeedDrops {
    /// The reasons with their counts, in the exported order.
    pub fn by_reason(&self) -> [(&'static str, u64); 4] {
        [
            ("queue_full", self.queue_full),
            ("backlog_full", self.backlog_full),
            ("refused", self.refused),
            ("backlog_file", self.backlog_file),
        ]
    }
}

/// One capture session's numbering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SeqEntry {
    /// The number of the session's next record.
    next: u64,
    /// When the session last numbered a record (Unix seconds).
    last_used_unix_s: u64,
}

impl SeqEntry {
    fn idle_at(&self, now_unix_s: u64) -> bool {
        now_unix_s.saturating_sub(self.last_used_unix_s) > SEQ_IDLE_LIMIT.as_secs()
    }
}

/// The record numbers of the capture sessions this proxy numbers (see the
/// module documentation, "Record numbers"), shared by the handle, which
/// numbers, and the task, which writes them to [`USAGE_SEQ_FILE`].
#[derive(Debug, Default)]
struct SeqBook {
    sessions: HashMap<String, SeqEntry>,
    /// Changed since [`USAGE_SEQ_FILE`] was last written.
    dirty: bool,
}

impl SeqBook {
    /// The number of `session`'s next record, produced at `now_unix_s`.
    fn stamp(&mut self, session: &str, now_unix_s: u64) -> u64 {
        if !self.sessions.contains_key(session) && self.sessions.len() >= SEQ_SESSIONS_MAX {
            self.forget_least_recent();
        }
        let fresh = SeqEntry {
            next: 1,
            last_used_unix_s: now_unix_s,
        };
        let entry = self.sessions.entry(session.to_string()).or_insert(fresh);
        if entry.idle_at(now_unix_s) {
            // Forgotten: the session numbers from 1 again, which its reader
            // sees as a number going backwards.
            *entry = fresh;
        }
        let seq = entry.next;
        entry.next = seq.saturating_add(1);
        entry.last_used_unix_s = now_unix_s;
        self.dirty = true;
        seq
    }

    /// Forget the session that numbered a record least recently.
    fn forget_least_recent(&mut self) {
        let oldest = self
            .sessions
            .iter()
            .min_by_key(|(_, entry)| entry.last_used_unix_s)
            .map(|(session, _)| session.clone());
        if let Some(session) = oldest {
            self.sessions.remove(&session);
        }
    }

    /// Forget the sessions idle past [`SEQ_IDLE_LIMIT`], then the least
    /// recent past [`SEQ_SESSIONS_MAX`].
    fn forget_stale(&mut self, now_unix_s: u64) {
        self.sessions.retain(|_, entry| !entry.idle_at(now_unix_s));
        while self.sessions.len() > SEQ_SESSIONS_MAX {
            self.forget_least_recent();
        }
    }
}

/// [`USAGE_SEQ_FILE`] as written and read.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SeqDocument {
    format: String,
    sessions: BTreeMap<String, SeqEntry>,
}

/// What reading [`USAGE_SEQ_FILE`] found.
#[derive(Debug)]
enum SeqRead {
    /// No file.
    Missing,
    /// The sessions' numbering.
    Loaded(HashMap<String, SeqEntry>),
    /// A file that cannot be used, and why.
    Unusable(String),
}

/// Read [`USAGE_SEQ_FILE`] at `path` as [`read_spill`] reads the backlog
/// file (owner-only, bounded).
fn read_seq_file(path: &Path) -> SeqRead {
    let text = match read_owner_only_bounded(path, SEQ_FILE_BYTES_MAX) {
        Ok(text) => text,
        Err(OwnerOnlyReadError::Io { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            return SeqRead::Missing;
        }
        Err(OwnerOnlyReadError::Io { action, source }) => {
            return SeqRead::Unusable(format!("{action}: {source}"));
        }
        Err(OwnerOnlyReadError::Permissions { mode }) => {
            return SeqRead::Unusable(format!(
                "owned by another user or accessible to others (mode {mode:03o})"
            ));
        }
    };
    match serde_json::from_str::<SeqDocument>(&text) {
        Ok(document) if document.format != USAGE_SEQ_FORMAT => SeqRead::Unusable(format!(
            "unknown format {:?}",
            document.format.chars().take(64).collect::<String>()
        )),
        Ok(document) if document.sessions.values().any(|entry| entry.next == 0) => {
            SeqRead::Unusable("a session's next number is 0".to_string())
        }
        Ok(document) => SeqRead::Loaded(document.sessions.into_iter().collect()),
        Err(error) => SeqRead::Unusable(format!("not valid: {error}")),
    }
}

/// The numbering a forwarder starts with: what `path` keeps, if anything.
/// An unusable file is logged and removed, and numbering starts afresh. The
/// read is small and bounded and runs once, at start, before the first
/// record can be numbered, so it is done here rather than on the task.
fn load_seq_book(path: &Path, now_unix_s: u64) -> SeqBook {
    let mut book = SeqBook::default();
    match read_seq_file(path) {
        SeqRead::Missing => {}
        SeqRead::Loaded(sessions) => {
            book.sessions = sessions;
            book.forget_stale(now_unix_s);
            tracing::info!(
                path = %path.display(),
                sessions = book.sessions.len(),
                "loaded the usage record numbers a previous start kept"
            );
        }
        SeqRead::Unusable(reason) => {
            tracing::warn!(
                path = %path.display(),
                reason,
                "the usage record number file cannot be used; removed, numbering every session \
                 from 1 again"
            );
            match std::fs::remove_file(path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => tracing::warn!(
                    path = %path.display(),
                    %error,
                    "cannot remove the usage record number file"
                ),
                _ => {}
            }
        }
    }
    book
}

/// Now, in Unix seconds (0 for a clock before 1970).
fn unix_now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// Lock `book`; a panic elsewhere while it was held leaves numbers that are
/// still numbers, so a poisoned lock is used as it is.
fn lock_book(book: &Mutex<SeqBook>) -> MutexGuard<'_, SeqBook> {
    book.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The queue and its sender task (see the module documentation).
pub struct UsageForwarder {
    queue: mpsc::Sender<LlmProxyUsageItem>,
    counters: Arc<FeedCounters>,
    seq: Arc<Mutex<SeqBook>>,
}

impl fmt::Debug for UsageForwarder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UsageForwarder")
            .field("dropped", &self.dropped())
            .field("backlog_dropped", &self.backlog_dropped())
            .field("held", &self.held())
            .field("drops", &self.drops())
            .finish()
    }
}

impl UsageForwarder {
    /// Start the sender task on the current runtime, posting to `poster`
    /// with the default [`RetryPolicy`] and [`BacklogBounds`], keeping the
    /// backlog in memory only.
    pub fn start(poster: Arc<dyn UsagePoster>, capacity: usize) -> Arc<Self> {
        Self::start_configured(poster, UsageFeedConfig::new(capacity))
    }

    /// [`Self::start`] with the waits of `retry`.
    pub fn start_with(
        poster: Arc<dyn UsagePoster>,
        capacity: usize,
        retry: RetryPolicy,
    ) -> Arc<Self> {
        Self::start_configured(
            poster,
            UsageFeedConfig {
                retry,
                ..UsageFeedConfig::new(capacity)
            },
        )
    }

    /// Start the sender task on the current runtime as `config` says. With a
    /// state directory, the record numbers a previous feed kept there are
    /// loaded first, and the task loads the backlog it kept and posts it
    /// before any new item.
    pub fn start_configured(poster: Arc<dyn UsagePoster>, config: UsageFeedConfig) -> Arc<Self> {
        let (queue, receiver) = mpsc::channel::<LlmProxyUsageItem>(config.capacity.max(1));
        let counters = Arc::new(FeedCounters::default());
        let seq_path = config.state_dir.as_ref().map(|dir| dir.join(USAGE_SEQ_FILE));
        let seq = Arc::new(Mutex::new(
            seq_path
                .as_deref()
                .map(|path| load_seq_book(path, unix_now_s()))
                .unwrap_or_default(),
        ));
        let feed = Feed {
            poster,
            receiver,
            closed: false,
            backlog: Backlog::new(config.bounds),
            retry: config.retry,
            clock: config.clock,
            spill: config
                .state_dir
                .map(|dir| Spill::new(dir.join(USAGE_BACKLOG_FILE), config.bounds)),
            failures: 0,
            retry_at: None,
            refusal_logged: AtomicBool::new(false),
            counters: counters.clone(),
            seq: seq.clone(),
            seq_file: seq_path.map(|path| SeqFile {
                path,
                written_at: None,
                failing: false,
            }),
            hub_takes_no_seq: false,
        };
        tokio::spawn(feed.run());
        Arc::new(Self {
            queue,
            counters,
            seq,
        })
    }

    /// How many items were dropped because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.counters.queue_dropped.load(Ordering::Relaxed)
    }

    /// How many items the backlog dropped for room (its oldest).
    pub fn backlog_dropped(&self) -> u64 {
        self.counters.backlog_dropped.load(Ordering::Relaxed)
    }

    /// The items dropped so far, by reason.
    pub fn drops(&self) -> FeedDrops {
        FeedDrops {
            queue_full: self.dropped(),
            backlog_full: self.backlog_dropped(),
            refused: self.counters.refused.load(Ordering::Relaxed),
            backlog_file: self.counters.backlog_file.load(Ordering::Relaxed),
        }
    }

    /// How many items the backlog holds, a post in flight included: the
    /// items not yet delivered, apart from those still in the queue.
    pub fn held(&self) -> usize {
        self.counters.held.load(Ordering::Relaxed)
    }
}

impl UsageSink for UsageForwarder {
    /// Number `item` if it is a record (see the module documentation, "Record
    /// numbers"), then queue it. The number is taken before the queue can
    /// drop the item, so a drop here is a hole too.
    fn emit(&self, mut item: LlmProxyUsageItem) {
        if item.record.is_some() {
            item.seq = Some(lock_book(&self.seq).stamp(&item.capture_session_id, unix_now_s()));
        }
        if self.queue.try_send(item).is_err() {
            let dropped = self.counters.queue_dropped.fetch_add(1, Ordering::Relaxed) + 1;
            if dropped.is_power_of_two() {
                tracing::warn!(dropped, "usage record queue full; records dropped");
            }
        }
    }

    fn drops(&self) -> Option<FeedDrops> {
        Some(UsageForwarder::drops(self))
    }
}

/// One item the backlog holds, with its JSON size.
#[derive(Debug)]
struct Held {
    item: LlmProxyUsageItem,
    bytes: usize,
}

/// The JSON size of `item` as a post or the backlog file carries it.
fn json_size(item: &LlmProxyUsageItem) -> usize {
    // Serializing a plain struct of strings, bytes and numbers to a Vec
    // cannot fail; a failure would count it at zero rather than panic.
    serde_json::to_vec(item).map(|bytes| bytes.len()).unwrap_or(0)
}

/// What was dropped, for one log line.
#[derive(Debug, Default)]
struct DropTally {
    records: usize,
    notices: usize,
    /// Distinct sessions, at most [`DROPPED_SESSIONS_COUNTED`].
    sessions: BTreeSet<String>,
}

impl DropTally {
    fn add(&mut self, item: &LlmProxyUsageItem) {
        if item.record.is_some() {
            self.records += 1;
        } else {
            self.notices += 1;
        }
        if self.sessions.len() < DROPPED_SESSIONS_COUNTED {
            self.sessions.insert(item.ah_session_id.clone());
        }
    }

    fn is_empty(&self) -> bool {
        self.records + self.notices == 0
    }

    fn items(&self) -> usize {
        self.records + self.notices
    }

    /// Up to [`DROPPED_SESSIONS_LOGGED`] of the sessions, comma-separated.
    fn session_ids(&self) -> String {
        self.sessions
            .iter()
            .take(DROPPED_SESSIONS_LOGGED)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// The items not yet delivered, oldest first (see the module documentation,
/// "The backlog"). The front [`Self::in_flight`] items are the ones the post
/// in flight carries: room is never made by dropping them, since that post
/// may deliver them; once it fails they are the oldest again, and the first
/// to go.
#[derive(Debug)]
struct Backlog {
    items: VecDeque<Held>,
    bytes: usize,
    in_flight: usize,
    bounds: BacklogBounds,
    /// What was dropped for room since the last log line.
    dropped: DropTally,
    /// The sizes of the front groups of items to post alone, in order: the
    /// halves of a batch the hub refused for one malformed item, split until
    /// that item is alone. A group bounds a post's size only, so items the
    /// backlog drops for room meanwhile shift its edges without harm.
    segments: VecDeque<usize>,
    /// The post in flight is the front group of [`Self::segments`], of this
    /// size.
    in_flight_segment: Option<usize>,
}

impl Backlog {
    fn new(bounds: BacklogBounds) -> Self {
        Self {
            items: VecDeque::new(),
            bytes: 0,
            in_flight: 0,
            bounds,
            dropped: DropTally::default(),
            segments: VecDeque::new(),
            in_flight_segment: None,
        }
    }

    fn len(&self) -> usize {
        self.items.len()
    }

    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Hold `item` behind the others; the number of older items dropped to
    /// make room for it.
    fn push(&mut self, item: LlmProxyUsageItem) -> usize {
        let bytes = json_size(&item);
        self.bytes += bytes;
        self.items.push_back(Held { item, bytes });
        self.make_room()
    }

    /// Drop the oldest items not in flight until the bounds hold (or only
    /// the post in flight is left); how many were dropped.
    fn make_room(&mut self) -> usize {
        let mut dropped = 0;
        while (self.items.len() > self.bounds.max_items || self.bytes > self.bounds.max_bytes)
            && self.items.len() > self.in_flight
        {
            let Some(oldest) = self.items.remove(self.in_flight) else {
                break;
            };
            self.bytes -= oldest.bytes;
            self.dropped.add(&oldest.item);
            dropped += 1;
        }
        dropped
    }

    /// The next post: the oldest items, at most [`LLM_PROXY_USAGE_BATCH_MAX`]
    /// of them and [`POST_BYTES_MAX`] of JSON, at least one. They are in
    /// flight until [`Self::delivered`], [`Self::discard_in_flight`] or
    /// [`Self::release`].
    fn take_batch(&mut self) -> LlmProxyUsageBatch {
        self.in_flight_segment = self.segments.pop_front();
        let max_items = self.in_flight_segment.map_or(LLM_PROXY_USAGE_BATCH_MAX, |size| {
            size.clamp(1, LLM_PROXY_USAGE_BATCH_MAX)
        });
        let mut bytes = 0;
        let mut items = Vec::new();
        for held in &self.items {
            if items.len() == max_items
                || (!items.is_empty() && bytes + held.bytes > POST_BYTES_MAX)
            {
                break;
            }
            bytes += held.bytes;
            items.push(held.item.clone());
        }
        self.in_flight = items.len();
        LlmProxyUsageBatch { items }
    }

    /// The post in flight was taken: its items are delivered.
    fn delivered(&mut self) {
        self.discard_in_flight();
    }

    /// Remove the post in flight's items, returning a tally of them.
    fn discard_in_flight(&mut self) -> DropTally {
        let mut tally = DropTally::default();
        for held in self.items.drain(..self.in_flight) {
            self.bytes -= held.bytes;
            tally.add(&held.item);
        }
        self.in_flight = 0;
        self.in_flight_segment = None;
        tally
    }

    /// The post in flight failed: its items are the oldest held again, and
    /// what came in while it was in flight may now drop them for room; how
    /// many were dropped.
    fn release(&mut self) -> usize {
        if let Some(size) = self.in_flight_segment.take() {
            self.segments.push_front(size);
        }
        self.in_flight = 0;
        self.make_room()
    }

    /// The hub refused the post in flight (two items or more) for one
    /// malformed item: its halves are posted next, one at a time; how many
    /// items were dropped for room meanwhile, as in [`Self::release`].
    fn split_in_flight(&mut self) -> usize {
        let count = self.in_flight;
        let first = count / 2;
        self.segments.push_front(count - first);
        self.segments.push_front(first);
        self.in_flight_segment = None;
        self.in_flight = 0;
        self.make_room()
    }

    /// What was dropped for room since the last call.
    fn take_dropped(&mut self) -> DropTally {
        std::mem::take(&mut self.dropped)
    }

    fn iter(&self) -> impl Iterator<Item = &LlmProxyUsageItem> {
        self.items.iter().map(|held| &held.item)
    }
}

/// The backlog file as written.
#[derive(Serialize)]
struct SpillDocumentOut<'a> {
    format: &'a str,
    items: Vec<&'a LlmProxyUsageItem>,
}

/// The backlog file as read: each item parsed on its own, so one malformed
/// item costs only itself.
#[derive(Deserialize)]
struct SpillDocumentIn {
    format: String,
    items: Vec<serde_json::Value>,
}

/// What reading the backlog file found.
#[derive(Debug)]
enum SpillRead {
    /// No file.
    Missing,
    /// The file's items, oldest first, and how many of them were malformed.
    Loaded {
        items: Vec<LlmProxyUsageItem>,
        malformed: usize,
    },
    /// A file that cannot be used, and why.
    Unusable(String),
}

/// Read the backlog file at `path`, at most `max_bytes` of it, refusing
/// what [`read_owner_only_bounded`] refuses (a symlink, a file that is not
/// regular, another owner's, one with a group or other bit).
fn read_spill(path: &Path, max_bytes: u64) -> SpillRead {
    let text = match read_owner_only_bounded(path, max_bytes) {
        Ok(text) => text,
        Err(OwnerOnlyReadError::Io { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            return SpillRead::Missing;
        }
        Err(OwnerOnlyReadError::Io { action, source }) => {
            return SpillRead::Unusable(format!("{action}: {source}"));
        }
        Err(OwnerOnlyReadError::Permissions { mode }) => {
            return SpillRead::Unusable(format!(
                "owned by another user or accessible to others (mode {mode:03o})"
            ));
        }
    };
    let document = match serde_json::from_str::<SpillDocumentIn>(&text) {
        Ok(document) if document.format == USAGE_BACKLOG_FORMAT => document,
        Ok(document) => {
            return SpillRead::Unusable(format!(
                "unknown format {:?}",
                document.format.chars().take(64).collect::<String>()
            ));
        }
        Err(error) => return SpillRead::Unusable(format!("not valid: {error}")),
    };
    let mut malformed = 0;
    let items = document
        .items
        .into_iter()
        .filter_map(|value| {
            serde_json::from_value::<LlmProxyUsageItem>(value)
                .inspect_err(|_| malformed += 1)
                .ok()
        })
        .collect();
    SpillRead::Loaded { items, malformed }
}

/// The backlog file of one state directory and when it is written (see the
/// module documentation, "Kept across a restart").
#[derive(Debug)]
struct Spill {
    path: PathBuf,
    max_file_bytes: u64,
    /// The file mirrors the backlog: set from the first failed post (or a
    /// file loaded at start) until the backlog is empty and the file removed.
    armed: bool,
    /// The backlog changed since the file was last written.
    dirty: bool,
    /// When the file was last written, or a write last failed.
    written_at: Option<Duration>,
    /// The last write failed (logged once until one succeeds).
    failing: bool,
}

impl Spill {
    fn new(path: PathBuf, bounds: BacklogBounds) -> Self {
        Self {
            path,
            max_file_bytes: bounds.max_file_bytes(),
            armed: false,
            dirty: false,
            written_at: None,
            failing: false,
        }
    }

    /// When the file is due to be written, if it is.
    fn due_at(&self) -> Option<Duration> {
        (self.armed && self.dirty)
            .then(|| self.written_at.map_or(Duration::ZERO, |at| at + SPILL_INTERVAL))
    }

    /// Start mirroring the backlog, writing it as soon as it is due.
    fn arm(&mut self) {
        self.armed = true;
        self.dirty = true;
    }

    /// The backlog changed.
    fn touch(&mut self) {
        if self.armed {
            self.dirty = true;
        }
    }
}

/// The forwarder's task: the queue's receiver, the backlog and the waits.
struct Feed {
    poster: Arc<dyn UsagePoster>,
    receiver: mpsc::Receiver<LlmProxyUsageItem>,
    /// Every sender is gone: no item comes any more.
    closed: bool,
    backlog: Backlog,
    retry: RetryPolicy,
    clock: Arc<dyn FeedClock>,
    spill: Option<Spill>,
    /// Failed posts in a row.
    failures: u32,
    /// No post before this time (after a failed post).
    retry_at: Option<Duration>,
    refusal_logged: AtomicBool,
    counters: Arc<FeedCounters>,
    /// The record numbers the handle stamps.
    seq: Arc<Mutex<SeqBook>>,
    /// Where they are kept, with a state directory.
    seq_file: Option<SeqFile>,
    /// The hub took a batch only once its `seq` was stripped: no batch
    /// carries `seq` any more in this process (see the module documentation).
    hub_takes_no_seq: bool,
}

/// [`USAGE_SEQ_FILE`] of one state directory and when it was written.
#[derive(Debug)]
struct SeqFile {
    path: PathBuf,
    /// When the file was last written, or a write last failed.
    written_at: Option<Duration>,
    /// The last write failed (logged once until one succeeds).
    failing: bool,
}

/// Whether any item of `batch` carries a record number.
fn carries_seq(batch: &LlmProxyUsageBatch) -> bool {
    batch.items.iter().any(|item| item.seq.is_some())
}

/// `batch` without record numbers, for a hub that predates them.
fn without_seq(batch: &LlmProxyUsageBatch) -> LlmProxyUsageBatch {
    LlmProxyUsageBatch {
        items: batch
            .items
            .iter()
            .map(|item| LlmProxyUsageItem {
                seq: None,
                ..item.clone()
            })
            .collect(),
    }
}

impl Feed {
    async fn run(mut self) {
        self.load_spill().await;
        loop {
            if !self.wait_for_post().await {
                break;
            }
            // Live: the first item goes at once, with whatever queued up
            // behind it.
            while let Ok(item) = self.receiver.try_recv() {
                self.hold(item);
            }
            self.log_backlog_drops();
            let mut batch = self.backlog.take_batch();
            if self.hub_takes_no_seq {
                batch = without_seq(&batch);
            }
            let mut result = self.post(&batch).await;
            if carries_seq(&batch) && result.as_ref().is_ok_and(PostAnswer::is_codeless_refusal) {
                // A hub built before `seq` refuses any batch carrying it with
                // a `400` or `422` and no code: post the same items once more
                // without it, so a mixed rollout loses no record.
                tracing::info!(
                    count = batch.items.len(),
                    status = result.as_ref().map_or(0, |answer| answer.status),
                    problem = %problem_text(&result),
                    "the server refused usage records carrying seq with no code; \
                     posting them once more without it"
                );
                batch = without_seq(&batch);
                result = self.post(&batch).await;
                if result.as_ref().is_ok_and(|answer| (200..300).contains(&answer.status)) {
                    self.hub_takes_no_seq = true;
                    tracing::warn!(
                        "the Agent Harbor server does not take usage record numbers (seq) yet; \
                         this proxy sends none until it restarts, so devices see no numbers"
                    );
                }
            }
            let stop = self.settle(&batch, result).await;
            self.sync_spill().await;
            if stop {
                break;
            }
        }
        self.log_backlog_drops();
        // The numbers handed out since the last write, for the next start.
        if lock_book(&self.seq).dirty {
            self.write_seq().await;
        }
    }

    /// Hold an item taken from the queue.
    fn hold(&mut self, item: LlmProxyUsageItem) {
        let dropped = self.backlog.push(item);
        self.count_backlog_drops(dropped);
        self.backlog_changed();
    }

    fn count_backlog_drops(&self, dropped: usize) {
        if dropped > 0 {
            self.counters.backlog_dropped.fetch_add(dropped as u64, Ordering::Relaxed);
        }
    }

    fn count_refused(&self, dropped: usize) {
        if dropped > 0 {
            self.counters.refused.fetch_add(dropped as u64, Ordering::Relaxed);
        }
    }

    fn count_backlog_file_drops(&self, dropped: usize) {
        if dropped > 0 {
            self.counters.backlog_file.fetch_add(dropped as u64, Ordering::Relaxed);
        }
    }

    /// Take one receive's outcome: an item, or the queue's end.
    fn accept(&mut self, received: Option<LlmProxyUsageItem>) {
        match received {
            Some(item) => self.hold(item),
            None => self.closed = true,
        }
    }

    fn backlog_changed(&mut self) {
        self.counters.held.store(self.backlog.len(), Ordering::Relaxed);
        if let Some(spill) = &mut self.spill {
            spill.touch();
        }
    }

    /// When [`USAGE_SEQ_FILE`] is due to be written, if it is: as soon as
    /// the numbers changed, then at most every [`SPILL_INTERVAL`].
    fn seq_due_at(&self) -> Option<Duration> {
        let file = self.seq_file.as_ref()?;
        lock_book(&self.seq)
            .dirty
            .then(|| file.written_at.map_or(Duration::ZERO, |at| at + SPILL_INTERVAL))
    }

    /// How long until the backlog file or the number file is due.
    fn file_wait(&self) -> Option<Duration> {
        let due = [
            self.spill.as_ref().and_then(Spill::due_at),
            self.seq_due_at(),
        ]
        .into_iter()
        .flatten()
        .min()?;
        Some(due.saturating_sub(self.clock.now()))
    }

    /// Write whichever of the backlog file and the number file is due.
    async fn write_due_files(&mut self) {
        let now = self.clock.now();
        if self.spill.as_ref().and_then(Spill::due_at).is_some_and(|due| due <= now) {
            self.write_spill().await;
        }
        if self.seq_due_at().is_some_and(|due| due <= now) {
            self.write_seq().await;
        }
    }

    /// Wait until the backlog holds an item and no failed post's wait is
    /// pending, taking items from the queue and writing the backlog file as
    /// they come due meanwhile. `false`: the queue is closed and nothing is
    /// left to post.
    async fn wait_for_post(&mut self) -> bool {
        let clock = self.clock.clone();
        loop {
            if self.retry_at.is_some_and(|at| clock.now() >= at) {
                self.retry_at = None;
            }
            if !self.backlog.is_empty() && self.retry_at.is_none() {
                return true;
            }
            if self.closed && self.backlog.is_empty() {
                return false;
            }
            let retry_wait = self
                .retry_at
                .filter(|_| !self.backlog.is_empty())
                .map(|at| at.saturating_sub(clock.now()));
            let file_wait = self.file_wait();
            tokio::select! {
                biased;
                received = self.receiver.recv(), if !self.closed => self.accept(received),
                () = sleep_for(clock.as_ref(), retry_wait) => self.retry_at = None,
                () = sleep_for(clock.as_ref(), file_wait) => self.write_due_files().await,
            }
        }
    }

    /// Post `batch`, taking items from the queue and writing the backlog
    /// file as it comes due while the post is in flight, so a post that
    /// takes up to the client's limit never leaves the queue to fill.
    async fn post(&mut self, batch: &LlmProxyUsageBatch) -> anyhow::Result<PostAnswer> {
        let poster = self.poster.clone();
        let clock = self.clock.clone();
        let post = poster.post(batch);
        tokio::pin!(post);
        loop {
            let file_wait = self.file_wait();
            tokio::select! {
                biased;
                result = &mut post => return result,
                received = self.receiver.recv(), if !self.closed => self.accept(received),
                () = sleep_for(clock.as_ref(), file_wait) => self.write_due_files().await,
            }
        }
    }

    /// Act on the outcome of posting `batch`; `true` when the task should
    /// stop (the queue is closed and the hub does not take posts).
    async fn settle(
        &mut self,
        batch: &LlmProxyUsageBatch,
        result: anyhow::Result<PostAnswer>,
    ) -> bool {
        let count = batch.items.len();
        let outcome = PostOutcome::of(&result);
        let problem = problem_text(&result);
        if !outcome.retryable() {
            if self.failures > 0 {
                tracing::info!(
                    failed_posts = self.failures,
                    held = self.backlog.len(),
                    "the Agent Harbor server answers usage posts again"
                );
            }
            self.failures = 0;
            self.retry_at = None;
        }
        match outcome {
            PostOutcome::Taken => self.backlog.delivered(),
            PostOutcome::Refused(status) => {
                if !self.refusal_logged.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        status,
                        problem,
                        "the Agent Harbor server refuses this proxy's usage records; \
                         mint its service token with --scope llm-usage:write so \
                         devices see their sessions' usage live"
                    );
                } else {
                    tracing::debug!(status, problem, count, "usage records refused again");
                }
                let tally = self.backlog.discard_in_flight();
                self.count_refused(tally.items());
            }
            PostOutcome::ItemInvalid if self.backlog.in_flight > 1 => {
                tracing::info!(
                    status = 400,
                    problem,
                    count,
                    "the server refused one malformed usage record of a batch; posting its \
                     halves to isolate it"
                );
                let dropped = self.backlog.split_in_flight();
                self.count_backlog_drops(dropped);
            }
            PostOutcome::ItemInvalid | PostOutcome::Rejected(_) => {
                let status = result.as_ref().map_or(0, |answer| answer.status);
                tracing::warn!(
                    status,
                    problem,
                    count,
                    "the server did not take usage records"
                );
                let tally = self.backlog.discard_in_flight();
                self.count_refused(tally.items());
                log_rejected(&tally, &format!("HTTP {status}"));
            }
            PostOutcome::Transient(_) | PostOutcome::NoAnswer => {
                self.failures = self.failures.saturating_add(1);
                let attempt = self.failures;
                match outcome {
                    PostOutcome::Transient(status) => tracing::warn!(
                        status,
                        problem,
                        count,
                        attempt,
                        "the server did not take usage records"
                    ),
                    _ => {
                        // `{error:#}` prints the whole chain: whether the
                        // post timed out, was refused or was reset is in its
                        // causes.
                        let error =
                            result.err().map(|error| format!("{error:#}")).unwrap_or_default();
                        tracing::warn!(
                            error,
                            count,
                            attempt,
                            "posting usage records to the server failed"
                        );
                    }
                }
                let dropped = self.backlog.release();
                self.count_backlog_drops(dropped);
                self.retry_at = Some(self.clock.now() + self.retry.backoff(self.failures));
                if let Some(spill) = &mut self.spill {
                    spill.arm();
                }
                self.backlog_changed();
                if self.closed {
                    // No item comes any more and the hub does not answer:
                    // keep what is held for the next start, and stop.
                    self.write_spill().await;
                    return true;
                }
                return false;
            }
        }
        self.backlog_changed();
        false
    }

    /// Log what the backlog dropped for room since the last line (at most
    /// one line per post).
    fn log_backlog_drops(&mut self) {
        let tally = self.backlog.take_dropped();
        if tally.is_empty() {
            return;
        }
        tracing::warn!(
            records = tally.records,
            notices = tally.notices,
            sessions = tally.sessions.len(),
            session_ids = %tally.session_ids(),
            dropped_in_all = self.counters.backlog_dropped.load(Ordering::Relaxed),
            held = self.backlog.len(),
            "the usage record backlog is full; dropped its oldest items"
        );
    }

    /// Load the backlog file a previous feed kept, if any, in front of
    /// everything this feed takes.
    async fn load_spill(&mut self) {
        let Some(spill) = &self.spill else {
            return;
        };
        let path = spill.path.clone();
        let max_bytes = spill.max_file_bytes;
        let read = {
            let path = path.clone();
            tokio::task::spawn_blocking(move || read_spill(&path, max_bytes))
                .await
                .unwrap_or_else(|error| SpillRead::Unusable(format!("reader failed: {error}")))
        };
        match read {
            SpillRead::Missing => {}
            SpillRead::Unusable(reason) => {
                tracing::warn!(
                    path = %path.display(),
                    reason,
                    "the usage record backlog file cannot be used; removed, starting with an \
                     empty backlog"
                );
                // Its item count is unknown: one, so the loss shows.
                self.count_backlog_file_drops(1);
                remove_spill_file(&path).await;
            }
            SpillRead::Loaded { items, malformed } => {
                let listed = items.len() + malformed;
                for item in items {
                    self.hold(item);
                }
                self.count_backlog_file_drops(malformed);
                if malformed > 0 {
                    tracing::warn!(
                        path = %path.display(),
                        malformed,
                        listed,
                        "dropped malformed items of the usage record backlog file"
                    );
                }
                tracing::info!(
                    path = %path.display(),
                    loaded = self.backlog.len(),
                    listed,
                    "loaded the usage record backlog a previous start kept; posting it first"
                );
                if let Some(spill) = &mut self.spill {
                    // The file lists what is held: it is rewritten only once
                    // the backlog changes, and removed once it is empty.
                    spill.armed = true;
                    spill.dirty = malformed > 0 || self.backlog.dropped.items() > 0;
                }
                self.log_backlog_drops();
                self.sync_spill().await;
            }
        }
    }

    /// Write the backlog file now (atomically, mode `0600`), if there is one
    /// to keep.
    async fn write_spill(&mut self) {
        let now = self.clock.now();
        let Some(spill) = &mut self.spill else {
            return;
        };
        if !spill.armed {
            return;
        }
        let document = SpillDocumentOut {
            format: USAGE_BACKLOG_FORMAT,
            items: self.backlog.iter().collect(),
        };
        let bytes = match serde_json::to_vec(&document) {
            Ok(bytes) => bytes,
            Err(error) => {
                spill.written_at = Some(now);
                if !std::mem::replace(&mut spill.failing, true) {
                    tracing::warn!(%error, "cannot encode the usage record backlog file");
                }
                return;
            }
        };
        let written = write_owner_only(&spill.path, bytes).await;
        spill.written_at = Some(now);
        match written {
            Ok(()) => {
                spill.dirty = false;
                if std::mem::replace(&mut spill.failing, false) {
                    tracing::info!(
                        path = %spill.path.display(),
                        "the usage record backlog file is written again"
                    );
                }
            }
            Err(error) => {
                if !std::mem::replace(&mut spill.failing, true) {
                    tracing::warn!(
                        path = %spill.path.display(),
                        error,
                        "cannot write the usage record backlog file; a restart now loses what \
                         the backlog holds"
                    );
                }
            }
        }
    }

    /// Write [`USAGE_SEQ_FILE`] now (atomically, mode `0600`), forgetting
    /// the stale sessions first.
    async fn write_seq(&mut self) {
        let now = self.clock.now();
        let Some(file) = &mut self.seq_file else {
            return;
        };
        let encoded = {
            let mut book = lock_book(&self.seq);
            book.forget_stale(unix_now_s());
            book.dirty = false;
            serde_json::to_vec(&SeqDocument {
                format: USAGE_SEQ_FORMAT.to_string(),
                sessions: book.sessions.iter().map(|(id, entry)| (id.clone(), *entry)).collect(),
            })
        };
        file.written_at = Some(now);
        let written = match encoded {
            Ok(bytes) => write_owner_only(&file.path, bytes).await,
            Err(error) => Err(format!("cannot encode it: {error}")),
        };
        match written {
            Ok(()) => {
                if std::mem::replace(&mut file.failing, false) {
                    tracing::info!(
                        path = %file.path.display(),
                        "the usage record number file is written again"
                    );
                }
            }
            Err(error) => {
                // Not written: write it again when next due.
                lock_book(&self.seq).dirty = true;
                if !std::mem::replace(&mut file.failing, true) {
                    tracing::warn!(
                        path = %file.path.display(),
                        error,
                        "cannot write the usage record number file; a restart now numbers \
                         sessions from 1 again"
                    );
                }
            }
        }
    }

    /// Remove the backlog file once the backlog is empty.
    async fn sync_spill(&mut self) {
        let empty = self.backlog.is_empty();
        let Some(spill) = &mut self.spill else {
            return;
        };
        if spill.armed && empty {
            spill.armed = false;
            spill.dirty = false;
            spill.written_at = None;
            remove_spill_file(&spill.path).await;
        }
    }
}

/// Remove the backlog file at `path`; a missing one is fine, another failure
/// is logged.
async fn remove_spill_file(path: &Path) {
    let target = path.to_path_buf();
    let removed = tokio::task::spawn_blocking(move || match std::fs::remove_file(&target) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
        _ => Ok(()),
    })
    .await
    .unwrap_or_else(|error| Err(format!("remover failed: {error}")));
    if let Err(error) = removed {
        tracing::warn!(
            path = %path.display(),
            error,
            "cannot remove the usage record backlog file"
        );
    }
}

/// Log the items of a post a final answer (`answer`) dropped: how many
/// records and session notices it held, and which sessions they were for.
fn log_rejected(tally: &DropTally, answer: &str) {
    tracing::warn!(
        records = tally.records,
        notices = tally.notices,
        sessions = tally.sessions.len(),
        session_ids = %tally.session_ids(),
        answer,
        "the server did not take a batch of usage records; its records are dropped"
    );
}

#[cfg(test)]
mod tests {
    //! The forwarder against a recording poster and scripted ones (stand-ins
    //! for the server: what is under test is the queue, batching, the
    //! backlog, its bounds and file, refusal handling, re-posts, their waits
    //! and their logs, and an answer sequence such as "no answer, 503, 429,
    //! 200" or "refused for two minutes of tokio's paused clock, then 200"
    //! cannot be had from a real server on demand). The real server route
    //! has its own tests in `ah-rest-server`, and
    //! `tests/usage_feed_reposts.rs` drives the real forwarder and server
    //! client against the real server, through a port that refuses
    //! connections for two minutes and a relay that withholds an answer.

    use super::*;
    use crate::remote::state::write_atomic;
    use std::sync::Mutex;

    /// The most posts a test poster takes. No test here needs more than a
    /// few dozen. A forwarder that re-posts what was taken (or loops in some
    /// other way) gets answers at once from these posters, so it never
    /// yields, and the test's runtime never runs the test again or moves
    /// its paused clock: the test would hang until nextest's limit. Past
    /// this many posts the poster panics instead, which ends the forwarder's
    /// task, and the test fails on its own deadline.
    const POSTS_MAX: usize = 10_000;

    /// Record one post in `posts`, panicking past [`POSTS_MAX`].
    fn record_post<T>(posts: &Mutex<Vec<T>>, post: T) {
        let mut posts = posts.lock().expect("lock");
        assert!(
            posts.len() < POSTS_MAX,
            "more than {POSTS_MAX} posts: the forwarder loops"
        );
        posts.push(post);
    }

    #[derive(Debug, Default)]
    struct Recording {
        batches: Mutex<Vec<LlmProxyUsageBatch>>,
        status: u16,
    }

    impl Recording {
        fn new(status: u16) -> Arc<Self> {
            Arc::new(Self {
                status,
                ..Default::default()
            })
        }

        fn ids(&self) -> Vec<String> {
            ids_of(&self.batches.lock().expect("lock"))
        }
    }

    impl UsagePoster for Recording {
        fn post<'a>(
            &'a self,
            batch: &'a LlmProxyUsageBatch,
        ) -> BoxFuture<'a, anyhow::Result<PostAnswer>> {
            Box::pin(async move {
                record_post(&self.batches, batch.clone());
                Ok(self.status.into())
            })
        }
    }

    /// The request ids of `batches`' records, in post order.
    fn ids_of(batches: &[LlmProxyUsageBatch]) -> Vec<String> {
        batches
            .iter()
            .flat_map(|batch| batch.items.iter())
            .filter_map(|item| item.record.as_ref())
            .map(|record| record.request_id_str().into_owned())
            .collect()
    }

    fn item(id: &str) -> LlmProxyUsageItem {
        LlmProxyUsageItem {
            capture_session_id: "cs".into(),
            ah_session_id: "ses".into(),
            device_id: "dev".into(),
            token_sha256: "00".repeat(32),
            seq: None,
            record: Some(SessionLlmUsageEvent {
                request_id: id.as_bytes().to_vec(),
                ..Default::default()
            }),
        }
    }

    fn numbered(count: usize) -> Vec<String> {
        (0..count).map(|index| format!("r{index:03}")).collect()
    }

    /// An error as `ServerClient::post` returns it: the cause under the
    /// context it adds.
    fn post_error(cause: &str) -> anyhow::Error {
        anyhow::Error::new(std::io::Error::other(cause.to_string()))
            .context("post usage records to the Agent Harbor server")
    }

    /// Wait (on tokio's clock) until `done`, failing after `limit`.
    async fn until(limit: Duration, what: &str, mut done: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + limit;
        while !done() {
            assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn every_item_is_posted_once_in_order() {
        let poster = Recording::new(200);
        let forwarder = UsageForwarder::start(poster.clone(), 16);
        for id in ["a", "b", "c"] {
            forwarder.emit(item(id));
        }
        until(Duration::from_secs(10), "three records posted", || {
            poster.ids().len() >= 3
        })
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(poster.ids(), vec!["a", "b", "c"]);
        assert_eq!(forwarder.dropped(), 0);
        assert_eq!(forwarder.held(), 0);
    }

    /// The log lines written while `body` runs on this thread (and the tasks a
    /// current-thread runtime runs on it), without ANSI colours.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Captured {
        fn install(&self) -> tracing::subscriber::DefaultGuard {
            let writer = self.clone();
            tracing::subscriber::set_default(
                tracing_subscriber::fmt()
                    .with_ansi(false)
                    .with_max_level(tracing::Level::DEBUG)
                    .with_writer(move || writer.clone())
                    .finish(),
            )
        }

        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().expect("lock")).into_owned()
        }

        /// The lines containing `needle`.
        fn lines_with(&self, needle: &str) -> Vec<String> {
            self.text()
                .lines()
                .filter(|line| line.contains(needle))
                .map(str::to_string)
                .collect()
        }
    }

    /// The `name=N` field of a log line.
    fn field(line: &str, name: &str) -> usize {
        let prefix = format!("{name}=");
        line.split_whitespace()
            .find_map(|word| word.strip_prefix(prefix.as_str()))
            .and_then(|value| value.parse().ok())
            .unwrap_or_else(|| panic!("no {name}= in {line}"))
    }

    /// A poster that answers each post with the next of `answers` (the last
    /// one again once they run out), recording every batch it was given.
    #[derive(Debug)]
    struct Scripted {
        answers: Mutex<VecDeque<Result<u16, &'static str>>>,
        last: Result<u16, &'static str>,
        batches: Mutex<Vec<LlmProxyUsageBatch>>,
    }

    impl Scripted {
        fn new(answers: &[Result<u16, &'static str>]) -> Arc<Self> {
            Arc::new(Self {
                answers: Mutex::new(answers.iter().copied().collect()),
                last: *answers.last().expect("an answer"),
                batches: Mutex::new(Vec::new()),
            })
        }

        fn posts(&self) -> Vec<Vec<String>> {
            self.batches
                .lock()
                .expect("lock")
                .iter()
                .map(|batch| ids_of(std::slice::from_ref(batch)))
                .collect()
        }
    }

    impl UsagePoster for Scripted {
        fn post<'a>(
            &'a self,
            batch: &'a LlmProxyUsageBatch,
        ) -> BoxFuture<'a, anyhow::Result<PostAnswer>> {
            Box::pin(async move {
                record_post(&self.batches, batch.clone());
                let answer = self.answers.lock().expect("lock").pop_front().unwrap_or(self.last);
                answer.map(PostAnswer::from).map_err(post_error)
            })
        }
    }

    const FAST: RetryPolicy = RetryPolicy {
        first_backoff: Duration::from_millis(5),
        max_backoff: Duration::from_millis(20),
    };

    /// Wait until `poster` saw `posts` posts, then a little longer so a post
    /// that should not come would.
    async fn settle(poster: &Scripted, posts: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while poster.posts().len() < posts {
            assert!(
                tokio::time::Instant::now() < deadline,
                "posts: {:?}",
                poster.posts()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    /// A post that got no answer is logged with its whole error chain, so the
    /// cause (here a reset connection) is in the line, not only the context.
    #[tokio::test]
    async fn a_failed_post_logs_its_cause() {
        let log = Captured::default();
        let _guard = log.install();
        let poster = Scripted::new(&[Err("connection reset by peer"), Ok(200)]);
        let forwarder = UsageForwarder::start_with(poster.clone(), 16, FAST);
        forwarder.emit(item("a"));
        settle(&poster, 2).await;
        let text = log.text();
        let line = text
            .lines()
            .find(|line| line.contains("posting usage records to the server failed"))
            .unwrap_or_else(|| panic!("no failure line: {text}"));
        assert!(
            line.contains(
                "post usage records to the Agent Harbor server: connection reset by peer"
            ),
            "the line names the cause under its context: {line}"
        );
        assert!(line.contains("attempt=1"), "{line}");
        let resumed = log.lines_with("answers usage posts again");
        assert_eq!(resumed.len(), 1, "{text}");
        assert_eq!(field(&resumed[0], "failed_posts"), 1, "{}", resumed[0]);
    }

    /// A post with no answer, or a transient answer, is posted again, the same
    /// items, until the server takes it; nothing is dropped.
    #[tokio::test]
    async fn a_post_with_no_answer_is_posted_again_until_taken() {
        let log = Captured::default();
        let _guard = log.install();
        let poster = Scripted::new(&[Err("operation timed out"), Ok(503), Ok(429), Ok(200)]);
        let forwarder = UsageForwarder::start_with(poster.clone(), 16, FAST);
        forwarder.emit(item("a"));
        forwarder.emit(item("b"));
        settle(&poster, 4).await;
        let posts = poster.posts();
        assert_eq!(posts.len(), 4, "{posts:?}");
        assert!(
            posts.iter().all(|post| post == &posts[0]),
            "the same items: {posts:?}"
        );
        assert_eq!(posts[0], vec!["a", "b"], "{posts:?}");
        assert!(!log.text().contains("dropped"), "{}", log.text());
        assert_eq!(forwarder.held(), 0);
    }

    /// The hub of 2026-11-22: every connection refused for two minutes of
    /// tokio's paused clock, while records keep coming, then answered. Every
    /// record is posted to the server that takes it exactly once, in order,
    /// and nothing is dropped. With the earlier five-post limit (about 15 s)
    /// every record of the first 105 s was given up.
    #[tokio::test(start_paused = true)]
    async fn a_hub_down_for_two_minutes_loses_nothing() {
        let log = Captured::default();
        let _guard = log.install();
        let poster = Outage::new(Duration::from_secs(120), Duration::ZERO);
        let forwarder = UsageForwarder::start_configured(poster.clone(), UsageFeedConfig::new(64));
        let ids = numbered(20);
        // One record every 7 s: the first at the outage's start, the last
        // (133 s) after it.
        for id in &ids {
            forwarder.emit(item(id));
            tokio::time::sleep(Duration::from_secs(7)).await;
        }
        until(Duration::from_secs(600), "the backlog delivered", || {
            forwarder.held() == 0 && poster.taken_ids().len() >= ids.len()
        })
        .await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(poster.taken_ids(), ids, "every record once, in order");
        // Vacuity: the outage outlasted the old re-post window, and the
        // posts in it really failed.
        let refused = poster.refused_at();
        assert!(
            refused.len() > 5,
            "more refused posts than the old limit: {refused:?}"
        );
        let first = refused.first().copied().expect("a refused post");
        let last = refused.last().copied().expect("a refused post");
        assert!(
            last - first >= Duration::from_secs(90),
            "refused for far longer than the old 15 s window: {refused:?}"
        );
        assert_eq!(forwarder.dropped(), 0);
        assert_eq!(forwarder.backlog_dropped(), 0);
        let text = log.text();
        assert!(
            !text.contains("dropped"),
            "nothing logged as dropped: {text}"
        );
        assert!(
            text.contains("Connection refused"),
            "the failures were refusals: {text}"
        );
    }

    /// A poster for an outage: every post until `outage` has passed on
    /// tokio's clock (from the poster's creation) is refused, each after
    /// `post_takes`; later posts are taken. It records when each post was
    /// made, what each taken post carried and when the refused ones failed.
    #[derive(Debug)]
    struct Outage {
        start: tokio::time::Instant,
        outage: Duration,
        post_takes: Duration,
        posts: Mutex<Vec<(Duration, bool, LlmProxyUsageBatch)>>,
    }

    impl Outage {
        fn new(outage: Duration, post_takes: Duration) -> Arc<Self> {
            Arc::new(Self {
                start: tokio::time::Instant::now(),
                outage,
                post_takes,
                posts: Mutex::new(Vec::new()),
            })
        }

        /// When each post started, and whether it was taken.
        fn post_times(&self) -> Vec<(Duration, bool)> {
            self.posts
                .lock()
                .expect("lock")
                .iter()
                .map(|(at, taken, _)| (*at, *taken))
                .collect()
        }

        fn refused_at(&self) -> Vec<Duration> {
            self.post_times()
                .into_iter()
                .filter(|(_, taken)| !taken)
                .map(|(at, _)| at)
                .collect()
        }

        fn taken_ids(&self) -> Vec<String> {
            let taken: Vec<LlmProxyUsageBatch> = self
                .posts
                .lock()
                .expect("lock")
                .iter()
                .filter(|(_, taken, _)| *taken)
                .map(|(_, _, batch)| batch.clone())
                .collect();
            ids_of(&taken)
        }
    }

    impl UsagePoster for Outage {
        fn post<'a>(
            &'a self,
            batch: &'a LlmProxyUsageBatch,
        ) -> BoxFuture<'a, anyhow::Result<PostAnswer>> {
            Box::pin(async move {
                let at = self.start.elapsed();
                let taken = at >= self.outage;
                record_post(&self.posts, (at, taken, batch.clone()));
                if taken {
                    return Ok(200.into());
                }
                tokio::time::sleep(self.post_takes).await;
                Err(post_error(
                    "tcp connect error: Connection refused (os error 111)",
                ))
            })
        }
    }

    /// The waits between failed posts double from 1 s and stop at 30 s, and
    /// once the hub answers the rest of the backlog goes at once.
    #[tokio::test(start_paused = true)]
    async fn the_backoff_is_capped_and_posting_resumes_when_the_hub_answers() {
        let poster = Outage::new(Duration::from_secs(300), Duration::ZERO);
        let forwarder =
            UsageForwarder::start_configured(poster.clone(), UsageFeedConfig::new(2048));
        // More than two posts' worth, so the drain after the outage takes
        // several posts.
        let ids = numbered(1200);
        for id in &ids {
            forwarder.emit(item(id));
        }
        until(Duration::from_secs(900), "the backlog delivered", || {
            forwarder.held() == 0 && poster.taken_ids().len() >= ids.len()
        })
        .await;
        let times = poster.post_times();
        let refused: Vec<Duration> =
            times.iter().filter(|(_, taken)| !taken).map(|(at, _)| *at).collect();
        let gaps: Vec<u64> = refused.windows(2).map(|pair| (pair[1] - pair[0]).as_secs()).collect();
        assert_eq!(&gaps[..6], &[1, 2, 4, 8, 16, 30], "{gaps:?}");
        assert!(
            gaps.iter().all(|gap| *gap <= 30),
            "capped at 30 s: {gaps:?}"
        );
        assert!(
            refused.len() >= 12,
            "refused through the outage: {refused:?}"
        );
        let taken: Vec<Duration> =
            times.iter().filter(|(_, taken)| *taken).map(|(at, _)| *at).collect();
        assert_eq!(
            taken.len(),
            3,
            "1200 items in posts of at most 500: {times:?}"
        );
        let last_refused = *refused.last().expect("refused");
        assert!(
            taken[0] - last_refused <= Duration::from_secs(30),
            "the first post after the outage within the cap: {times:?}"
        );
        assert!(
            taken[0] >= Duration::from_secs(300),
            "taken only once the hub answers: {times:?}"
        );
        assert_eq!(
            taken[2], taken[0],
            "the rest of the backlog goes at once: {times:?}"
        );
        assert_eq!(poster.taken_ids(), ids);
    }

    /// The queue never fills while the hub is down: the task takes items
    /// from it while it waits between posts and while a post is in flight
    /// (here each refused post takes 10 s, as a post to a hub that never
    /// answers takes the client's limit).
    #[tokio::test(start_paused = true)]
    async fn the_queue_keeps_draining_while_the_hub_is_down() {
        let poster = Outage::new(Duration::from_secs(90), Duration::from_secs(10));
        let forwarder = UsageForwarder::start_configured(poster.clone(), UsageFeedConfig::new(4));
        let ids = numbered(60);
        for id in &ids {
            forwarder.emit(item(id));
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        until(Duration::from_secs(600), "the backlog delivered", || {
            forwarder.held() == 0 && poster.taken_ids().len() >= ids.len()
        })
        .await;
        assert_eq!(forwarder.dropped(), 0, "the queue of 4 never filled");
        assert_eq!(poster.taken_ids(), ids);
        // Vacuity: posts were in flight for 10 s and the waits grew past the
        // queue's room, so a task that does not drain meanwhile drops.
        let refused = poster.refused_at();
        assert!(
            refused.windows(2).any(|pair| pair[1] - pair[0] > Duration::from_secs(10)),
            "{refused:?}"
        );
    }

    /// FHA-M5 (`specs/LLM-Request-Capture.md` LRC-AREQ1, "Remote proxy"): the
    /// backlog is sized for a hub stop of `--cutover-buffer` at 200 records a
    /// minute, x2, but never below the floor it had before the setting. The
    /// default 30 minutes (12,000 items) keeps the floor, and so does
    /// anything up to about 82 minutes.
    #[test]
    fn the_default_cutover_buffer_keeps_the_floor() {
        let floor = BacklogBounds::default();
        assert_eq!(
            (floor.max_items, floor.max_bytes),
            (32_768, 32 * 1024 * 1024)
        );
        for buffer in [CUTOVER_BUFFER_DEFAULT, Duration::from_secs(81 * 60)] {
            let sizing = BacklogBounds::for_cutover(buffer);
            assert_eq!(sizing.bounds, floor, "{buffer:?}");
            assert!(!sizing.capped(), "{buffer:?}");
        }
        assert_eq!(CUTOVER_BUFFER_DEFAULT, Duration::from_secs(30 * 60));
        // Vacuity: past the floor the formula takes over.
        assert_eq!(
            BacklogBounds::for_cutover(Duration::from_secs(82 * 60)).bounds.max_items,
            32_800
        );
    }

    /// Two hours of a hub stop: 48,000 items (120 x 200 x 2) and 48,000 KiB
    /// (46.9 MiB), under the cap.
    #[test]
    fn a_two_hour_cutover_buffer_holds_48000_items_and_46_9_mib() {
        let sizing = BacklogBounds::for_cutover(Duration::from_secs(2 * 60 * 60));
        assert_eq!(
            sizing.bounds,
            BacklogBounds {
                max_items: 48_000,
                max_bytes: 48_000 * 1024,
            }
        );
        assert!(!sizing.capped());
        assert_eq!(sizing.needed, sizing.bounds);
    }

    /// A day's buffer would need 576,000 items and 562.5 MiB: it gets the cap,
    /// 262,144 items and 256 MiB, and says what it would have needed.
    #[test]
    fn a_24_hour_cutover_buffer_gets_the_cap() {
        let sizing = BacklogBounds::for_cutover(CUTOVER_BUFFER_MAX);
        assert_eq!(
            sizing.bounds,
            BacklogBounds {
                max_items: 262_144,
                max_bytes: 256 * 1024 * 1024,
            }
        );
        assert!(sizing.capped());
        assert_eq!(
            sizing.needed,
            BacklogBounds {
                max_items: 576_000,
                max_bytes: 576_000 * 1024,
            }
        );
        assert_eq!(CUTOVER_BUFFER_MAX, Duration::from_secs(24 * 60 * 60));
    }

    /// The setting's grammar is the daemon's `[hub] cutover-buffer`'s: a whole
    /// number of `s`, `m` or `h`, from 1 minute to 24 hours.
    #[test]
    fn the_cutover_buffer_reads_the_hub_grammar() {
        for (text, secs) in [("30m", 1800), ("60s", 60), ("2h", 7200), ("24h", 86_400)] {
            assert_eq!(
                parse_cutover_buffer(text),
                Ok(Duration::from_secs(secs)),
                "{text}"
            );
        }
        for text in ["59s", "25h", "", "30", "m", "1.5h", "-1m", "30 m", "1d"] {
            assert!(parse_cutover_buffer(text).is_err(), "{text:?}");
        }
    }

    /// A hub stop of the whole `--cutover-buffer`, with records arriving at the
    /// stated rate with its headroom (400 a minute), loses none: every record
    /// is delivered once, in order, when the hub answers. Two hours is the
    /// case that shows it, 48,000 records, since below about 82 minutes the
    /// floor alone would hold them.
    #[tokio::test(start_paused = true)]
    async fn a_hub_stop_of_the_cutover_buffer_drops_no_usage_record() {
        let buffer = Duration::from_secs(2 * 60 * 60);
        let per_minute = USAGE_RECORDS_PER_MINUTE * USAGE_BACKLOG_HEADROOM;
        let poster = Outage::new(buffer, Duration::ZERO);
        let forwarder = UsageForwarder::start_configured(
            poster.clone(),
            UsageFeedConfig {
                bounds: BacklogBounds::for_cutover(buffer).bounds,
                ..UsageFeedConfig::new(USAGE_QUEUE_CAPACITY)
            },
        );
        let minutes = buffer.as_secs() / 60;
        let ids = numbered(usize::try_from(minutes * per_minute).expect("fits"));
        for minute in ids.chunks(usize::try_from(per_minute).expect("fits")) {
            for id in minute {
                forwarder.emit(item(id));
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        // Wait for the backlog to empty, not for every record: a backlog
        // that dropped some never delivers them all, and the assertions
        // below say so at once.
        until(buffer * 2, "the backlog delivered", || {
            forwarder.held() == 0 && !poster.taken_ids().is_empty()
        })
        .await;
        assert_eq!(
            forwarder.backlog_dropped(),
            0,
            "a stop of the buffer drops nothing"
        );
        assert_eq!(forwarder.dropped(), 0);
        assert_eq!(poster.taken_ids(), ids, "every record once, in order");
        // Vacuity: the records outnumber the floor, so the floor alone drops.
        assert!(ids.len() > BacklogBounds::default().max_items);
    }

    /// Past the bound, today's behaviour: the oldest records are dropped
    /// first, counted (`usage_feed_dropped_total{reason="backlog_full"}`) and
    /// logged, exactly as many as did not fit.
    #[tokio::test(start_paused = true)]
    async fn past_the_cutover_bound_drops_are_counted_and_logged() {
        let log = Captured::default();
        let _guard = log.install();
        let buffer = Duration::from_secs(2 * 60 * 60);
        let bounds = BacklogBounds::for_cutover(buffer).bounds;
        // The hub stays down until every record is in, so all of the excess
        // meets a full backlog (they take about 123 minutes at 400 a minute).
        let poster = Outage::new(buffer * 2, Duration::ZERO);
        let forwarder = UsageForwarder::start_configured(
            poster.clone(),
            UsageFeedConfig {
                bounds,
                ..UsageFeedConfig::new(USAGE_QUEUE_CAPACITY)
            },
        );
        let excess = 1000;
        let ids = numbered(bounds.max_items + excess);
        for minute in ids.chunks(400) {
            for id in minute {
                forwarder.emit(item(id));
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        until(buffer * 3, "the backlog delivered", || {
            forwarder.held() == 0 && !poster.taken_ids().is_empty()
        })
        .await;
        assert_eq!(forwarder.backlog_dropped(), excess as u64);
        assert_eq!(
            poster.taken_ids(),
            ids[excess..].to_vec(),
            "the oldest went first"
        );
        let logged: usize = log
            .lines_with("the usage record backlog is full")
            .iter()
            .map(|line| field(line, "records"))
            .sum();
        assert_eq!(logged, excess, "every drop logged");
    }

    /// A backlog over its bound drops its oldest items, counts them and logs
    /// them; the newest are delivered once the hub answers.
    #[tokio::test(start_paused = true)]
    async fn an_overflowing_backlog_drops_the_oldest_and_logs_them() {
        let log = Captured::default();
        let _guard = log.install();
        let poster = Outage::new(Duration::from_secs(60), Duration::ZERO);
        let forwarder = UsageForwarder::start_configured(
            poster.clone(),
            UsageFeedConfig {
                bounds: BacklogBounds {
                    max_items: 5,
                    max_bytes: usize::MAX,
                },
                ..UsageFeedConfig::new(64)
            },
        );
        let ids = numbered(12);
        for id in &ids {
            forwarder.emit(item(id));
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        until(Duration::from_secs(600), "the backlog delivered", || {
            forwarder.held() == 0 && !poster.taken_ids().is_empty()
        })
        .await;
        assert_eq!(poster.taken_ids(), ids[7..].to_vec(), "the newest five");
        assert_eq!(forwarder.backlog_dropped(), 7);
        let lines = log.lines_with("the usage record backlog is full");
        assert!(!lines.is_empty(), "{}", log.text());
        let logged: usize = lines.iter().map(|line| field(line, "records")).sum();
        assert_eq!(logged, 7, "{lines:?}");
        assert!(
            lines.iter().all(|line| line.contains("session_ids=ses")),
            "{lines:?}"
        );
        assert!(
            lines.len() <= poster.post_times().len(),
            "at most one line per post: {lines:?}"
        );
    }

    /// The byte bound drops the oldest items too.
    #[tokio::test(start_paused = true)]
    async fn the_byte_bound_drops_the_oldest_too() {
        let poster = Outage::new(Duration::from_secs(30), Duration::ZERO);
        // The backlog holds each record as the forwarder numbered it (seq 1-8,
        // one digit each).
        let size = json_size(&LlmProxyUsageItem {
            seq: Some(1),
            ..item("r000")
        });
        let forwarder = UsageForwarder::start_configured(
            poster.clone(),
            UsageFeedConfig {
                bounds: BacklogBounds {
                    max_items: usize::MAX,
                    max_bytes: 3 * size,
                },
                ..UsageFeedConfig::new(64)
            },
        );
        let ids = numbered(8);
        for id in &ids {
            forwarder.emit(item(id));
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        until(Duration::from_secs(600), "the backlog delivered", || {
            forwarder.held() == 0 && !poster.taken_ids().is_empty()
        })
        .await;
        assert_eq!(poster.taken_ids(), ids[5..].to_vec(), "the newest three");
        assert_eq!(forwarder.backlog_dropped(), 5);
    }

    /// A post holds at most 500 items and 1 MiB of JSON.
    #[test]
    fn a_post_is_bounded_by_items_and_bytes() {
        let mut backlog = Backlog::new(BacklogBounds::default());
        for id in numbered(600) {
            backlog.push(item(&id));
        }
        assert_eq!(backlog.take_batch().items.len(), LLM_PROXY_USAGE_BATCH_MAX);
        backlog.release();
        let mut large = Backlog::new(BacklogBounds::default());
        let mut big = item("big");
        if let Some(record) = &mut big.record {
            record.model = vec![b'm'; 300 * 1024];
        }
        for _ in 0..5 {
            large.push(big.clone());
        }
        let batch = large.take_batch();
        assert_eq!(batch.items.len(), 3, "three of about 300 KiB fit in 1 MiB");
        let mut huge = Backlog::new(BacklogBounds::default());
        let mut alone = item("alone");
        if let Some(record) = &mut alone.record {
            record.model = vec![b'm'; 2 * POST_BYTES_MAX];
        }
        huge.push(alone);
        assert_eq!(huge.take_batch().items.len(), 1, "a larger item goes alone");
    }

    /// A paused current-thread runtime of its own, so a test can drop it in
    /// the middle of an outage as a crash would end the proxy: its tasks
    /// stop where they are, with nothing run on the way out.
    fn paused_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .expect("runtime")
    }

    fn with_state_dir(dir: &Path, capacity: usize) -> UsageFeedConfig {
        UsageFeedConfig {
            state_dir: Some(dir.to_path_buf()),
            ..UsageFeedConfig::new(capacity)
        }
    }

    /// The request ids the backlog file lists.
    fn file_ids(path: &Path) -> Vec<String> {
        let text = std::fs::read_to_string(path).expect("read the backlog file");
        let document: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        assert_eq!(document["format"], USAGE_BACKLOG_FORMAT);
        document["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["record"]["requestId"].as_str().expect("requestId").to_string())
            .collect()
    }

    /// A proxy that crashes during an outage keeps its backlog in the state
    /// directory: the next start posts it first, each record once, and
    /// removes the file once it is delivered.
    #[test]
    fn a_restart_delivers_the_kept_backlog_exactly_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(USAGE_BACKLOG_FILE);
        let before = Scripted::new(&[Ok(200), Err("tcp connect error: Connection refused")]);
        {
            let runtime = paused_runtime();
            runtime.block_on(async {
                let forwarder = UsageForwarder::start_configured(
                    before.clone(),
                    with_state_dir(dir.path(), 16),
                );
                forwarder.emit(item("delivered"));
                settle(&before, 1).await;
                for id in ["b", "c", "d"] {
                    forwarder.emit(item(id));
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                tokio::time::sleep(SPILL_INTERVAL * 2).await;
                assert_eq!(forwarder.held(), 3);
            });
            // Vacuity: the file lists the backlog, the delivered record not.
            assert_eq!(file_ids(&path), vec!["b", "c", "d"]);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
            // The crash: the runtime and its tasks end here.
        }
        assert_eq!(before.posts()[0], vec!["delivered"]);
        let after = Recording::new(200);
        let runtime = paused_runtime();
        runtime.block_on(async {
            let forwarder =
                UsageForwarder::start_configured(after.clone(), with_state_dir(dir.path(), 16));
            forwarder.emit(item("e"));
            until(
                Duration::from_secs(60),
                "the kept backlog delivered",
                || after.ids().len() >= 4,
            )
            .await;
            tokio::time::sleep(Duration::from_secs(60)).await;
            assert_eq!(forwarder.held(), 0);
        });
        assert_eq!(
            after.ids(),
            vec!["b", "c", "d", "e"],
            "kept first, once each"
        );
        assert!(
            !path.exists(),
            "the file is removed once the backlog is delivered"
        );
    }

    /// Without failed posts nothing is written: the file is for outages.
    #[tokio::test(start_paused = true)]
    async fn a_hub_that_answers_leaves_no_backlog_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let poster = Recording::new(200);
        let forwarder =
            UsageForwarder::start_configured(poster.clone(), with_state_dir(dir.path(), 16));
        for id in ["a", "b"] {
            forwarder.emit(item(id));
            tokio::time::sleep(SPILL_INTERVAL * 2).await;
        }
        assert_eq!(poster.ids(), vec!["a", "b"]);
        assert!(!dir.path().join(USAGE_BACKLOG_FILE).exists());
    }

    /// A backlog file that cannot be used is logged and removed, and the
    /// feed starts with an empty backlog and works; a malformed item costs
    /// only itself.
    #[tokio::test(start_paused = true)]
    async fn a_corrupt_backlog_file_is_discarded_with_a_log() {
        let good = serde_json::to_string(&item("kept")).expect("item");
        let bounds = BacklogBounds {
            max_items: 64,
            max_bytes: 4096,
        };
        let cases: Vec<(&str, String, Option<u32>)> = vec![
            ("not JSON", "{\"format\": \"ah-usage-b".to_string(), None),
            (
                "another format",
                r#"{"format": "ah-usage-backlog/v0", "items": []}"#.to_string(),
                None,
            ),
            (
                "larger than twice the byte bound",
                format!(
                    r#"{{"format": "{USAGE_BACKLOG_FORMAT}", "items": [{good}], "pad": "{}"}}"#,
                    "x".repeat(9000)
                ),
                None,
            ),
            (
                "readable by others",
                format!(r#"{{"format": "{USAGE_BACKLOG_FORMAT}", "items": [{good}]}}"#),
                Some(0o644),
            ),
        ];
        for (case, contents, mode) in cases {
            let log = Captured::default();
            let _guard = log.install();
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join(USAGE_BACKLOG_FILE);
            write_atomic(&path, contents.as_bytes(), 0o600).expect("write");
            #[cfg(unix)]
            if let Some(mode) = mode {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
                    .expect("chmod");
            }
            #[cfg(not(unix))]
            if mode.is_some() {
                continue;
            }
            let poster = Recording::new(200);
            let forwarder = UsageForwarder::start_configured(
                poster.clone(),
                UsageFeedConfig {
                    bounds,
                    ..with_state_dir(dir.path(), 16)
                },
            );
            forwarder.emit(item("new"));
            until(Duration::from_secs(10), case, || !poster.ids().is_empty()).await;
            assert_eq!(poster.ids(), vec!["new"], "{case}: nothing loaded");
            assert_eq!(
                log.lines_with("backlog file cannot be used").len(),
                1,
                "{case}: {}",
                log.text()
            );
            assert!(!path.exists(), "{case}: removed");
            assert_eq!(
                forwarder.drops(),
                FeedDrops {
                    backlog_file: 1,
                    ..FeedDrops::default()
                },
                "{case}: an unusable file counts one"
            );
        }

        // One malformed item among good ones: dropped and counted.
        let log = Captured::default();
        let _guard = log.install();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(USAGE_BACKLOG_FILE);
        let contents = format!(
            r#"{{"format": "{USAGE_BACKLOG_FORMAT}", "items": [{good}, {{"capture_session_id": 7}}]}}"#
        );
        write_atomic(&path, contents.as_bytes(), 0o600).expect("write");
        let poster = Recording::new(200);
        let forwarder =
            UsageForwarder::start_configured(poster.clone(), with_state_dir(dir.path(), 16));
        forwarder.emit(item("new"));
        until(Duration::from_secs(10), "posted", || {
            poster.ids().len() >= 2
        })
        .await;
        assert_eq!(poster.ids(), vec!["kept", "new"]);
        let malformed = log.lines_with("dropped malformed items");
        assert_eq!(malformed.len(), 1, "{}", log.text());
        assert_eq!(field(&malformed[0], "malformed"), 1);
        assert_eq!(
            forwarder.drops().backlog_file,
            1,
            "the malformed item is counted"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!path.exists(), "removed once delivered");
    }

    /// A refusal or a rejection is final: posted once, and the next item is
    /// posted afresh. A `400` is final too when its body has a code other
    /// than [`USAGE_ITEM_INVALID_CODE`] (`tests/usage_feed_seq.rs`,
    /// `a_400_with_another_code_is_not_bisected`); a `400` or `422` with no
    /// code to a batch carrying `seq` is first posted once more without it
    /// (`an_old_hub_gets_every_record_without_seq` there).
    #[tokio::test]
    async fn a_refused_or_rejected_post_is_not_posted_again() {
        for status in [401u16, 403, 404, 413] {
            let poster = Scripted::new(&[Ok(status), Ok(200)]);
            let forwarder = UsageForwarder::start_with(poster.clone(), 16, FAST);
            forwarder.emit(item("a"));
            settle(&poster, 1).await;
            assert_eq!(poster.posts().len(), 1, "HTTP {status} is posted once");
            forwarder.emit(item("next"));
            settle(&poster, 2).await;
            assert_eq!(poster.posts()[1], vec!["next"], "HTTP {status}");
            assert_eq!(forwarder.held(), 0);
        }
    }

    /// A rejected post's items are logged with what they held.
    #[tokio::test]
    async fn a_rejected_post_is_logged_with_its_records() {
        let log = Captured::default();
        let _guard = log.install();
        let poster = Scripted::new(&[Ok(400)]);
        let forwarder = UsageForwarder::start_with(poster.clone(), 16, FAST);
        forwarder.emit(item("lost"));
        settle(&poster, 1).await;
        let lines = log.lines_with("did not take a batch of usage records");
        assert_eq!(lines.len(), 1, "{}", log.text());
        for field in [
            "records=1",
            "notices=0",
            "sessions=1",
            "session_ids=ses",
            "HTTP 400",
        ] {
            assert!(lines[0].contains(field), "{field} in {}", lines[0]);
        }
    }

    #[test]
    fn the_backoff_doubles_up_to_its_bound() {
        let retry = RetryPolicy::default();
        let waits: Vec<u64> = (1..=8).map(|failures| retry.backoff(failures).as_secs()).collect();
        assert_eq!(waits, vec![1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(retry.backoff(u32::MAX), Duration::from_secs(30));
    }

    #[tokio::test]
    async fn a_full_queue_drops_and_counts_without_blocking() {
        // A poster that never answers keeps the first item in flight.
        #[derive(Debug)]
        struct Stuck;
        impl UsagePoster for Stuck {
            fn post<'a>(
                &'a self,
                _batch: &'a LlmProxyUsageBatch,
            ) -> BoxFuture<'a, anyhow::Result<PostAnswer>> {
                Box::pin(futures::future::pending())
            }
        }
        let forwarder = UsageForwarder::start(Arc::new(Stuck), 2);
        forwarder.emit(item("in-flight"));
        tokio::time::sleep(Duration::from_millis(50)).await;
        // Emitted without yielding, so the task cannot take any of them
        // before the queue of 2 is full.
        for id in ["q1", "q2", "over-1", "over-2"] {
            forwarder.emit(item(id));
        }
        assert_eq!(forwarder.dropped(), 2);
    }

    /// The record numbers of `batches`' records, in post order.
    fn seqs_of(batches: &[LlmProxyUsageBatch]) -> Vec<Option<u64>> {
        batches
            .iter()
            .flat_map(|batch| batch.items.iter())
            .filter(|item| item.record.is_some())
            .map(|item| item.seq)
            .collect()
    }

    /// LSM8-D16 / M2f `a_dropped_record_leaves_a_counted_hole`: records are
    /// numbered when they are produced, so records 1-4, where the queue is
    /// full at record 2 and the hub answers the post holding record 4 with a
    /// final `413`, reach the hub as 1 and 3 taken; one `queue_full` and one
    /// `refused` are counted. Control: with room in the queue and `200`s,
    /// 1-4 are taken and nothing is counted.
    #[tokio::test]
    async fn a_dropped_record_leaves_a_counted_hole() {
        for (capacity, last_answer) in [(1, 413u16), (16, 200)] {
            let poster = Scripted::new(&[Ok(200), Ok(200), Ok(last_answer)]);
            let forwarder = UsageForwarder::start(poster.clone(), capacity);
            // Emitted without yielding: the task cannot take "a" before "b"
            // comes, so a queue of 1 is full for "b".
            forwarder.emit(item("a"));
            forwarder.emit(item("b"));
            until(Duration::from_secs(10), "a posted", || {
                !poster.posts().is_empty()
            })
            .await;
            for id in ["c", "d"] {
                let posted = poster.posts().len();
                forwarder.emit(item(id));
                until(Duration::from_secs(10), id, || {
                    poster.posts().len() > posted
                })
                .await;
            }
            settle(&poster, poster.posts().len()).await;
            let batches = poster.batches.lock().expect("lock").clone();
            let taken: Vec<Option<u64>> = if capacity == 1 {
                seqs_of(&batches[..batches.len() - 1])
            } else {
                seqs_of(&batches)
            };
            if capacity == 1 {
                assert_eq!(poster.posts(), vec![vec!["a"], vec!["c"], vec!["d"]]);
                assert_eq!(taken, vec![Some(1), Some(3)], "b's number is the hole");
                assert_eq!(
                    seqs_of(&batches[2..]),
                    vec![Some(4)],
                    "d refused with its number"
                );
                assert_eq!(
                    forwarder.drops(),
                    FeedDrops {
                        queue_full: 1,
                        refused: 1,
                        ..FeedDrops::default()
                    }
                );
            } else {
                assert_eq!(
                    taken,
                    vec![Some(1), Some(2), Some(3), Some(4)],
                    "control: no hole"
                );
                assert_eq!(forwarder.drops(), FeedDrops::default());
            }
        }
    }

    /// M2f `a_repost_keeps_its_original_seq`, its variant: a post that got
    /// no answer (a timeout) is posted again with the same numbers.
    #[tokio::test]
    async fn a_repost_after_a_timeout_keeps_its_numbers() {
        let poster = Scripted::new(&[Err("operation timed out"), Ok(200)]);
        let forwarder = UsageForwarder::start_with(poster.clone(), 16, FAST);
        forwarder.emit(item("a"));
        forwarder.emit(item("b"));
        settle(&poster, 2).await;
        let batches = poster.batches.lock().expect("lock").clone();
        assert_eq!(batches.len(), 2, "posted, then posted again");
        assert_eq!(seqs_of(&batches[..1]), vec![Some(1), Some(2)]);
        assert_eq!(
            seqs_of(&batches[1..]),
            seqs_of(&batches[..1]),
            "the same numbers"
        );
    }

    /// The items the backlog drops for room are counted `backlog_full`, and
    /// nothing else is counted.
    #[tokio::test]
    async fn the_backlog_drops_for_room_are_counted() {
        let poster = Scripted::new(&[Err("tcp connect error: Connection refused")]);
        let forwarder = UsageForwarder::start_configured(
            poster.clone(),
            UsageFeedConfig {
                retry: FAST,
                bounds: BacklogBounds {
                    max_items: 3,
                    max_bytes: 1024 * 1024,
                },
                ..UsageFeedConfig::new(16)
            },
        );
        for id in numbered(5) {
            forwarder.emit(item(&id));
        }
        until(Duration::from_secs(10), "two dropped for room", || {
            forwarder.drops().backlog_full == 2
        })
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            forwarder.drops(),
            FeedDrops {
                backlog_full: 2,
                ..FeedDrops::default()
            }
        );
        assert_eq!(forwarder.held(), 3);
    }

    /// A session's numbers are kept while it produces records, forgotten
    /// once it is idle past [`SEQ_IDLE_LIMIT`] (not at it), and, past
    /// [`SEQ_SESSIONS_MAX`] sessions, the least recently numbered session is
    /// forgotten first; a forgotten session numbers from 1 again.
    #[test]
    fn a_session_is_forgotten_when_idle_or_past_the_cap() {
        let start = 1_000_000;
        let limit = SEQ_IDLE_LIMIT.as_secs();
        let mut book = SeqBook::default();
        assert_eq!(book.stamp("a", start), 1);
        assert_eq!(book.stamp("a", start + 10), 2);
        assert_eq!(
            book.stamp("a", start + 10 + limit),
            3,
            "idle exactly the limit: kept"
        );
        assert_eq!(
            book.stamp("a", start + 10 + 2 * limit + 1),
            1,
            "idle past the limit: from 1 again"
        );

        let mut book = SeqBook::default();
        for n in 0..SEQ_SESSIONS_MAX {
            book.stamp(&format!("s{n}"), start + n as u64);
        }
        let later = start + SEQ_SESSIONS_MAX as u64;
        assert_eq!(
            book.stamp("s0", later),
            2,
            "s0 numbered again: now the most recent"
        );
        assert_eq!(book.stamp("new", later + 1), 1);
        assert_eq!(book.sessions.len(), SEQ_SESSIONS_MAX);
        assert!(
            !book.sessions.contains_key("s1"),
            "the least recent is forgotten"
        );
        assert_eq!(book.stamp("s2", later + 2), 2, "the others are kept");
        assert_eq!(
            book.stamp("s1", later + 3),
            1,
            "a forgotten session numbers from 1"
        );
    }

    /// An unusable number file is logged and removed, numbering starts at 1,
    /// and the file is written again, owner-only, with the new numbers.
    #[tokio::test]
    async fn an_unusable_number_file_is_removed_and_numbering_restarts() {
        let log = Captured::default();
        let _guard = log.install();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(USAGE_SEQ_FILE);
        write_atomic(&path, b"{not json", 0o600).expect("write");
        let poster = Recording::new(200);
        let forwarder =
            UsageForwarder::start_configured(poster.clone(), with_state_dir(dir.path(), 16));
        assert_eq!(
            log.lines_with("number file cannot be used").len(),
            1,
            "{}",
            log.text()
        );
        forwarder.emit(item("a"));
        until(Duration::from_secs(10), "a posted", || {
            !poster.ids().is_empty()
        })
        .await;
        assert_eq!(
            seqs_of(&poster.batches.lock().expect("lock")),
            vec![Some(1)]
        );
        until(Duration::from_secs(10), "the file written again", || {
            matches!(read_seq_file(&path), SeqRead::Loaded(ref sessions)
                if sessions.get("cs").map(|entry| entry.next) == Some(2))
        })
        .await;
    }

    /// A problem body is logged by its code, else its type, with its title
    /// and detail, cut to [`PROBLEM_LOG_BYTES`] at a character boundary; a
    /// body that is not a JSON object has no summary.
    #[test]
    fn a_problem_is_logged_by_code_else_type_and_capped() {
        let coded = ProblemSummary::from_body(
            br#"{"type":"t","title":"Bad Request","status":400,"detail":"item 2","code":"c"}"#,
        )
        .expect("a problem");
        assert_eq!(coded.log_text(), "code=c; title=Bad Request; detail=item 2");
        let typed =
            ProblemSummary::from_body(br#"{"type":"t","title":"x","code":7}"#).expect("a problem");
        assert_eq!(
            typed.log_text(),
            "type=t; title=x",
            "a code that is not text is left out"
        );
        assert_eq!(ProblemSummary::from_body(b"not json"), None);
        assert_eq!(ProblemSummary::from_body(b"[1]"), None);
        let long = serde_json::json!({ "detail": "\u{e9}".repeat(PROBLEM_LOG_BYTES) });
        let text = ProblemSummary::from_body(long.to_string().as_bytes())
            .expect("a problem")
            .log_text();
        assert!(
            text.len() <= PROBLEM_LOG_BYTES && text.len() > PROBLEM_LOG_BYTES - 4,
            "{}",
            text.len()
        );
    }
}
