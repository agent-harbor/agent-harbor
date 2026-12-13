// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Goose Session File Watcher
//!
//! This module provides [`GooseSessionWatcher`] for monitoring Goose
//! session files and parsing new entries as they're written.
//!
//! # Session File Location
//!
//! Goose session state is stored in goose's PLATFORM-SPECIFIC sessions
//! directory (see [`ah_core::agent_paths::goose_sessions_dir`], which documents
//! goose's own `etcetera` resolution):
//! ```text
//! unix:    ~/.local/share/goose/sessions/sessions.db
//! Windows: %APPDATA%\Block\goose\data\sessions\sessions.db
//! ```
//!
//! Goose 1.28 uses one shared SQLite database in WAL mode. Legacy releases'
//! (1.0-1.9) per-session `YYYYMMDD_HHMMSS.jsonl` transcripts remain supported.
//!
//! # Entry Format
//!
//! SQLite sessions are selected by id and read from the structured `sessions`
//! and `messages` tables. In legacy JSONL, the first line is Goose's
//! `SessionMetadata` header (no session id: the file stem is the id) and every
//! other line is a `Message`, whose content blocks serialize exactly as a
//! `sessions.db` row's `content_json` does. Both are documented in
//! `docs/research/Goose-Session-File-Format.md`.
//!
//! # Usage
//!
//! ```rust,ignore
//! use ah_agents::session_watchers::GooseSessionWatcher;
//! use std::path::PathBuf;
//!
//! let path = PathBuf::from("/home/user/.local/share/goose/sessions/sessions.db");
//! let mut watcher = GooseSessionWatcher::new_pinned(path, "20260815_1".to_string());
//!
//! let mut rx = watcher.start(true).await?;
//! while let Some(event) = rx.recv().await {
//!     println!("New entry: {:?}", event.entry_type);
//! }
//! ```

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ah_core::observed_events::AgentType;
use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
use async_trait::async_trait;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::open_session_file_async;
use super::store_value_bounds::{
    CappedValueReader, MAX_RECORD_VALUE_BYTES, OverCapLedger, limit_value_length,
    open_watched_store,
};
use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IncrementalJsonlParser, JsonlFramingLimits,
    SessionEntryType, SessionFileEvent, SessionFileWatcher, SessionWatcherError,
    SessionWatcherResult, SqliteStoreSession, TailWake, recorded_time_span_ms,
};

// The JSONL block shape of Agent Harbor's earlier Goose fixtures, still read
// ([`GooseSessionWatcher::legacy_message_entries`]).
use crate::goose::GooseContentBlock;

/// Goose session file watcher.
///
/// This watcher monitors a current Goose SQLite store or a legacy JSONL
/// transcript and emits [`SessionFileEvent`]s as entries are written.
///
/// # Implementation Details
///
/// Like other watchers, this uses polling. SQLite readers are pinned to a
/// launch-owned session id when used by recorder ingestion; JSONL readers track
/// whether the first metadata/header line has been consumed.
#[derive(Debug)]
pub struct GooseSessionWatcher {
    /// Path to the session file being watched
    session_path: PathBuf,
    /// Session selected by launch ownership checks for a shared SQLite store.
    session_id: Option<String>,
    /// Whether the watcher is currently running
    running: Arc<AtomicBool>,
    /// Current byte offset in the file
    offset: Arc<AtomicU64>,
    /// Whether the latest complete SQLite scan found no new events.
    caught_up: Arc<AtomicBool>,
    /// Entries that failed to parse; see [`EntryParseFailures`].
    parse_failures: Arc<EntryParseFailures>,
    /// Whether the source is read once as a complete source
    /// ([`SessionFileWatcher::prepare_complete_read`]): a SQLite scan that
    /// fails then ends the read instead of being retried on the next poll.
    complete_read: bool,
    /// Shutdown signal sender
    shutdown_tx: Option<mpsc::Sender<()>>,
    /// How the SQLite watch waits at the end of the store
    /// ([`SessionFileWatcher::set_tail_wake`]); the JSONL format polls.
    tail_wake: TailWake,
}

#[derive(Clone)]
struct GooseSqliteWatchState {
    running: Arc<AtomicBool>,
    events_seen: Arc<AtomicU64>,
    caught_up: Arc<AtomicBool>,
    complete_read: bool,
    /// Nudged by the recording's discovery watch, or polling
    /// (`specs/AHR-Event-Fusion.md` § "Tail wakeups").
    tail_wake: TailWake,
    /// Where skipped store values are counted
    /// ([`SessionFileWatcher::entry_parse_failures`]).
    parse_failures: Arc<EntryParseFailures>,
}

/// Result envelope used by Goose's serialized tool request/response blocks.
/// This mirrors `conversation::tool_result_serde` in Goose 1.28.
#[derive(Debug, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
enum GooseStoredResult<T> {
    Success { value: T },
    Error { error: String },
}

#[derive(Debug, Deserialize)]
struct GooseStoredToolCall {
    name: String,
    #[serde(default)]
    arguments: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum GooseStoredToolResponse {
    Current {
        #[serde(default)]
        content: Vec<serde_json::Value>,
        #[serde(default, rename = "isError")]
        is_error: Option<bool>,
    },
    /// Goose 1.28 still accepts and can import the pre-CallToolResult shape,
    /// whose successful value is the content array itself.
    Legacy(Vec<serde_json::Value>),
}

/// Structured subset of Goose 1.28's `MessageContent` enum. Unknown variants
/// remain forward-compatible and are ignored without scraping their JSON text.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum GooseStoredContentBlock {
    Text {
        text: String,
    },
    ToolRequest {
        id: String,
        #[serde(rename = "toolCall")]
        tool_call: GooseStoredResult<GooseStoredToolCall>,
    },
    ToolResponse {
        id: String,
        #[serde(rename = "toolResult")]
        tool_result: GooseStoredResult<GooseStoredToolResponse>,
    },
    Thinking {
        thinking: String,
    },
    Reasoning {
        text: String,
    },
    SystemNotification {
        msg: String,
    },
    #[serde(other)]
    Unsupported,
}

impl GooseSessionWatcher {
    /// Create a new Goose session watcher.
    ///
    /// # Arguments
    ///
    /// * `session_path` - Path to the session JSONL file to watch
    pub fn new(session_path: PathBuf) -> Self {
        Self::new_with_session_id(session_path, None)
    }

    /// Create a watcher pinned to one session in Goose's shared SQLite store.
    pub fn new_pinned(session_path: PathBuf, session_id: String) -> Self {
        Self::new_with_session_id(session_path, Some(session_id))
    }

    /// Every session in Goose's shared SQLite store `db_path`, most recently
    /// updated first (the order an unpinned watcher picks from), with its
    /// working directory and how many messages it holds.
    ///
    /// A reader that covers the whole store, such as `ah session-file audit`
    /// (`specs/Fleet-Session-Archive.md` §6), reads each one through a watcher
    /// pinned to it ([`Self::new_pinned`]).
    pub fn list_sqlite_sessions(db_path: &Path) -> SessionWatcherResult<Vec<SqliteStoreSession>> {
        let sqlite_error = |e: rusqlite::Error| SessionWatcherError::Io(std::io::Error::other(e));
        // A one-shot read of a foreign file: full untrusted-database
        // hardening, `quick_check` included, and no file is created or written beside the store
        // (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`).
        let conn = open_watched_store(db_path, ForeignOpenOptions::new().without_side_files())
            .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
        let has_working_dir = conn
            .prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'working_dir'")
            .and_then(|mut stmt| stmt.exists([]))
            .map_err(sqlite_error)?;
        let working_dir = if has_working_dir {
            "working_dir"
        } else {
            "NULL"
        };
        let mut stmt = conn
            .prepare(&format!(
                "SELECT id, {working_dir}, \
                 (SELECT COUNT(*) FROM messages WHERE messages.session_id = sessions.id), \
                 (SELECT MIN(created_timestamp) FROM messages \
                  WHERE messages.session_id = sessions.id), \
                 (SELECT MAX(created_timestamp) FROM messages \
                  WHERE messages.session_id = sessions.id) \
                 FROM sessions ORDER BY updated_at DESC, created_at DESC, id DESC"
            ))
            .map_err(sqlite_error)?;
        let sessions = stmt
            .query_map([], |row| {
                // `created_timestamp` is in seconds (Goose's
                // `Message::created`).
                let millis =
                    |seconds: Option<i64>| seconds.and_then(|seconds| seconds.checked_mul(1000));
                let recorded_times_ms =
                    recorded_time_span_ms([millis(row.get(3)?), millis(row.get(4)?)]);
                Ok(SqliteStoreSession {
                    id: row.get(0)?,
                    cwd: row.get::<_, Option<String>>(1)?.filter(|cwd| !cwd.trim().is_empty()),
                    message_count: u64::try_from(row.get::<_, i64>(2)?).unwrap_or_default(),
                    recorded_times_ms,
                })
            })
            .map_err(sqlite_error)?;
        sessions.map(|session| session.map_err(sqlite_error)).collect()
    }

    /// Whether the legacy JSONL session `jsonl_path` is wholly a session of
    /// the `sessions.db` beside it, so that a reader of the whole store reads
    /// the store's copy and counts the file as a duplicate.
    ///
    /// Goose 1.10 replaced the per-session JSONL files with `sessions.db`.
    /// When it creates the store (only then), it imports every legacy file
    /// into it under the file's stem as the session id, one `messages` row
    /// per message line with the line's `role` and `created` as the row's
    /// `role` and `created_timestamp`, and leaves the file in place
    /// (`SessionStorage::import_legacy` and `replace_conversation` in
    /// `crates/goose/src/session/session_manager.rs`, and `load_session` in
    /// `crates/goose/src/session/legacy.rs`, <https://github.com/block/goose>,
    /// tag `v1.10.0`). The store's copy is the one Goose 1.10+ resumes and
    /// appends to (`docs/research/Goose-Session-File-Format.md`, "Legacy
    /// JSONL sessions").
    ///
    /// The file counts as held only when every one of its messages has a row
    /// of the same role and creation time in that session (as a multiset), so
    /// that nothing the file holds is left unread: a Goose 1.9 or older that
    /// kept appending to the file after the import, a line Goose's own import
    /// skipped as unparseable, or a message without a `created` time keeps
    /// the file a session of its own.
    ///
    /// `Ok(false)` when there is no `sessions.db` beside the file, or it holds
    /// no session of the file's stem. The file is framed as the watcher
    /// frames it, and read only up to the per-session budget
    /// ([`JsonlFramingLimits::max_session_read_bytes`]): a longer file, a line
    /// longer than a record may be, or an unterminated last line that is not
    /// a whole record, is `Ok(false)`, a session of its own, like any line
    /// that cannot be matched to a row.
    ///
    /// # Errors
    ///
    /// The file cannot be read, or the store exists but cannot be opened or
    /// queried.
    pub fn sqlite_store_holds_legacy_session(jsonl_path: &Path) -> SessionWatcherResult<bool> {
        let Some(session_id) = jsonl_path.file_stem().and_then(|stem| stem.to_str()) else {
            return Ok(false);
        };
        let Some(db_path) = jsonl_path.parent().map(|dir| dir.join("sessions.db")) else {
            return Ok(false);
        };
        if !db_path.is_file() {
            return Ok(false);
        }
        // The file's messages by (role, created). A line that is no message
        // with a `created` time cannot be matched to a row: unless it is the
        // `SessionMetadata` header, the file is not held.
        let mut unmatched: HashMap<(String, i64), usize> = HashMap::new();
        // The converter's framing ([`IncrementalJsonlParser`]), so the lines
        // are the records the watcher reads: past a leading byte order mark
        // (the header line is matched as the header it is), blank lines left
        // out, and never more than a record's worth of one line in memory.
        let limits = JsonlFramingLimits::SESSION_WATCHERS;
        let mut file = super::open_session_file(jsonl_path)?;
        if file.metadata()?.len() > limits.max_session_read_bytes {
            return Ok(false);
        }
        let mut parser = IncrementalJsonlParser::with_limits(0, limits);
        let mut index = 0_usize;
        let mut held = true;
        let mut match_line = |line: &str| {
            let value = serde_json::from_str::<serde_json::Value>(line).ok();
            let role = value.as_ref().and_then(|v| v.get("role")).and_then(|r| r.as_str());
            let created = value.as_ref().and_then(|v| v.get("created")).and_then(|c| c.as_i64());
            match (role, created) {
                (Some(role), Some(created)) => {
                    *unmatched.entry((role.to_string(), created)).or_default() += 1;
                }
                // The header has no `role`.
                (None, _) if index == 0 && value.as_ref().is_some_and(|v| v.is_object()) => {}
                _ => held = false,
            }
            index += 1;
        };
        let read = parser.read_records_from_blocking(
            &mut file,
            limits.max_session_read_bytes,
            |_, line| match_line(&line),
        )?;
        // A file without a trailing newline: its last line is a record when
        // it is a whole JSON value, as a line of its own would be.
        if let Some((_, line)) = parser.take_complete_partial_line() {
            match_line(&line);
        }
        if !held || !read.reached_end || parser.has_partial_line() || parser.skipped_lines() > 0 {
            return Ok(false);
        }
        let io_error = |e: rusqlite::Error| SessionWatcherError::Io(std::io::Error::other(e));
        let conn = open_watched_store(&db_path, ForeignOpenOptions::new().without_side_files())
            .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
        let in_store = conn
            .prepare("SELECT 1 FROM sessions WHERE id = ?1")
            .and_then(|mut stmt| stmt.exists([session_id]))
            .map_err(io_error)?;
        if !in_store {
            return Ok(false);
        }
        let mut stmt = conn
            .prepare("SELECT role, created_timestamp FROM messages WHERE session_id = ?1")
            .map_err(io_error)?;
        let rows = stmt
            .query_map([session_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(io_error)?;
        for row in rows {
            let key = row.map_err(io_error)?;
            if let Some(count) = unmatched.get_mut(&key) {
                *count -= 1;
                if *count == 0 {
                    unmatched.remove(&key);
                }
            }
        }
        Ok(unmatched.is_empty())
    }

    fn new_with_session_id(session_path: PathBuf, session_id: Option<String>) -> Self {
        Self {
            session_path,
            session_id,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            caught_up: Arc::new(AtomicBool::new(false)),
            parse_failures: EntryParseFailures::new(),
            complete_read: false,
            shutdown_tx: None,
            tail_wake: TailWake::polling(),
        }
    }

    /// Parse one line of a legacy Goose JSONL session into its events.
    ///
    /// The format is what Goose 1.0-1.9 wrote to
    /// `sessions/<YYYYMMDD_HHMMSS>.jsonl` before `sessions.db`
    /// (`crates/goose/src/session/storage.rs` in
    /// <https://github.com/block/goose>, e.g. tag `v1.7.0`):
    ///
    /// - The first line is `SessionMetadata` ([`Self::legacy_header_entry`]).
    ///   Goose itself accepts a file whose first line is a message, so a
    ///   first line with `role` and `content` is read as one.
    /// - Every other line is a `conversation::message::Message`
    ///   (`{"role","created","content":[…]}`), whose `content` blocks are the
    ///   same `MessageContent` serialization `sessions.db` stores in
    ///   `messages.content_json`. Each block converts as a row's block does
    ///   ([`Self::content_block_to_entry`]), so a line yields one event per
    ///   block, in order, each keeping the whole line as its raw record.
    ///
    /// A line that is not a JSON object, or a message without a `role` or a
    /// `content` array, fails to parse (`specs/Native-Session-Migration.md`
    /// R2).
    pub fn parse_entry(
        &self,
        line_offset: u64,
        json_line: &str,
        is_first_line: bool,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let parse_error = |message: String| SessionWatcherError::JsonParse {
            offset: line_offset,
            message,
        };
        let value: serde_json::Value = serde_json::from_str(json_line)
            .map_err(|e| parse_error(format!("Failed to parse Goose JSONL line: {e}")))?;
        let Some(record) = value.as_object() else {
            return Err(parse_error(
                "Goose JSONL line is not a JSON object".to_string(),
            ));
        };
        let is_message = record.contains_key("role") && record.contains_key("content");
        let entries = if is_first_line && !is_message {
            vec![self.legacy_header_entry(&value)]
        } else {
            Self::legacy_message_entries(&value).map_err(parse_error)?
        };

        Ok(entries
            .into_iter()
            .map(|entry_type| {
                let event_id = format!("goose-{}", Uuid::new_v4());
                let mut event =
                    SessionFileEvent::new(event_id, entry_type, line_offset, AgentType::Goose);
                event.raw_json = Some(json_line.to_string());
                // Detect sub-agent activity: Goose can delegate to sub-agents
                // via specific tool names.
                if let SessionEntryType::ToolUse {
                    ref tool_name,
                    tool_id: Some(ref id),
                    ..
                } = event.entry_type
                {
                    if Self::is_sub_agent_tool(tool_name) {
                        event.sub_agent_id = Some(id.clone());
                    }
                }
                event
            })
            .collect())
    }

    /// Check whether a tool name indicates a sub-agent dispatch.
    ///
    /// Goose extensions can spawn sub-agents. Known patterns include:
    /// - "Task" (shared protocol with Claude Code / OpenCode)
    /// - "dispatch_agent" (generic agent dispatch)
    /// - Tool names containing "agent" in the Goose extension namespace
    ///
    /// TODO: Goose sub-agent delegation may also appear as separate entries
    /// marked with a different agent context, or via extension-specific tool
    /// names not yet known. Update this list as Goose sub-agent patterns are
    /// discovered in real session files.
    fn is_sub_agent_tool(tool_name: &str) -> bool {
        tool_name == "Task"
            || tool_name == "dispatch_agent"
            || tool_name.ends_with("__agent")
            || tool_name.ends_with("__delegate")
    }

    /// The session header of a legacy JSONL session's first line, Goose's
    /// `SessionMetadata`: `working_dir`, `description`, `schedule_id`,
    /// `message_count`, the token counters (`total_tokens`, `input_tokens`,
    /// `output_tokens` and their `accumulated_*` totals) and
    /// `extension_data`.
    ///
    /// `SessionMetadata` holds no session id: Goose names a session by its
    /// file stem (`20250625_135230`), so the header does too. Agent Harbor's
    /// earlier synthetic fixtures wrote a `session_id` field, which still
    /// wins when present. Every field is kept as the header's metadata.
    fn legacy_header_entry(&self, header: &serde_json::Value) -> SessionEntryType {
        let text = |key: &str| header.get(key).and_then(serde_json::Value::as_str);
        let session_id = text("session_id")
            .filter(|id| !id.trim().is_empty())
            .map(str::to_string)
            .or_else(|| {
                self.session_path.file_stem().and_then(|stem| stem.to_str()).map(str::to_string)
            })
            .unwrap_or_default();
        SessionEntryType::SessionHeader {
            session_id,
            cwd: text("working_dir").unwrap_or_default().to_string(),
            metadata: header.clone(),
        }
    }

    /// The events of one legacy JSONL `Message`: one per content block, in
    /// order. A block is read as Goose's `MessageContent`
    /// ([`GooseStoredContentBlock`]); one that does not deserialize as that
    /// is read as the shape Agent Harbor's own earlier fixtures wrote
    /// ([`GooseContentBlock`]: `tool_name`/`arguments` on a request,
    /// `tool_name`/`content` on a response), and else becomes an `Unknown`
    /// entry, so a block is never dropped unseen.
    fn legacy_message_entries(
        message: &serde_json::Value,
    ) -> Result<Vec<SessionEntryType>, String> {
        let role = message
            .get("role")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "Goose message has no string `role`".to_string())?;
        let blocks = message
            .get("content")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| "Goose message has no `content` array".to_string())?;
        Ok(blocks
            .iter()
            .filter_map(|block| {
                match serde_json::from_value::<GooseStoredContentBlock>(block.clone()) {
                    Ok(stored) => Self::content_block_to_entry(stored, role),
                    Err(error) => {
                        match serde_json::from_value::<GooseContentBlock>(block.clone()) {
                            Ok(fixture) => Some(Self::fixture_block_to_entry(fixture, role)),
                            Err(_) => Some(SessionEntryType::Unknown {
                                description: format!(
                                    "Malformed Goose JSONL content block: {error}"
                                ),
                            }),
                        }
                    }
                }
            })
            .collect())
    }

    /// A block of the JSONL shape Agent Harbor's earlier fixtures wrote
    /// ([`GooseContentBlock`]), which Goose itself never wrote.
    fn fixture_block_to_entry(block: GooseContentBlock, role: &str) -> SessionEntryType {
        match block {
            GooseContentBlock::Text { text } if role == "user" => {
                SessionEntryType::UserMessage { content: text }
            }
            GooseContentBlock::Text { text } => SessionEntryType::AgentMessage {
                content: text,
                is_thinking: false,
            },
            GooseContentBlock::ToolRequest {
                id,
                tool_name,
                arguments,
            } => SessionEntryType::ToolUse {
                tool_name,
                tool_id: Some(id),
                args: arguments,
            },
            GooseContentBlock::ToolResponse { id, content, .. } => SessionEntryType::ToolResult {
                tool_id: id,
                content,
                is_error: false,
            },
        }
    }

    /// Whether a `user` row holds nothing but goose's own per-turn
    /// orientation block.
    ///
    /// goose 1.50.1 persists `<turn-context>` as its OWN `user` row in
    /// `sessions.db`, next to the human prompt. It is machine-generated — the
    /// current time, the working directory, the turn budget, the todo
    /// reminder — and goose's own system prompt says of it: "Use it to stay
    /// oriented, but do not treat it as part of the user's request."
    /// (`tests/fixtures/recorded-agent-requests/goose/1.46.0/request.json` in
    /// `llm-api-proxy`.) Projecting it would put a second "user message" into
    /// the AHR that the human never typed, so it is dropped here exactly as
    /// the Claude projection drops that agent's attachment and bootstrap
    /// records.
    ///
    /// Both ends of the envelope are required, and the text must be nothing
    /// BUT the envelope: a human prompt that happens to quote the tag is still
    /// a prompt. (On the wire goose appends the block to the prompt inside one
    /// message; that shape is a real user turn and stays projected.)
    ///
    /// Public because the tests that read `sessions.db` directly have to agree
    /// with this projection about what counts as a user message, and a second
    /// copy of the rule is a second thing to forget: the session-file/AHR
    /// agreement test compared one side that dropped the envelope against one
    /// side that kept it.
    pub fn is_turn_context_envelope(text: &str) -> bool {
        let trimmed = text.trim();
        trimmed.starts_with("<turn-context>") && trimmed.ends_with("</turn-context>")
    }

    /// Convert a single Goose `MessageContent` block into a
    /// `SessionEntryType`: an element of a `sessions.db` row's
    /// `messages.content_json`, or of a legacy JSONL message's `content`
    /// (both are Goose's own serialization of the block,
    /// `crates/goose/src/conversation/message.rs`). The blocks are tagged:
    ///
    /// - text:         `{"type":"text","text":"..."}`
    /// - toolRequest:  `{"type":"toolRequest","id":"call_1",
    ///                    "toolCall":{"status":"success",
    ///                                "value":{"name":"developer__shell",
    ///                                         "arguments":{...}}}}`
    /// - toolResponse: `{"type":"toolResponse","id":"call_1",
    ///                    "toolResult":{"status":"success",
    ///                                  "value":{"content":[...],"isError":false}}}`
    ///
    /// Tool-response messages carry the `user` role in the DB, but we classify
    /// by block type first so they surface as `ToolResult`, not `UserMessage`.
    ///
    /// A `user` row holding only goose's own `<turn-context>` envelope is not
    /// projected at all; see [`Self::is_turn_context_envelope`].
    ///
    /// [`Self::project_sqlite_block`] is the same projection for a block the
    /// caller has not deserialized.
    fn content_block_to_entry(
        block: GooseStoredContentBlock,
        role: &str,
    ) -> Option<SessionEntryType> {
        match block {
            GooseStoredContentBlock::Text { text } => {
                if role == "user" {
                    if Self::is_turn_context_envelope(&text) {
                        return None;
                    }
                    Some(SessionEntryType::UserMessage { content: text })
                } else {
                    Some(SessionEntryType::AgentMessage {
                        content: text,
                        is_thinking: false,
                    })
                }
            }
            GooseStoredContentBlock::ToolRequest { id, tool_call } => match tool_call {
                GooseStoredResult::Success { value } => Some(SessionEntryType::ToolUse {
                    tool_name: value.name,
                    tool_id: Some(id),
                    args: value.arguments.unwrap_or_else(|| serde_json::json!({})),
                }),
                // Goose could not turn the model's call into a tool call (an
                // unknown tool, arguments that are not JSON); it records the
                // error in place of the call and answers it with a failed
                // `toolResponse` of the same id. The call is kept, named
                // `unknown` as R2 names a call whose source gives no name,
                // with the error as its arguments, so that result pairs.
                GooseStoredResult::Error { error } => Some(SessionEntryType::ToolUse {
                    tool_name: "unknown".to_string(),
                    tool_id: Some(id),
                    args: serde_json::json!({ "error": error }),
                }),
            },
            GooseStoredContentBlock::ToolResponse { id, tool_result } => match tool_result {
                GooseStoredResult::Success { value } => {
                    let (content, is_error) = match value {
                        GooseStoredToolResponse::Current { content, is_error } => {
                            (content, is_error.unwrap_or(false))
                        }
                        GooseStoredToolResponse::Legacy(content) => (content, false),
                    };
                    Some(SessionEntryType::ToolResult {
                        tool_id: id,
                        content: Self::render_tool_response_content(&content),
                        is_error,
                    })
                }
                GooseStoredResult::Error { error } => Some(SessionEntryType::ToolResult {
                    tool_id: id,
                    content: error,
                    is_error: true,
                }),
            },
            GooseStoredContentBlock::Thinking { thinking }
            | GooseStoredContentBlock::Reasoning { text: thinking } => {
                Some(SessionEntryType::AgentMessage {
                    content: thinking,
                    is_thinking: true,
                })
            }
            GooseStoredContentBlock::SystemNotification { msg } => {
                Some(SessionEntryType::AgentMessage {
                    content: msg,
                    is_thinking: false,
                })
            }
            GooseStoredContentBlock::Unsupported => None,
        }
    }

    /// Project one block of a Goose SQLite `messages.content_json` array, as
    /// the SQLite watcher does: `None` for a block that maps to no entry (a
    /// variant this projection does not model, or goose's own
    /// `<turn-context>` row), and [`SessionEntryType::Unknown`] for a block
    /// that does not deserialize.
    ///
    /// `ah session import` converts a stored session block by block with it,
    /// and keeps a block that yields `None` or `Unknown` as a raw record
    /// (`specs/Fleet-Session-Archive.md` §3 "Upload format").
    pub fn project_sqlite_block(block: &serde_json::Value, role: &str) -> Option<SessionEntryType> {
        match serde_json::from_value::<GooseStoredContentBlock>(block.clone()) {
            Ok(block) => Self::content_block_to_entry(block, role),
            Err(error) => Some(SessionEntryType::Unknown {
                description: format!("Malformed Goose SQLite content block: {error}"),
            }),
        }
    }

    /// The text of a tool result's MCP `Content` items: a text item's
    /// `text`; an image or audio item as `[image <mimeType>]` (or `audio`),
    /// so that the base64 `data` of a screenshot never reaches the AHR's
    /// text or the index (the raw record keeps it); any other item as its
    /// JSON.
    fn render_tool_response_content(content: &[serde_json::Value]) -> String {
        content
            .iter()
            .map(|item| {
                if let Some(text) = item.get("text").and_then(serde_json::Value::as_str) {
                    return text.to_owned();
                }
                let kind = item.get("type").and_then(serde_json::Value::as_str);
                match kind {
                    Some(kind @ ("image" | "audio")) => {
                        let mime = item
                            .get("mimeType")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("unknown");
                        format!("[{kind} {mime}]")
                    }
                    _ => item.to_string(),
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Stable logical identity for one stored content block.
    ///
    /// Goose can replace a conversation by deleting and reinserting every
    /// message row. SQLite row ids therefore are not durable deduplication
    /// keys: using them replays the whole pre-compaction conversation. Hash the
    /// serialized logical block plus its message-local position instead, and pair it with
    /// an occurrence ordinal so two genuinely identical messages created in
    /// the same second remain distinct.
    fn sqlite_block_fingerprint(
        role: &str,
        created_timestamp: i64,
        block_json: &str,
        block_index: usize,
    ) -> [u8; 32] {
        let mut hasher = Sha256::new();
        for bytes in [
            role.as_bytes(),
            &created_timestamp.to_le_bytes(),
            block_json.as_bytes(),
            &block_index.to_le_bytes(),
        ] {
            hasher.update(bytes.len().to_le_bytes());
            hasher.update(bytes);
        }
        hasher.finalize().into()
    }

    /// Read one selected session's messages from a Goose SQLite `sessions.db`,
    /// emitting only logical blocks not seen in a previous poll.
    ///
    /// An explicitly pinned id is preserved. A generic watcher selects the most
    /// recently updated session once, then pins that id for its remaining life.
    fn read_latest_sqlite_events(
        db_path: &Path,
        selected_session_id: &mut Option<String>,
        seen_blocks: &mut HashSet<([u8; 32], usize)>,
        start_from_end: bool,
        event_index: &mut u64,
        over_cap: &mut OverCapLedger,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        // Goose's store is a foreign file, reopened on every poll: the
        // untrusted-database hardening applies, without the whole-file
        // `quick_check` an every-poll reopen cannot afford (see
        // `ah_foreign_sqlite::IntegrityScan::PerPageChecksOnly`). No file is
        // created or written beside the store (`ForeignOpenMode::NoSideFiles`).
        let conn = open_foreign_sqlite(
            db_path,
            ForeignOpenOptions::new().without_side_files().polling(),
        )
        .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
        // No value longer than a record is loaded: `content_json` is fetched
        // through a capped reader, and any other value that long fails the
        // poll (SEC-681).
        limit_value_length(&conn);

        let session_id = match selected_session_id.as_ref() {
            Some(session_id) => session_id.clone(),
            None => match conn.query_row(
                "SELECT id FROM sessions ORDER BY updated_at DESC, created_at DESC, id DESC LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            ) {
                Ok(id) => {
                    *selected_session_id = Some(id.clone());
                    id
                }
                Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(Vec::new()),
                Err(e) => return Err(SessionWatcherError::Io(std::io::Error::other(e))),
            },
        };

        // `content_json` is never selected: its `typeof()` is (answered from
        // the record header), and the value is fetched by `rowid` through a
        // reader that measures it first and skips one longer than a record
        // (SEC-681, `store_value_bounds`).
        let mut contents =
            CappedValueReader::new(&conn, "messages", "content_json", MAX_RECORD_VALUE_BYTES);
        let mut stmt = conn
            .prepare(
                "SELECT role, rowid, typeof(content_json), created_timestamp FROM messages \
                 WHERE session_id = ?1 \
                 ORDER BY created_timestamp, id",
            )
            .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
        let mut rows = stmt
            .query([&session_id])
            .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;

        let mut events = Vec::new();
        let mut fingerprint_occurrences = HashMap::<[u8; 32], usize>::new();
        while let Some(row) =
            rows.next().map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?
        {
            let role: String =
                row.get(0).map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
            let rowid: i64 =
                row.get(1).map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
            let content_type: String =
                row.get(2).map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
            let created_timestamp: i64 =
                row.get(3).map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
            // A message longer than a record, or too costly to parse, is
            // skipped and counted once, never read (SEC-681); a NULL one holds
            // no blocks.
            let Some(content_bytes) = over_cap
                .fetch_json(&mut contents, rowid, &content_type, || {
                    format!("Goose SQLite message {rowid} of session {session_id}")
                })
                .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?
            else {
                continue;
            };
            let content_json = String::from_utf8(content_bytes)
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
            let raw_blocks: Vec<serde_json::Value> = match serde_json::from_str(&content_json) {
                Ok(blocks) => blocks,
                Err(error) => {
                    let fingerprint = Self::sqlite_block_fingerprint(
                        &role,
                        created_timestamp,
                        &content_json,
                        usize::MAX,
                    );
                    let occurrence = fingerprint_occurrences.entry(fingerprint).or_default();
                    let block_key = (fingerprint, *occurrence);
                    *occurrence = occurrence.saturating_add(1);
                    if seen_blocks.insert(block_key) && !start_from_end {
                        let mut event = SessionFileEvent::new(
                            format!("goose-sqlite-{}", Uuid::new_v4()),
                            SessionEntryType::Unknown {
                                description: format!(
                                    "Malformed Goose SQLite content_json in session {session_id}: {error}"
                                ),
                            },
                            *event_index,
                            AgentType::Goose,
                        );
                        event.raw_json = Some(content_json);
                        events.push(event);
                        *event_index += 1;
                    }
                    continue;
                }
            };
            for (block_idx, raw_block) in raw_blocks.into_iter().enumerate() {
                let raw_block_json = raw_block.to_string();
                let fingerprint = Self::sqlite_block_fingerprint(
                    &role,
                    created_timestamp,
                    &raw_block_json,
                    block_idx,
                );
                let occurrence = fingerprint_occurrences.entry(fingerprint).or_default();
                let block_key = (fingerprint, *occurrence);
                *occurrence = occurrence.saturating_add(1);
                if !seen_blocks.insert(block_key) {
                    continue;
                }
                if start_from_end {
                    continue;
                }
                let entry_type = match serde_json::from_value::<GooseStoredContentBlock>(raw_block)
                {
                    Ok(block) => Self::content_block_to_entry(block, &role),
                    Err(error) => Some(SessionEntryType::Unknown {
                        description: format!(
                            "Malformed Goose SQLite content block in session {session_id}: {error}"
                        ),
                    }),
                };
                if let Some(entry_type) = entry_type {
                    let mut event = SessionFileEvent::new(
                        format!("goose-sqlite-{}", Uuid::new_v4()),
                        entry_type,
                        *event_index,
                        AgentType::Goose,
                    );
                    event.raw_json = Some(raw_block_json);
                    events.push(event);
                    *event_index += 1;
                }
            }
        }

        Ok(events)
    }

    /// Poll a Goose SQLite `sessions.db`, forwarding newly-appended message
    /// blocks as [`SessionFileEvent`]s. Mirrors the OpenCode SQLite watch loop.
    async fn watch_loop_sqlite(
        db_path: PathBuf,
        mut selected_session_id: Option<String>,
        state: GooseSqliteWatchState,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let mut seen_blocks: HashSet<([u8; 32], usize)> = HashSet::new();
        let mut event_index = state.events_seen.load(Ordering::Relaxed);
        // The store values skipped as longer than a record, counted once each.
        let mut over_cap =
            OverCapLedger::new(Arc::clone(&state.parse_failures), "GooseSessionWatcher");
        let mut first_read = true;

        loop {
            if !state.running.load(Ordering::Relaxed) {
                return;
            }
            if shutdown_rx.try_recv().is_ok() {
                state.running.store(false, Ordering::Relaxed);
                return;
            }
            if !db_path.exists() {
                if state.complete_read {
                    // A complete store that is gone cannot be read to its
                    // end; closing the channel tells the reader so.
                    warn!(
                        "GooseSessionWatcher: SQLite store vanished during a complete read: {}",
                        db_path.display()
                    );
                    state.running.store(false, Ordering::Relaxed);
                    return;
                }
                // Its creation is a change discovery reports.
                state.tail_wake.wait().await;
                continue;
            }

            let skip_existing = start_from_end && first_read;
            state.caught_up.store(false, Ordering::Relaxed);
            match Self::read_latest_sqlite_events(
                &db_path,
                &mut selected_session_id,
                &mut seen_blocks,
                skip_existing,
                &mut event_index,
                &mut over_cap,
            ) {
                Ok(events) => {
                    first_read = false;
                    let emitted = events.len();
                    for event in events {
                        if event_tx.send(event).await.is_err() {
                            state.running.store(false, Ordering::Relaxed);
                            return;
                        }
                        state.events_seen.store(event_index, Ordering::Relaxed);
                    }
                    state.caught_up.store(emitted == 0, Ordering::Relaxed);
                }
                Err(e) if state.complete_read => {
                    // Nobody writes a complete store, so a failed scan will
                    // fail again: end the read, which the reader reports as
                    // incomplete, rather than retry it forever.
                    warn!(
                        "GooseSessionWatcher: SQLite read failed during a complete read of {}: {}",
                        db_path.display(),
                        e
                    );
                    state.running.store(false, Ordering::Relaxed);
                    return;
                }
                Err(e) => {
                    trace!(
                        "GooseSessionWatcher: SQLite read failed for {}: {}",
                        db_path.display(),
                        e
                    );
                }
            }

            // Wait for the store to change: a nudge from the recording's
            // watch (its `-wal` sidecar is routed here), or the poll interval
            // when nothing nudges.
            state.tail_wake.wait().await;
        }
    }

    /// Watch the file and emit events on the channel.
    async fn watch_loop(
        session_path: PathBuf,
        running: Arc<AtomicBool>,
        offset: Arc<AtomicU64>,
        parse_failures: Arc<EntryParseFailures>,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let watcher = GooseSessionWatcher {
            session_path: session_path.clone(),
            session_id: None,
            running: running.clone(),
            offset: offset.clone(),
            caught_up: Arc::new(AtomicBool::new(false)),
            parse_failures: Arc::clone(&parse_failures),
            complete_read: false,
            shutdown_tx: None,
            tail_wake: TailWake::polling(),
        };

        let mut parser = IncrementalJsonlParser::new(0)
            .counting_skipped_lines_in(Arc::clone(&parse_failures), "GooseSessionWatcher");
        let mut buffer = vec![0u8; 8192];
        let mut line_count: u64 = 0; // Track line number for header detection

        // Wait for file to exist
        let mut file = loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }

            match open_session_file_async(&session_path).await {
                Ok(f) => {
                    break f;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    trace!(
                        "GooseSessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Err(e) => {
                    warn!(
                        "GooseSessionWatcher: Error opening file: {} - {}",
                        session_path.display(),
                        e
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        };

        // Seek to end if requested
        if start_from_end {
            if let Ok(pos) = file.seek(SeekFrom::End(0)).await {
                offset.store(pos, Ordering::Relaxed);
                parser.reset(pos);
                // The lines already written are not read. All the count
                // decides is whether an appended line is the file's first
                // (the header), and it is not when anything came before it:
                // the prefix is not read to count its lines.
                line_count = u64::from(pos > 0);
                debug!(
                    "GooseSessionWatcher: Starting from end at offset {}, after a header: {}",
                    pos,
                    pos > 0
                );
            }
        }

        // Main watch loop
        loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }

            let current_offset = offset.load(Ordering::Relaxed);
            if let Err(e) = file.seek(SeekFrom::Start(current_offset)).await {
                warn!("GooseSessionWatcher: Error seeking: {}", e);
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            match file.read(&mut buffer).await {
                Ok(0) => {
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Ok(bytes_read) => {
                    let data = &buffer[..bytes_read];
                    trace!(
                        "GooseSessionWatcher: Read {} bytes at offset {}",
                        bytes_read, current_offset
                    );

                    let lines = parser.parse_new_content(data);

                    for (line_offset, json_line) in lines {
                        let is_first_line = line_count == 0;
                        line_count += 1;

                        match watcher.parse_entry(line_offset, &json_line, is_first_line) {
                            Ok(events) => {
                                for event in events {
                                    if event_tx.send(event).await.is_err() {
                                        running.store(false, Ordering::Relaxed);
                                        return;
                                    }
                                }
                            }
                            Err(e) => {
                                parse_failures.record("GooseSessionWatcher", Some(line_offset), &e);
                            }
                        }
                    }

                    offset.store(parser.offset(), Ordering::Relaxed);
                }
                Err(e) => {
                    warn!("GooseSessionWatcher: Error reading file: {}", e);
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;

                    // Check for file truncation
                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("GooseSessionWatcher: File truncated, resetting");
                            offset.store(0, Ordering::Relaxed);
                            parser.reset(0);
                            line_count = 0;

                            if let Ok(f) = open_session_file_async(&session_path).await {
                                file = f;
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Dropping a running watcher ends its watch task; see
/// [`super::signal_watch_task_stop`].
impl Drop for GooseSessionWatcher {
    fn drop(&mut self) {
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for GooseSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Goose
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
        let session_id = self.session_id.clone();
        let running = self.running.clone();
        let offset = self.offset.clone();
        let parse_failures = self.parse_failures.clone();
        let caught_up = self.caught_up.clone();
        let complete_read = self.complete_read;
        let tail_wake = self.tail_wake.clone();

        // Current Goose persists a SQLite `sessions.db`; older releases used
        // per-session JSONL files. Dispatch on the extension so both formats are
        // supported (the JSONL path preserves backwards compatibility with
        // existing fixtures and tests).
        let is_sqlite = session_path.extension().is_some_and(|ext| ext == "db");

        tokio::spawn(async move {
            if is_sqlite {
                Self::watch_loop_sqlite(
                    session_path,
                    session_id,
                    GooseSqliteWatchState {
                        running,
                        events_seen: offset,
                        caught_up,
                        complete_read,
                        tail_wake,
                        parse_failures,
                    },
                    event_tx,
                    shutdown_rx,
                    start_from_end,
                )
                .await;
            } else {
                Self::watch_loop(
                    session_path,
                    running,
                    offset,
                    parse_failures,
                    event_tx,
                    shutdown_rx,
                    start_from_end,
                )
                .await;
            }
        });

        debug!(
            "GooseSessionWatcher: Started watching {}",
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
            "GooseSessionWatcher: Stopped watching {}",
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

    fn current_offset(&self) -> u64 {
        self.offset.load(Ordering::Relaxed)
    }

    fn entry_parse_failures(&self) -> Option<Arc<EntryParseFailures>> {
        Some(Arc::clone(&self.parse_failures))
    }

    fn prepare_complete_read(&mut self) {
        self.complete_read = true;
    }

    fn is_caught_up(&self) -> bool {
        if self.session_path.extension().is_some_and(|ext| ext == "db") {
            return self.caught_up.load(Ordering::Relaxed);
        }
        match std::fs::metadata(&self.session_path) {
            Ok(metadata) => self.current_offset() >= metadata.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;
    use rusqlite::Connection;
    use tempfile::TempDir;
    use tokio::fs;
    use tokio::io::AsyncWriteExt;
    use tokio::time::{Duration, timeout};

    struct GooseWatcherTestLog {
        path: PathBuf,
    }

    impl GooseWatcherTestLog {
        fn new(test_name: &str) -> anyhow::Result<Self> {
            let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target/test-logs/goose-session-watcher");
            std::fs::create_dir_all(&directory)
                .with_context(|| format!("create test log directory {}", directory.display()))?;
            let path = directory.join(format!(
                "{test_name}-{}-{}.log",
                std::process::id(),
                Uuid::new_v4()
            ));
            std::fs::write(&path, format!("test={test_name}\n"))
                .with_context(|| format!("initialize test log {}", path.display()))?;
            Ok(Self { path })
        }

        fn append(&self, content: impl AsRef<str>) -> anyhow::Result<()> {
            use std::io::Write as _;

            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.path)
                .with_context(|| format!("open test log {}", self.path.display()))?;
            writeln!(file, "{}", content.as_ref())
                .with_context(|| format!("append test log {}", self.path.display()))
        }

        fn failure_hint(&self) -> String {
            let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({size} bytes)", self.path.display())
        }
    }

    /// The one event a line must yield.
    fn single_event(parsed: SessionWatcherResult<Vec<SessionFileEvent>>) -> SessionFileEvent {
        let mut events = parsed.expect("Should parse");
        assert_eq!(
            events.len(),
            1,
            "one event per single-block line: {events:?}"
        );
        events.remove(0)
    }

    /// Helper to create a Goose header.
    fn make_header(session_id: &str) -> String {
        format!(
            r#"{{"working_dir":"/workspace","description":"Test session","message_count":0,"total_tokens":0,"model":"claude-3-5-sonnet","provider":"anthropic","session_id":"{}","created":1705320000.0}}"#,
            session_id
        )
    }

    /// Helper to create a Goose user message.
    fn make_user_message(content: &str) -> String {
        format!(
            r#"{{"role":"user","content":[{{"type":"text","text":"{}"}}],"created":1705320001.0}}"#,
            content
        )
    }

    /// Helper to create a Goose assistant message.
    fn make_assistant_message(content: &str) -> String {
        format!(
            r#"{{"role":"assistant","content":[{{"type":"text","text":"{}"}}],"created":1705320002.0}}"#,
            content
        )
    }

    /// Helper to create a Goose tool request message.
    fn make_tool_request(tool_name: &str, tool_id: &str) -> String {
        format!(
            r#"{{"role":"assistant","content":[{{"type":"toolRequest","id":"{}","tool_name":"{}","arguments":{{"command":"ls -la"}}}}],"created":1705320003.0}}"#,
            tool_id, tool_name
        )
    }

    /// Helper to create a Goose tool response message.
    fn make_tool_response(tool_id: &str, content: &str) -> String {
        format!(
            r#"{{"role":"assistant","content":[{{"type":"toolResponse","id":"{}","tool_name":"developer__shell","content":"{}"}}],"created":1705320004.0}}"#,
            tool_id, content
        )
    }

    // ========================================================================
    // Basic Tests
    // ========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_watcher_creation() {
        let path = PathBuf::from("/tmp/20250115_120000.jsonl");
        let watcher = GooseSessionWatcher::new(path.clone());

        assert_eq!(watcher.session_path(), path.as_path());
        assert_eq!(watcher.agent_type(), AgentType::Goose);
        assert!(!watcher.is_running());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_header() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_header("test-session-001");

        let event = single_event(watcher.parse_entry(0, &json, true));

        match event.entry_type {
            SessionEntryType::SessionHeader {
                session_id,
                cwd,
                metadata,
            } => {
                assert_eq!(session_id, "test-session-001");
                assert_eq!(cwd, "/workspace");
                assert!(metadata.get("model").is_some());
            }
            _ => panic!("Expected SessionHeader, got {:?}", event.entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_user_message() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_user_message("Hello, Goose!");

        let event = single_event(watcher.parse_entry(100, &json, false));

        match event.entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Hello, Goose!");
            }
            _ => panic!("Expected UserMessage, got {:?}", event.entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_assistant_message() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_assistant_message("I'll help you!");

        let event = single_event(watcher.parse_entry(100, &json, false));

        match event.entry_type {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => {
                assert_eq!(content, "I'll help you!");
                assert!(!is_thinking);
            }
            _ => panic!("Expected AgentMessage, got {:?}", event.entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tool_request() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_tool_request("developer__shell", "tc_abc123");

        let event = single_event(watcher.parse_entry(200, &json, false));

        match event.entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "developer__shell");
                assert_eq!(tool_id, Some("tc_abc123".to_string()));
                assert!(args.get("command").is_some());
            }
            _ => panic!("Expected ToolUse, got {:?}", event.entry_type),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tool_response() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_tool_response("tc_abc123", "file1.txt\\nfile2.txt");

        let event = single_event(watcher.parse_entry(300, &json, false));

        match event.entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_id, "tc_abc123");
                assert!(content.contains("file1.txt"));
                assert!(!is_error);
            }
            _ => panic!("Expected ToolResult, got {:?}", event.entry_type),
        }
    }

    // ========================================================================
    // Integration Tests
    // ========================================================================

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_detects_writes() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("20250115_120000.jsonl");

        // Create initial file with header
        let header = make_header("test-session");
        fs::write(&session_path, format!("{}\n", header))
            .await
            .expect("Failed to write");

        let mut watcher = GooseSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start");

        // Should receive header
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::SessionHeader { .. }
        ));

        // Append message
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&session_path)
            .await
            .expect("Failed to open");

        let message = make_assistant_message("Hello!");
        file.write_all(format!("{}\n", message).as_bytes())
            .await
            .expect("Failed to write");
        file.flush().await.expect("Failed to flush");

        // Should receive message
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::AgentMessage { .. }
        ));

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_batched_writes() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("20250115_120000.jsonl");

        fs::write(&session_path, "").await.expect("Failed to create");

        let mut watcher = GooseSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start");

        // Write multiple entries at once
        let entries = [
            make_header("test-session"),
            make_user_message("Message 1"),
            make_assistant_message("Response 1"),
            make_tool_request("developer__shell", "tc_001"),
            make_tool_response("tc_001", "output"),
        ];

        let content = entries.join("\n") + "\n";
        fs::write(&session_path, content).await.expect("Failed to write");

        // Should receive all entries
        let mut received = 0;
        while received < 5 {
            match timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Some(_)) => received += 1,
                Ok(None) => panic!("Channel closed after {} events", received),
                Err(_) => panic!("Timeout after {} events", received),
            }
        }

        assert_eq!(received, 5);
        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_start_from_end() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("20250115_120000.jsonl");

        // Create file with existing entries
        let entries = [
            make_header("test-session"),
            make_user_message("Old message"),
        ];
        fs::write(&session_path, entries.join("\n") + "\n")
            .await
            .expect("Failed to write");

        let mut watcher = GooseSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(true).await.expect("Failed to start");

        // Give watcher time to seek
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Append new entry
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&session_path)
            .await
            .expect("Failed to open");

        let new_message = make_assistant_message("New response");
        file.write_all(format!("{}\n", new_message).as_bytes())
            .await
            .expect("Failed to write");
        file.flush().await.expect("Failed to flush");

        // Should only receive the new entry (not treated as header since line_count was set)
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        match &event.entry_type {
            SessionEntryType::AgentMessage { content, .. } => {
                assert_eq!(content, "New response");
            }
            _ => panic!("Expected AgentMessage, got {:?}", event.entry_type),
        }

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_tool_request_and_response() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("20250115_120000.jsonl");

        // Create file with tool request and response
        let entries = [
            make_header("test-session"),
            make_tool_request("developer__shell", "tc_test"),
            make_tool_response("tc_test", "command output"),
        ];
        fs::write(&session_path, entries.join("\n") + "\n")
            .await
            .expect("Failed to write");

        let mut watcher = GooseSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start");

        // Receive header
        let _ = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        // Receive tool request
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(event.entry_type, SessionEntryType::ToolUse { .. }));

        // Receive tool response
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::ToolResult { .. }
        ));

        watcher.stop().await.expect("Failed to stop");
    }

    /// A store-wide reader lists every session of the shared store, most
    /// recently updated first, with its working directory and message count.
    #[test]
    #[serial_test::parallel(env)]
    fn test_list_sqlite_sessions_reports_cwd_and_message_count() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let db_path = temp_dir.path().join("sessions.db");
        let conn = Connection::open(&db_path)?;
        conn.execute_batch(
            "CREATE TABLE sessions (\
                 id TEXT PRIMARY KEY, working_dir TEXT NOT NULL, \
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL\
             );\
             CREATE TABLE messages (\
                 id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, role TEXT NOT NULL, \
                 content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL\
             );\
             INSERT INTO sessions (id, working_dir, created_at, updated_at) VALUES \
                 ('older', '/work/a', '2026-08-01 12:00:00', '2026-08-01 12:00:00'), \
                 ('newer', '', '2026-08-01 12:00:01', '2026-08-01 12:00:05');\
             INSERT INTO messages (session_id, role, content_json, created_timestamp) VALUES \
                 ('older', 'user', '[]', 1), ('older', 'assistant', '[]', 2);",
        )?;
        drop(conn);
        assert_eq!(
            GooseSessionWatcher::list_sqlite_sessions(&db_path)?,
            vec![
                SqliteStoreSession {
                    id: "newer".to_string(),
                    cwd: None,
                    message_count: 0,
                    recorded_times_ms: Vec::new(),
                },
                SqliteStoreSession {
                    id: "older".to_string(),
                    cwd: Some("/work/a".to_string()),
                    message_count: 2,
                    // Its messages' `created_timestamp`s, 1 s and 2 s.
                    recorded_times_ms: vec![1_000, 2_000],
                },
            ]
        );
        Ok(())
    }

    /// A legacy JSONL session that Goose 1.10+ imported into `sessions.db`
    /// is held by the store whether or not the file starts with a UTF-8 byte
    /// order mark (Windows PowerShell 5.1 writes one when it rewrites a
    /// file), as the converter reads past one: the BOM-prefixed header is
    /// still the header. A BOM before a later line is that line's own text,
    /// which keeps the file a session of its own.
    #[test]
    #[serial_test::parallel(env)]
    fn a_leading_bom_does_not_unhold_an_imported_legacy_session() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let db_path = temp_dir.path().join("sessions.db");
        let conn = Connection::open(&db_path)?;
        conn.execute_batch(
            "CREATE TABLE sessions (\
                 id TEXT PRIMARY KEY, working_dir TEXT NOT NULL, \
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL\
             );\
             CREATE TABLE messages (\
                 id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, role TEXT NOT NULL, \
                 content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL\
             );\
             INSERT INTO sessions (id, working_dir, created_at, updated_at) VALUES \
                 ('legacy', '/work/a', '2026-08-01 12:00:00', '2026-08-01 12:00:00');\
             INSERT INTO messages (session_id, role, content_json, created_timestamp) VALUES \
                 ('legacy', 'user', '[]', 1740823000), \
                 ('legacy', 'assistant', '[]', 1740823005);",
        )?;
        drop(conn);
        let header = r#"{"working_dir":"/work/a","description":"d","message_count":2}"#;
        let messages = concat!(
            r#"{"role":"user","created":1740823000,"content":[]}"#,
            "\n",
            r#"{"role":"assistant","created":1740823005,"content":[]}"#,
            "\n",
        );
        let legacy = temp_dir.path().join("legacy.jsonl");
        for prefix in ["", "\u{feff}"] {
            std::fs::write(&legacy, format!("{prefix}{header}\n{messages}"))?;
            assert!(
                GooseSessionWatcher::sqlite_store_holds_legacy_session(&legacy)?,
                "held with prefix {prefix:?}"
            );
        }
        std::fs::write(&legacy, format!("{header}\n\u{feff}{messages}"))?;
        assert!(!GooseSessionWatcher::sqlite_store_holds_legacy_session(
            &legacy
        )?);
        Ok(())
    }

    /// Goose's `sessions.db` belongs to Goose: the store-wide listing, the
    /// watcher's poll and the import's whole-session read leave its directory
    /// as it was, creating no `-wal` or
    /// `-shm` and writing none
    /// (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`, FSA2m class M6).
    #[test]
    #[serial_test::parallel(env)]
    fn test_sqlite_reads_create_and_write_no_file_beside_the_store() -> anyhow::Result<()> {
        let temp_dir = TempDir::new()?;
        let db_path = temp_dir.path().join("sessions.db");
        let conn = Connection::open(&db_path)?;
        conn.execute_batch(
            "CREATE TABLE sessions (\
                 id TEXT PRIMARY KEY, working_dir TEXT NOT NULL, \
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL\
             );\
             CREATE TABLE messages (\
                 id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, role TEXT NOT NULL, \
                 content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL\
             );\
             INSERT INTO sessions (id, working_dir, created_at, updated_at) VALUES \
                 ('invented', '/work/a', '2026-08-01 12:00:00', '2026-08-01 12:00:05');\
             INSERT INTO messages (session_id, role, content_json, created_timestamp) VALUES \
                 ('invented', 'user', '[{\"type\":\"text\",\"text\":\"hello\"}]', 1);",
        )?;
        drop(conn);
        crate::test_support::assert_reads_leave_store_untouched(
            "goose_sqlite_store",
            &db_path,
            |db_path| {
                let sessions =
                    GooseSessionWatcher::list_sqlite_sessions(db_path).expect("list the sessions");
                assert_eq!(sessions.len(), 1);
                let mut selected = None;
                let events = GooseSessionWatcher::read_latest_sqlite_events(
                    db_path,
                    &mut selected,
                    &mut HashSet::new(),
                    false,
                    &mut 0,
                    &mut OverCapLedger::new(EntryParseFailures::new(), "GooseSessionWatcher"),
                )
                .expect("poll the store");
                assert_eq!(selected.as_deref(), Some("invented"));
                assert!(!events.is_empty(), "the poll read the session");
                // `ah session import`'s whole-session read of the same store.
                let records = crate::session_watchers::store_records::goose_sqlite_records(
                    db_path,
                    Some("invented"),
                )
                .expect("read the session's records")
                .expect("the session is in the store");
                assert_eq!(records.records.len(), 2, "the session row and its message");
            },
        );
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_sqlite_watcher_pins_session_across_concurrent_updates() -> anyhow::Result<()> {
        let log = GooseWatcherTestLog::new("sqlite-pinning-and-compaction-deduplication")?;
        let temp_dir = TempDir::new()
            .with_context(|| format!("create Goose SQLite fixture; {}", log.failure_hint()))?;
        let db_path = temp_dir.path().join("sessions.db");

        let conn = Connection::open(&db_path)
            .with_context(|| format!("create Goose database; {}", log.failure_hint()))?;
        conn.execute_batch(
            "CREATE TABLE sessions (\
                 id TEXT PRIMARY KEY, working_dir TEXT NOT NULL, \
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL\
             );\
             CREATE TABLE messages (\
                 id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, role TEXT NOT NULL, \
                 content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL\
             );",
        )
        .with_context(|| format!("create Goose schema; {}", log.failure_hint()))?;
        conn.execute(
            "INSERT INTO sessions (id, working_dir, created_at, updated_at) \
             VALUES ('target', '/workspace', '2026-08-01 12:00:00', '2026-08-01 12:00:00'), \
                    ('foreign', '/foreign', '2026-08-01 12:00:01', '2026-08-01 12:00:02')",
            [],
        )
        .with_context(|| format!("insert Goose sessions; {}", log.failure_hint()))?;
        conn.execute(
            "INSERT INTO messages (id, session_id, role, content_json, created_timestamp) \
             VALUES (1, 'target', 'assistant', ?1, 1), \
                    (2, 'foreign', 'assistant', ?2, 2)",
            rusqlite::params![
                r#"[{"type":"text","text":"TARGET_INITIAL"}]"#,
                r#"[{"type":"text","text":"FOREIGN_INITIAL"}]"#,
            ],
        )
        .with_context(|| format!("insert initial Goose messages; {}", log.failure_hint()))?;

        let mut watcher = GooseSessionWatcher::new_pinned(db_path, "target".to_string());
        let mut rx = watcher
            .start(false)
            .await
            .with_context(|| format!("start pinned Goose watcher; {}", log.failure_hint()))?;
        let first = timeout(Duration::from_secs(2), rx.recv())
            .await
            .with_context(|| format!("target initial event timeout; {}", log.failure_hint()))?
            .with_context(|| format!("Goose watcher closed; {}", log.failure_hint()))?;

        conn.execute(
            "UPDATE sessions SET updated_at = '2026-08-01 12:00:03' WHERE id = 'foreign'",
            [],
        )
        .with_context(|| format!("make foreign session newest; {}", log.failure_hint()))?;
        conn.execute(
            "INSERT INTO messages (id, session_id, role, content_json, created_timestamp) \
             VALUES (3, 'foreign', 'assistant', ?1, 3), \
                    (4, 'target', 'assistant', ?2, 4)",
            rusqlite::params![
                r#"[{"type":"text","text":"FOREIGN_NEWEST"}]"#,
                r#"[{"type":"text","text":"TARGET_APPENDED"}]"#,
            ],
        )
        .with_context(|| format!("insert concurrent Goose updates; {}", log.failure_hint()))?;
        let second = timeout(Duration::from_secs(2), rx.recv())
            .await
            .with_context(|| format!("target appended event timeout; {}", log.failure_hint()))?
            .with_context(|| format!("Goose watcher closed; {}", log.failure_hint()))?;
        timeout(Duration::from_secs(2), async {
            while !watcher.is_caught_up() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .with_context(|| {
            format!(
                "pinned Goose watcher did not report caught up; {}",
                log.failure_hint()
            )
        })?;

        // Goose's replace_conversation path deletes and reinserts the complete
        // conversation during compaction. New SQLite row ids must not replay
        // the already-forwarded logical blocks; only the genuinely new block
        // is eligible after replacement.
        conn.execute("DELETE FROM messages WHERE session_id = 'target'", [])
            .with_context(|| {
                format!(
                    "delete target rows for compaction replacement; {}",
                    log.failure_hint()
                )
            })?;
        conn.execute(
            "INSERT INTO messages (id, session_id, role, content_json, created_timestamp) \
             VALUES (5, 'target', 'assistant', ?1, 1), \
                    (6, 'target', 'assistant', ?2, 4), \
                    (7, 'target', 'assistant', ?3, 5)",
            rusqlite::params![
                r#"[{"type":"text","text":"TARGET_INITIAL"}]"#,
                r#"[{"type":"text","text":"TARGET_APPENDED"}]"#,
                r#"[{"type":"text","text":"TARGET_AFTER_COMPACTION"}]"#,
            ],
        )
        .with_context(|| {
            format!(
                "replace compacted Goose conversation; {}",
                log.failure_hint()
            )
        })?;
        let third = timeout(Duration::from_secs(2), rx.recv())
            .await
            .with_context(|| {
                format!(
                    "post-compaction target event timeout; {}",
                    log.failure_hint()
                )
            })?
            .with_context(|| {
                format!(
                    "Goose watcher closed after compaction; {}",
                    log.failure_hint()
                )
            })?;
        watcher
            .stop()
            .await
            .with_context(|| format!("stop pinned Goose watcher; {}", log.failure_hint()))?;

        let rendered = format!(
            "first={first:?}\nsecond={second:?}\nthird={third:?}\ncaught_up={}\n",
            watcher.is_caught_up()
        );
        log.append(&rendered)?;
        anyhow::ensure!(
            rendered.contains("TARGET_INITIAL") && rendered.contains("TARGET_APPENDED"),
            "pinned target events were not preserved; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            !rendered.contains("FOREIGN"),
            "a newer foreign Goose session took over the pinned watcher; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            matches!(
                third.entry_type,
                SessionEntryType::AgentMessage { ref content, .. }
                    if content == "TARGET_AFTER_COMPACTION"
            ),
            "compaction replayed an already-seen Goose block: {third:?}; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// Goose 1.28 writes all sessions to `sessions.db` with WAL journaling.
    /// Prove the public path inference selects the SQLite watcher and that the
    /// watcher reads both committed WAL rows and later appends without relying
    /// on the removed per-session JSONL format.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_goose_128_wal_store_is_discovered_and_captured() -> anyhow::Result<()> {
        let log = GooseWatcherTestLog::new("goose-1.28-wal-discovery-capture")?;
        let temp = TempDir::new().context("create Goose 1.28 fixture")?;
        let sessions_dir = ah_core::agent_paths::goose_sessions_dir(temp.path());
        std::fs::create_dir_all(&sessions_dir).with_context(|| {
            format!(
                "create isolated Goose sessions directory; {}",
                log.failure_hint()
            )
        })?;
        let database = sessions_dir.join(ah_core::agent_paths::GOOSE_SESSIONS_DB_FILE);
        let connection = Connection::open(&database)
            .with_context(|| format!("create sessions.db; {}", log.failure_hint()))?;
        let journal_mode = connection
            .query_row("PRAGMA journal_mode = WAL", [], |row| {
                row.get::<_, String>(0)
            })
            .with_context(|| format!("enable Goose WAL mode; {}", log.failure_hint()))?;
        log.append(format!(
            "database={}\njournal_mode={journal_mode}",
            database.display()
        ))?;
        anyhow::ensure!(
            journal_mode.eq_ignore_ascii_case("wal"),
            "Goose fixture did not enter WAL mode: {journal_mode}; {}",
            log.failure_hint()
        );
        connection
            .execute_batch(
                "CREATE TABLE schema_version (\
                     version INTEGER PRIMARY KEY, applied_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP\
                 );\
                 INSERT INTO schema_version (version) VALUES (8);\
                 CREATE TABLE sessions (\
                     id TEXT PRIMARY KEY, name TEXT NOT NULL DEFAULT '', \
                     description TEXT NOT NULL DEFAULT '', user_set_name BOOLEAN DEFAULT FALSE, \
                     session_type TEXT NOT NULL DEFAULT 'user', working_dir TEXT NOT NULL, \
                     created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, \
                     updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP, extension_data TEXT DEFAULT '{}', \
                     total_tokens INTEGER, input_tokens INTEGER, output_tokens INTEGER, \
                     accumulated_total_tokens INTEGER, accumulated_input_tokens INTEGER, \
                     accumulated_output_tokens INTEGER, schedule_id TEXT, recipe_json TEXT, \
                     user_recipe_values_json TEXT, provider_name TEXT, model_config_json TEXT, \
                     goose_mode TEXT NOT NULL DEFAULT 'auto'\
                 );\
                 CREATE TABLE messages (\
                     id INTEGER PRIMARY KEY AUTOINCREMENT, message_id TEXT, \
                     session_id TEXT NOT NULL REFERENCES sessions(id), role TEXT NOT NULL, \
                     content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL, \
                     timestamp TIMESTAMP DEFAULT CURRENT_TIMESTAMP, tokens INTEGER, metadata_json TEXT\
                 );",
            )
            .with_context(|| format!("create Goose 1.28 schema; {}", log.failure_hint()))?;
        connection
            .execute(
                "INSERT INTO sessions (id, working_dir) VALUES (?1, ?2)",
                rusqlite::params!["20260815_1", temp.path().to_string_lossy()],
            )
            .with_context(|| format!("insert Goose session; {}", log.failure_hint()))?;

        let insert_message = |role: &str, timestamp: i64, content: serde_json::Value| {
            connection.execute(
                "INSERT INTO messages (message_id, session_id, role, content_json, created_timestamp) \
                 VALUES (?1, '20260815_1', ?2, ?3, ?4)",
                rusqlite::params![
                    format!("msg-{timestamp}"),
                    role,
                    content.to_string(),
                    timestamp
                ],
            )
        };
        insert_message(
            "user",
            1,
            serde_json::json!([{"type":"text","text":"What is 2+2?"}]),
        )
        .with_context(|| format!("insert user message; {}", log.failure_hint()))?;
        insert_message(
            "assistant",
            2,
            serde_json::json!([
                {"type":"reasoning","text":"Add the two integers."},
                {"type":"toolRequest","id":"malformed-call","toolCall":{
                    "status":"success","value":{"arguments":{"command":"missing name"}}
                }},
                {"type":"futureContent","payload":{"must":"be ignored"}},
                {"type":"text","text":"The answer is 4."},
                {"type":"toolRequest","id":"call-1","toolCall":{
                    "status":"success","value":{"name":"developer__shell","arguments":{"command":"printf 4"}}
                }}
            ]),
        )
        .with_context(|| format!("insert assistant message; {}", log.failure_hint()))?;
        connection
            .execute(
                "INSERT INTO messages (message_id, session_id, role, content_json, created_timestamp) \
                 VALUES ('malformed-message', '20260815_1', 'assistant', 'not-json', 3)",
                [],
            )
            .with_context(|| {
                format!(
                    "insert malformed Goose content_json; {}",
                    log.failure_hint()
                )
            })?;
        insert_message(
            "user",
            4,
            serde_json::json!([
                {"type":"toolResponse","id":"call-1","toolResult":{
                    "status":"success","value":{"content":[{"type":"text","text":"4"}],"isError":null}
                }},
                {"type":"toolResponse","id":"legacy-call","toolResult":{
                    "status":"success","value":[{"type":"text","text":"legacy output"}]
                }}
            ]),
        )
        .with_context(|| format!("insert tool result; {}", log.failure_hint()))?;

        let wal_path = database.with_file_name("sessions.db-wal");
        anyhow::ensure!(
            wal_path.is_file(),
            "Goose fixture did not retain its WAL sidecar; {}",
            log.failure_hint()
        );
        let (mut watcher, agent_type) = crate::session_watchers::create_watcher_for_path(&database)
            .await
            .with_context(|| {
                format!(
                    "public watcher inference rejected sessions.db; {}",
                    log.failure_hint()
                )
            })?;
        anyhow::ensure!(
            agent_type == AgentType::Goose,
            "sessions.db inferred as {agent_type:?}; {}",
            log.failure_hint()
        );
        let explicit_root_database = temp.path().join("explicit-root/data/sessions/sessions.db");
        let unrelated_database = temp.path().join("unrelated/sessions.db");
        anyhow::ensure!(
            crate::session_watchers::infer_agent_type_from_path(&explicit_root_database)
                == AgentType::Goose,
            "valid GOOSE_PATH_ROOT sessions.db was not inferred as Goose: {}; {}",
            explicit_root_database.display(),
            log.failure_hint()
        );
        anyhow::ensure!(
            matches!(
                crate::session_watchers::infer_agent_type_from_path(&unrelated_database),
                AgentType::Unknown(_)
            ),
            "arbitrary sessions.db was inferred as Goose: {}; {}",
            unrelated_database.display(),
            log.failure_hint()
        );
        let mut receiver = watcher
            .start(false)
            .await
            .with_context(|| format!("start Goose SQLite watcher; {}", log.failure_hint()))?;

        let mut events = Vec::new();
        while events.len() < 8 {
            events.push(
                timeout(Duration::from_secs(2), receiver.recv())
                    .await
                    .with_context(|| format!("wait for WAL event; {}", log.failure_hint()))?
                    .with_context(|| format!("Goose watcher closed; {}", log.failure_hint()))?,
            );
        }
        connection
            .execute(
                "INSERT INTO sessions (id, working_dir, created_at, updated_at) \
                 VALUES ('foreign-session', '/foreign', \
                         datetime('now'), datetime('now', '+1 minute'))",
                [],
            )
            .with_context(|| {
                format!("insert concurrent foreign session; {}", log.failure_hint())
            })?;
        connection
            .execute(
                "INSERT INTO messages (message_id, session_id, role, content_json, created_timestamp) \
                 VALUES ('foreign-message', 'foreign-session', 'assistant', ?1, 4)",
                [r#"[{"type":"text","text":"FOREIGN_SESSION_LEAK"}]"#],
            )
            .with_context(|| format!("insert concurrent foreign message; {}", log.failure_hint()))?;
        insert_message(
            "assistant",
            5,
            serde_json::json!([{"type":"text","text":"Captured after the first WAL scan."}]),
        )
        .with_context(|| format!("append live WAL message; {}", log.failure_hint()))?;
        events.push(
            timeout(Duration::from_secs(2), receiver.recv())
                .await
                .with_context(|| format!("wait for appended WAL event; {}", log.failure_hint()))?
                .with_context(|| {
                    format!("Goose watcher closed after append; {}", log.failure_hint())
                })?,
        );
        watcher
            .stop()
            .await
            .with_context(|| format!("stop Goose watcher; {}", log.failure_hint()))?;

        let rendered = format!(
            "database={}\nwal={}\nevents={events:#?}",
            database.display(),
            wal_path.display()
        );
        log.append(&rendered)?;
        anyhow::ensure!(
            events
                .iter()
                .filter(|event| matches!(&event.entry_type, SessionEntryType::Unknown { .. }))
                .count()
                == 2,
            "malformed Goose row/block content was not isolated while later events continued; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            !rendered.contains("FOREIGN_SESSION_LEAK"),
            "generic Goose watcher switched away from its initially selected session; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            events.iter().any(|event| matches!(
                &event.entry_type,
                SessionEntryType::UserMessage { content } if content == "What is 2+2?"
            )),
            "Goose user request was not captured; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            events.iter().any(|event| matches!(
                &event.entry_type,
                SessionEntryType::AgentMessage { content, is_thinking: false }
                    if content == "The answer is 4."
            )),
            "Goose assistant response was not captured; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            events.iter().any(|event| matches!(
                &event.entry_type,
                SessionEntryType::ToolResult { content, is_error: false, .. } if content == "4"
            )),
            "Goose structured tool response was not captured; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            events.iter().any(|event| matches!(
                &event.entry_type,
                SessionEntryType::ToolResult { content, is_error: false, .. }
                    if content == "legacy output"
            )),
            "Goose legacy-import tool response was not captured; {}",
            log.failure_hint()
        );
        anyhow::ensure!(
            events.iter().any(|event| event
                .message_content()
                .is_some_and(|content| content == "Captured after the first WAL scan.")),
            "Goose watcher did not observe a live WAL append; {}",
            log.failure_hint()
        );
        log.append("result=ok")?;
        Ok(())
    }

    /// goose's own per-turn orientation block is not a user turn.
    ///
    /// goose 1.50.1 writes `<turn-context>` as a SECOND `user` row in
    /// `sessions.db`, which the AHR used to record as a second `UserInput`
    /// that no human typed. The row text is verbatim from the live
    /// direct-PTY capture
    /// (`live-goose-direct-pty-send-prompt-projects-events-2286024-*.log`),
    /// with the workspace path replaced.
    #[test]
    #[serial_test::parallel(env)]
    fn goose_turn_context_row_is_not_projected_as_a_user_message() {
        let envelope = "<turn-context>\n                        <current-time>2026-10-02 07:24:00 +03:00</current-time>\n                        <working-directory>/workspace</working-directory>\n\n                        Current tasks and notes:\n                        Once given a task, immediately update your todo with all explicit and                         implicit requirements\n\n                        </turn-context>";
        assert!(
            GooseSessionWatcher::content_block_to_entry(
                GooseStoredContentBlock::Text {
                    text: envelope.to_string(),
                },
                "user",
            )
            .is_none(),
            "goose's own turn-context row must not reach the AHR as a user message"
        );

        // The human prompt is still a prompt, including when goose appends the
        // envelope to it inside ONE message (the shape it uses on the wire).
        for prompt in [
            "What is 2+2?",
            "Explain the <turn-context> block goose sends",
            &format!("What is 2+2?\n{envelope}"),
        ] {
            assert!(
                matches!(
                    GooseSessionWatcher::content_block_to_entry(
                        GooseStoredContentBlock::Text {
                            text: prompt.to_string(),
                        },
                        "user",
                    ),
                    Some(SessionEntryType::UserMessage { content }) if content == prompt
                ),
                "a real user turn must stay projected: {prompt:?}"
            );
        }
    }

    /// FSA2m class M8: a session as Goose's per-session JSONL store (before
    /// `sessions.db`, Goose 1.0-1.9) wrote it. The header is Goose's
    /// `SessionMetadata` (no session id, model or provider: the id is the
    /// file stem), and every message is Goose's `Message`, whose tool request
    /// and response wrap the call and the result in the `tool_result_serde`
    /// envelope (`{"status":"success","value":…}` or
    /// `{"status":"error","error":…}`). The reader used to reject the header
    /// and the tool request, losing the session's identity and the call. The
    /// shape is synthetic, built from Goose's `session/storage.rs` and
    /// `conversation/message.rs` (v1.7.0).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn legacy_jsonl_session_converts_header_and_enveloped_tool_calls() -> anyhow::Result<()> {
        let log = GooseWatcherTestLog::new(
            "legacy_jsonl_session_converts_header_and_enveloped_tool_calls",
        )?;
        let temp_dir = TempDir::new()?;
        let session_path = temp_dir.path().join("20250301_101500.jsonl");
        let lines = [
            r#"{"working_dir":"/work/project","description":"synthetic legacy session","schedule_id":null,"message_count":6,"total_tokens":120,"input_tokens":100,"output_tokens":20,"accumulated_total_tokens":120,"accumulated_input_tokens":100,"accumulated_output_tokens":20}"#,
            r#"{"role":"user","created":1740823000,"content":[{"type":"text","text":"show the readme"}]}"#,
            r#"{"role":"assistant","created":1740823001,"content":[{"type":"text","text":"Reading it."},{"type":"toolRequest","id":"toolu_read","toolCall":{"status":"success","value":{"name":"developer__text_editor","arguments":{"path":"/work/project/README"}}}}]}"#,
            r#"{"role":"user","created":1740823002,"content":[{"type":"toolResponse","id":"toolu_read","toolResult":{"status":"success","value":[{"type":"text","text":"synthetic readme","annotations":{"audience":["assistant"]}},{"type":"image","data":"iVBORw0KGgoAAAANSUhEUg==","mimeType":"image/png","annotations":{"priority":0.0}}]}}]}"#,
            r#"{"role":"assistant","created":1740823003,"content":[{"type":"toolRequest","id":"toolu_bad","toolCall":{"status":"error","error":"synthetic: could not interpret tool call"}}]}"#,
            r#"{"role":"user","created":1740823004,"content":[{"type":"toolResponse","id":"toolu_bad","toolResult":{"status":"error","error":"synthetic: tool not found"}}]}"#,
            r#"{"role":"assistant","created":1740823005,"content":[{"type":"text","text":"Done."}]}"#,
        ];
        std::fs::write(&session_path, lines.join("\n") + "\n")?;

        let mut watcher = GooseSessionWatcher::new(session_path.clone());
        let events = crate::session_watchers::read_complete_session_file(&mut watcher).await?;
        let failures = watcher.entry_parse_failures().map(|f| f.count()).unwrap_or_default();
        for event in &events {
            log.append(format!("{:?}", event.entry_type))?;
        }
        log.append(format!("parse_failures={failures}"))?;
        let hint = log.failure_hint();

        assert_eq!(failures, 0, "no record may be rejected; {hint}");
        let kinds: Vec<_> = events.iter().map(|event| &event.entry_type).collect();
        assert!(
            matches!(
                kinds.first(),
                Some(SessionEntryType::SessionHeader { session_id, cwd, metadata })
                    if session_id == "20250301_101500"
                        && cwd == "/work/project"
                        && metadata["description"] == "synthetic legacy session"
                        && metadata["accumulated_total_tokens"] == 120
            ),
            "the header names the session by its file stem and keeps its metadata; {hint}"
        );
        assert!(
            kinds.iter().any(|kind| matches!(kind, SessionEntryType::AgentMessage { content, .. } if content == "Reading it.")),
            "the text beside a tool request is kept; {hint}"
        );
        assert!(
            kinds.iter().any(|kind| matches!(
                kind,
                SessionEntryType::ToolUse { tool_name, tool_id, args }
                    if tool_name == "developer__text_editor"
                        && tool_id.as_deref() == Some("toolu_read")
                        && args["path"] == "/work/project/README"
            )),
            "the enveloped tool request is a call; {hint}"
        );
        assert!(
            kinds.iter().any(|kind| matches!(
                kind,
                SessionEntryType::ToolResult { tool_id, content, is_error }
                    if tool_id == "toolu_read"
                        && content.contains("synthetic readme")
                        && content.contains("image/png")
                        && !content.contains("iVBORw0KGgo")
                        && !*is_error
            )),
            "the result keeps its text and names its image without its bytes; {hint}"
        );
        assert!(
            kinds.iter().any(|kind| matches!(
                kind,
                SessionEntryType::ToolUse { tool_name, tool_id, args }
                    if tool_name == "unknown"
                        && tool_id.as_deref() == Some("toolu_bad")
                        && args["error"] == "synthetic: could not interpret tool call"
            )),
            "a tool request Goose could not interpret is a call named unknown, so its failed result pairs; {hint}"
        );
        assert!(
            kinds.iter().any(|kind| matches!(
                kind,
                SessionEntryType::ToolResult { tool_id, content, is_error }
                    if tool_id == "toolu_bad" && content == "synthetic: tool not found" && *is_error
            )),
            "the failed result is kept as a failure; {hint}"
        );
        assert!(
            kinds.iter().any(|kind| matches!(kind, SessionEntryType::AgentMessage { content, .. } if content == "Done.")),
            "the read reaches the last record; {hint}"
        );
        assert!(
            !kinds.iter().any(|kind| matches!(kind, SessionEntryType::Unknown { .. })),
            "every record converts; {hint}"
        );
        Ok(())
    }
}
