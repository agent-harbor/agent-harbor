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
//! per-session `YYYYMMDD_HHMMSS.jsonl` transcripts remain supported.
//!
//! # Entry Format
//!
//! SQLite sessions are selected by id and read from the structured `sessions`
//! and `messages` tables. In legacy JSONL, the first line is a metadata header
//! and subsequent lines are role/content messages.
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
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IncrementalJsonlParser, SessionEntryType,
    SessionFileEvent, SessionFileWatcher, SessionWatcherError, SessionWatcherResult,
    SqliteStoreSession,
};

// Re-export Goose session entry types for parsing
use crate::goose::{GooseContentBlock, GooseHeader, GooseMessage};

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
}

#[derive(Clone)]
struct GooseSqliteWatchState {
    running: Arc<AtomicBool>,
    events_seen: Arc<AtomicU64>,
    caught_up: Arc<AtomicBool>,
    complete_read: bool,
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
        // hardening, `quick_check` included.
        let conn = open_foreign_sqlite(db_path, ForeignOpenOptions::new())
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
                 (SELECT COUNT(*) FROM messages WHERE messages.session_id = sessions.id) \
                 FROM sessions ORDER BY updated_at DESC, created_at DESC, id DESC"
            ))
            .map_err(sqlite_error)?;
        let sessions = stmt
            .query_map([], |row| {
                Ok(SqliteStoreSession {
                    id: row.get(0)?,
                    cwd: row.get::<_, Option<String>>(1)?.filter(|cwd| !cwd.trim().is_empty()),
                    message_count: u64::try_from(row.get::<_, i64>(2)?).unwrap_or_default(),
                })
            })
            .map_err(sqlite_error)?;
        sessions.map(|session| session.map_err(sqlite_error)).collect()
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
        }
    }

    /// Parse a Goose session entry into a SessionFileEvent.
    ///
    /// This method tries to parse the line as either a header or a message.
    pub fn parse_entry(
        &self,
        line_offset: u64,
        json_line: &str,
        is_first_line: bool,
    ) -> SessionWatcherResult<SessionFileEvent> {
        let entry_type = if is_first_line {
            // First line should be the header
            self.try_parse_header(line_offset, json_line)?
        } else {
            // Subsequent lines are messages
            self.try_parse_message(line_offset, json_line)?
        };

        let event_id = format!("goose-{}", Uuid::new_v4());
        let mut event = SessionFileEvent::new(event_id, entry_type, line_offset, AgentType::Goose);
        event.raw_json = Some(json_line.to_string());

        // Detect sub-agent activity: Goose can delegate to sub-agents via specific
        // tool names. Check for known sub-agent dispatch patterns in ToolUse events.
        if let SessionEntryType::ToolUse {
            ref tool_name,
            ref tool_id,
            ..
        } = event.entry_type
        {
            if Self::is_sub_agent_tool(tool_name) {
                if let Some(id) = tool_id {
                    event.sub_agent_id = Some(id.clone());
                }
            }
        }

        Ok(event)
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

    /// Try to parse a line as a Goose header.
    fn try_parse_header(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<SessionEntryType> {
        let header: GooseHeader =
            serde_json::from_str(json_line).map_err(|e| SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse GooseHeader: {}", e),
            })?;

        Ok(SessionEntryType::SessionHeader {
            session_id: header.session_id,
            cwd: header.working_dir,
            metadata: serde_json::json!({
                "description": header.description,
                "message_count": header.message_count,
                "total_tokens": header.total_tokens,
                "model": header.model,
                "provider": header.provider,
                "created": header.created,
            }),
        })
    }

    /// Try to parse a line as a Goose message.
    fn try_parse_message(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<SessionEntryType> {
        let message: GooseMessage =
            serde_json::from_str(json_line).map_err(|e| SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse GooseMessage: {}", e),
            })?;

        self.convert_message(&message)
    }

    /// Convert a GooseMessage into a SessionEntryType.
    fn convert_message(&self, message: &GooseMessage) -> SessionWatcherResult<SessionEntryType> {
        // Check if this is a tool request or response
        for block in &message.content {
            match block {
                GooseContentBlock::ToolRequest {
                    id,
                    tool_name,
                    arguments,
                } => {
                    return Ok(SessionEntryType::ToolUse {
                        tool_name: tool_name.clone(),
                        tool_id: Some(id.clone()),
                        args: arguments.clone(),
                    });
                }
                GooseContentBlock::ToolResponse {
                    id,
                    tool_name: _,
                    content,
                } => {
                    return Ok(SessionEntryType::ToolResult {
                        tool_id: id.clone(),
                        content: content.clone(),
                        is_error: false, // Goose doesn't have explicit error flag
                    });
                }
                _ => {}
            }
        }

        // Extract text content
        let text = message
            .content
            .iter()
            .filter_map(|b| {
                if let GooseContentBlock::Text { text } = b {
                    Some(text.as_str())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n");

        if message.role == "user" {
            Ok(SessionEntryType::UserMessage { content: text })
        } else {
            Ok(SessionEntryType::AgentMessage {
                content: text,
                is_thinking: false, // Goose doesn't have thinking blocks
            })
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

    /// Convert a single Goose SQLite `messages.content_json` block into a
    /// `SessionEntryType`.
    ///
    /// Current Goose persists sessions to a SQLite `sessions.db` (not the
    /// reverse-engineered JSONL format the [`GooseHeader`]/[`GooseMessage`]
    /// types model). Each `messages.content_json` is a JSON array of tagged
    /// blocks:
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
    fn sqlite_content_block_to_entry(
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
                GooseStoredResult::Error { error } => Some(SessionEntryType::Unknown {
                    description: format!("Goose tool request {id} failed to deserialize: {error}"),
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
            Ok(block) => Self::sqlite_content_block_to_entry(block, role),
            Err(error) => Some(SessionEntryType::Unknown {
                description: format!("Malformed Goose SQLite content block: {error}"),
            }),
        }
    }

    fn render_tool_response_content(content: &[serde_json::Value]) -> String {
        content
            .iter()
            .map(|item| {
                item.get("text")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| item.to_string())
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
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        // Goose's store is a foreign file, reopened on every poll: the
        // untrusted-database hardening applies, without the whole-file
        // `quick_check` an every-poll reopen cannot afford (see
        // `ah_foreign_sqlite::IntegrityScan::PerPageChecksOnly`).
        let conn = open_foreign_sqlite(db_path, ForeignOpenOptions::new().polling())
            .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;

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

        let mut stmt = conn
            .prepare(
                "SELECT role, content_json, created_timestamp FROM messages \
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
            let content_json: String =
                row.get(1).map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
            let created_timestamp: i64 =
                row.get(2).map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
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
                    Ok(block) => Self::sqlite_content_block_to_entry(block, &role),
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
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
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

            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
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
        };

        let mut parser = IncrementalJsonlParser::new(0);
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

            match File::open(&session_path).await {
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
                // If starting from end, we've "missed" existing lines
                // Count them for line_count tracking
                if let Ok(content) = tokio::fs::read_to_string(&session_path).await {
                    line_count = content.lines().count() as u64;
                }
                debug!(
                    "GooseSessionWatcher: Starting from end at offset {}, line_count={}",
                    pos, line_count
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
                            Ok(event) => {
                                if event_tx.send(event).await.is_err() {
                                    running.store(false, Ordering::Relaxed);
                                    return;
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

                            if let Ok(f) = File::open(&session_path).await {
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

        debug!(
            "GooseSessionWatcher: Stopped watching {}",
            self.session_path.display()
        );
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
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
    fn test_watcher_creation() {
        let path = PathBuf::from("/tmp/20250115_120000.jsonl");
        let watcher = GooseSessionWatcher::new(path.clone());

        assert_eq!(watcher.session_path(), path.as_path());
        assert_eq!(watcher.agent_type(), AgentType::Goose);
        assert!(!watcher.is_running());
    }

    #[test]
    fn test_parse_header() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_header("test-session-001");

        let event = watcher.parse_entry(0, &json, true).expect("Should parse");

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
    fn test_parse_user_message() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_user_message("Hello, Goose!");

        let event = watcher.parse_entry(100, &json, false).expect("Should parse");

        match event.entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Hello, Goose!");
            }
            _ => panic!("Expected UserMessage, got {:?}", event.entry_type),
        }
    }

    #[test]
    fn test_parse_assistant_message() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_assistant_message("I'll help you!");

        let event = watcher.parse_entry(100, &json, false).expect("Should parse");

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
    fn test_parse_tool_request() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_tool_request("developer__shell", "tc_abc123");

        let event = watcher.parse_entry(200, &json, false).expect("Should parse");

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
    fn test_parse_tool_response() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_tool_response("tc_abc123", "file1.txt\\nfile2.txt");

        let event = watcher.parse_entry(300, &json, false).expect("Should parse");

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
                },
                SqliteStoreSession {
                    id: "older".to_string(),
                    cwd: Some("/work/a".to_string()),
                    message_count: 2,
                },
            ]
        );
        Ok(())
    }

    #[tokio::test]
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
    fn goose_turn_context_row_is_not_projected_as_a_user_message() {
        let envelope = "<turn-context>\n                        <current-time>2026-10-02 07:24:00 +03:00</current-time>\n                        <working-directory>/workspace</working-directory>\n\n                        Current tasks and notes:\n                        Once given a task, immediately update your todo with all explicit and                         implicit requirements\n\n                        </turn-context>";
        assert!(
            GooseSessionWatcher::sqlite_content_block_to_entry(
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
                    GooseSessionWatcher::sqlite_content_block_to_entry(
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
}
