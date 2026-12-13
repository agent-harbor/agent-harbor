// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenCode Session File Watcher (1.1.x Multi-File Format)
//!
//! This module provides [`OpenCodeSessionWatcher`] for monitoring OpenCode
//! session files and parsing new entries as they're written.
//!
//! # OpenCode 1.1.x Session File Format
//!
//! OpenCode 1.1.x uses a multi-file storage format where data is split across
//! multiple directories:
//!
//! ```text
//! ~/.local/share/opencode/storage/
//! ├── session/{projectID}/ses_*.json    # Session metadata (no messages)
//! ├── message/{sessionID}/msg_*.json    # Message metadata (role, timestamps)
//! └── part/{messageID}/prt_*.json       # Message content (text, tools, etc.)
//! ```
//!
//! ## Session File Example
//!
//! ```json
//! {
//!   "id": "ses_abc123",
//!   "slug": "quick-canyon",
//!   "version": "1.1.23",
//!   "projectID": "global",
//!   "directory": "/workspace",
//!   "title": "New session",
//!   "time": {"created": 1770034882037, "updated": 1770034882126},
//!   "summary": {"additions": 0, "deletions": 0, "files": 0}
//! }
//! ```
//!
//! ## Message File Example
//!
//! ```json
//! {
//!   "id": "msg_abc123",
//!   "sessionID": "ses_abc123",
//!   "role": "user",
//!   "time": {"created": 1770033710660},
//!   "agent": "build"
//! }
//! ```
//!
//! ## Part File Examples
//!
//! Text content:
//! ```json
//! {"id": "prt_abc", "type": "text", "text": "Hello, how can I help?"}
//! ```
//!
//! Tool call with result:
//! ```json
//! {
//!   "id": "prt_xyz",
//!   "type": "tool",
//!   "callID": "call_123",
//!   "tool": "bash",
//!   "state": {
//!     "status": "completed",
//!     "input": {"command": "ls -la"},
//!     "output": "file1.txt\nfile2.txt"
//!   }
//! }
//! ```
//!
//! # Usage
//!
//! ```rust,ignore
//! use ah_agents::session_watchers::OpenCodeSessionWatcher;
//! use std::path::PathBuf;
//!
//! // Watch a session file (watcher extracts session ID and monitors related dirs)
//! let path = PathBuf::from("/home/user/.local/share/opencode/storage/session/global/ses_abc.json");
//! let mut watcher = OpenCodeSessionWatcher::new(path);
//!
//! let mut rx = watcher.start(true).await?;
//! while let Some(event) = rx.recv().await {
//!     println!("New entry: {:?}", event.entry_type);
//! }
//! ```
//!
//! # References
//!
//! - OpenCode project: https://github.com/sst/opencode
//! - Storage format based on analysis of OpenCode 1.1.x source code

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ah_core::observed_events::AgentType;
use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::store_value_bounds::{
    CappedValueReader, MAX_RECORD_VALUE_BYTES, OverCapLedger, limit_value_length,
    open_watched_store, short_key,
};
use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, JsonlFramingLimits, SessionEntryType,
    SessionFileEvent, SessionFileWatcher, SessionWatcherError, SessionWatcherResult,
    SqliteStoreSession, TailWake, check_parse_cost, read_bounded, recorded_time_span_ms,
};

// ============================================================================
// OpenCode 1.1.x Format Types
// ============================================================================

/// OpenCode 1.1.x session metadata (stored in session files).
///
/// Session files only contain metadata about the session, not the actual
/// messages. Messages are stored in separate files under `storage/message/`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenCode11xSession {
    /// Session ID (e.g., "ses_abc123")
    pub id: String,
    /// Human-readable slug
    #[serde(default)]
    pub slug: String,
    /// OpenCode version
    #[serde(default)]
    pub version: String,
    /// Project ID (hash of working directory, or "global")
    #[serde(rename = "projectID", default)]
    pub project_id: String,
    /// Working directory
    #[serde(default)]
    pub directory: String,
    /// Session title
    #[serde(default)]
    pub title: String,
    /// Timestamps
    #[serde(default)]
    pub time: OpenCode11xTime,
    /// Summary statistics
    #[serde(default)]
    pub summary: OpenCode11xSummary,
    /// The session that spawned this one (a sub-agent's session); `None`
    /// for a top-level session. OpenCode writes `parentID` in the session
    /// file and `parent_id` in the SQLite store's `session` table (the
    /// JSON-to-SQLite migration of OpenCode 1.14.31 maps one to the other:
    /// `parent_id: B0.parentID ?? null`).
    #[serde(rename = "parentID", default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

/// The SQLite store a watch loop reads: OpenCode's own `opencode.db`, or
/// another agent's store that keeps OpenCode's `session` / `message` / `part`
/// schema with JSON `data` columns (ZCode's `db.sqlite`,
/// [`super::zcode`]; `docs/research/ZCode-Session-File-Format.md`). The
/// scan, the tool-lifecycle tracking and the part projection are shared; the
/// dialect names what differs.
#[derive(Debug)]
pub(crate) struct SqliteStoreDialect {
    /// The agent whose events the watcher emits.
    pub(crate) agent_type: AgentType,
    /// The prefix of the emitted event ids (`<prefix>-sqlite-<part>-<uuid>`).
    pub(crate) event_prefix: &'static str,
    /// `ORDER BY` of a session's `message` rows.
    pub(crate) message_order: &'static str,
    /// `ORDER BY` of a message's `part` rows.
    pub(crate) part_order: &'static str,
    /// Skip messages whose `data.metadata.visibility` is `model-only`: the
    /// reminders an agent sends the model but never shows (ZCode's
    /// environment, date and listing messages).
    pub(crate) skip_model_only_messages: bool,
}

/// OpenCode's own store. Its rows carry no `sequence` column, so they are
/// ordered by creation time.
pub(crate) static OPENCODE_SQLITE: SqliteStoreDialect = SqliteStoreDialect {
    agent_type: AgentType::OpenCode,
    event_prefix: "opencode",
    message_order: "ORDER BY time_created, id",
    part_order: "ORDER BY time_created, id",
    skip_model_only_messages: false,
};

/// Whether a message row's `data` marks it as shown only to the model.
fn is_model_only_message(message_json: &serde_json::Value) -> bool {
    message_json["metadata"]["visibility"].as_str() == Some("model-only")
}

/// The `SessionHeader` an OpenCode watcher emits once for the session it
/// reads (each store's), before its first entry: the session id, which
/// `opencode --session <id>` keeps when it continues the session (its CLI's
/// `--session` / `-s`, "session id to continue"), the working directory, and
/// as metadata the OpenCode version and the parent session (`parentID`,
/// null for a top-level session). A reader that follows a conversation
/// across launches (the cost lineage of `specs/LLM-Request-Capture.md`
/// LRC-AREQ2) reads the id from it, as from the other agents' headers.
fn session_header_event(
    session_id: &str,
    cwd: Option<&str>,
    version: Option<&str>,
    parent_id: Option<&str>,
    index: u64,
) -> SessionFileEvent {
    dialect_session_header_event(&OPENCODE_SQLITE, session_id, cwd, version, parent_id, index)
}

/// [`session_header_event`] for the store `dialect` describes.
fn dialect_session_header_event(
    dialect: &SqliteStoreDialect,
    session_id: &str,
    cwd: Option<&str>,
    version: Option<&str>,
    parent_id: Option<&str>,
    index: u64,
) -> SessionFileEvent {
    let metadata = serde_json::json!({
        "version": version,
        "parentID": parent_id,
    });
    SessionFileEvent::new(
        format!(
            "{}-session-{session_id}-{}",
            dialect.event_prefix,
            Uuid::new_v4()
        ),
        SessionEntryType::SessionHeader {
            session_id: session_id.to_string(),
            cwd: cwd.unwrap_or_default().to_string(),
            metadata,
        },
        index,
        dialect.agent_type.clone(),
    )
}

/// OpenCode 1.1.x message metadata (stored in message files).
///
/// Message files contain metadata about each message but not the actual
/// content. Content is stored in part files under `storage/part/`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenCode11xMessage {
    /// Message ID (e.g., "msg_abc123")
    pub id: String,
    /// Session ID this message belongs to
    #[serde(rename = "sessionID", alias = "session_id", default)]
    pub session_id: String,
    /// Message role: "user" or "assistant"
    pub role: String,
    /// Timestamps
    #[serde(default)]
    pub time: OpenCode11xTime,
    /// Parent message ID (for threading)
    #[serde(rename = "parentID", alias = "parent_id", default)]
    pub parent_id: Option<String>,
    /// Model ID used for this message
    #[serde(rename = "modelID", alias = "model_id", default)]
    pub model_id: Option<String>,
    /// Provider ID
    #[serde(rename = "providerID", alias = "provider_id", default)]
    pub provider_id: Option<String>,
    /// Agent name
    #[serde(default)]
    pub agent: Option<String>,
}

/// OpenCode 1.1.x part (stored in part files).
///
/// Parts contain the actual message content. A single message may have
/// multiple parts (e.g., text + tool calls).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenCode11xPart {
    /// Part ID (e.g., "prt_abc123")
    pub id: String,
    /// Session ID
    #[serde(rename = "sessionID", alias = "session_id", default)]
    pub session_id: String,
    /// Message ID this part belongs to
    #[serde(rename = "messageID", alias = "message_id", default)]
    pub message_id: String,
    /// Part type: "text", "tool", "step-start", "step-finish", "reasoning", etc.
    #[serde(rename = "type")]
    pub part_type: String,

    // Fields for "text" type
    /// Text content (for "text" type)
    #[serde(default)]
    pub text: Option<String>,

    // Fields for "tool" type
    /// Tool call ID (for "tool" type)
    #[serde(rename = "callID", alias = "call_id", default)]
    pub call_id: Option<String>,
    /// Tool name (for "tool" type)
    #[serde(default)]
    pub tool: Option<String>,
    /// Tool state including input/output (for "tool" type)
    #[serde(default)]
    pub state: Option<OpenCode11xToolState>,

    // Fields for "reasoning" type
    /// Reasoning content
    #[serde(default)]
    pub reasoning: Option<String>,

    /// Fields of a "file" part.
    #[serde(flatten)]
    pub file: OpenCode11xFileFields,
}

/// The fields of an OpenCode `file` part (`MessageV2.FilePart` in
/// `packages/opencode/src/session/message-v2.ts`): an attachment the user
/// added to a prompt (an `@` file or directory mention, a pasted image), or
/// one a tool returned.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpenCode11xFileFields {
    /// The attachment's media type (`text/plain`, `application/x-directory`,
    /// `image/png`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    /// The file's display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    /// `file://<path>` for a file on disk, or a `data:` URL holding the
    /// attachment's bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Where the mention came from: `{type: "file"|"symbol", path, text}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<serde_json::Value>,
}

/// Tool execution state in a tool part.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenCode11xToolState {
    /// Execution status: "pending", "running", "completed", "error"
    #[serde(default)]
    pub status: String,
    /// Tool input (JSON object with tool-specific fields)
    #[serde(default)]
    pub input: Option<serde_json::Value>,
    /// Tool output string (a completed call)
    #[serde(default)]
    pub output: Option<String>,
    /// The failure message (a failed call, `status: "error"`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Tool title/description
    #[serde(default)]
    pub title: Option<String>,
    /// Additional metadata
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    /// Execution time
    #[serde(default)]
    pub time: Option<OpenCode11xTimeRange>,
}

/// Time range for tool execution.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenCode11xTimeRange {
    /// Start timestamp (milliseconds)
    #[serde(default)]
    pub start: u64,
    /// End timestamp (milliseconds)
    #[serde(default)]
    pub end: u64,
}

/// Timestamps for sessions and messages.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenCode11xTime {
    /// Creation timestamp (milliseconds since epoch)
    #[serde(default)]
    pub created: u64,
    /// Last update timestamp (milliseconds since epoch)
    #[serde(default)]
    pub updated: u64,
    /// Completion timestamp (milliseconds since epoch)
    #[serde(default)]
    pub completed: u64,
}

/// Summary statistics for sessions.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenCode11xSummary {
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub files: u64,
}

// ============================================================================
// Legacy OpenCode Format Types (pre-1.1.x)
// Keep these for backwards compatibility with tests that use the old format.
// ============================================================================

/// Legacy OpenCode session (pre-1.1.x format with messages array).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeSession {
    pub session_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub model: String,
    pub messages: Vec<OpenCodeMessage>,
    pub metadata: OpenCodeMetadata,
}

/// Legacy OpenCode message (pre-1.1.x format).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<OpenCodeToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

/// Legacy OpenCode tool call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub call_type: String,
    pub function: OpenCodeFunction,
}

impl OpenCodeToolCall {
    pub fn new(id: String, name: String, arguments: String) -> Self {
        Self {
            id,
            call_type: "function".to_string(),
            function: OpenCodeFunction { name, arguments },
        }
    }
}

/// Legacy OpenCode function.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeFunction {
    pub name: String,
    pub arguments: String,
}

/// Legacy OpenCode metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeMetadata {
    pub cwd: String,
    pub agent: String,
    pub provider: String,
}

// ============================================================================
// OpenCode Session Watcher (1.1.x Multi-File Format)
// ============================================================================

/// OpenCode session file watcher for 1.1.x multi-file format.
///
/// This watcher monitors OpenCode's multi-file storage structure:
/// - Session files in `storage/session/{projectID}/ses_*.json`
/// - Message files in `storage/message/{sessionID}/msg_*.json`
/// - Part files in `storage/part/{messageID}/prt_*.json`
///
/// # Implementation Details
///
/// 1. Accepts a session file path (e.g., `.../ses_abc.json`)
/// 2. Extracts the session ID from the filename
/// 3. Polls the `storage/message/{sessionID}/` directory for new message files
/// 4. For each message, polls `storage/part/{messageID}/` for part files
/// 5. Correlates parts into SessionFileEvent objects
#[derive(Debug)]
pub struct OpenCodeSessionWatcher {
    /// Path to the session file being watched
    session_path: PathBuf,
    /// Base storage directory (e.g., ~/.local/share/opencode/storage)
    storage_base: PathBuf,
    /// Session ID extracted from the session file (may be populated during watching)
    #[allow(dead_code)]
    session_id: Option<String>,
    /// Whether the watcher is currently running
    running: Arc<AtomicBool>,
    /// Progress counters shared with the spawned watch loop.
    progress: WatchProgress,
    /// Whether the store is read once as a complete source
    /// ([`SessionFileWatcher::prepare_complete_read`]): a SQLite scan that
    /// fails then ends the read instead of being retried on the next poll.
    complete_read: bool,
    /// Messages created before this time (Unix ms) are the session's history
    /// ([`Self::with_history_before`]): their parts are never emitted.
    history_before_ms: Option<u64>,
    /// The SQLite store this watcher reads ([`OPENCODE_SQLITE`] unless built
    /// by [`Self::sqlite_store`]).
    sqlite_dialect: &'static SqliteStoreDialect,
    /// Read `session_path` as a SQLite store whatever its extension
    /// ([`Self::sqlite_store`]); otherwise only a `.db` file is one.
    force_sqlite: bool,
    /// Shutdown signal sender
    shutdown_tx: Option<mpsc::Sender<()>>,
    /// How the SQLite watch waits at the end of the store
    /// ([`SessionFileWatcher::set_tail_wake`]); the JSON formats poll.
    tail_wake: TailWake,
    /// The store values a SQLite watch skipped (longer than a record may be,
    /// or too costly to parse), counted as failed entries
    /// ([`SessionFileWatcher::entry_parse_failures`]).
    parse_failures: Arc<EntryParseFailures>,
}

/// Progress a watch loop publishes back to the [`OpenCodeSessionWatcher`]
/// handle it was spawned from.
///
/// Two facts travel together because they are updated together at the end of
/// every scan pass, and callers need both: how much has been emitted, and
/// whether there is anything left to emit right now.
#[derive(Debug, Clone, Default)]
struct WatchProgress {
    /// Number of events already emitted. This is an event COUNT, not a byte
    /// offset — see [`OpenCodeSessionWatcher::current_offset`].
    events_seen: Arc<AtomicU64>,
    /// Whether the most recently completed scan pass found nothing new.
    ///
    /// This is what backs [`SessionFileWatcher::is_caught_up`] for OpenCode,
    /// and it exists because the trait's default byte-offset implementation
    /// cannot work here: `events_seen` is a count, and the watched path is
    /// either a SQLite database or a session index file whose length has no
    /// relation to how many events have been emitted. Comparing the two never
    /// becomes true, so a caller draining after agent exit waited out its
    /// entire timeout on every single run before falling back. "The most
    /// recent completed scan found nothing new" is the real signal, and it is
    /// available within one poll interval of the agent's last write.
    ///
    /// Starts `false`: before any pass has completed we have no evidence that
    /// the source has been consumed, and claiming otherwise would let a caller
    /// stop the watcher before it had read anything.
    caught_up: Arc<AtomicBool>,
    /// Whether the most recently completed scan pass found nothing new to
    /// emit, records it deferred aside. Backs
    /// [`SessionFileWatcher::has_read_to_end`]: a deferred record (a part
    /// OpenCode never finished writing) never completes once the session has
    /// ended, so a consumer ending the watch stops here instead of waiting for
    /// `caught_up`.
    ///
    /// It describes the LATEST pass, like `caught_up`, and is not sticky: live
    /// consumers (the recorder, the in-VM replay) end a watch on it while the
    /// store may still have grown since an earlier empty pass, and a pass that
    /// emitted rows has not shown that nothing follows them.
    reached_end: Arc<AtomicBool>,
}

impl WatchProgress {
    fn events_seen(&self) -> u64 {
        self.events_seen.load(Ordering::Relaxed)
    }

    fn set_events_seen(&self, count: u64) {
        self.events_seen.store(count, Ordering::Relaxed);
    }

    fn is_caught_up(&self) -> bool {
        self.caught_up.load(Ordering::Relaxed)
    }

    /// Record the outcome of one completed scan pass. `emitted` is how many
    /// events that pass sent downstream; `deferred` is how many records it saw
    /// but deliberately left unprojected because they are still being written.
    ///
    /// Call this only after a pass that actually read the source: a pass that
    /// bailed out early (file missing, read error) has learned nothing about
    /// whether we are caught up and must leave the flag alone rather than
    /// claim we are.
    ///
    /// A pass that emitted nothing but deferred something is NOT caught up —
    /// more of that record is still coming. Reporting caught-up there would let
    /// a drain waiter (`ah-rest-server`'s session-file drain) stop while the
    /// assistant message it is waiting for is still mid-stream.
    fn scan_completed(&self, emitted: usize, deferred: usize) {
        self.caught_up.store(emitted == 0 && deferred == 0, Ordering::Relaxed);
        self.reached_end.store(emitted == 0, Ordering::Relaxed);
    }

    fn has_reached_end(&self) -> bool {
        self.reached_end.load(Ordering::Relaxed)
    }
}

/// How the 1.1.x JSON store's watch loop starts: from the end, and where the
/// session's history ends ([`OpenCodeSessionWatcher::with_history_before`]).
#[derive(Debug, Clone)]
struct JsonWatchMode {
    start_from_end: bool,
    history_before_ms: Option<u64>,
    /// Where the files skipped for their length or cost are counted
    /// ([`OpenCodeSessionWatcher::entry_parse_failures`]).
    parse_failures: Arc<EntryParseFailures>,
}

/// How the SQLite watch loop reads the store: whether it skips what is
/// already there, and whether the store is complete
/// ([`OpenCodeSessionWatcher::complete_read`]).
#[derive(Debug, Clone)]
struct SqliteWatchMode {
    start_from_end: bool,
    complete_read: bool,
    /// The store being read.
    dialect: &'static SqliteStoreDialect,
    /// [`OpenCodeSessionWatcher::with_history_before`], Unix ms.
    history_before_ms: Option<u64>,
    /// How the watcher waits for the store to change: nudged by the
    /// recording's discovery watch, or polling (`specs/AHR-Event-Fusion.md`
    /// § "Tail wakeups").
    tail_wake: TailWake,
    /// Where skipped store values are counted
    /// ([`OpenCodeSessionWatcher::parse_failures`]).
    parse_failures: Arc<EntryParseFailures>,
}

/// The outcome of one scan of the OpenCode SQLite store.
struct SqliteScan {
    /// Events to forward downstream, in store order.
    events: Vec<SessionFileEvent>,
    /// Rows seen but deliberately not projected because they are still being
    /// written. A scan that defers has not caught up.
    deferred: usize,
}

/// The durable events one mutable OpenCode tool part can produce.
///
/// OpenCode updates one part (a SQLite `part` row, or a 1.1.x part file) as a
/// tool call moves from `pending` to `running` and finally to `completed` or
/// `error`. Those updates describe one logical call, not a new call on every
/// write. Keep a monotonic high-water mark per part so live ingestion emits
/// one use and one result while still preserving consecutive calls that
/// happen to use the same tool. In SQLite the retained identity combines the
/// row id with OpenCode's callID so a defensive import that reuses a row id
/// cannot inherit an earlier call's lifecycle.
///
/// The use and the result both carry the part's callID as their tool ID, so
/// a consumer pairs them (FSA2 class 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ToolLifecycle {
    Pending,
    Use,
    Result,
}

impl ToolLifecycle {
    /// The stage a tool part's `state.status` names; `None` for a status
    /// OpenCode does not write.
    fn of_status(status: &str) -> Option<Self> {
        match status {
            "pending" => Some(Self::Pending),
            "running" => Some(Self::Use),
            "completed" | "error" => Some(Self::Result),
            _ => None,
        }
    }
}

/// The event of an OpenCode `file` part: an attachment reference,
/// `[attached file: <name>, <mime>, <where>]`, as a message of the part's
/// message's role, so that the attachment stays in the timeline and its name
/// in the index.
///
/// OpenCode keeps an attachment's content elsewhere or not as text. For a
/// text file or a directory, the prompt carries the content in the
/// `synthetic` text parts OpenCode writes beside the file part ("Called the
/// Read tool with the following input: …" and the file's text), which
/// convert as the prompt's text; for an image or a PDF, the `url` is a
/// `data:` URL of its bytes (`SessionPrompt.prompt` in
/// `packages/opencode/src/session/prompt.ts`). So `<where>` is the file's
/// path (`source.path`, else a `file:` URL's path), never the bytes of a
/// `data:` URL, which stay only in the raw record
/// (`docs/research/OpenCode-Session-File-Format.md`, "File parts").
fn file_part_entry(
    role: &str,
    filename: Option<&str>,
    mime: Option<&str>,
    url: Option<&str>,
    source_path: Option<&str>,
) -> SessionEntryType {
    fn non_empty(value: Option<&str>) -> Option<&str> {
        value.filter(|value| !value.trim().is_empty())
    }
    let location = non_empty(source_path).map(str::to_string).or_else(|| match non_empty(url) {
        Some(url) if url.starts_with("data:") => Some("inline data".to_string()),
        Some(url) => Some(url.strip_prefix("file://").unwrap_or(url).to_string()),
        None => None,
    });
    let mut fields: Vec<String> = Vec::new();
    fields.extend(non_empty(filename).map(str::to_string));
    fields.extend(non_empty(mime).map(str::to_string));
    fields.extend(location);
    let content = format!("[attached file: {}]", fields.join(", "));
    if role == "assistant" {
        SessionEntryType::AgentMessage {
            content,
            is_thinking: false,
        }
    } else {
        SessionEntryType::UserMessage { content }
    }
}

/// The content of a finished tool part's result: `state.output` for a
/// completed call, `state.error` for a failed one. OpenCode's failed state
/// (`ToolStateError` in `message-v2.ts`) holds the failure message in
/// `error` and has no `output`; a failed part that has an `output` and no
/// `error` (as Agent Harbor's OpenCode writer wrote one before FSA2 round
/// C2) keeps that `output`. The result is marked failed by the caller,
/// from the status.
fn finished_tool_output(status: &str, output: Option<&str>, error: Option<&str>) -> String {
    let content = if status == "error" {
        error.or(output)
    } else {
        output
    };
    content.unwrap_or_default().to_string()
}

/// What a 1.1.x watcher has done with one part file.
#[derive(Debug, Clone, Copy)]
struct SeenJsonPart {
    /// The furthest tool stage seen; `None` for a part that is not a call.
    tool_lifecycle: Option<ToolLifecycle>,
    tool_use_emitted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum SqlitePartIdentity {
    Row(String),
    Tool { row_id: String, call_id: String },
}

#[derive(Debug, Clone)]
struct SeenSqlitePart {
    /// The SHA-256 of the part's `data` as last seen: what tells a changed
    /// row from an unchanged one, at 32 bytes a part instead of the part's
    /// JSON (a live session's parts hold every tool output, SEC-681).
    digest: [u8; 32],
    tool_lifecycle: Option<ToolLifecycle>,
    tool_use_emitted: bool,
}

/// The OpenCode JSON file at `path` (a session, message or part file of
/// the 1.1.x storage, or a legacy session document), read for parsing: at
/// most a record's length ([`MAX_RECORD_VALUE_BYTES`]) and a record's parse
/// cost ([`check_parse_cost`]), opened without following a symlink or
/// blocking on a FIFO ([`read_bounded`], SEC-681). `None` when it cannot be
/// read or is longer or costlier than that: the watcher skips it, as it
/// skips a file it cannot parse. A file skipped for its length or cost is
/// counted as a failed entry in `over_cap`, when given, once for as long as
/// it keeps its length: a watch meets it again on every pass.
async fn read_json_file(path: &Path, over_cap: Option<&mut OverCapLedger>) -> Option<Vec<u8>> {
    let (bytes, detail) = match read_bounded(path, MAX_RECORD_VALUE_BYTES).await {
        Ok(Some(bytes)) => match check_parse_cost(&bytes, &JsonlFramingLimits::SESSION_WATCHERS) {
            Ok(()) => return Some(bytes),
            Err(costly) => (bytes.len() as u64, costly.to_string()),
        },
        Ok(None) => {
            // Not read. Its length as the file system reports it, which
            // names it in the warning and in the ledger.
            let bytes = fs::symlink_metadata(path).await.map_or(0, |metadata| metadata.len());
            (
                bytes,
                format!(
                    "skipping a file of {bytes} bytes, more than the {MAX_RECORD_VALUE_BYTES} \
                     bytes a record may hold"
                ),
            )
        }
        Err(error) => {
            trace!(path = %path.display(), %error, "OpenCodeSessionWatcher: cannot read");
            return None;
        }
    };
    let name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    let what = format!("OpenCode file {}", short_key(&name));
    let reason = format!("{what}: {detail}");
    match over_cap {
        Some(ledger) => {
            ledger.count_skipped(&what, bytes, &reason);
        }
        None => debug!(path = %path.display(), "OpenCodeSessionWatcher: {reason}"),
    }
    None
}

/// The name the watcher counts the store values and files it skips under.
const WATCHER_NAME: &str = "OpenCodeSessionWatcher";

/// How an unpinned scan of an OpenCode SQLite store picks its session: the
/// most recently updated one.
const SQLITE_SESSION_RECENCY_ORDER: &str = "ORDER BY time_updated DESC, time_created DESC, id DESC";

/// The `session` row an OpenCode SQLite store records for the session a scan
/// reads ([`OpenCodeSessionWatcher::select_sqlite_session`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeSqliteSession {
    /// The session's `id` (`ses_…`).
    pub id: String,
    /// The session's working directory (the `directory` column); `None` when
    /// it is empty or the store has no such column.
    pub directory: Option<String>,
    /// How many sessions the store holds.
    pub session_count: usize,
}

/// One `session` row of an OpenCode SQLite store, as a reader covering
/// every session of the store lists it
/// ([`OpenCodeSessionWatcher::list_sqlite_session_rows`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeSqliteSessionRow {
    /// The session's `id` (`ses_…`).
    pub id: String,
    /// The `directory` column, when the store has it and it is not blank.
    pub cwd: Option<String>,
    /// The `version` column (the OpenCode version that created the session),
    /// when the store has it and it is not blank.
    pub version: Option<String>,
    /// The `time_created` column (milliseconds since the Unix epoch).
    pub time_created: Option<i64>,
    /// The `time_updated` column (milliseconds since the Unix epoch).
    pub time_updated: Option<i64>,
    /// How many `message` rows the store holds for the session.
    pub message_count: u64,
}

impl OpenCodeSessionWatcher {
    /// Create a new OpenCode session watcher.
    ///
    /// # Arguments
    ///
    /// * `session_path` - Path to the session JSON file to watch. The watcher
    ///   extracts the session ID from this path and monitors related directories.
    ///
    /// # Note
    ///
    /// The file does not need to exist when the watcher is created. The
    /// watcher will wait for the file to be created if it doesn't exist.
    pub fn new(session_path: PathBuf) -> Self {
        Self::new_with_session_id(session_path, None)
    }

    /// Treat every message created before `boundary` as the session's
    /// history: its parts are never emitted, whenever the watcher reads them,
    /// and only messages created since are. A recorder that follows a
    /// session a launch continues (`opencode --session <id>`, `--continue`)
    /// sets it to the launch's start, so the conversation the session already
    /// held is not this launch's, and nothing the resumed agent writes is
    /// lost however late the watcher starts (`start(true)` would drop what it
    /// wrote before the watcher's first scan). The session's header is still
    /// emitted.
    #[must_use]
    pub fn with_history_before(mut self, boundary: std::time::SystemTime) -> Self {
        self.history_before_ms = boundary
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|since| u64::try_from(since.as_millis()).ok());
        self
    }

    /// Create a watcher pinned to one session in a shared SQLite store.
    ///
    /// OpenCode's stable format keeps all sessions in `opencode.db`. Callers
    /// that have established launch ownership must pass the proven session ID
    /// so polling cannot switch to a concurrently updated session. The ID is
    /// also harmless for the older per-session formats, which derive their
    /// identity from the session file itself.
    pub fn new_pinned(session_path: PathBuf, session_id: String) -> Self {
        Self::new_with_session_id(session_path, Some(session_id))
    }

    /// A watcher of another agent's SQLite store with OpenCode's schema
    /// ([`SqliteStoreDialect`]), at `db_path` whatever its file name, pinned
    /// to `session_id` when one is given.
    pub(crate) fn sqlite_store(
        db_path: PathBuf,
        session_id: Option<String>,
        dialect: &'static SqliteStoreDialect,
    ) -> Self {
        let mut watcher = Self::new_with_session_id(db_path, session_id);
        watcher.sqlite_dialect = dialect;
        watcher.force_sqlite = true;
        watcher
    }

    fn new_with_session_id(session_path: PathBuf, session_id: Option<String>) -> Self {
        // Derive the storage base from the session path. OpenCode 1.1.x uses
        // .../storage/session/{projectID}/ses_*.json, while 1.2.x stores events
        // in .../opencode/*.db. SQLite paths do not use `storage_base`.
        let default_data_dir =
            || ah_core::agent_paths::opencode_data_dir_for_current_env(&dirs_home());
        let storage_base = if session_path.extension().is_some_and(|ext| ext == "db") {
            session_path.parent().map(Path::to_path_buf).unwrap_or_else(default_data_dir)
        } else {
            session_path
                .parent() // {projectID}
                .and_then(|p| p.parent()) // session
                .and_then(|p| p.parent()) // storage
                .map(|p| p.to_path_buf())
                // Fallback to the default storage location.
                .unwrap_or_else(|| default_data_dir().join("storage"))
        };

        Self {
            session_path,
            storage_base,
            session_id,
            running: Arc::new(AtomicBool::new(false)),
            progress: WatchProgress::default(),
            complete_read: false,
            history_before_ms: None,
            sqlite_dialect: &OPENCODE_SQLITE,
            force_sqlite: false,
            shutdown_tx: None,
            tail_wake: TailWake::polling(),
            parse_failures: EntryParseFailures::new(),
        }
    }

    /// Extract session ID from the session file, counting it in `over_cap`
    /// when it is skipped for its length or cost ([`read_json_file`]).
    async fn read_session(
        session_path: &Path,
        over_cap: &mut OverCapLedger,
    ) -> Option<OpenCode11xSession> {
        let content = read_json_file(session_path, Some(over_cap)).await?;
        serde_json::from_slice(&content).ok()
    }

    fn is_known_non_event_part_type(part_type: &str) -> bool {
        matches!(
            part_type,
            // OpenCode MessageV2.Part includes these storage/lifecycle records.
            // They carry snapshots, patches, retry/compaction metadata, or step
            // accounting, but not user text, assistant text, or tool calls.
            // Schema reference:
            // https://github.com/sst/opencode/blob/dev/packages/opencode/src/session/message-v2.ts
            "step-start" | "step-finish" | "snapshot" | "patch" | "retry" | "compaction"
        )
    }

    /// Get the message directory for a session.
    #[allow(dead_code)]
    fn message_dir(&self) -> PathBuf {
        self.storage_base
            .join("message")
            .join(self.session_id.as_deref().unwrap_or("unknown"))
    }

    /// Get the part directory for a message.
    #[allow(dead_code)]
    fn part_dir(&self, message_id: &str) -> PathBuf {
        self.storage_base.join("part").join(message_id)
    }

    /// Read and parse all message files for this session.
    #[allow(dead_code)]
    async fn read_messages(&self) -> Vec<OpenCode11xMessage> {
        let msg_dir = self.message_dir();
        let mut messages = Vec::new();

        let mut entries = match fs::read_dir(&msg_dir).await {
            Ok(entries) => entries,
            Err(_) => return messages,
        };

        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                if let Some(content) = read_json_file(&path, None).await {
                    if let Ok(msg) = serde_json::from_slice::<OpenCode11xMessage>(&content) {
                        messages.push(msg);
                    }
                }
            }
        }

        // Sort by creation time
        messages.sort_by_key(|m| m.time.created);
        messages
    }

    /// Read and parse all part files for a message.
    #[allow(dead_code)]
    async fn read_parts(&self, message_id: &str) -> Vec<OpenCode11xPart> {
        let part_dir = self.part_dir(message_id);
        let mut parts = Vec::new();

        let mut entries = match fs::read_dir(&part_dir).await {
            Ok(entries) => entries,
            Err(_) => return parts,
        };

        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                if let Some(content) = read_json_file(&path, None).await {
                    if let Ok(part) = serde_json::from_slice::<OpenCode11xPart>(&content) {
                        parts.push(part);
                    }
                }
            }
        }

        parts
    }

    /// Main watch loop for 1.1.x multi-file format.
    async fn watch_loop_11x(
        session_path: PathBuf,
        storage_base: PathBuf,
        running: Arc<AtomicBool>,
        progress: WatchProgress,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        mode: JsonWatchMode,
    ) {
        let JsonWatchMode {
            start_from_end,
            history_before_ms,
            parse_failures,
        } = mode;
        let mut over_cap = OverCapLedger::new(parse_failures, WATCHER_NAME);
        // Wait for session file to exist and read session ID
        let session = loop {
            if !running.load(Ordering::Relaxed) {
                debug!("OpenCodeSessionWatcher: Shutdown requested before session file found");
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                debug!("OpenCodeSessionWatcher: Shutdown signal received");
                running.store(false, Ordering::Relaxed);
                return;
            }

            if let Some(session) = Self::read_session(&session_path, &mut over_cap).await {
                debug!("OpenCodeSessionWatcher: Found session ID: {}", session.id);
                break session;
            }

            trace!(
                "OpenCodeSessionWatcher: Waiting for session file: {}",
                session_path.display()
            );
            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
        };

        // Who the session is, before any of its entries, whether or not the
        // watcher starts from the end (a continued session's file exists
        // before the launch that continues it).
        let header = session_header_event(
            &session.id,
            Some(session.directory.as_str()).filter(|cwd| !cwd.is_empty()),
            Some(session.version.as_str()).filter(|version| !version.is_empty()),
            session.parent_id.as_deref(),
            progress.events_seen(),
        );
        if event_tx.send(header).await.is_err() {
            debug!("OpenCodeSessionWatcher: Event channel closed");
            running.store(false, Ordering::Relaxed);
            return;
        }
        progress.set_events_seen(progress.events_seen() + 1);
        let session_id = session.id;

        let msg_dir = storage_base.join("message").join(&session_id);
        let part_base = storage_base.join("part");

        // Track which messages and parts we've already processed. A tool part
        // file is rewritten as its call runs and completes, so for a part the
        // furthest stage handled is kept, not only that it was seen.
        let mut seen_messages: HashSet<String> = HashSet::new();
        let mut seen_parts: HashMap<String, SeenJsonPart> = HashMap::new();

        // If starting from end, mark all existing content as seen
        if start_from_end {
            // Read existing messages
            if let Ok(mut entries) = fs::read_dir(&msg_dir).await {
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let path = entry.path();
                    if path.extension().is_some_and(|ext| ext == "json") {
                        if let Some(content) = read_json_file(&path, Some(&mut over_cap)).await {
                            if let Ok(msg) = serde_json::from_slice::<OpenCode11xMessage>(&content)
                            {
                                seen_messages.insert(msg.id.clone());

                                // Mark all parts as seen
                                let part_dir = part_base.join(&msg.id);
                                if let Ok(mut part_entries) = fs::read_dir(&part_dir).await {
                                    while let Ok(Some(part_entry)) = part_entries.next_entry().await
                                    {
                                        let part_path = part_entry.path();
                                        if part_path.extension().is_some_and(|ext| ext == "json") {
                                            if let Some(part_content) =
                                                read_json_file(&part_path, Some(&mut over_cap))
                                                    .await
                                            {
                                                if let Ok(part) =
                                                    serde_json::from_slice::<OpenCode11xPart>(
                                                        &part_content,
                                                    )
                                                {
                                                    // A call still in flight
                                                    // gets its use recovered
                                                    // with its result, as in
                                                    // SQLite.
                                                    seen_parts.insert(
                                                        part.id.clone(),
                                                        SeenJsonPart {
                                                            tool_lifecycle:
                                                                Self::json_tool_lifecycle(&part),
                                                            tool_use_emitted: false,
                                                        },
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            debug!(
                "OpenCodeSessionWatcher: Starting from end with {} messages, {} parts seen",
                seen_messages.len(),
                seen_parts.len()
            );
        }

        let mut event_index = progress.events_seen();

        // Main polling loop
        loop {
            if !running.load(Ordering::Relaxed) {
                debug!("OpenCodeSessionWatcher: Shutdown requested");
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                debug!("OpenCodeSessionWatcher: Shutdown signal received");
                running.store(false, Ordering::Relaxed);
                return;
            }

            let mut emitted_this_pass = 0usize;

            // Read all messages
            let mut messages = Vec::new();
            if let Ok(mut entries) = fs::read_dir(&msg_dir).await {
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let path = entry.path();
                    if path.extension().is_some_and(|ext| ext == "json") {
                        if let Some(content) = read_json_file(&path, Some(&mut over_cap)).await {
                            if let Ok(msg) = serde_json::from_slice::<OpenCode11xMessage>(&content)
                            {
                                messages.push(msg);
                            }
                        }
                    }
                }
            }

            // Sort by creation time
            messages.sort_by_key(|m| m.time.created);

            // Process each message
            for message in &messages {
                // A message of the session's history (`with_history_before`)
                // has its parts read only to be marked seen.
                let history = history_before_ms.is_some_and(|before| message.time.created < before);
                // Read parts for this message
                let part_dir = part_base.join(&message.id);
                let mut parts = Vec::new();

                if let Ok(mut entries) = fs::read_dir(&part_dir).await {
                    while let Ok(Some(entry)) = entries.next_entry().await {
                        let path = entry.path();
                        if path.extension().is_some_and(|ext| ext == "json") {
                            if let Some(content) = read_json_file(&path, Some(&mut over_cap)).await
                            {
                                if let Ok(part) =
                                    serde_json::from_slice::<OpenCode11xPart>(&content)
                                {
                                    parts.push(part);
                                }
                            }
                        }
                    }
                }

                // Process new parts, and tool parts that moved on
                for part in parts {
                    if history {
                        seen_parts.entry(part.id.clone()).or_insert(SeenJsonPart {
                            tool_lifecycle: Self::json_tool_lifecycle(&part),
                            tool_use_emitted: true,
                        });
                        continue;
                    }
                    let events =
                        Self::json_part_events(message, &part, &mut seen_parts, event_index);
                    for event in events {
                        if event_tx.send(event).await.is_err() {
                            debug!("OpenCodeSessionWatcher: Event channel closed");
                            running.store(false, Ordering::Relaxed);
                            return;
                        }
                        event_index += 1;
                        emitted_this_pass += 1;
                        progress.set_events_seen(event_index);
                    }
                }

                // Mark message as seen
                seen_messages.insert(message.id.clone());
            }

            // This pass walked the whole message/part tree, so its emit count
            // is a complete answer to "is there anything left to forward?".
            progress.scan_completed(emitted_this_pass, 0);

            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
        }
    }

    /// Static version of part_to_event for use in watch loop and external parsing.
    pub fn part_to_event_static(
        message: &OpenCode11xMessage,
        part: &OpenCode11xPart,
        index: u64,
    ) -> Option<SessionFileEvent> {
        let entry_type = match part.part_type.as_str() {
            "text" => {
                let content = part.text.clone().unwrap_or_default();
                if content.is_empty() {
                    return None;
                }
                match message.role.as_str() {
                    "user" => SessionEntryType::UserMessage { content },
                    "assistant" => SessionEntryType::AgentMessage {
                        content,
                        is_thinking: false,
                    },
                    _ => SessionEntryType::Unknown {
                        description: format!("Unknown role: {}", message.role),
                    },
                }
            }

            "reasoning" => {
                let content =
                    part.reasoning.clone().or_else(|| part.text.clone()).unwrap_or_default();
                if content.is_empty() {
                    return None;
                }
                SessionEntryType::AgentMessage {
                    content,
                    is_thinking: true,
                }
            }

            "tool" => {
                return match Self::json_tool_lifecycle(part)? {
                    ToolLifecycle::Pending => None,
                    ToolLifecycle::Use => Self::json_tool_use_event(part, index),
                    ToolLifecycle::Result => {
                        let state = part.state.as_ref()?;
                        Some(Self::json_tool_event(
                            part,
                            SessionEntryType::ToolResult {
                                // The call's own ID, as its `ToolUse` carries
                                // it, so the two pair (FSA2 class 8).
                                tool_id: part.call_id.clone().unwrap_or_default(),
                                content: finished_tool_output(
                                    &state.status,
                                    state.output.as_deref(),
                                    state.error.as_deref(),
                                ),
                                is_error: state.status == "error",
                            },
                            index,
                        ))
                    }
                };
            }

            "file" => {
                let source_path = part
                    .file
                    .source
                    .as_ref()
                    .and_then(|source| source.get("path"))
                    .and_then(serde_json::Value::as_str);
                file_part_entry(
                    &message.role,
                    part.file.filename.as_deref(),
                    part.file.mime.as_deref(),
                    part.file.url.as_deref(),
                    source_path,
                )
            }

            other if Self::is_known_non_event_part_type(other) => return None,

            other => {
                trace!("Unknown part type: {}", other);
                SessionEntryType::Unknown {
                    description: format!("Unknown OpenCode part type: {other}"),
                }
            }
        };

        let event_id = format!("opencode-{}-{}", part.id, Uuid::new_v4());
        Some(SessionFileEvent::new(
            event_id,
            entry_type,
            index,
            AgentType::OpenCode,
        ))
    }

    /// The events one pass of the 1.1.x watcher emits for `part`, given what
    /// `seen` records of it, which it updates.
    ///
    /// A part that is not a tool call is emitted once. A tool part is emitted
    /// again whenever its stage advances: the call when it runs, the result
    /// when it completes, and both when the first pass to see it finds it
    /// already finished, so the result never goes without its call.
    fn json_part_events(
        message: &OpenCode11xMessage,
        part: &OpenCode11xPart,
        seen: &mut HashMap<String, SeenJsonPart>,
        first_index: u64,
    ) -> Vec<SessionFileEvent> {
        let lifecycle = Self::json_tool_lifecycle(part);
        let previous = seen.get(&part.id).copied();
        if let Some(previous) = previous {
            let advances = match (lifecycle, previous.tool_lifecycle) {
                (Some(current), Some(handled)) => current > handled,
                (Some(_), None) => true,
                (None, _) => false,
            };
            if !advances {
                return Vec::new();
            }
        }
        let mut tool_use_emitted = previous.is_some_and(|seen| seen.tool_use_emitted);
        let mut events = Vec::new();
        if lifecycle == Some(ToolLifecycle::Result) && !tool_use_emitted {
            events.extend(Self::json_tool_use_event(part, first_index));
        }
        let index = first_index + events.len() as u64;
        events.extend(Self::part_to_event_static(message, part, index));
        tool_use_emitted |= events
            .iter()
            .any(|event| matches!(event.entry_type, SessionEntryType::ToolUse { .. }));
        seen.insert(
            part.id.clone(),
            SeenJsonPart {
                tool_lifecycle: lifecycle.max(previous.and_then(|seen| seen.tool_lifecycle)),
                tool_use_emitted,
            },
        );
        events
    }

    /// The lifecycle stage of a 1.1.x `tool` part; `None` for any other part,
    /// a tool part without a state, or a status OpenCode does not write.
    fn json_tool_lifecycle(part: &OpenCode11xPart) -> Option<ToolLifecycle> {
        if part.part_type != "tool" {
            return None;
        }
        ToolLifecycle::of_status(&part.state.as_ref()?.status)
    }

    /// The call of a 1.1.x `tool` part. A completed or failed part keeps its
    /// call's input, so the call is recovered from it when the watcher first
    /// sees the part finished (a one-shot read always does).
    fn json_tool_use_event(part: &OpenCode11xPart, index: u64) -> Option<SessionFileEvent> {
        let state = part.state.as_ref()?;
        Some(Self::json_tool_event(
            part,
            SessionEntryType::ToolUse {
                tool_name: part.tool.clone().unwrap_or_else(|| "unknown".to_string()),
                tool_id: Some(part.call_id.clone().unwrap_or_default()),
                args: state.input.clone().unwrap_or(serde_json::Value::Null),
            },
            index,
        ))
    }

    /// An event of a 1.1.x `tool` part. A call of OpenCode's sub-agent tools
    /// (`Task`, `dispatch_agent`, the same protocol as Claude Code's) and its
    /// result are tagged with the callID as their sub-agent.
    fn json_tool_event(
        part: &OpenCode11xPart,
        entry_type: SessionEntryType,
        index: u64,
    ) -> SessionFileEvent {
        let mut event = SessionFileEvent::new(
            format!("opencode-{}-{}", part.id, Uuid::new_v4()),
            entry_type,
            index,
            AgentType::OpenCode,
        );
        let is_sub_agent_tool = matches!(part.tool.as_deref(), Some("Task" | "dispatch_agent"));
        if let Some(call_id) = part.call_id.as_ref().filter(|id| !id.is_empty()) {
            if is_sub_agent_tool {
                event.sub_agent_id = Some(call_id.clone());
            }
        }
        event
    }

    fn sqlite_part_json_to_event(
        role: &str,
        part_json: &serde_json::Value,
        index: u64,
    ) -> Option<SessionFileEvent> {
        Self::dialect_part_json_to_event(&OPENCODE_SQLITE, role, part_json, index)
    }

    /// [`Self::sqlite_part_json_to_event`] for the store `dialect` describes.
    fn dialect_part_json_to_event(
        dialect: &SqliteStoreDialect,
        role: &str,
        part_json: &serde_json::Value,
        index: u64,
    ) -> Option<SessionFileEvent> {
        let part_type = part_json["type"].as_str().unwrap_or_default();
        let part_id = part_json["id"].as_str().unwrap_or("unknown");

        let entry_type = match part_type {
            "text" => {
                let content = part_json["text"].as_str().unwrap_or_default().to_string();
                if content.is_empty() {
                    return None;
                }

                match role {
                    "user" => SessionEntryType::UserMessage { content },
                    "assistant" => SessionEntryType::AgentMessage {
                        content,
                        is_thinking: false,
                    },
                    other => SessionEntryType::Unknown {
                        description: format!("Unknown role: {other}"),
                    },
                }
            }
            "reasoning" => {
                let content = part_json["reasoning"]
                    .as_str()
                    .or_else(|| part_json["text"].as_str())
                    .unwrap_or_default()
                    .to_string();
                if content.is_empty() {
                    return None;
                }
                SessionEntryType::AgentMessage {
                    content,
                    is_thinking: true,
                }
            }
            "tool" => {
                let lifecycle = Self::sqlite_tool_lifecycle(part_json)?;
                let call_id = Self::sqlite_tool_call_id(part_json)?;
                let state = &part_json["state"];
                let status = state["status"].as_str().unwrap_or_default();

                if lifecycle == ToolLifecycle::Pending {
                    return None;
                }
                if lifecycle == ToolLifecycle::Result {
                    let content = finished_tool_output(
                        status,
                        state["output"].as_str(),
                        state["error"].as_str(),
                    );
                    SessionEntryType::ToolResult {
                        // The call's own ID, as its `ToolUse` carries it, so
                        // the two pair (FSA2 class 8).
                        tool_id: call_id.to_string(),
                        content,
                        is_error: status == "error",
                    }
                } else {
                    Self::sqlite_tool_use_entry(part_json)?
                }
            }
            "file" => file_part_entry(
                role,
                part_json["filename"].as_str(),
                part_json["mime"].as_str(),
                part_json["url"].as_str(),
                part_json["source"]["path"].as_str(),
            ),
            other if Self::is_known_non_event_part_type(other) => return None,
            other => {
                trace!("Unknown OpenCode SQLite part type: {}", other);
                SessionEntryType::Unknown {
                    description: format!("Unknown OpenCode SQLite part type: {other}"),
                }
            }
        };

        Some(SessionFileEvent::new(
            format!(
                "{}-sqlite-{part_id}-{}",
                dialect.event_prefix,
                Uuid::new_v4()
            ),
            entry_type,
            index,
            dialect.agent_type.clone(),
        ))
    }

    fn sqlite_tool_call_id(part_json: &serde_json::Value) -> Option<&str> {
        part_json["callID"]
            .as_str()
            .or_else(|| part_json["call_id"].as_str())
            .filter(|call_id| !call_id.trim().is_empty())
    }

    fn sqlite_tool_name(part_json: &serde_json::Value) -> Option<&str> {
        part_json["tool"].as_str().filter(|tool_name| !tool_name.trim().is_empty())
    }

    fn sqlite_tool_use_entry(part_json: &serde_json::Value) -> Option<SessionEntryType> {
        Some(SessionEntryType::ToolUse {
            tool_name: Self::sqlite_tool_name(part_json)?.to_string(),
            tool_id: Some(Self::sqlite_tool_call_id(part_json)?.to_string()),
            args: part_json["state"]["input"].clone(),
        })
    }

    fn sqlite_tool_lifecycle(part_json: &serde_json::Value) -> Option<ToolLifecycle> {
        if part_json["type"].as_str() != Some("tool") {
            return None;
        }
        Self::sqlite_tool_name(part_json)?;
        Self::sqlite_tool_call_id(part_json)?;

        ToolLifecycle::of_status(part_json["state"]["status"].as_str()?)
    }

    /// Project one OpenCode part, as stored (a SQLite `part.data` document, or
    /// a `storage/part/<message>/<part>.json` file; both hold the same
    /// `MessageV2.Part`), in a message of `role`, read once and whole.
    ///
    /// Unlike a polling watcher, which projects a tool part as it advances, a
    /// one-shot reader sees each tool part once, so a finished call yields its
    /// [`SessionEntryType::ToolUse`] and then its
    /// [`SessionEntryType::ToolResult`], both keyed by the part's `callID` so
    /// they pair. A part that maps to nothing (bookkeeping parts such as
    /// `step-start`, empty text, a `pending` call) yields no entry, and a part
    /// of an unknown type, or a tool part without a name, call id or known
    /// status, yields [`SessionEntryType::Unknown`].
    ///
    /// `ah session import` converts a stored session part by part with it and
    /// keeps every part that yields no event as a raw record
    /// (`specs/Fleet-Session-Archive.md` §3 "Upload format").
    pub fn project_part(role: &str, part_json: &serde_json::Value) -> Vec<SessionEntryType> {
        if part_json["type"].as_str() != Some("tool") {
            return Self::sqlite_part_json_to_event(role, part_json, 0)
                .map(|event| vec![event.entry_type])
                .unwrap_or_default();
        }
        let call =
            Self::sqlite_tool_lifecycle(part_json).zip(Self::sqlite_tool_use_entry(part_json));
        let Some((lifecycle, call)) = call else {
            return vec![SessionEntryType::Unknown {
                description: "OpenCode tool part without a tool name, call id or known status"
                    .to_string(),
            }];
        };
        match lifecycle {
            ToolLifecycle::Pending => Vec::new(),
            ToolLifecycle::Use => vec![call],
            // The result as the watcher projects a finished part, keyed by the
            // call's own ID.
            ToolLifecycle::Result => std::iter::once(call)
                .chain(
                    Self::sqlite_part_json_to_event(role, part_json, 0)
                        .map(|event| event.entry_type),
                )
                .collect(),
        }
    }

    fn sqlite_part_identity(part_id: &str, part_json: &serde_json::Value) -> SqlitePartIdentity {
        match (
            part_json["type"].as_str(),
            Self::sqlite_tool_call_id(part_json),
        ) {
            (Some("tool"), Some(call_id)) => SqlitePartIdentity::Tool {
                row_id: part_id.to_string(),
                call_id: call_id.to_string(),
            },
            _ => SqlitePartIdentity::Row(part_id.to_string()),
        }
    }

    /// Is this `part` row still being written?
    ///
    /// OpenCode's SQLite `part` rows are **mutable**: the assistant's text part
    /// is inserted empty when the stream opens and UPDATED in place as tokens
    /// arrive. Captured first-hand from opencode 1.15.4 (a 193 ms window here):
    ///
    /// ```text
    /// t=2.832  {"type":"text","text":"","time":{"start":1787742570798}}
    /// t=3.025  {"type":"text","text":"The answer is 4.","time":{"start":...,"end":1787742570993}}
    /// ```
    ///
    /// `time.end` is opencode's own completion marker, so a `text`/`reasoning`
    /// part carrying a `time` object without an `end` is still in flight and
    /// must not be projected yet. Records with no `time` object at all — user
    /// text parts and the pre-`time` formats the 1.1.x fixtures use — are
    /// written once and are complete on sight.
    ///
    /// Tool input is also mutable while its state is `pending`: OpenCode's
    /// schema retains both the partial input and its raw streamed form. Wait
    /// for `running`, when the arguments are executable, before projecting the
    /// call. The bookkeeping types (`step-*`, `snapshot`, `patch`, …) project
    /// to no event at all; deferring those on an unrelated `time` shape would
    /// leave the watcher permanently "not caught up" and stall every drain.
    fn sqlite_part_is_still_streaming(part_json: &serde_json::Value) -> bool {
        match part_json["type"].as_str() {
            Some("text") | Some("reasoning") => {
                let time = &part_json["time"];
                time.is_object() && time["end"].is_null()
            }
            Some("tool") => part_json["state"]["status"].as_str() == Some("pending"),
            _ => false,
        }
    }

    /// The session a scan of the SQLite store `db_path` reads when it is not
    /// pinned (the most recently updated), with the working directory its
    /// `session` row records. `None` for a store with no sessions.
    ///
    /// A one-shot reader (`ah session-file`) takes the session's identity
    /// from this row (`specs/Native-Session-Migration.md` R3, R4) and pins
    /// its watcher to [`OpenCodeSqliteSession::id`] ([`Self::new_pinned`]),
    /// so the events and the identity come from the same session.
    pub fn select_sqlite_session(
        db_path: &Path,
    ) -> SessionWatcherResult<Option<OpenCodeSqliteSession>> {
        Ok(Self::query_sqlite_sessions(db_path, None)?.into_iter().next())
    }

    /// The `session` row of `session_id` in the SQLite store `db_path`, for
    /// a reader that reads one named session of a store holding many (`ah
    /// session-file audit`, `specs/Fleet-Session-Archive.md` §6). `None`
    /// when the store has no such session.
    pub fn sqlite_session_by_id(
        db_path: &Path,
        session_id: &str,
    ) -> SessionWatcherResult<Option<OpenCodeSqliteSession>> {
        Ok(Self::query_sqlite_sessions(db_path, Some(session_id))?.into_iter().next())
    }

    /// Every session of the SQLite store `db_path`, most recently updated
    /// first, with its working directory and how many messages it holds.
    ///
    /// A reader that covers the whole store, such as `ah session-file audit`
    /// (`specs/Fleet-Session-Archive.md` §6), reads each one through a watcher
    /// pinned to its id ([`Self::new_pinned`]). A reader that covers a whole
    /// OpenCode data directory reads it through
    /// [`OpenCodeSessionIndex`](super::opencode_index::OpenCodeSessionIndex)
    /// instead, which also drops the copies of a session that OpenCode's
    /// JSON-to-SQLite migration left in the legacy JSON storage.
    pub fn list_sqlite_sessions(db_path: &Path) -> SessionWatcherResult<Vec<SqliteStoreSession>> {
        Ok(Self::list_sqlite_session_rows(db_path)?
            .into_iter()
            .map(|row| SqliteStoreSession {
                id: row.id,
                cwd: row.cwd,
                message_count: row.message_count,
                recorded_times_ms: recorded_time_span_ms([row.time_created, row.time_updated]),
            })
            .collect())
    }

    /// Every `session` row of the SQLite store `db_path`, most recently
    /// updated first, with what a reader needs to choose between copies of
    /// one session held by several stores: its message count, its update
    /// time and the OpenCode version that wrote it. A column older stores
    /// lack (`directory`, `version`) reads as `None`.
    pub fn list_sqlite_session_rows(
        db_path: &Path,
    ) -> SessionWatcherResult<Vec<OpenCodeSqliteSessionRow>> {
        let sqlite_error = |e: rusqlite::Error| SessionWatcherError::Io(std::io::Error::other(e));
        // OpenCode's store is a foreign file; a one-shot read gets the full
        // untrusted-database hardening, and no file is created or written
        // beside the store (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`).
        // Its `quick_check` runs once per state of the store in this process
        // (`IntegrityScan::QuickCheckOncePerFileState`): a bulk import reads
        // every session of one store, and a whole-file scan per session made
        // an import of a 72 MB store of 8,781 sessions take a day (m4,
        // 2026-12-01).
        let conn = open_watched_store(
            db_path,
            ForeignOpenOptions::new().without_side_files().checked_once_while_unchanged(),
        )
        .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
        let directory_column = Self::sqlite_directory_column(&conn)?;
        let version_column = Self::sqlite_session_column_or_null(&conn, "version")?;
        let query = format!(
            "SELECT id, {directory_column}, {version_column}, time_created, time_updated, \
             (SELECT COUNT(*) FROM message WHERE message.session_id = session.id) \
             FROM session {SQLITE_SESSION_RECENCY_ORDER}"
        );
        let mut stmt = conn.prepare(&query).map_err(sqlite_error)?;
        let non_blank = |value: Option<String>| value.filter(|value| !value.trim().is_empty());
        let rows = stmt
            .query_map([], |row| {
                Ok(OpenCodeSqliteSessionRow {
                    id: row.get(0)?,
                    cwd: non_blank(row.get::<_, Option<String>>(1)?),
                    version: non_blank(row.get::<_, Option<String>>(2)?),
                    time_created: row.get::<_, Option<i64>>(3)?,
                    time_updated: row.get::<_, Option<i64>>(4)?,
                    message_count: u64::try_from(row.get::<_, i64>(5)?).unwrap_or_default(),
                })
            })
            .map_err(sqlite_error)?;
        rows.map(|row| row.map_err(sqlite_error)).collect()
    }

    /// `column` when the store's `session` table has it, else `NULL`, so a
    /// query reads stores written by OpenCode versions without that column.
    /// `column` is one of this module's literals, never input.
    fn sqlite_session_column_or_null(
        conn: &rusqlite::Connection,
        column: &'static str,
    ) -> SessionWatcherResult<&'static str> {
        let present = conn
            .prepare("SELECT 1 FROM pragma_table_info('session') WHERE name = ?1")
            .and_then(|mut stmt| stmt.exists([column]))
            .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
        Ok(if present { column } else { "NULL" })
    }

    /// `directory` when the store's `session` table has that column, else
    /// `NULL` (older stores).
    fn sqlite_directory_column(conn: &rusqlite::Connection) -> SessionWatcherResult<&'static str> {
        Self::sqlite_session_column_or_null(conn, "directory")
    }

    /// The `session` rows of `db_path` in recency order: the most recent
    /// one, or the one named `session_id`.
    fn query_sqlite_sessions(
        db_path: &Path,
        session_id: Option<&str>,
    ) -> SessionWatcherResult<Vec<OpenCodeSqliteSession>> {
        let sqlite_error = |e: rusqlite::Error| SessionWatcherError::Io(std::io::Error::other(e));
        // OpenCode's store is a foreign file; a one-shot read gets the full
        // untrusted-database hardening, and no file is created or written
        // beside the store (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`).
        // Its `quick_check` runs once per state of the store in this process
        // (`IntegrityScan::QuickCheckOncePerFileState`): a bulk import reads
        // every session of one store, and a whole-file scan per session made
        // an import of a 72 MB store of 8,781 sessions take a day (m4,
        // 2026-12-01).
        let conn = open_watched_store(
            db_path,
            ForeignOpenOptions::new().without_side_files().checked_once_while_unchanged(),
        )
        .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
        let session_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM session", [], |row| row.get(0))
            .map_err(sqlite_error)?;
        let session_count = usize::try_from(session_count).unwrap_or(usize::MAX);
        let directory_column = Self::sqlite_directory_column(&conn)?;
        let select = format!("SELECT id, {directory_column} FROM session");
        let mut stmt = match session_id {
            Some(_) => conn.prepare(&format!("{select} WHERE id = ?1")),
            None => conn.prepare(&format!("{select} {SQLITE_SESSION_RECENCY_ORDER} LIMIT 1")),
        }
        .map_err(sqlite_error)?;
        let row = |row: &rusqlite::Row<'_>| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        };
        let rows = match session_id {
            Some(id) => stmt.query_map([id], row),
            None => stmt.query_map([], row),
        }
        .map_err(sqlite_error)?;
        rows.map(|row| {
            let (id, directory) = row.map_err(sqlite_error)?;
            Ok(OpenCodeSqliteSession {
                id,
                directory: directory.filter(|directory| !directory.trim().is_empty()),
                session_count,
            })
        })
        .collect()
    }

    /// [`Self::read_dialect_sqlite_events`] for OpenCode's own store, the
    /// shape the scan tests call it in (the watch loop passes its dialect).
    #[cfg(test)]
    fn read_latest_sqlite_events(
        db_path: &Path,
        pinned_session_id: Option<&str>,
        seen_parts: &mut HashMap<SqlitePartIdentity, SeenSqlitePart>,
        start_from_end: bool,
        event_index: &mut u64,
        header_for: &mut Option<String>,
        history_before_ms: Option<u64>,
    ) -> SessionWatcherResult<SqliteScan> {
        Self::read_dialect_sqlite_events(
            &OPENCODE_SQLITE,
            db_path,
            pinned_session_id,
            seen_parts,
            start_from_end,
            event_index,
            header_for,
            history_before_ms,
            &mut OverCapLedger::new(EntryParseFailures::new(), WATCHER_NAME),
        )
    }

    /// [`Self::read_latest_sqlite_events`] for the store `dialect` describes.
    #[allow(clippy::too_many_arguments)]
    fn read_dialect_sqlite_events(
        dialect: &SqliteStoreDialect,
        db_path: &Path,
        pinned_session_id: Option<&str>,
        seen_parts: &mut HashMap<SqlitePartIdentity, SeenSqlitePart>,
        start_from_end: bool,
        event_index: &mut u64,
        header_for: &mut Option<String>,
        history_before_ms: Option<u64>,
        over_cap: &mut OverCapLedger,
    ) -> SessionWatcherResult<SqliteScan> {
        // Reopened on every poll: the untrusted-database hardening applies,
        // without the whole-file `quick_check` an every-poll reopen cannot
        // afford (`ah_foreign_sqlite::IntegrityScan::PerPageChecksOnly`). No
        // file is created or written beside the store
        // (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`).
        let conn = open_foreign_sqlite(
            db_path,
            ForeignOpenOptions::new().without_side_files().polling(),
        )
        .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
        // No value longer than a record is loaded: the record columns
        // (`message.data`, `part.data`) are fetched through capped readers,
        // and any other value that long fails the scan (SEC-681).
        limit_value_length(&conn);

        let session_id = match pinned_session_id {
            Some(session_id) => session_id.to_owned(),
            None => match conn.query_row(
                &format!("SELECT id FROM session {SQLITE_SESSION_RECENCY_ORDER} LIMIT 1"),
                [],
                |row| row.get::<_, String>(0),
            ) {
                Ok(session_id) => session_id,
                Err(rusqlite::Error::QueryReturnedNoRows) => {
                    return Ok(SqliteScan {
                        events: Vec::new(),
                        deferred: 0,
                    });
                }
                Err(e) => return Err(SessionWatcherError::Io(std::io::Error::other(e))),
            },
        };

        let mut events = Vec::new();
        // The session's header, once per session the scan follows (an
        // unpinned watcher follows the most recent one), before its entries
        // and whether or not the existing ones are skipped.
        if header_for.as_deref() != Some(session_id.as_str()) {
            let directory_column = Self::sqlite_directory_column(&conn)?;
            let version_column = Self::sqlite_session_column_or_null(&conn, "version")?;
            let parent_column = Self::sqlite_session_column_or_null(&conn, "parent_id")?;
            let row = conn.query_row(
                &format!(
                    "SELECT {directory_column}, {version_column}, {parent_column} \
                     FROM session WHERE id = ?1"
                ),
                [&session_id],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            );
            match row {
                Ok((directory, version, parent_id)) => {
                    let non_blank =
                        |value: Option<String>| value.filter(|value| !value.trim().is_empty());
                    events.push(dialect_session_header_event(
                        dialect,
                        &session_id,
                        non_blank(directory).as_deref(),
                        non_blank(version).as_deref(),
                        non_blank(parent_id).as_deref(),
                        *event_index,
                    ));
                    *event_index += 1;
                    *header_for = Some(session_id.clone());
                }
                // A pinned session not written yet: its header comes with
                // its row.
                Err(rusqlite::Error::QueryReturnedNoRows) => {}
                Err(e) => return Err(SessionWatcherError::Io(std::io::Error::other(e))),
            }
        }

        // A row's `data` is never selected: its `typeof()` is (answered from
        // the record header), and the value is fetched by `rowid` through a
        // reader that measures it first and skips one longer than a record
        // (SEC-681, `store_value_bounds`).
        let mut message_values =
            CappedValueReader::new(&conn, "message", "data", MAX_RECORD_VALUE_BYTES);
        let mut part_values = CappedValueReader::new(&conn, "part", "data", MAX_RECORD_VALUE_BYTES);
        let mut message_stmt = conn
            .prepare(&format!(
                "SELECT rowid, id, typeof(data), time_created FROM message WHERE session_id = ?1 {}",
                dialect.message_order
            ))
            .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
        let mut message_rows = message_stmt
            .query([&session_id])
            .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
        let mut deferred = 0_usize;

        while let Some(message_row) = message_rows
            .next()
            .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?
        {
            let message_rowid: i64 = message_row
                .get(0)
                .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
            let message_id: String = message_row
                .get(1)
                .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
            let message_type: String = message_row
                .get(2)
                .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
            // A message longer than a record, or too costly to parse, is
            // skipped with its parts and counted once; a NULL one has no
            // parts to project.
            let Some(message_data) = over_cap
                .fetch_json(&mut message_values, message_rowid, &message_type, || {
                    format!("OpenCode SQLite message {}", short_key(&message_id))
                })
                .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?
            else {
                continue;
            };
            let message_json: serde_json::Value =
                serde_json::from_slice(&message_data).map_err(|e| {
                    SessionWatcherError::JsonParse {
                        offset: *event_index,
                        message: format!("Failed to parse OpenCode SQLite message: {e}"),
                    }
                })?;
            if dialect.skip_model_only_messages && is_model_only_message(&message_json) {
                continue;
            }
            let role = message_json["role"].as_str().unwrap_or("assistant");
            // A message of the session's history (`with_history_before`):
            // its parts are recorded as seen, never projected.
            let message_created_ms = message_row.get::<_, Option<i64>>(3).ok().flatten();
            let history = history_before_ms.is_some_and(|before| {
                message_created_ms
                    .is_some_and(|created| u64::try_from(created).unwrap_or(0) < before)
            });

            let mut part_stmt = conn
                .prepare(&format!(
                    "SELECT rowid, id, typeof(data) FROM part \
                     WHERE session_id = ?1 AND message_id = ?2 {}",
                    dialect.part_order
                ))
                .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
            let mut part_rows = part_stmt
                .query(rusqlite::params![&session_id, &message_id])
                .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;

            while let Some(part_row) = part_rows
                .next()
                .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?
            {
                let part_rowid: i64 = part_row
                    .get(0)
                    .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
                let part_id: String = part_row
                    .get(1)
                    .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
                let part_type: String = part_row
                    .get(2)
                    .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
                // A part longer than a record, or too costly to parse, is
                // skipped and counted once, never read (SEC-681).
                let Some(part_bytes) = over_cap
                    .fetch_json(&mut part_values, part_rowid, &part_type, || {
                        format!("OpenCode SQLite part {}", short_key(&part_id))
                    })
                    .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?
                else {
                    continue;
                };
                let part_digest: [u8; 32] = Sha256::digest(&part_bytes).into();

                let parsed = String::from_utf8(part_bytes)
                    .map_err(|error| error.to_string())
                    .and_then(|part_data| {
                        serde_json::from_str::<serde_json::Value>(&part_data)
                            .map(|part_json| (part_data, part_json))
                            .map_err(|error| error.to_string())
                    });
                let (part_data, part_json) = match parsed {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        // A row we cannot parse must not discard the events this
                        // pass already gathered, and must not be recorded as
                        // seen — a torn read of a row mid-update is exactly the
                        // case that resolves itself on the next poll.
                        warn!(
                            part_id = %part_id,
                            %error,
                            "Skipping unparsable OpenCode SQLite part; will retry on the next scan"
                        );
                        deferred += 1;
                        continue;
                    }
                };
                let identity = Self::sqlite_part_identity(&part_id, &part_json);

                // Dedupe on both the logical identity and current content.
                // OpenCode mutates rows in place, and defensive import paths
                // may reuse a row id for a different retained callID.
                if seen_parts.get(&identity).is_some_and(|seen| seen.digest == part_digest) {
                    continue;
                }

                let current_tool_lifecycle = Self::sqlite_tool_lifecycle(&part_json);
                let previous_tool_lifecycle =
                    seen_parts.get(&identity).and_then(|seen| seen.tool_lifecycle);
                let tool_lifecycle =
                    previous_tool_lifecycle.into_iter().chain(current_tool_lifecycle).max();
                let previous_tool_use_emitted =
                    seen_parts.get(&identity).is_some_and(|seen| seen.tool_use_emitted);

                if start_from_end || history {
                    // Baseline pass: remember both the bytes and the logical
                    // lifecycle stage we are choosing to ignore. A pending
                    // baseline call may still advance to a result later.
                    seen_parts.insert(
                        identity,
                        SeenSqlitePart {
                            digest: part_digest,
                            tool_lifecycle,
                            tool_use_emitted: false,
                        },
                    );
                    continue;
                }

                if Self::sqlite_part_is_still_streaming(&part_json) {
                    // Leave it unrecorded so the completed state is projected
                    // once opencode stamps `time.end`.
                    trace!(
                        part_id = %part_id,
                        "Deferring OpenCode SQLite part that is still streaming"
                    );
                    deferred += 1;
                    continue;
                }

                let advances_tool_lifecycle = match current_tool_lifecycle {
                    Some(current) => {
                        previous_tool_lifecycle.is_none_or(|previous| current > previous)
                    }
                    None => true,
                };
                let missed_tool_use = current_tool_lifecycle == Some(ToolLifecycle::Result)
                    && advances_tool_lifecycle
                    && !previous_tool_use_emitted;
                let mut tool_use_emitted = previous_tool_use_emitted;
                if missed_tool_use {
                    // Polling can first observe a fast call only after it has
                    // completed. Completed/error rows retain the final input
                    // and callID, so recover the use before emitting the result
                    // instead of losing one half of the logical lifecycle.
                    if let Some(entry_type) = Self::sqlite_tool_use_entry(&part_json) {
                        let mut event = SessionFileEvent::new(
                            format!(
                                "{}-sqlite-{part_id}-{}",
                                dialect.event_prefix,
                                Uuid::new_v4()
                            ),
                            entry_type,
                            *event_index,
                            dialect.agent_type.clone(),
                        );
                        event.raw_json = Some(part_data.clone());
                        events.push(event);
                        *event_index += 1;
                        tool_use_emitted = true;
                    }
                }
                if advances_tool_lifecycle {
                    if let Some(mut event) =
                        Self::dialect_part_json_to_event(dialect, role, &part_json, *event_index)
                    {
                        event.raw_json = Some(part_data.clone());
                        if matches!(&event.entry_type, SessionEntryType::ToolUse { .. }) {
                            tool_use_emitted = true;
                        }
                        events.push(event);
                        *event_index += 1;
                    }
                }
                seen_parts.insert(
                    identity,
                    SeenSqlitePart {
                        digest: part_digest,
                        tool_lifecycle,
                        tool_use_emitted,
                    },
                );
            }
        }

        Ok(SqliteScan { events, deferred })
    }

    async fn watch_loop_sqlite(
        db_path: PathBuf,
        pinned_session_id: Option<String>,
        running: Arc<AtomicBool>,
        progress: WatchProgress,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        mode: SqliteWatchMode,
    ) {
        let SqliteWatchMode {
            start_from_end,
            complete_read,
            dialect,
            history_before_ms,
            tail_wake,
            parse_failures,
        } = mode;
        // The store values skipped as longer than a record, counted once each.
        let mut over_cap = OverCapLedger::new(parse_failures, WATCHER_NAME);
        // Logical row/call identity -> the exact payload, highest lifecycle,
        // and whether this watcher actually emitted the call's ToolUse.
        let mut seen_parts: HashMap<SqlitePartIdentity, SeenSqlitePart> = HashMap::new();
        let mut event_index = progress.events_seen();
        let mut first_read = true;
        let mut consecutive_read_failures = 0_u32;
        // The session whose header was emitted.
        let mut header_for: Option<String> = None;

        loop {
            if !running.load(Ordering::Relaxed) {
                debug!("OpenCodeSessionWatcher: SQLite shutdown requested");
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                debug!("OpenCodeSessionWatcher: SQLite shutdown signal received");
                running.store(false, Ordering::Relaxed);
                return;
            }

            if !db_path.exists() {
                if complete_read {
                    // A complete store that is gone cannot be read to its
                    // end; closing the channel tells the reader so.
                    warn!(
                        path = %db_path.display(),
                        "OpenCodeSessionWatcher: SQLite store vanished during a complete read"
                    );
                    running.store(false, Ordering::Relaxed);
                    return;
                }
                // Nothing to consume yet, and nothing learned about whether we
                // are caught up — leave the flag as it stands. Its creation is
                // a change discovery reports, so a nudged wake ends then.
                tail_wake.wait().await;
                continue;
            }

            let skip_existing = start_from_end && first_read;
            match Self::read_dialect_sqlite_events(
                dialect,
                &db_path,
                pinned_session_id.as_deref(),
                &mut seen_parts,
                skip_existing,
                &mut event_index,
                &mut header_for,
                history_before_ms,
                &mut over_cap,
            ) {
                Ok(scan) => {
                    first_read = false;
                    consecutive_read_failures = 0;
                    // The scan returns every part whose stored state differs
                    // from what we last projected, so an empty result means the
                    // database holds nothing we have not already forwarded.
                    let emitted = scan.events.len();
                    for event in scan.events {
                        if event_tx.send(event).await.is_err() {
                            debug!("OpenCodeSessionWatcher: SQLite event channel closed");
                            running.store(false, Ordering::Relaxed);
                            return;
                        }
                        progress.set_events_seen(event_index);
                    }
                    progress.scan_completed(emitted, scan.deferred);
                }
                Err(e) if complete_read => {
                    // Nobody writes a complete store, so a failed scan will
                    // fail again: end the read, which the reader reports as
                    // incomplete, rather than retry it forever.
                    warn!(
                        path = %db_path.display(),
                        "OpenCodeSessionWatcher: SQLite read failed during a complete read: {e}"
                    );
                    running.store(false, Ordering::Relaxed);
                    return;
                }
                Err(e) => {
                    // A single failed read is normal (the store is written
                    // concurrently), but a read that keeps failing produces a
                    // watcher that is silently blind. Surface that instead of
                    // leaving the only evidence at trace level.
                    consecutive_read_failures += 1;
                    if consecutive_read_failures == 1
                        || consecutive_read_failures.is_multiple_of(100)
                    {
                        warn!(
                            path = %db_path.display(),
                            attempts = consecutive_read_failures,
                            "OpenCodeSessionWatcher: SQLite read failed: {e}"
                        );
                    } else {
                        trace!(
                            "OpenCodeSessionWatcher: SQLite read failed for {}: {}",
                            db_path.display(),
                            e
                        );
                    }
                }
            }

            // Wait for the store to change: a nudge from the recording's
            // watch (OpenCode writes the `-wal` sidecar, which discovery
            // routes here), or the poll interval when nothing nudges.
            tail_wake.wait().await;
        }
    }

    // ========================================================================
    // Legacy Format Support (for backwards compatibility with tests)
    // ========================================================================

    /// Main watch loop for legacy single-file format (pre-1.1.x).
    ///
    /// The legacy format stores all messages in a single JSON file that is
    /// rewritten on each update. We need to poll the file for changes and
    /// parse new messages incrementally.
    async fn watch_loop_legacy(
        session_path: PathBuf,
        running: Arc<AtomicBool>,
        progress: WatchProgress,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
        parse_failures: Arc<EntryParseFailures>,
    ) {
        // A document skipped for its length or cost is counted once while it
        // keeps its length ([`read_json_file`]).
        let mut over_cap = OverCapLedger::new(parse_failures, WATCHER_NAME);
        let mut messages_seen: usize = 0;
        let mut last_file_len: u64 = 0;
        let mut file_found = false;

        // Initial phase: wait for file to exist
        while !file_found {
            if !running.load(Ordering::Relaxed) {
                debug!("OpenCodeSessionWatcher: Shutdown requested before file found");
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                debug!("OpenCodeSessionWatcher: Shutdown signal received");
                running.store(false, Ordering::Relaxed);
                return;
            }

            match fs::metadata(&session_path).await {
                Ok(metadata) => {
                    file_found = true;
                    last_file_len = metadata.len();

                    // Read and process the initial file content
                    if let Some(content) = read_json_file(&session_path, Some(&mut over_cap)).await
                    {
                        if let Ok(session) = serde_json::from_slice::<OpenCodeSession>(&content) {
                            if start_from_end {
                                // Just count messages to skip them
                                messages_seen = session.messages.len();
                                progress.set_events_seen(messages_seen as u64);
                                progress.scan_completed(0, 0);
                                debug!(
                                    "OpenCodeSessionWatcher: Starting from end, {} messages seen",
                                    messages_seen
                                );
                            } else {
                                // Emit events for existing messages
                                match Self::parse_new_entries_legacy(&content, 0) {
                                    Ok(events) => {
                                        let new_count = events.len();
                                        for event in events {
                                            if event_tx.send(event).await.is_err() {
                                                debug!(
                                                    "OpenCodeSessionWatcher: Event channel closed"
                                                );
                                                running.store(false, Ordering::Relaxed);
                                                return;
                                            }
                                        }
                                        messages_seen = new_count;
                                        progress.set_events_seen(messages_seen as u64);
                                        progress.scan_completed(new_count, 0);
                                        debug!(
                                            "OpenCodeSessionWatcher: Initial parse emitted {} events",
                                            new_count
                                        );
                                    }
                                    Err(e) => {
                                        debug!(
                                            "OpenCodeSessionWatcher: Error parsing initial file: {}",
                                            e
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                Err(_) => {
                    trace!(
                        "OpenCodeSessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                }
            }

            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
        }

        // Main watch loop
        loop {
            if !running.load(Ordering::Relaxed) {
                debug!("OpenCodeSessionWatcher: Shutdown requested");
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                debug!("OpenCodeSessionWatcher: Shutdown signal received");
                running.store(false, Ordering::Relaxed);
                return;
            }

            // Check if file has changed
            let current_len = match fs::metadata(&session_path).await {
                Ok(m) => m.len(),
                Err(e) => {
                    trace!(
                        "OpenCodeSessionWatcher: Error checking file: {} - {}",
                        session_path.display(),
                        e
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                    continue;
                }
            };

            if current_len != last_file_len {
                last_file_len = current_len;

                // Read and parse the file
                let Some(content) = read_json_file(&session_path, Some(&mut over_cap)).await else {
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                    continue;
                };

                match Self::parse_new_entries_legacy(&content, messages_seen) {
                    Ok(events) => {
                        let new_event_count = events.len();
                        for event in events {
                            if event_tx.send(event).await.is_err() {
                                debug!("OpenCodeSessionWatcher: Event channel closed");
                                running.store(false, Ordering::Relaxed);
                                return;
                            }
                        }
                        messages_seen += new_event_count;
                        progress.set_events_seen(messages_seen as u64);
                        progress.scan_completed(new_event_count, 0);
                        debug!(
                            "OpenCodeSessionWatcher: Emitted {} new events, total seen: {}",
                            new_event_count, messages_seen
                        );
                    }
                    Err(e) => {
                        debug!("OpenCodeSessionWatcher: Error parsing session: {}", e);
                    }
                }
            } else {
                // The file is byte-identical to the last pass, so everything it
                // holds has already been forwarded.
                progress.scan_completed(0, 0);
            }

            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
        }
    }

    /// Parse a legacy OpenCode session file and return new events.
    /// This is kept for backwards compatibility with tests using the old format.
    #[allow(dead_code)]
    fn parse_new_entries_legacy(
        content: &[u8],
        messages_seen: usize,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let session: OpenCodeSession =
            serde_json::from_slice(content).map_err(|e| SessionWatcherError::JsonParse {
                offset: 0,
                message: format!("Failed to parse OpenCode session JSON: {}", e),
            })?;

        let mut events = Vec::new();

        for (idx, message) in session.messages.iter().enumerate().skip(messages_seen) {
            let entry_type = Self::convert_legacy_message_to_entry_type(message);
            let event_id = format!("opencode-{}-{}", idx, Uuid::new_v4());

            let mut event =
                SessionFileEvent::new(event_id, entry_type, idx as u64, AgentType::OpenCode);

            if let Ok(raw) = serde_json::to_string(message) {
                event.raw_json = Some(raw);
            }

            events.push(event);
        }

        Ok(events)
    }

    /// Convert a legacy OpenCode message to a SessionEntryType.
    #[allow(dead_code)]
    fn convert_legacy_message_to_entry_type(message: &OpenCodeMessage) -> SessionEntryType {
        match message.role.as_str() {
            "user" => SessionEntryType::UserMessage {
                content: message.content.clone().unwrap_or_default(),
            },

            "assistant" => {
                if let Some(tool_calls) = &message.tool_calls {
                    if let Some(first_call) = tool_calls.first() {
                        let args: serde_json::Value = crate::session_watchers::parse_embedded_json(
                            &first_call.function.arguments,
                        )
                        .unwrap_or(serde_json::Value::Null);

                        return SessionEntryType::ToolUse {
                            tool_name: first_call.function.name.clone(),
                            tool_id: Some(first_call.id.clone()),
                            args,
                        };
                    }
                }

                SessionEntryType::AgentMessage {
                    content: message.content.clone().unwrap_or_default(),
                    is_thinking: false,
                }
            }

            "tool" => SessionEntryType::ToolResult {
                tool_id: message.tool_call_id.clone().unwrap_or_default(),
                content: message.content.clone().unwrap_or_default(),
                is_error: false,
            },

            other => SessionEntryType::Unknown {
                description: format!("Unknown message role: {}", other),
            },
        }
    }
}

/// Get the user's home directory.
fn dirs_home() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
}

/// Dropping a running watcher ends its watch task; see
/// [`super::signal_watch_task_stop`].
impl Drop for OpenCodeSessionWatcher {
    fn drop(&mut self) {
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for OpenCodeSessionWatcher {
    fn agent_type(&self) -> AgentType {
        self.sqlite_dialect.agent_type.clone()
    }

    fn session_path(&self) -> &Path {
        &self.session_path
    }

    async fn start(
        &mut self,
        start_from_end: bool,
    ) -> SessionWatcherResult<mpsc::Receiver<SessionFileEvent>> {
        if self.running.load(Ordering::Relaxed) {
            return Err(SessionWatcherError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "Watcher is already running",
            )));
        }

        let (event_tx, event_rx) = mpsc::channel(100);
        let (shutdown_tx, shutdown_rx) = mpsc::channel(1);

        self.running.store(true, Ordering::Relaxed);
        self.shutdown_tx = Some(shutdown_tx);

        let session_path = self.session_path.clone();
        let storage_base = self.storage_base.clone();
        let session_id = self.session_id.clone();
        let running = self.running.clone();
        let progress = self.progress.clone();
        let complete_read = self.complete_read;
        let history_before_ms = self.history_before_ms;
        let tail_wake = self.tail_wake.clone();
        let parse_failures = Arc::clone(&self.parse_failures);

        // Detect format: 1.2.x uses SQLite DBs; 1.1.x uses
        // storage/session/{projectID}/ses_*.json path structure.
        // Normalize to forward slashes for cross-platform comparison (Windows uses backslashes).
        let session_path_normalized = session_path.to_string_lossy().replace('\\', "/");
        let is_sqlite_format =
            self.force_sqlite || session_path.extension().is_some_and(|ext| ext == "db");
        let dialect = self.sqlite_dialect;
        let is_11x_format = session_path_normalized.contains("/storage/session/");

        if is_sqlite_format {
            debug!(
                "OpenCodeSessionWatcher: Using SQLite format for {}",
                session_path.display()
            );
            tokio::spawn(async move {
                Self::watch_loop_sqlite(
                    session_path,
                    session_id,
                    running,
                    progress,
                    event_tx,
                    shutdown_rx,
                    SqliteWatchMode {
                        start_from_end,
                        complete_read,
                        dialect,
                        history_before_ms,
                        tail_wake,
                        parse_failures,
                    },
                )
                .await;
            });
        } else if is_11x_format {
            debug!(
                "OpenCodeSessionWatcher: Using 1.1.x multi-file format for {}",
                session_path.display()
            );
            tokio::spawn(async move {
                Self::watch_loop_11x(
                    session_path,
                    storage_base,
                    running,
                    progress,
                    event_tx,
                    shutdown_rx,
                    JsonWatchMode {
                        start_from_end,
                        history_before_ms,
                        parse_failures,
                    },
                )
                .await;
            });
        } else {
            debug!(
                "OpenCodeSessionWatcher: Using legacy single-file format for {}",
                session_path.display()
            );
            tokio::spawn(async move {
                Self::watch_loop_legacy(
                    session_path,
                    running,
                    progress,
                    event_tx,
                    shutdown_rx,
                    start_from_end,
                    parse_failures,
                )
                .await;
            });
        }

        debug!(
            "OpenCodeSessionWatcher: Started watching {}",
            self.session_path.display()
        );
        Ok(event_rx)
    }

    async fn stop(&mut self) -> SessionWatcherResult<()> {
        if !self.running.load(Ordering::Relaxed) {
            return Ok(());
        }

        self.running.store(false, Ordering::Relaxed);

        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(()).await;
        }
        // A nudged wait would otherwise last until its fallback.
        self.tail_wake.interrupt();

        debug!(
            "OpenCodeSessionWatcher: Stopped watching {}",
            self.session_path.display()
        );
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    fn set_tail_wake(&mut self, wake: TailWake) {
        self.tail_wake = wake;
    }

    /// **Not a byte offset.** OpenCode's session state lives in a SQLite
    /// database (1.2.x) or a tree of JSON files (1.1.x), neither of which the
    /// watcher reads by seeking, so it reports how many events it has emitted
    /// instead. Nothing may compare this against a file length — see
    /// [`Self::is_caught_up`], which is the supported way to ask whether the
    /// watcher has consumed everything available.
    fn current_offset(&self) -> u64 {
        self.progress.events_seen()
    }

    /// Reports whether the most recently completed scan pass found nothing new,
    /// overriding the trait's byte-offset default, which would compare an event
    /// count against a database file's length and therefore never be true.
    fn is_caught_up(&self) -> bool {
        self.progress.is_caught_up()
    }

    fn entry_parse_failures(&self) -> Option<Arc<EntryParseFailures>> {
        Some(Arc::clone(&self.parse_failures))
    }

    fn prepare_complete_read(&mut self) {
        self.complete_read = true;
    }

    /// The latest completed scan found nothing new, even if it deferred a part
    /// that is still streaming: once the session has ended (a complete store,
    /// or a live one whose agent has exited) that part will never finish.
    fn has_read_to_end(&self) -> bool {
        self.progress.has_reached_end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use tempfile::TempDir;
    use tokio::fs;
    use tokio::time::{Duration, timeout};

    /// `has_read_to_end` reports the latest completed pass, not any earlier
    /// one. A live consumer ends the watch on it once the session is over
    /// (FSA2 round A2): if an empty pass early in the session left it set for
    /// good, a watcher starved after the agent's last write would be stopped
    /// before any pass had read those rows, and they would be lost.
    #[test]
    #[serial_test::parallel(env)]
    fn reached_end_describes_the_latest_scan_pass() {
        let progress = WatchProgress::default();
        assert!(!progress.has_reached_end(), "no pass has completed yet");

        progress.scan_completed(0, 0);
        assert!(progress.has_reached_end(), "an empty pass reached the end");

        progress.scan_completed(3, 0);
        assert!(
            !progress.has_reached_end(),
            "a pass that emitted rows has not shown that nothing follows them"
        );

        progress.scan_completed(0, 1);
        assert!(
            progress.has_reached_end() && !progress.is_caught_up(),
            "a pass that only deferred a streaming part reached the end, but is not caught up"
        );
    }

    // ========================================================================
    // Test Helpers for 1.1.x Format
    // ========================================================================

    fn create_test_log(name: &str) -> PathBuf {
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("opencode-session-watcher");
        std::fs::create_dir_all(&log_dir).expect("create test log dir");
        let log_path = log_dir.join(format!("{}-{}.log", name, Uuid::new_v4()));
        std::fs::write(&log_path, "").expect("create test log");
        log_path
    }

    fn append_test_log(log_path: &Path, content: &str) {
        use std::io::Write as _;

        let mut log =
            std::fs::OpenOptions::new().append(true).open(log_path).expect("open test log");
        writeln!(log, "{content}").expect("append test log");
    }

    fn write_test_log(name: &str, content: &str) {
        let log_path = create_test_log(name);
        append_test_log(&log_path, content);
    }

    /// Receive the watcher's first event, which must be the session's
    /// header, and return the session id it names.
    async fn expect_session_header(rx: &mut mpsc::Receiver<SessionFileEvent>) -> String {
        let event = timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("the session's header in time")
            .expect("the channel is open");
        let SessionEntryType::SessionHeader { session_id, .. } = event.entry_type else {
            panic!("the first event is the session's header: {event:?}");
        };
        session_id
    }

    async fn setup_11x_storage(temp_dir: &TempDir) -> (PathBuf, String) {
        let storage = temp_dir.path().join("storage");
        let session_dir = storage.join("session").join("global");
        let message_dir = storage.join("message");
        let part_dir = storage.join("part");

        fs::create_dir_all(&session_dir).await.unwrap();
        fs::create_dir_all(&message_dir).await.unwrap();
        fs::create_dir_all(&part_dir).await.unwrap();

        let session_id = "ses_test123";
        let session = OpenCode11xSession {
            id: session_id.to_string(),
            slug: "test-session".to_string(),
            version: "1.1.23".to_string(),
            project_id: "global".to_string(),
            directory: "/workspace".to_string(),
            title: "Test Session".to_string(),
            time: OpenCode11xTime {
                created: 1700000000000,
                updated: 1700000000000,
                completed: 0,
            },
            summary: OpenCode11xSummary::default(),
            parent_id: None,
        };

        let session_path = session_dir.join(format!("{}.json", session_id));
        fs::write(&session_path, serde_json::to_string(&session).unwrap())
            .await
            .unwrap();

        // Create message directory for this session
        fs::create_dir_all(message_dir.join(session_id)).await.unwrap();

        (session_path, session_id.to_string())
    }

    async fn add_user_message(temp_dir: &TempDir, session_id: &str, msg_id: &str, content: &str) {
        let storage = temp_dir.path().join("storage");
        let msg_dir = storage.join("message").join(session_id);
        let part_dir = storage.join("part").join(msg_id);

        fs::create_dir_all(&msg_dir).await.unwrap();
        fs::create_dir_all(&part_dir).await.unwrap();

        // Create message file
        let message = OpenCode11xMessage {
            id: msg_id.to_string(),
            session_id: session_id.to_string(),
            role: "user".to_string(),
            time: OpenCode11xTime {
                created: chrono::Utc::now().timestamp_millis() as u64,
                updated: 0,
                completed: 0,
            },
            parent_id: None,
            model_id: None,
            provider_id: None,
            agent: None,
        };
        fs::write(
            msg_dir.join(format!("{}.json", msg_id)),
            serde_json::to_string(&message).unwrap(),
        )
        .await
        .unwrap();

        // Create part file
        let part = OpenCode11xPart {
            id: format!("prt_{}", msg_id),
            session_id: session_id.to_string(),
            message_id: msg_id.to_string(),
            part_type: "text".to_string(),
            text: Some(content.to_string()),
            call_id: None,
            tool: None,
            state: None,
            reasoning: None,
            file: OpenCode11xFileFields::default(),
        };
        fs::write(
            part_dir.join(format!("prt_{}.json", msg_id)),
            serde_json::to_string(&part).unwrap(),
        )
        .await
        .unwrap();
    }

    async fn add_assistant_message(
        temp_dir: &TempDir,
        session_id: &str,
        msg_id: &str,
        content: &str,
    ) {
        let storage = temp_dir.path().join("storage");
        let msg_dir = storage.join("message").join(session_id);
        let part_dir = storage.join("part").join(msg_id);

        fs::create_dir_all(&msg_dir).await.unwrap();
        fs::create_dir_all(&part_dir).await.unwrap();

        let message = OpenCode11xMessage {
            id: msg_id.to_string(),
            session_id: session_id.to_string(),
            role: "assistant".to_string(),
            time: OpenCode11xTime {
                created: chrono::Utc::now().timestamp_millis() as u64,
                updated: 0,
                completed: 0,
            },
            parent_id: None,
            model_id: None,
            provider_id: None,
            agent: None,
        };
        fs::write(
            msg_dir.join(format!("{}.json", msg_id)),
            serde_json::to_string(&message).unwrap(),
        )
        .await
        .unwrap();

        let part = OpenCode11xPart {
            id: format!("prt_{}", msg_id),
            session_id: session_id.to_string(),
            message_id: msg_id.to_string(),
            part_type: "text".to_string(),
            text: Some(content.to_string()),
            call_id: None,
            tool: None,
            state: None,
            reasoning: None,
            file: OpenCode11xFileFields::default(),
        };
        fs::write(
            part_dir.join(format!("prt_{}.json", msg_id)),
            serde_json::to_string(&part).unwrap(),
        )
        .await
        .unwrap();
    }

    async fn add_tool_call(
        temp_dir: &TempDir,
        session_id: &str,
        msg_id: &str,
        tool_name: &str,
        output: &str,
    ) {
        write_tool_part(
            temp_dir,
            session_id,
            msg_id,
            tool_name,
            "completed",
            Some(output),
        )
        .await;
    }

    /// Write (or rewrite) an assistant message `msg_id` holding one `tool`
    /// part, callID `call_123`, in `status`: OpenCode 1.1.x rewrites a part
    /// file in place as its call runs and completes.
    async fn write_tool_part(
        temp_dir: &TempDir,
        session_id: &str,
        msg_id: &str,
        tool_name: &str,
        status: &str,
        output: Option<&str>,
    ) {
        let storage = temp_dir.path().join("storage");
        let msg_dir = storage.join("message").join(session_id);
        let part_dir = storage.join("part").join(msg_id);

        fs::create_dir_all(&msg_dir).await.unwrap();
        fs::create_dir_all(&part_dir).await.unwrap();

        let message = OpenCode11xMessage {
            id: msg_id.to_string(),
            session_id: session_id.to_string(),
            role: "assistant".to_string(),
            time: OpenCode11xTime {
                created: chrono::Utc::now().timestamp_millis() as u64,
                updated: 0,
                completed: 0,
            },
            parent_id: None,
            model_id: None,
            provider_id: None,
            agent: None,
        };
        fs::write(
            msg_dir.join(format!("{}.json", msg_id)),
            serde_json::to_string(&message).unwrap(),
        )
        .await
        .unwrap();

        let part = OpenCode11xPart {
            id: format!("prt_{}", msg_id),
            session_id: session_id.to_string(),
            message_id: msg_id.to_string(),
            part_type: "tool".to_string(),
            text: None,
            call_id: Some("call_123".to_string()),
            tool: Some(tool_name.to_string()),
            state: Some(OpenCode11xToolState {
                status: status.to_string(),
                input: Some(serde_json::json!({"command": "ls -la"})),
                output: output.map(str::to_string),
                error: None,
                title: None,
                metadata: None,
                time: None,
            }),
            reasoning: None,
            file: OpenCode11xFileFields::default(),
        };
        fs::write(
            part_dir.join(format!("prt_{}.json", msg_id)),
            serde_json::to_string(&part).unwrap(),
        )
        .await
        .unwrap();
    }

    fn setup_sqlite_storage(temp_dir: &TempDir) -> PathBuf {
        let db_path = temp_dir.path().join("opencode-stable.db");
        let conn = Connection::open(&db_path).expect("open sqlite db");
        conn.execute_batch(
            r#"
            CREATE TABLE session (
                id TEXT PRIMARY KEY,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                data TEXT NOT NULL,
                time_created INTEGER NOT NULL
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                message_id TEXT NOT NULL,
                data TEXT NOT NULL,
                time_created INTEGER NOT NULL
            );
            "#,
        )
        .expect("create sqlite schema");

        conn.execute(
            "INSERT INTO session (id, time_created, time_updated) VALUES (?1, ?2, ?3)",
            rusqlite::params!["ses_sqlite", 1_i64, 3_i64],
        )
        .expect("insert session");

        let user_message = OpenCode11xMessage {
            id: "msg_user".to_string(),
            session_id: "ses_sqlite".to_string(),
            role: "user".to_string(),
            time: OpenCode11xTime {
                created: 1,
                updated: 0,
                completed: 0,
            },
            parent_id: None,
            model_id: None,
            provider_id: None,
            agent: None,
        };
        let tool_message = OpenCode11xMessage {
            id: "msg_tool".to_string(),
            session_id: "ses_sqlite".to_string(),
            role: "assistant".to_string(),
            time: OpenCode11xTime {
                created: 2,
                updated: 0,
                completed: 0,
            },
            parent_id: None,
            model_id: None,
            provider_id: None,
            agent: None,
        };
        conn.execute(
            "INSERT INTO message (id, session_id, data, time_created) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                &user_message.id,
                "ses_sqlite",
                serde_json::to_string(&user_message).expect("serialize user message"),
                1_i64
            ],
        )
        .expect("insert user message");
        conn.execute(
            "INSERT INTO message (id, session_id, data, time_created) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                &tool_message.id,
                "ses_sqlite",
                serde_json::to_string(&tool_message).expect("serialize tool message"),
                2_i64
            ],
        )
        .expect("insert tool message");

        let user_part = OpenCode11xPart {
            id: "prt_user".to_string(),
            session_id: "ses_sqlite".to_string(),
            message_id: "msg_user".to_string(),
            part_type: "text".to_string(),
            text: Some("Create a helper module".to_string()),
            call_id: None,
            tool: None,
            state: None,
            reasoning: None,
            file: OpenCode11xFileFields::default(),
        };
        let tool_part = OpenCode11xPart {
            id: "prt_tool".to_string(),
            session_id: "ses_sqlite".to_string(),
            message_id: "msg_tool".to_string(),
            part_type: "tool".to_string(),
            text: None,
            call_id: Some("call_abc".to_string()),
            tool: Some("read".to_string()),
            state: Some(OpenCode11xToolState {
                status: "completed".to_string(),
                input: Some(serde_json::json!({"filePath": "src/lib.rs"})),
                output: Some("pub fn helper() {}".to_string()),
                error: None,
                title: None,
                metadata: None,
                time: None,
            }),
            reasoning: None,
            file: OpenCode11xFileFields::default(),
        };
        conn.execute(
            "INSERT INTO part (id, session_id, message_id, data, time_created) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                &user_part.id,
                "ses_sqlite",
                "msg_user",
                serde_json::to_string(&user_part).expect("serialize user part"),
                1_i64
            ],
        )
        .expect("insert user part");
        conn.execute(
            "INSERT INTO part (id, session_id, message_id, data, time_created) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                &tool_part.id,
                "ses_sqlite",
                "msg_tool",
                serde_json::to_string(&tool_part).expect("serialize tool part"),
                2_i64
            ],
        )
        .expect("insert tool part");

        db_path
    }

    // ========================================================================
    // 1.1.x Format Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_watcher_creation() {
        let path =
            PathBuf::from("/home/user/.local/share/opencode/storage/session/global/ses_test.json");
        let watcher = OpenCodeSessionWatcher::new(path.clone());

        assert_eq!(watcher.session_path(), path.as_path());
        assert_eq!(watcher.agent_type(), AgentType::OpenCode);
        assert!(!watcher.is_running());
        assert_eq!(watcher.current_offset(), 0);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_11x_watcher_detects_messages() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let (session_path, session_id) = setup_11x_storage(&temp_dir).await;

        let mut watcher = OpenCodeSessionWatcher::new(session_path);
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");
        // The session's header comes first (`session_header_event`).
        expect_session_header(&mut rx).await;

        // Give watcher time to start
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Add a user message
        add_user_message(&temp_dir, &session_id, "msg_001", "Hello OpenCode!").await;

        // Wait for event
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout waiting for event")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::UserMessage { .. }
        ));

        if let SessionEntryType::UserMessage { content } = &event.entry_type {
            assert_eq!(content, "Hello OpenCode!");
        }

        watcher.stop().await.expect("Failed to stop watcher");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_11x_watcher_detects_assistant_messages() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let (session_path, session_id) = setup_11x_storage(&temp_dir).await;

        let mut watcher = OpenCodeSessionWatcher::new(session_path);
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");
        // The session's header comes first (`session_header_event`).
        expect_session_header(&mut rx).await;

        tokio::time::sleep(Duration::from_millis(100)).await;

        add_assistant_message(
            &temp_dir,
            &session_id,
            "msg_002",
            "I'll help you with that.",
        )
        .await;

        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::AgentMessage { .. }
        ));

        if let SessionEntryType::AgentMessage {
            content,
            is_thinking,
        } = &event.entry_type
        {
            assert_eq!(content, "I'll help you with that.");
            assert!(!is_thinking);
        }

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_11x_watcher_detects_tool_calls() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let (session_path, session_id) = setup_11x_storage(&temp_dir).await;

        let mut watcher = OpenCodeSessionWatcher::new(session_path);
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");
        // The session's header comes first (`session_header_event`).
        expect_session_header(&mut rx).await;

        tokio::time::sleep(Duration::from_millis(100)).await;

        add_tool_call(
            &temp_dir,
            &session_id,
            "msg_003",
            "bash",
            "file1.txt\nfile2.txt",
        )
        .await;

        // A part first seen completed still yields its call before its result.
        let mut events = Vec::new();
        for _ in 0..2 {
            let event = timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("Timeout")
                .expect("Channel closed");
            events.push(event.entry_type);
        }

        assert!(
            matches!(&events[0], SessionEntryType::ToolUse { tool_name, tool_id: Some(id), .. }
                if tool_name == "bash" && id == "call_123"),
            "{events:#?}"
        );
        assert!(
            matches!(&events[1], SessionEntryType::ToolResult { tool_id, content, is_error }
                if tool_id == "call_123" && content.contains("file1.txt") && !is_error),
            "{events:#?}"
        );

        watcher.stop().await.expect("Failed to stop");
    }

    /// The `(call ID, call, result)` triples of a read, in event order: each
    /// result is listed under the call it names.
    fn tool_pairs(events: &[SessionFileEvent]) -> Vec<(String, bool, bool)> {
        let mut pairs: Vec<(String, bool, bool)> = Vec::new();
        for event in events {
            match &event.entry_type {
                SessionEntryType::ToolUse {
                    tool_id: Some(id), ..
                } => pairs.push((id.clone(), true, false)),
                SessionEntryType::ToolResult { tool_id, .. } => {
                    match pairs.iter_mut().find(|(id, _, result)| id == tool_id && !*result) {
                        Some(pair) => pair.2 = true,
                        None => pairs.push((tool_id.clone(), false, true)),
                    }
                }
                _ => {}
            }
        }
        pairs
    }

    /// FSA1 class 8 (OpenCode): a tool result names the call it completes by
    /// the call's own ID. Before the fix the reader named the result
    /// `<tool>:<callID>` and its call `<callID>`, so the converter paired
    /// neither and dropped the output. Both store layouts, one-shot reads.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn class8_tool_result_carries_its_calls_id_in_both_layouts() {
        let log = create_test_log("class8_tool_result_carries_its_calls_id");

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let db_path = setup_sqlite_storage(&temp_dir);
        let mut watcher = OpenCodeSessionWatcher::new_pinned(db_path, "ses_sqlite".to_string());
        let sqlite = crate::session_watchers::read_complete_session_file(&mut watcher)
            .await
            .expect("read the SQLite store");
        append_test_log(&log, &format!("sqlite={sqlite:#?}"));

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let (session_path, session_id) = setup_11x_storage(&temp_dir).await;
        add_tool_call(&temp_dir, &session_id, "msg_003", "bash", "out").await;
        let mut watcher = OpenCodeSessionWatcher::new(session_path);
        let json = crate::session_watchers::read_complete_session_file(&mut watcher)
            .await
            .expect("read the 1.1.x store");
        append_test_log(&log, &format!("json={json:#?}"));

        for (layout, events) in [("sqlite", &sqlite), ("1.1.x json", &json)] {
            let pairs = tool_pairs(events);
            assert!(
                !pairs.is_empty() && pairs.iter().all(|(_, call, result)| *call && *result),
                "{layout}: every call is followed by the result that names it: {pairs:?}; log {}",
                log.display()
            );
        }
    }

    /// FSA1 class 8, live: a 1.1.x watcher that saw a call running delivers
    /// its result when the part file is rewritten as completed. Before the
    /// fix it remembered the part as seen after the call, and the result was
    /// never read.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn class8_live_11x_watcher_delivers_the_result_of_a_running_call() {
        let log = create_test_log("class8_live_11x_watcher_delivers_the_result");
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let (session_path, session_id) = setup_11x_storage(&temp_dir).await;

        let mut watcher = OpenCodeSessionWatcher::new(session_path);
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");
        // The session's header comes first (`session_header_event`).
        expect_session_header(&mut rx).await;
        write_tool_part(&temp_dir, &session_id, "msg_003", "bash", "running", None).await;
        let call = timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("the call arrives")
            .expect("Channel closed");
        append_test_log(&log, &format!("call={call:#?}"));
        assert!(
            matches!(&call.entry_type, SessionEntryType::ToolUse { tool_id: Some(id), .. } if id == "call_123"),
            "log {}",
            log.display()
        );

        write_tool_part(
            &temp_dir,
            &session_id,
            "msg_003",
            "bash",
            "completed",
            Some("done"),
        )
        .await;
        let result = timeout(Duration::from_secs(5), rx.recv()).await;
        append_test_log(&log, &format!("result={result:#?}"));
        let result = result
            .unwrap_or_else(|_| panic!("the result never arrived; log {}", log.display()))
            .expect("Channel closed");
        assert!(
            matches!(&result.entry_type, SessionEntryType::ToolResult { tool_id, content, .. }
                if tool_id == "call_123" && content == "done"),
            "log {}",
            log.display()
        );
        watcher.stop().await.expect("Failed to stop");
    }

    /// A failed call as OpenCode writes it (`ToolStateError` in
    /// `message-v2.ts`): `status: "error"` with the failure message in
    /// `state.error` and no `output`. Synthetic.
    fn failed_tool_part(id: &str, session_id: &str, message_id: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "sessionID": session_id,
            "messageID": message_id,
            "type": "tool",
            "callID": "call_failed",
            "tool": "bash",
            "state": {
                "status": "error",
                "input": {"command": "false"},
                "error": "Error: command exited with code 1",
                "time": {"start": 1, "end": 2},
            },
        })
    }

    /// FSA2 round C2: a failed OpenCode call keeps its failure message as a
    /// failed result, in both store layouts. OpenCode keeps the message in
    /// `state.error`; before the fix both readers read only `state.output`,
    /// so the result was empty.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn c2_a_failed_call_keeps_its_error_as_a_failed_result_in_both_layouts() {
        let log = create_test_log("c2_failed_call_keeps_its_error");

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let db_path = setup_sqlite_storage(&temp_dir);
        Connection::open(&db_path)
            .expect("open sqlite db")
            .execute(
                "UPDATE part SET data = ?1 WHERE id = 'prt_tool'",
                rusqlite::params![
                    failed_tool_part("prt_tool", "ses_sqlite", "msg_tool").to_string()
                ],
            )
            .expect("fail the call");
        let mut watcher = OpenCodeSessionWatcher::new_pinned(db_path, "ses_sqlite".to_string());
        let sqlite = crate::session_watchers::read_complete_session_file(&mut watcher)
            .await
            .expect("read the SQLite store");
        append_test_log(&log, &format!("sqlite={sqlite:#?}"));

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let (session_path, session_id) = setup_11x_storage(&temp_dir).await;
        write_tool_part(&temp_dir, &session_id, "msg_003", "bash", "running", None).await;
        fs::write(
            temp_dir.path().join("storage/part/msg_003/prt_msg_003.json"),
            failed_tool_part("prt_msg_003", &session_id, "msg_003").to_string(),
        )
        .await
        .expect("fail the call");
        let mut watcher = OpenCodeSessionWatcher::new(session_path);
        let json = crate::session_watchers::read_complete_session_file(&mut watcher)
            .await
            .expect("read the 1.1.x store");
        append_test_log(&log, &format!("json={json:#?}"));

        for (layout, events) in [("sqlite", &sqlite), ("1.1.x json", &json)] {
            let results: Vec<_> = events
                .iter()
                .filter_map(|event| match &event.entry_type {
                    SessionEntryType::ToolResult {
                        tool_id,
                        content,
                        is_error,
                    } => Some((tool_id.as_str(), content.as_str(), *is_error)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                results,
                vec![("call_failed", "Error: command exited with code 1", true)],
                "{layout}: the failure message is the failed result; log {}",
                log.display()
            );
            assert_eq!(
                tool_pairs(events),
                vec![("call_failed".to_string(), true, true)],
                "{layout}: the failed call is still a call with its result; log {}",
                log.display()
            );
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_sqlite_watcher_detects_existing_user_and_tool_events() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let db_path = setup_sqlite_storage(&temp_dir);
        write_test_log(
            "test_sqlite_watcher_detects_existing_user_and_tool_events",
            &format!("db_path={}", db_path.display()),
        );

        let mut watcher = OpenCodeSessionWatcher::new(db_path);
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");
        // The session's header comes first (`session_header_event`).
        expect_session_header(&mut rx).await;

        let mut events = Vec::new();
        while events.len() < 3 {
            let event = timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("Timeout")
                .expect("Channel closed");
            events.push(event);
        }

        assert!(
            events
                .iter()
                .any(|event| matches!(event.entry_type, SessionEntryType::UserMessage { .. })),
            "SQLite watcher must emit native user messages"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event.entry_type, SessionEntryType::ToolUse { .. })),
            "SQLite watcher must recover native tool-use evidence from a completed row"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event.entry_type, SessionEntryType::ToolResult { .. })),
            "SQLite watcher must emit native tool evidence"
        );

        watcher.stop().await.expect("Failed to stop");
    }

    /// Insert the session/message scaffolding a streaming assistant part needs,
    /// and return the db path plus the part id the test will mutate.
    fn setup_streaming_assistant_part(temp_dir: &TempDir) -> (PathBuf, String) {
        let db_path = temp_dir.path().join("opencode.db");
        let conn = Connection::open(&db_path).expect("open sqlite db");
        conn.execute_batch(
            r#"
            CREATE TABLE session (
                id TEXT PRIMARY KEY,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                data TEXT NOT NULL,
                time_created INTEGER NOT NULL
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                message_id TEXT NOT NULL,
                data TEXT NOT NULL,
                time_created INTEGER NOT NULL
            );
            INSERT INTO session (id, time_created, time_updated) VALUES ('ses_stream', 1, 1);
            INSERT INTO message (id, session_id, data, time_created)
                VALUES ('msg_assistant', 'ses_stream', '{"role":"assistant"}', 1);
            "#,
        )
        .expect("create sqlite schema");

        // The exact first state opencode 1.15.4 writes when the stream opens:
        // the row exists, the text is empty, and `time` carries only `start`.
        let part_id = "prt_streaming".to_string();
        conn.execute(
            "INSERT INTO part (id, session_id, message_id, data, time_created) \
             VALUES (?1, 'ses_stream', 'msg_assistant', ?2, 1)",
            rusqlite::params![
                &part_id,
                r#"{"type":"text","text":"","time":{"start":1787742570798}}"#
            ],
        )
        .expect("insert streaming part");
        (db_path, part_id)
    }

    fn setup_mutable_tool_storage(temp_dir: &TempDir, log_path: &Path) -> PathBuf {
        let db_path = temp_dir.path().join("opencode-tools.db");
        let conn = Connection::open(&db_path).unwrap_or_else(|error| {
            panic!(
                "open mutable tool database: {error}; full log: {}",
                log_path.display()
            )
        });
        conn.execute_batch(
            r#"
            CREATE TABLE session (
                id TEXT PRIMARY KEY,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                data TEXT NOT NULL,
                time_created INTEGER NOT NULL
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                message_id TEXT NOT NULL,
                data TEXT NOT NULL,
                time_created INTEGER NOT NULL
            );
            INSERT INTO session (id, time_created, time_updated) VALUES ('ses_tools', 1, 1);
            INSERT INTO message (id, session_id, data, time_created)
                VALUES ('msg_tools', 'ses_tools', '{"role":"assistant"}', 1);
            "#,
        )
        .unwrap_or_else(|error| {
            panic!(
                "create mutable tool schema: {error}; full log: {}",
                log_path.display()
            )
        });
        append_test_log(log_path, &format!("db_path={}", db_path.display()));
        db_path
    }

    struct MutableToolPart<'a> {
        part_id: &'a str,
        call_id: &'a str,
        tool_name: &'a str,
        status: &'a str,
        revision: u64,
        time_created: i64,
    }

    impl<'a> MutableToolPart<'a> {
        fn new(
            part_id: &'a str,
            call_id: &'a str,
            tool_name: &'a str,
            status: &'a str,
            revision: u64,
            time_created: i64,
        ) -> Self {
            Self {
                part_id,
                call_id,
                tool_name,
                status,
                revision,
                time_created,
            }
        }
    }

    struct MutableToolHarness {
        _temp_dir: TempDir,
        db_path: PathBuf,
        log_path: PathBuf,
        seen_parts: HashMap<SqlitePartIdentity, SeenSqlitePart>,
        event_index: u64,
    }

    impl MutableToolHarness {
        fn new(test_name: &str) -> Self {
            let log_path = create_test_log(test_name);
            let temp_dir = TempDir::new().unwrap_or_else(|error| {
                panic!("create temp dir: {error}; full log: {}", log_path.display())
            });
            let db_path = setup_mutable_tool_storage(&temp_dir, &log_path);
            Self {
                _temp_dir: temp_dir,
                db_path,
                log_path,
                seen_parts: HashMap::new(),
                event_index: 0,
            }
        }

        fn write(&self, part: MutableToolPart<'_>) {
            let state = match part.status {
                "pending" => serde_json::json!({
                    "status": "pending",
                    "input": {"path": "src/lib.rs", "revision": part.revision},
                    "raw": format!("partial-{}", part.revision),
                }),
                "running" => serde_json::json!({
                    "status": "running",
                    "input": {"path": "src/lib.rs", "revision": part.revision},
                    "metadata": {"revision": part.revision},
                    "time": {"start": 100},
                }),
                "completed" | "error" => serde_json::json!({
                    "status": part.status,
                    "input": {"path": "src/lib.rs", "revision": part.revision},
                    "output": format!("{}-{}", part.status, part.call_id),
                    "metadata": {"revision": part.revision},
                    "time": {"start": 100, "end": 200},
                }),
                status => serde_json::json!({
                    "status": status,
                    "input": {"path": "src/lib.rs", "revision": part.revision},
                    "output": format!("unsupported-{status}"),
                }),
            };
            self.write_raw(
                part.part_id,
                part.time_created,
                serde_json::json!({
                    "id": part.part_id,
                    "sessionID": "ses_tools",
                    "messageID": "msg_tools",
                    "type": "tool",
                    "callID": part.call_id,
                    "tool": part.tool_name,
                    "state": state,
                }),
            );
        }

        fn write_raw(&self, part_id: &str, time_created: i64, part_json: serde_json::Value) {
            let data = part_json.to_string();
            let conn = Connection::open(&self.db_path).unwrap_or_else(|error| {
                panic!(
                    "reopen database: {error}; full log: {}",
                    self.log_path.display()
                )
            });
            conn.execute(
                "INSERT INTO part (id, session_id, message_id, data, time_created) \
                 VALUES (?1, 'ses_tools', 'msg_tools', ?2, ?3) \
                 ON CONFLICT(id) DO UPDATE SET data = excluded.data",
                rusqlite::params![part_id, data, time_created],
            )
            .unwrap_or_else(|error| {
                panic!(
                    "write tool part: {error}; full log: {}",
                    self.log_path.display()
                )
            });
            append_test_log(
                &self.log_path,
                &format!("write part_id={part_id} time_created={time_created} data={data}"),
            );
        }

        fn scan(&mut self, label: &str, start_from_end: bool) -> SqliteScan {
            let scan = OpenCodeSessionWatcher::read_latest_sqlite_events(
                &self.db_path,
                Some("ses_tools"),
                &mut self.seen_parts,
                start_from_end,
                &mut self.event_index,
                // These scans follow tool parts; the session's header is
                // covered by `the_sqlite_watcher_emits_the_session_header_once`.
                &mut Some("ses_tools".to_string()),
                None,
            )
            .unwrap_or_else(|error| {
                panic!(
                    "scan {label}: {error}; full log: {}",
                    self.log_path.display()
                )
            });
            append_test_log(
                &self.log_path,
                &format!(
                    "scan={label} start_from_end={start_from_end} deferred={} event_index={} events={:#?}",
                    scan.deferred, self.event_index, scan.events
                ),
            );
            scan
        }

        fn transition(&mut self, part: MutableToolPart<'_>, label: &str) -> SqliteScan {
            self.write(part);
            self.scan(label, false)
        }

        fn hint(&self) -> String {
            format!("full log: {}", self.log_path.display())
        }
    }

    fn tool_event_labels(scan: &SqliteScan) -> Vec<String> {
        scan.events
            .iter()
            .map(|event| match &event.entry_type {
                SessionEntryType::ToolUse {
                    tool_name,
                    tool_id: Some(tool_id),
                    ..
                } => format!("use:{tool_name}:{tool_id}"),
                SessionEntryType::ToolResult { tool_id, .. } => format!("result:{tool_id}"),
                other => format!("unexpected:{other:?}"),
            })
            .collect()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_sqlite_watcher_projects_one_use_and_result_per_mutable_tool_part() {
        let mut h = MutableToolHarness::new(
            "test_sqlite_watcher_projects_one_use_and_result_per_mutable_tool_part",
        );
        let pending = h.transition(
            MutableToolPart::new("prt_same", "call_same", "edit", "pending", 0, 1),
            "pending",
        );
        assert!(
            pending.events.is_empty() && pending.deferred == 1,
            "pending input was not deferred; {}",
            h.hint()
        );

        let running = h.transition(
            MutableToolPart::new("prt_same", "call_same", "edit", "running", 1, 1),
            "running",
        );
        assert_eq!(
            tool_event_labels(&running),
            ["use:edit:call_same"],
            "{}",
            h.hint()
        );

        let running_update = h.transition(
            MutableToolPart::new("prt_same", "call_same", "edit", "running", 2, 1),
            "running-update",
        );
        assert!(
            running_update.events.is_empty(),
            "running mutation duplicated ToolUse; {}",
            h.hint()
        );

        let completed = h.transition(
            MutableToolPart::new("prt_same", "call_same", "edit", "completed", 3, 1),
            "completed",
        );
        assert_eq!(
            tool_event_labels(&completed),
            ["result:call_same"],
            "{}",
            h.hint()
        );

        let terminal_update = h.transition(
            MutableToolPart::new("prt_same", "call_same", "edit", "error", 4, 1),
            "terminal-update",
        );
        assert!(
            terminal_update.events.is_empty() && h.event_index == 2,
            "terminal mutation duplicated ToolResult; {}",
            h.hint()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_sqlite_watcher_preserves_distinct_consecutive_calls_to_same_tool() {
        let mut h = MutableToolHarness::new(
            "test_sqlite_watcher_preserves_distinct_consecutive_calls_to_same_tool",
        );
        h.write(MutableToolPart::new(
            "prt_read_one",
            "call_read_one",
            "read",
            "running",
            1,
            1,
        ));
        h.write(MutableToolPart::new(
            "prt_read_two",
            "call_read_two",
            "read",
            "running",
            1,
            2,
        ));
        let scan = h.scan("two-read-calls", false);
        assert_eq!(
            tool_event_labels(&scan),
            ["use:read:call_read_one", "use:read:call_read_two"],
            "{}",
            h.hint()
        );
        assert_eq!(h.event_index, 2, "{}", h.hint());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_sqlite_watcher_treats_reused_row_with_new_call_id_as_a_new_call() {
        let mut h = MutableToolHarness::new(
            "test_sqlite_watcher_treats_reused_row_with_new_call_id_as_a_new_call",
        );
        for (call_id, revision) in [("call_read_one", 1), ("call_read_two", 2)] {
            let use_scan = h.transition(
                MutableToolPart::new("prt_reused", call_id, "read", "running", revision, 1),
                call_id,
            );
            assert_eq!(
                tool_event_labels(&use_scan),
                [format!("use:read:{call_id}")],
                "row reuse suppressed a distinct call; {}",
                h.hint()
            );
            let result_scan = h.transition(
                MutableToolPart::new("prt_reused", call_id, "read", "completed", revision + 10, 1),
                "result",
            );
            assert_eq!(
                tool_event_labels(&result_scan),
                [format!("result:{call_id}")],
                "{}",
                h.hint()
            );
        }
        assert_eq!(h.event_index, 4, "{}", h.hint());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_sqlite_watcher_recovers_use_before_terminal_first_observed() {
        let mut h = MutableToolHarness::new(
            "test_sqlite_watcher_recovers_use_before_terminal_first_observed",
        );
        let scan = h.transition(
            MutableToolPart::new("prt_fast", "call_fast", "bash", "completed", 1, 1),
            "terminal-first",
        );
        assert_eq!(
            tool_event_labels(&scan),
            ["use:bash:call_fast", "result:call_fast"],
            "{}",
            h.hint()
        );
        assert_eq!(
            scan.events.iter().map(|event| event.file_offset).collect::<Vec<_>>(),
            [0, 1],
            "recovered events were not ordered; {}",
            h.hint()
        );
        assert_ne!(
            scan.events[0].event_id,
            scan.events[1].event_id,
            "{}",
            h.hint()
        );
        assert!(
            scan.events.iter().all(|event| {
                event.event_id.starts_with("opencode-sqlite-prt_fast-")
                    && event.raw_json.as_deref().is_some_and(|raw| {
                        raw.contains("\"callID\":\"call_fast\"")
                            && raw.contains("\"status\":\"completed\"")
                    })
            }),
            "recovered events lost identity or raw_json; {}",
            h.hint()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_sqlite_watcher_start_from_end_completes_only_in_flight_calls() {
        let mut h = MutableToolHarness::new(
            "test_sqlite_watcher_start_from_end_completes_only_in_flight_calls",
        );
        for part in [
            MutableToolPart::new("prt_pending", "call_pending", "edit", "pending", 1, 1),
            MutableToolPart::new("prt_running", "call_running", "bash", "running", 1, 2),
            MutableToolPart::new("prt_terminal", "call_terminal", "read", "completed", 1, 3),
        ] {
            h.write(part);
        }
        assert!(h.scan("baseline", true).events.is_empty(), "{}", h.hint());

        h.write(MutableToolPart::new(
            "prt_running",
            "call_running",
            "bash",
            "running",
            2,
            2,
        ));
        h.write(MutableToolPart::new(
            "prt_terminal",
            "call_terminal",
            "read",
            "completed",
            2,
            3,
        ));
        assert!(
            h.scan("historical-mutations", false).events.is_empty(),
            "historical rows replayed after mutation; {}",
            h.hint()
        );

        let pending_running = h.transition(
            MutableToolPart::new("prt_pending", "call_pending", "edit", "running", 2, 1),
            "pending-became-running",
        );
        assert_eq!(
            tool_event_labels(&pending_running),
            ["use:edit:call_pending"],
            "{}",
            h.hint()
        );

        h.write(MutableToolPart::new(
            "prt_pending",
            "call_pending",
            "edit",
            "completed",
            3,
            1,
        ));
        h.write(MutableToolPart::new(
            "prt_running",
            "call_running",
            "bash",
            "completed",
            3,
            2,
        ));
        let completed = h.scan("in-flight-completed", false);
        assert_eq!(
            tool_event_labels(&completed),
            [
                "result:call_pending",
                "use:bash:call_running",
                "result:call_running",
            ],
            "in-flight baseline call produced a dangling result; {}",
            h.hint()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_sqlite_watcher_rejects_unknown_and_malformed_tool_states() {
        let mut h = MutableToolHarness::new(
            "test_sqlite_watcher_rejects_unknown_and_malformed_tool_states",
        );
        h.write(MutableToolPart::new(
            "prt_unknown",
            "call_unknown",
            "bash",
            "queued",
            1,
            1,
        ));
        h.write_raw(
            "prt_missing_status",
            2,
            serde_json::json!({
                "id": "prt_missing_status",
                "type": "tool",
                "callID": "call_missing_status",
                "tool": "read",
                "state": {"input": {}, "output": "must not imply completion"},
            }),
        );
        h.write_raw(
            "prt_missing_call",
            3,
            serde_json::json!({
                "id": "prt_missing_call",
                "type": "tool",
                "tool": "edit",
                "state": {"status": "completed", "input": {}, "output": "unsafe"},
            }),
        );
        assert!(
            h.scan("invalid", false).events.is_empty(),
            "invalid rows fabricated calls; {}",
            h.hint()
        );

        let valid_update = h.transition(
            MutableToolPart::new("prt_unknown", "call_unknown", "bash", "running", 2, 1),
            "valid-update",
        );
        assert_eq!(
            tool_event_labels(&valid_update),
            ["use:bash:call_unknown"],
            "invalid state prevented a later valid transition; {}",
            h.hint()
        );
    }

    /// Regression: an assistant text part that the watcher first sees MID-STREAM
    /// must still be projected once it completes.
    ///
    /// OpenCode's `part` rows are mutable — the assistant text part is inserted
    /// empty and UPDATED in place as tokens arrive (measured window on this
    /// host: 193 ms). The watcher used to dedupe on the part id alone and mark a
    /// part consumed on first sight, so a poll landing inside that window
    /// consumed the row while `text` was still `""` (which projects to no event
    /// at all) and skipped it on every later scan. The completed assistant
    /// message was then lost permanently: the session produced ZERO events even
    /// though the store held the full reply and opencode exited 0.
    ///
    /// That is what made the strict all-nine native-TUI smoke fail on OpenCode
    /// intermittently — 2 of 6 runs before this fix, always with
    /// "prompt completed without producing session events".
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_sqlite_watcher_projects_a_part_first_seen_mid_stream() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let (db_path, part_id) = setup_streaming_assistant_part(&temp_dir);
        write_test_log(
            "test_sqlite_watcher_projects_a_part_first_seen_mid_stream",
            &format!("db_path={} part_id={part_id}", db_path.display()),
        );

        let mut watcher = OpenCodeSessionWatcher::new(db_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");
        // The session's header comes first (`session_header_event`).
        expect_session_header(&mut rx).await;

        // Let the watcher scan the half-written row several times over. The old
        // code consumed it here, permanently.
        tokio::time::sleep(DEFAULT_POLL_INTERVAL * 8).await;
        assert!(
            rx.try_recv().is_err(),
            "an assistant part with no text yet must not be projected as an event"
        );

        // opencode completes the stream: same row, text filled in, `time.end`
        // stamped.
        let conn = Connection::open(&db_path).expect("reopen sqlite db");
        conn.execute(
            "UPDATE part SET data = ?1 WHERE id = ?2",
            rusqlite::params![
                r#"{"type":"text","text":"The answer is 4.","time":{"start":1787742570798,"end":1787742570993}}"#,
                &part_id
            ],
        )
        .expect("complete streaming part");
        drop(conn);

        let event = timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("watcher never projected the completed assistant message")
            .expect("Channel closed");
        match event.entry_type {
            SessionEntryType::AgentMessage {
                ref content,
                is_thinking,
            } => {
                assert_eq!(content, "The answer is 4.");
                assert!(!is_thinking);
            }
            ref other => panic!("expected the completed assistant message, got {other:?}"),
        }

        watcher.stop().await.expect("Failed to stop");
    }

    /// A one-shot read of a complete store returns even when the store holds
    /// a part OpenCode never finished writing (a text part without
    /// `time.end`): the watcher defers it, so it never reports itself caught
    /// up, but it has read the store to its end.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn complete_read_returns_when_a_part_never_finished_streaming() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let db_path = setup_sqlite_storage(&temp_dir);
        let conn = Connection::open(&db_path).expect("open sqlite db");
        let unfinished = serde_json::json!({
            "id": "prt_unfinished", "sessionID": "ses_sqlite", "messageID": "msg_tool",
            "type": "text", "text": "partial", "time": {"start": 3, "end": null}
        });
        conn.execute(
            "INSERT INTO part (id, session_id, message_id, data, time_created) \
             VALUES ('prt_unfinished', 'ses_sqlite', 'msg_tool', ?1, 3)",
            rusqlite::params![unfinished.to_string()],
        )
        .expect("insert unfinished part");
        drop(conn);

        let mut watcher = OpenCodeSessionWatcher::new_pinned(db_path, "ses_sqlite".to_string());
        let events = timeout(
            Duration::from_secs(60),
            crate::session_watchers::read_complete_session_file(&mut watcher),
        )
        .await
        .expect("a complete read must not wait for a part that will never finish")
        .expect("read");
        // The session's header comes first; the parts follow it.
        assert!(
            matches!(events[0].entry_type, SessionEntryType::SessionHeader { .. }),
            "{events:#?}"
        );
        let events = &events[1..];

        assert_eq!(
            events.len(),
            3,
            "the finished parts: the user text, and the tool part as call and result: {events:#?}"
        );
        assert!(
            !watcher.is_caught_up(),
            "the deferred part still keeps a live drain waiting"
        );
    }

    /// Regression: `is_caught_up` must be answerable for a watcher whose
    /// progress is not a byte offset.
    ///
    /// The drain wait in `ah-rest-server`'s session-file watcher used to ask
    /// `current_offset() >= file_len`. For OpenCode that compares an event
    /// COUNT against the size of a SQLite database, which is never true, so
    /// every OpenCode session burned the entire 10 s drain timeout after the
    /// agent exited and then logged a bogus "timed out draining" warning. This
    /// pins both halves of the fix: the flag becomes true once the source is
    /// drained, and it does so on a timescale set by the poll interval rather
    /// than by any caller's timeout.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_sqlite_watcher_reports_caught_up_after_draining() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let db_path = setup_sqlite_storage(&temp_dir);

        let mut watcher = OpenCodeSessionWatcher::new(db_path.clone());
        assert!(
            !watcher.is_caught_up(),
            "a watcher that has not scanned anything yet must not claim to be caught up"
        );

        let mut rx = watcher.start(false).await.expect("Failed to start watcher");
        // The session's header comes first (`session_header_event`).
        expect_session_header(&mut rx).await;
        let mut events = Vec::new();
        while events.len() < 2 {
            let event = timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("Timeout")
                .expect("Channel closed");
            events.push(event);
        }

        // Poll on a short interval under a generous deadline — the same shape
        // the executor's drain wait uses. A correct watcher flips within a
        // couple of poll intervals; the pre-fix behaviour never flips at all.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !watcher.is_caught_up() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "watcher never reported itself caught up after draining the database; \
                 events_seen={} db_len={}",
                watcher.current_offset(),
                std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0),
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // The reason the old check could not work: progress is a small event
        // count while the source is a multi-kilobyte database. Asserting the
        // inequality keeps anyone from reintroducing the comparison.
        let db_len = std::fs::metadata(&db_path).expect("db metadata").len();
        assert!(
            watcher.current_offset() < db_len,
            "this test is only meaningful while `current_offset` (an event count, \
             {}) stays below the database length ({db_len})",
            watcher.current_offset(),
        );

        watcher.stop().await.expect("Failed to stop");
    }

    /// The session an unpinned scan reads is the most recently updated, and
    /// its row's `directory` is reported; a store whose `session` table has no
    /// `directory` column (an older schema) reports none, and an empty store
    /// has no session.
    #[test]
    #[serial_test::parallel(env)]
    fn test_select_sqlite_session_reads_the_latest_row() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let db_path = setup_sqlite_storage(&temp_dir);
        assert_eq!(
            OpenCodeSessionWatcher::select_sqlite_session(&db_path).expect("select"),
            Some(OpenCodeSqliteSession {
                id: "ses_sqlite".to_string(),
                directory: None,
                session_count: 1,
            }),
            "no directory column"
        );

        let conn = Connection::open(&db_path).expect("open sqlite db");
        conn.execute_batch("ALTER TABLE session ADD COLUMN directory TEXT")
            .expect("add directory column");
        conn.execute(
            "UPDATE session SET directory = '/work/older' WHERE id = 'ses_sqlite'",
            [],
        )
        .expect("set directory");
        conn.execute(
            "INSERT INTO session (id, time_created, time_updated, directory) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params!["ses_newer", 5_i64, 50_i64, "/work/newer"],
        )
        .expect("insert newer session");
        drop(conn);
        assert_eq!(
            OpenCodeSessionWatcher::select_sqlite_session(&db_path).expect("select"),
            Some(OpenCodeSqliteSession {
                id: "ses_newer".to_string(),
                directory: Some("/work/newer".to_string()),
                session_count: 2,
            })
        );

        let empty = temp_dir.path().join("empty.db");
        Connection::open(&empty)
            .expect("open empty db")
            .execute_batch(
                "CREATE TABLE session (id TEXT PRIMARY KEY, time_created INTEGER NOT NULL, \
                 time_updated INTEGER NOT NULL, directory TEXT)",
            )
            .expect("create empty schema");
        assert_eq!(
            OpenCodeSessionWatcher::select_sqlite_session(&empty).expect("select"),
            None
        );
    }

    /// A store-wide reader lists every session, most recent first, with its
    /// directory and message count (an empty session has nothing to
    /// convert), and looks one up by id; an unknown id is `None`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_list_sqlite_sessions_and_lookup_by_id() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let db_path = setup_sqlite_storage(&temp_dir);
        let conn = Connection::open(&db_path).expect("open sqlite db");
        conn.execute_batch("ALTER TABLE session ADD COLUMN directory TEXT")
            .expect("add directory column");
        conn.execute(
            "INSERT INTO session (id, time_created, time_updated, directory) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params!["ses_empty", 5_i64, 50_i64, "/work/empty"],
        )
        .expect("insert empty session");
        drop(conn);
        let messages_of_first = {
            let conn = Connection::open(&db_path).expect("open sqlite db");
            conn.query_row(
                "SELECT COUNT(*) FROM message WHERE session_id = 'ses_sqlite'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("count messages")
        };
        assert!(messages_of_first > 0, "the fixture session has messages");
        let (created_of_first, updated_of_first) = Connection::open(&db_path)
            .expect("open sqlite db")
            .query_row(
                "SELECT time_created, time_updated FROM session WHERE id = 'ses_sqlite'",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .expect("read the session's times");
        assert!(
            0 < created_of_first && created_of_first < updated_of_first,
            "the fixture session was updated after it was created"
        );

        let sessions = OpenCodeSessionWatcher::list_sqlite_sessions(&db_path).expect("list");
        assert_eq!(
            sessions,
            vec![
                SqliteStoreSession {
                    id: "ses_empty".to_string(),
                    cwd: Some("/work/empty".to_string()),
                    message_count: 0,
                    // Its `time_created` and `time_updated`, earliest first.
                    recorded_times_ms: vec![5, 50],
                },
                SqliteStoreSession {
                    id: "ses_sqlite".to_string(),
                    cwd: None,
                    message_count: messages_of_first as u64,
                    recorded_times_ms: vec![created_of_first, updated_of_first],
                },
            ]
        );
        assert_eq!(
            OpenCodeSessionWatcher::sqlite_session_by_id(&db_path, "ses_sqlite").expect("lookup"),
            Some(OpenCodeSqliteSession {
                id: "ses_sqlite".to_string(),
                directory: None,
                session_count: 2,
            })
        );
        assert_eq!(
            OpenCodeSessionWatcher::sqlite_session_by_id(&db_path, "ses_missing").expect("lookup"),
            None
        );
    }

    /// OpenCode's store belongs to OpenCode: every read (the one-shot
    /// selection and listing, the watcher's poll, and the import's
    /// whole-session read) leaves its directory as
    /// it was, creating no `-wal` or `-shm` and writing none
    /// (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`, FSA2m class M6).
    #[test]
    #[serial_test::parallel(env)]
    fn test_sqlite_reads_create_and_write_no_file_beside_the_store() {
        let temp_dir = TempDir::new().expect("temp dir");
        let db_path = setup_sqlite_storage(&temp_dir);
        crate::test_support::assert_reads_leave_store_untouched(
            "opencode_sqlite_store",
            &db_path,
            |db_path| {
                let session = OpenCodeSessionWatcher::select_sqlite_session(db_path)
                    .expect("select the session");
                assert_eq!(
                    session.map(|session| session.id).as_deref(),
                    Some("ses_sqlite")
                );
                let rows = OpenCodeSessionWatcher::list_sqlite_session_rows(db_path)
                    .expect("list the sessions");
                assert_eq!(rows.len(), 1);
                let scan = OpenCodeSessionWatcher::read_latest_sqlite_events(
                    db_path,
                    Some("ses_sqlite"),
                    &mut HashMap::new(),
                    false,
                    &mut 0,
                    &mut None,
                    None,
                )
                .expect("poll the store");
                assert!(!scan.events.is_empty(), "the poll read the session");
                // `ah session import`'s whole-session read of the same store.
                let records = crate::session_watchers::store_records::opencode_sqlite_records(
                    db_path,
                    Some("ses_sqlite"),
                )
                .expect("read the session's records")
                .expect("the session is in the store");
                assert!(!records.records.is_empty(), "the import read the session");
            },
        );
    }

    /// SDS2: OpenCode's store is a foreign file. The one-shot session
    /// selection opens it with the full untrusted-database hardening, so a
    /// file that is not a database is refused by `quick_check`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_sqlite_reads_refuse_non_database_store() {
        let temp_dir = TempDir::new().expect("temp dir");
        let db_path = temp_dir.path().join("opencode.db");
        std::fs::write(&db_path, b"invented non-database bytes ".repeat(300)).expect("write");

        let error = OpenCodeSessionWatcher::select_sqlite_session(&db_path)
            .expect_err("a non-database store must be refused");
        assert!(error.to_string().contains("quick_check"), "{error}");
    }

    /// SDS2: the polling read skips `quick_check` but keeps the rest of the
    /// hardening. A planted `session` view whose `id` calls
    /// `sqlcipher_export()` (an engine function not marked innocuous; this
    /// crate's tests link SQLCipher through `ah-local-db`) is refused under
    /// `trusted_schema = OFF`. The unhardened control runs the same query and
    /// gets past the function check, so the refusal is the hardening's. (A
    /// non-database file cannot show this: the polling open accepts it and
    /// the first query fails the same way with or without the hardening.)
    #[test]
    #[serial_test::parallel(env)]
    fn test_sqlite_polling_read_keeps_trusted_schema_off() {
        let temp_dir = TempDir::new().expect("temp dir");
        let db_path = temp_dir.path().join("opencode.db");
        {
            let conn = Connection::open(&db_path).expect("create planted store");
            conn.execute_batch(
                "CREATE TABLE real_session (id TEXT, time_created INTEGER, time_updated INTEGER);
                 INSERT INTO real_session VALUES ('ses_invented', 1, 2);
                 CREATE VIEW session AS
                   SELECT sqlcipher_export('planted') || id AS id, time_created, time_updated
                   FROM real_session;
                 CREATE TABLE message (id TEXT, session_id TEXT, time_created INTEGER, data TEXT);",
            )
            .expect("plant a session view that calls sqlcipher_export");
        }
        let unsafe_function = "unsafe use of sqlcipher_export";

        let control =
            Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .expect("control: unhardened open");
        let control_result = control.query_row(
            &format!("SELECT id FROM session {SQLITE_SESSION_RECENCY_ORDER} LIMIT 1"),
            [],
            |row| row.get::<_, String>(0),
        );
        if let Err(control_error) = &control_result {
            assert!(
                !control_error.to_string().contains(unsafe_function),
                "control: an unhardened connection must not refuse the view: {control_error}"
            );
        }
        drop(control);

        let mut seen = HashMap::new();
        let mut index = 0;
        let Err(scan_error) = OpenCodeSessionWatcher::read_latest_sqlite_events(
            &db_path, None, &mut seen, false, &mut index, &mut None, None,
        ) else {
            panic!("the polling read must refuse the planted view");
        };
        assert!(
            scan_error.to_string().contains(unsafe_function),
            "the polling read must be refused by trusted_schema = OFF: {scan_error}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_sqlite_watcher_pins_session_across_concurrent_updates() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let db_path = setup_sqlite_storage(&temp_dir);
        let conn = Connection::open(&db_path).expect("open sqlite db for foreign session");
        conn.execute(
            "INSERT INTO session (id, time_created, time_updated) VALUES (?1, ?2, ?3)",
            rusqlite::params!["ses_foreign", 100_i64, 100_i64],
        )
        .expect("insert newer foreign session");
        conn.execute(
            "INSERT INTO message (id, session_id, data, time_created) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                "msg_foreign",
                "ses_foreign",
                serde_json::json!({"role": "user"}).to_string(),
                100_i64
            ],
        )
        .expect("insert foreign message");
        conn.execute(
            "INSERT INTO part (id, session_id, message_id, data, time_created) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                "prt_foreign",
                "ses_foreign",
                "msg_foreign",
                serde_json::json!({
                    "id": "prt_foreign",
                    "type": "text",
                    "text": "FOREIGN_SQLITE_SENTINEL"
                })
                .to_string(),
                100_i64
            ],
        )
        .expect("insert foreign part");
        drop(conn);

        let mut watcher = OpenCodeSessionWatcher::new_pinned(db_path, "ses_sqlite".to_string());
        let mut rx = watcher.start(false).await.expect("start pinned watcher");
        // The session's header comes first (`session_header_event`).
        expect_session_header(&mut rx).await;
        let mut events = Vec::new();
        while events.len() < 2 {
            events.push(
                timeout(Duration::from_secs(2), rx.recv())
                    .await
                    .expect("pinned watcher timeout")
                    .expect("pinned watcher channel closed"),
            );
        }
        write_test_log(
            "test_sqlite_watcher_pins_session_across_concurrent_updates",
            &format!("events={events:#?}"),
        );
        assert!(
            events.iter().any(|event| matches!(
                &event.entry_type,
                SessionEntryType::UserMessage { content }
                    if content == "Create a helper module"
            )),
            "pinned watcher lost its target session: {events:?}"
        );
        assert!(
            events.iter().all(|event| !event
                .raw_json
                .as_deref()
                .is_some_and(|raw| raw.contains("FOREIGN_SQLITE_SENTINEL"))),
            "pinned watcher switched to the newer foreign session: {events:?}"
        );

        watcher.stop().await.expect("stop pinned watcher");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_sqlite_parser_skips_known_opencode_metadata_parts() {
        for part_type in [
            "step-start",
            "step-finish",
            "snapshot",
            "patch",
            "retry",
            "compaction",
        ] {
            let part = serde_json::json!({
                "id": format!("prt_{part_type}"),
                "type": part_type,
            });
            let event = OpenCodeSessionWatcher::sqlite_part_json_to_event("assistant", &part, 0);
            assert!(
                event.is_none(),
                "{part_type} is OpenCode storage/lifecycle metadata, not user/agent/tool evidence",
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_sqlite_parser_reports_unknown_part_types() {
        let part = serde_json::json!({
            "id": "prt_future",
            "type": "future-opencode-event",
        });
        let event = OpenCodeSessionWatcher::sqlite_part_json_to_event("assistant", &part, 0)
            .expect("unknown part should stay visible");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::Unknown { ref description }
                if description == "Unknown OpenCode SQLite part type: future-opencode-event"
        ));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_11x_watcher_start_from_end() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let (session_path, session_id) = setup_11x_storage(&temp_dir).await;

        // Add messages before starting watcher
        add_user_message(&temp_dir, &session_id, "msg_old1", "Old message 1").await;
        add_assistant_message(&temp_dir, &session_id, "msg_old2", "Old response").await;

        let mut watcher = OpenCodeSessionWatcher::new(session_path);
        let mut rx = watcher.start(true).await.expect("Failed to start watcher");
        // The session's header comes first (`session_header_event`).
        expect_session_header(&mut rx).await;

        tokio::time::sleep(Duration::from_millis(100)).await;

        // Add new message after starting
        add_user_message(&temp_dir, &session_id, "msg_new", "New message").await;

        // Should only receive the new message
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        if let SessionEntryType::UserMessage { content } = &event.entry_type {
            assert_eq!(content, "New message");
        } else {
            panic!("Expected UserMessage, got {:?}", event.entry_type);
        }

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_11x_watcher_multiple_messages() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let (session_path, session_id) = setup_11x_storage(&temp_dir).await;

        let mut watcher = OpenCodeSessionWatcher::new(session_path);
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");
        // The session's header comes first (`session_header_event`).
        expect_session_header(&mut rx).await;

        tokio::time::sleep(Duration::from_millis(100)).await;

        // Add multiple messages
        add_user_message(&temp_dir, &session_id, "msg_a", "Message A").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        add_assistant_message(&temp_dir, &session_id, "msg_b", "Message B").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        add_user_message(&temp_dir, &session_id, "msg_c", "Message C").await;

        // Collect events
        let mut received = 0;
        while received < 3 {
            match timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Some(_)) => received += 1,
                Ok(None) => panic!("Channel closed after {} events", received),
                Err(_) => panic!("Timeout after {} events", received),
            }
        }

        assert_eq!(received, 3);
        watcher.stop().await.expect("Failed to stop");
    }

    // ========================================================================
    // Legacy Format Tests (backwards compatibility)
    // ========================================================================

    fn make_legacy_session(messages: Vec<OpenCodeMessage>) -> String {
        let session = OpenCodeSession {
            session_id: "test-session-001".to_string(),
            created_at: "2025-01-15T12:00:00.000Z".to_string(),
            updated_at: "2025-01-15T12:30:00.000Z".to_string(),
            model: "openai/gpt-4".to_string(),
            messages,
            metadata: OpenCodeMetadata {
                cwd: "/workspace".to_string(),
                agent: "default".to_string(),
                provider: "openai".to_string(),
            },
        };
        serde_json::to_string_pretty(&session).expect("Failed to serialize session")
    }

    fn make_user_message(content: &str) -> OpenCodeMessage {
        OpenCodeMessage {
            role: "user".to_string(),
            content: Some(content.to_string()),
            timestamp: Some("2025-01-15T12:00:00.000Z".to_string()),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    fn make_assistant_message(content: &str) -> OpenCodeMessage {
        OpenCodeMessage {
            role: "assistant".to_string(),
            content: Some(content.to_string()),
            timestamp: Some("2025-01-15T12:00:01.000Z".to_string()),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_legacy_user_message() {
        let messages = vec![make_user_message("Hello, OpenCode!")];
        let session_json = make_legacy_session(messages);

        let events = OpenCodeSessionWatcher::parse_new_entries_legacy(session_json.as_bytes(), 0)
            .expect("Should parse");

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].agent_type, AgentType::OpenCode);

        match &events[0].entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Hello, OpenCode!");
            }
            _ => panic!("Expected UserMessage, got {:?}", events[0].entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_legacy_assistant_message() {
        let messages = vec![make_assistant_message("I'll help you with that.")];
        let session_json = make_legacy_session(messages);

        let events = OpenCodeSessionWatcher::parse_new_entries_legacy(session_json.as_bytes(), 0)
            .expect("Should parse");

        assert_eq!(events.len(), 1);
        match &events[0].entry_type {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => {
                assert_eq!(content, "I'll help you with that.");
                assert!(!is_thinking);
            }
            _ => panic!("Expected AgentMessage, got {:?}", events[0].entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_legacy_only_new_messages() {
        let messages = vec![
            make_user_message("First message"),
            make_assistant_message("First response"),
            make_user_message("Second message"),
            make_assistant_message("Second response"),
        ];
        let session_json = make_legacy_session(messages);

        // Parse with 2 messages already seen
        let events = OpenCodeSessionWatcher::parse_new_entries_legacy(session_json.as_bytes(), 2)
            .expect("Should parse");

        assert_eq!(events.len(), 2, "Should only return 2 new messages");

        match &events[0].entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Second message");
            }
            _ => panic!("Expected UserMessage"),
        }
    }

    /// The `file` part of an OpenCode 1.0.105 prompt that mentions a file
    /// (`@README`), as the SQLite store and the JSON storage keep it, and a
    /// pasted image's (a `data:` URL). Both readers made it an `Unknown`
    /// entry (FSA2m, OpenCode `type=file`); it is the prompt's attachment, a
    /// reference to a file whose text the synthetic parts beside it carry.
    /// The shapes are synthetic, from `MessageV2.FilePart` in
    /// `packages/opencode/src/session/message-v2.ts` (v1.0.105).
    #[test]
    #[serial_test::parallel(env)]
    fn file_parts_convert_to_attachment_references_without_their_bytes() {
        let log = create_test_log("file_parts_convert_to_attachment_references");
        let mention = serde_json::json!({
            "id": "prt_file", "sessionID": "ses_file", "messageID": "msg_file", "type": "file",
            "mime": "text/plain", "filename": "README", "url": "file:///work/project/README",
            "source": {"type": "file", "path": "/work/project/README",
                       "text": {"value": "@README", "start": 5, "end": 12}}
        });
        let image = serde_json::json!({
            "id": "prt_img", "sessionID": "ses_file", "messageID": "msg_file", "type": "file",
            "mime": "image/png", "filename": "shot.png",
            "url": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUg=="
        });
        let message: OpenCode11xMessage = serde_json::from_value(serde_json::json!({
            "id": "msg_file", "sessionID": "ses_file", "role": "user", "time": {"created": 1}
        }))
        .expect("message");
        for (part, expected) in [
            (
                &mention,
                "[attached file: README, text/plain, /work/project/README]",
            ),
            (&image, "[attached file: shot.png, image/png, inline data]"),
        ] {
            let sqlite = OpenCodeSessionWatcher::sqlite_part_json_to_event("user", part, 0)
                .map(|event| event.entry_type);
            let json_part: OpenCode11xPart =
                serde_json::from_value(part.clone()).expect("json part");
            let json = OpenCodeSessionWatcher::part_to_event_static(&message, &json_part, 0)
                .map(|event| event.entry_type);
            append_test_log(&log, &format!("sqlite={sqlite:?}\njson={json:?}"));
            for (reader, entry) in [("sqlite", sqlite), ("json", json)] {
                assert!(
                    matches!(&entry, Some(SessionEntryType::UserMessage { content }) if content == expected),
                    "{reader} reader: {entry:?}; log={}",
                    log.display()
                );
            }
        }
    }

    // ========================================================================
    // Session header (the native session id for the cost lineage,
    // specs/LLM-Request-Capture.md LRC-AREQ2)
    // ========================================================================

    /// The session file of a 1.1.x JSON store, as OpenCode writes it
    /// (`storage/session/<projectID>/<id>.json`; `parentID` only on a
    /// sub-agent's session).
    async fn write_json_session(storage: &Path, id: &str, parent: Option<&str>) -> PathBuf {
        let dir = storage.join("session").join("global");
        fs::create_dir_all(&dir).await.expect("session dir");
        fs::create_dir_all(storage.join("message").join(id)).await.expect("message dir");
        let mut session = serde_json::json!({
            "id": id,
            "slug": "quick-canyon",
            "version": "1.1.23",
            "projectID": "global",
            "directory": "/work/project",
            "title": "New session",
            "time": {"created": 1_770_034_882_037_i64, "updated": 1_770_034_882_126_i64},
        });
        if let Some(parent) = parent {
            session["parentID"] = serde_json::Value::from(parent);
        }
        let path = dir.join(format!("{id}.json"));
        fs::write(&path, session.to_string()).await.expect("write the session");
        path
    }

    /// LRC-AREQ2: the JSON store's watcher names its session before any of
    /// its entries, from the start or from the end (a continued session's
    /// file exists before the launch that continues it), with the working
    /// directory, the version and the parent session; a sub-agent's session
    /// names its parent.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_json_watcher_emits_the_session_header_first() {
        for (start_from_end, parent) in [(false, None), (true, None), (false, Some("ses_parent"))] {
            let temp_dir = TempDir::new().expect("temp dir");
            let storage = temp_dir.path().join("storage");
            let path = write_json_session(&storage, "ses_main", parent).await;
            add_user_message(&temp_dir, "ses_main", "msg_001", "Hello").await;
            let mut watcher = OpenCodeSessionWatcher::new(path);
            let mut rx = watcher.start(start_from_end).await.expect("start");
            let event = timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("an event in time")
                .expect("the channel is open");
            assert_eq!(event.agent_type, AgentType::OpenCode);
            let SessionEntryType::SessionHeader {
                session_id,
                cwd,
                metadata,
            } = &event.entry_type
            else {
                panic!("start_from_end={start_from_end}: the header first: {event:?}");
            };
            assert_eq!(session_id, "ses_main");
            assert_eq!(cwd, "/work/project");
            assert_eq!(metadata["version"], "1.1.23");
            assert_eq!(
                metadata["parentID"],
                parent.map_or(serde_json::Value::Null, serde_json::Value::from)
            );
            if !start_from_end {
                let next = timeout(Duration::from_secs(5), rx.recv())
                    .await
                    .expect("the message in time")
                    .expect("the channel is open");
                assert!(
                    matches!(next.entry_type, SessionEntryType::UserMessage { .. }),
                    "{next:?}"
                );
            }
            watcher.stop().await.expect("stop");
        }
    }

    /// LRC-AREQ2: the SQLite store's watcher names the session it follows
    /// before its entries, once, with the columns the store has (OpenCode
    /// 1.14.31's `session` table: `directory`, `version`, `parent_id`); an
    /// unpinned watcher that moves on to a newer session names that one too.
    #[test]
    #[serial_test::parallel(env)]
    fn the_sqlite_watcher_emits_the_session_header_once() {
        let temp_dir = TempDir::new().expect("temp dir");
        let db_path = setup_sqlite_storage(&temp_dir);
        let conn = Connection::open(&db_path).expect("open the store");
        conn.execute_batch(
            "ALTER TABLE session ADD COLUMN directory TEXT; \
             ALTER TABLE session ADD COLUMN version TEXT; \
             ALTER TABLE session ADD COLUMN parent_id TEXT; \
             UPDATE session SET directory = '/work/project', version = '1.14.31' \
             WHERE id = 'ses_sqlite';",
        )
        .expect("the current schema");
        let headers = |events: &[SessionFileEvent]| {
            events
                .iter()
                .filter_map(|event| match &event.entry_type {
                    SessionEntryType::SessionHeader {
                        session_id,
                        cwd,
                        metadata,
                    } => Some((session_id.clone(), cwd.clone(), metadata.clone())),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let mut seen = HashMap::new();
        let mut index = 0;
        let mut header_for = None;
        let first = OpenCodeSessionWatcher::read_latest_sqlite_events(
            &db_path,
            None,
            &mut seen,
            false,
            &mut index,
            &mut header_for,
            None,
        )
        .expect("first scan");
        assert!(
            matches!(
                first.events[0].entry_type,
                SessionEntryType::SessionHeader { .. }
            ),
            "the header first: {:?}",
            first.events
        );
        assert_eq!(
            headers(&first.events),
            vec![(
                "ses_sqlite".to_string(),
                "/work/project".to_string(),
                serde_json::json!({"version": "1.14.31", "parentID": null}),
            )]
        );
        assert!(first.events.len() > 1, "and then its entries");
        let again = OpenCodeSessionWatcher::read_latest_sqlite_events(
            &db_path,
            None,
            &mut seen,
            false,
            &mut index,
            &mut header_for,
            None,
        )
        .expect("second scan");
        assert!(
            headers(&again.events).is_empty(),
            "once: {:?}",
            again.events
        );

        // A sub-agent's session, newer, becomes the one an unpinned watcher
        // follows; skipping its existing entries does not skip its header.
        conn.execute(
            "INSERT INTO session (id, time_created, time_updated, directory, version, parent_id) \
             VALUES ('ses_child', 10, 10, '/work/project', '1.14.31', 'ses_sqlite')",
            [],
        )
        .expect("a newer session");
        let child = OpenCodeSessionWatcher::read_latest_sqlite_events(
            &db_path,
            None,
            &mut seen,
            true,
            &mut index,
            &mut header_for,
            None,
        )
        .expect("third scan");
        assert_eq!(
            headers(&child.events),
            vec![(
                "ses_child".to_string(),
                "/work/project".to_string(),
                serde_json::json!({"version": "1.14.31", "parentID": "ses_sqlite"}),
            )]
        );
    }

    /// A store without the newer columns (`directory`, `version`,
    /// `parent_id`) still names the session.
    #[test]
    #[serial_test::parallel(env)]
    fn an_older_sqlite_store_still_names_its_session() {
        let temp_dir = TempDir::new().expect("temp dir");
        let db_path = setup_sqlite_storage(&temp_dir);
        let scan = OpenCodeSessionWatcher::read_latest_sqlite_events(
            &db_path,
            Some("ses_sqlite"),
            &mut HashMap::new(),
            false,
            &mut 0,
            &mut None,
            None,
        )
        .expect("scan");
        let SessionEntryType::SessionHeader {
            session_id,
            cwd,
            metadata,
        } = &scan.events[0].entry_type
        else {
            panic!("the header first: {:?}", scan.events);
        };
        assert_eq!(session_id, "ses_sqlite");
        assert_eq!(cwd, "");
        assert_eq!(
            metadata,
            &serde_json::json!({"version": null, "parentID": null})
        );
    }
}
