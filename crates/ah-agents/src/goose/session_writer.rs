// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Goose session writer implementation.
//!
//! This module provides [`GooseSessionWriter`], which synthesizes a Goose
//! `sessions.db` SQLite database from an observed event timeline so a real
//! goose binary can RESUME from it. Current Goose (1.2x+) persists every
//! session into a single SQLite `sessions.db` (schema version 15); the
//! reverse-engineered per-session JSONL format is a one-time legacy importer
//! and modern goose will not resume from it.
//!
//! # On-disk layout
//!
//! ```text
//! unix:    <XDG_DATA_HOME>/goose/sessions/sessions.db  (~/.local/share/goose/sessions/sessions.db)
//! Windows: %APPDATA%\Block\goose\data\sessions\sessions.db
//! ```
//!
//! Goose resolves this through `etcetera`, whose Windows strategy ignores the
//! `XDG_*` variables entirely. Never hardcode either form: derive it from
//! [`ah_core::agent_paths::goose_sessions_dir`], which documents goose's own
//! resolution.
//!
//! # SQLite schema (v15, matched from
//! `third-party/goose/crates/goose/src/session/session_manager.rs`)
//!
//! - `schema_version(version INTEGER PRIMARY KEY, applied_at TIMESTAMP)` seeded
//!   with `15` so goose skips migrations.
//! - `sessions(id TEXT PRIMARY KEY, name, description, user_set_name,
//!   session_type, working_dir NOT NULL, created_at, updated_at,
//!   extension_data, total_tokens, …, goose_mode NOT NULL DEFAULT 'auto',
//!   archived_at, project_id, parent_session_id)`.
//! - `messages(id INTEGER PK AUTOINCREMENT, message_id TEXT,
//!   session_id TEXT NOT NULL REFERENCES sessions(id), role TEXT NOT NULL,
//!   content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL,
//!   timestamp TIMESTAMP, tokens INTEGER, metadata_json TEXT)`.
//! - `usage_ledger(...)` (created so the v15 shape is complete).
//!
//! The session `id` follows goose's `YYYYMMDD_N` convention.
//!
//! # `content_json` block shapes (serde-tagged `MessageContent`,
//! `#[serde(tag = "type", rename_all = "camelCase")]`)
//!
//! - text:         `{"type":"text","text":"..."}`
//! - toolRequest:  `{"type":"toolRequest","id":"call_1",
//!                    "toolCall":{"status":"success",
//!                                "value":{"name":"developer__shell",
//!                                         "arguments":{...}}}}`
//! - toolResponse: `{"type":"toolResponse","id":"call_1",
//!                    "toolResult":{"status":"success",
//!                                  "value":{"content":[{"type":"text",
//!                                           "text":"..."}],"isError":false}}}`
//!
//! This is exactly the shape the Goose read watcher
//! ([`crate::session_watchers::GooseSessionWatcher`]) round-trips back to
//! observed events, and that a real goose binary deserializes on resume.
//!
//! # References
//!
//! - Goose project: https://github.com/block/goose

use crate::session_writer_registry::{DanglingCallHandling, WriterLoss};
use ah_core::agent_paths::goose_sessions_dir;
use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventKind, ObservedEventTimeline, Result as AhResult,
    SessionFileContent, SessionFileIdentity, SessionMetadata,
};
use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Contents read back from a goose `sessions.db`: `(session_id, working_dir,
/// rows)` where each row is `(role, content_json, created_at)`.
type GooseDbContents = (String, String, Vec<(String, String, i64)>);

/// MIME type for the SQLite session database.
const SQLITE_MIME_TYPE: &str = "application/x-sqlite3";

/// File extension for the Goose native session store.
const FILE_EXTENSION: &str = "db";

/// Goose SQLite schema version this writer emits (matches
/// `CURRENT_SCHEMA_VERSION` in goose's `session_manager.rs`). Seeding this value
/// makes goose treat the database as fully migrated and skip its migration path.
pub const GOOSE_SCHEMA_VERSION: i32 = 15;

// ============================================================================
// Legacy JSONL data structures (still consumed by the read watcher)
// ============================================================================
//
// Current goose persists SQLite, but the read watcher retains a JSONL parsing
// path for older per-session `*.jsonl` fixtures and its own unit tests. Those
// types live here (and are re-exported by `crate::goose`) so the watcher keeps
// compiling. The SQLite writer below builds JSON directly and does NOT use them.

/// Goose (legacy JSONL) session header.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GooseHeader {
    /// Working directory at session start
    pub working_dir: String,
    /// Human-readable session description
    pub description: String,
    /// Number of messages in the session
    pub message_count: usize,
    /// Total tokens used in the session
    pub total_tokens: u64,
    /// Model identifier
    pub model: String,
    /// Provider identifier
    pub provider: String,
    /// Unique session identifier
    pub session_id: String,
    /// Unix timestamp as float (seconds since epoch with fractional part)
    pub created: f64,
}

/// Goose (legacy JSONL) message entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GooseMessage {
    /// Message role: "user" or "assistant"
    pub role: String,
    /// Content blocks (text, toolRequest, toolResponse)
    pub content: Vec<GooseContentBlock>,
    /// Unix timestamp as float (seconds since epoch with fractional part)
    pub created: f64,
}

impl GooseMessage {
    /// Create a new user message with text content.
    pub fn user_text(text: String, timestamp: DateTime<Utc>) -> Self {
        Self {
            role: "user".to_string(),
            content: vec![GooseContentBlock::Text { text }],
            created: datetime_to_float(timestamp),
        }
    }

    /// Create a new assistant message with text content.
    pub fn assistant_text(text: String, timestamp: DateTime<Utc>) -> Self {
        Self {
            role: "assistant".to_string(),
            content: vec![GooseContentBlock::Text { text }],
            created: datetime_to_float(timestamp),
        }
    }

    /// Create an assistant message with a tool request.
    pub fn tool_request(
        id: String,
        tool_name: String,
        arguments: serde_json::Value,
        timestamp: DateTime<Utc>,
    ) -> Self {
        Self {
            role: "assistant".to_string(),
            content: vec![GooseContentBlock::ToolRequest {
                id,
                tool_name,
                arguments,
            }],
            created: datetime_to_float(timestamp),
        }
    }

    /// Create an assistant message with a tool response.
    pub fn tool_response(
        id: String,
        tool_name: String,
        content: String,
        timestamp: DateTime<Utc>,
    ) -> Self {
        Self {
            role: "assistant".to_string(),
            content: vec![GooseContentBlock::ToolResponse {
                id,
                tool_name,
                content,
            }],
            created: datetime_to_float(timestamp),
        }
    }
}

/// Content block within a Goose (legacy JSONL) message.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum GooseContentBlock {
    /// Plain text content
    Text {
        /// The text content
        text: String,
    },
    /// Tool invocation request
    ToolRequest {
        /// Unique identifier for this tool request
        id: String,
        /// Name of the tool to execute (e.g., "developer__shell")
        tool_name: String,
        /// Tool arguments as JSON
        arguments: serde_json::Value,
    },
    /// Tool execution response
    ToolResponse {
        /// ID of the corresponding tool request
        id: String,
        /// Name of the tool that was executed
        tool_name: String,
        /// Tool execution result content
        content: String,
    },
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Convert a DateTime<Utc> to a Unix timestamp float (legacy JSONL helper).
fn datetime_to_float(dt: DateTime<Utc>) -> f64 {
    dt.timestamp() as f64 + (dt.timestamp_subsec_nanos() as f64 / 1_000_000_000.0)
}

/// Map Agent Harbor tool names to Goose tool names.
///
/// Goose developer tools are prefixed with `developer__`.
pub fn map_tool_name_to_goose(tool_name: &str) -> String {
    match tool_name {
        "Bash" | "bash" | "runCmd" => "developer__shell".to_string(),
        "Read" | "read" | "readFile" | "Write" | "write" | "writeFile" | "Edit" | "edit"
        | "editFile" | "Grep" | "grep" | "Glob" | "glob" | "listDir" => {
            "developer__text_editor".to_string()
        }
        other => format!("developer__{}", other.to_lowercase()),
    }
}

/// Generate a unique tool call ID in the Goose format (`call_<hex>`), matching
/// the id shape goose's own providers emit.
fn generate_tool_call_id() -> String {
    let uuid = Uuid::new_v4();
    let hex = uuid.as_simple().to_string();
    format!("call_{}", &hex[..12])
}

/// Format a goose session id for the given day and per-day counter
/// (`YYYYMMDD_N`), matching goose's `create_session` id generator.
pub fn goose_session_id(day: DateTime<Utc>, n: u32) -> String {
    format!("{}_{}", day.format("%Y%m%d"), n)
}

/// The home goose's session store is derived from.
///
/// Goes through [`ah_core::resolve_effective_user_home`], which is `_AH_TEST_HOME`
/// → (Windows) `HOME`, `USERPROFILE` → `dirs::home_dir()`. That is the same
/// `HOME`-first precedence this function used to hand-roll, minus two defects:
/// `dirs::home_dir()` does NOT read `USERPROFILE` on Windows (it is
/// `SHGetKnownFolderPath(FOLDERID_Profile)`, a registry read), so the documented
/// Windows fallback never actually happened and the real profile was returned
/// instead; and the `/tmp` last resort is not a real path on Windows.
///
/// A `None` means no home resolved at all. `storage_pattern` cannot report that,
/// so it keeps a relative last resort — but one that stays inside the caller's
/// own directory rather than naming a fixed location on another volume.
fn dirs_home() -> PathBuf {
    ah_core::resolve_effective_user_home().unwrap_or_else(|| PathBuf::from("."))
}

// ============================================================================
// Internal SQLite message model
// ============================================================================

/// A message row destined for the `messages` table: a role, an ordered list of
/// serde-tagged `content_json` blocks, and a monotonically increasing
/// `created_timestamp` (seconds).
#[derive(Debug, Clone)]
struct GooseDbMessage {
    role: &'static str,
    blocks: Vec<serde_json::Value>,
    created_timestamp: i64,
}

/// Build a `text` content block.
fn text_block(text: &str) -> serde_json::Value {
    serde_json::json!({ "type": "text", "text": text })
}

/// Build a `toolRequest` content block in goose's `{status,value}` shape.
fn tool_request_block(
    id: &str,
    tool_name: &str,
    arguments: &serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "type": "toolRequest",
        "id": id,
        "toolCall": {
            "status": "success",
            "value": { "name": tool_name, "arguments": arguments },
        },
    })
}

/// Build a `toolResponse` content block in goose's `{status,value}` shape.
fn tool_response_block(id: &str, content: &str, is_error: bool) -> serde_json::Value {
    serde_json::json!({
        "type": "toolResponse",
        "id": id,
        "toolResult": {
            "status": "success",
            "value": {
                "content": [ text_block(content) ],
                "isError": is_error,
            },
        },
    })
}

// ============================================================================
// Goose Session Writer Implementation
// ============================================================================

/// Goose session writer that synthesizes a resumable `sessions.db` SQLite
/// database from an observed event timeline.
///
/// # Example
///
/// ```rust
/// use ah_agents::goose::GooseSessionWriter;
/// use ah_core::{AgentSessionWriter, AgentType};
///
/// let writer = GooseSessionWriter::new();
/// assert_eq!(writer.agent_type(), AgentType::Goose);
/// assert_eq!(writer.file_extension(), "db");
/// ```
#[derive(Debug, Clone, Default)]
pub struct GooseSessionWriter {}

impl GooseSessionWriter {
    /// What this writer loses of the history the model receives
    /// ([`crate::session_writer_registry::production_writer_fidelity`]): it skips thinking and
    /// the observed side effects that map to no message.
    pub const HISTORY_LOSSES: &'static [WriterLoss] = &[
        WriterLoss::Thinking,
        WriterLoss::FileModification,
        WriterLoss::TerminalCommand,
        WriterLoss::SubAgentBoundary,
        WriterLoss::LlmRequest,
        WriterLoss::DanglingToolCall,
    ];

    /// How this writer handles a dangling tool call (`ToolResult::no_result`):
    /// it drops it, as goose itself does (the registry's `DropDanglingCall`):
    /// before every provider request goose's `fix_tool_calling` removes each
    /// `toolRequest` no `toolResponse` answers
    /// (`third-party/goose/crates/goose-provider-types/src/conversation.rs`,
    /// "Removed orphaned tool request"). It never writes a result the tool
    /// did not produce.
    pub const DANGLING_TOOL_CALLS: DanglingCallHandling = DanglingCallHandling::Dropped;

    /// Create a new Goose session writer.
    pub fn new() -> Self {
        Self {}
    }

    /// The SQL that creates the full v15 schema and seeds `schema_version`.
    fn schema_sql() -> String {
        format!(
            r#"
            CREATE TABLE IF NOT EXISTS schema_version (
                version INTEGER PRIMARY KEY,
                applied_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
            );
            INSERT OR IGNORE INTO schema_version (version) VALUES ({schema_version});
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL DEFAULT '',
                description TEXT NOT NULL DEFAULT '',
                user_set_name BOOLEAN DEFAULT FALSE,
                session_type TEXT NOT NULL DEFAULT 'user',
                working_dir TEXT NOT NULL,
                created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                extension_data TEXT DEFAULT '{{}}',
                total_tokens INTEGER,
                input_tokens INTEGER,
                output_tokens INTEGER,
                cache_read_tokens INTEGER,
                cache_write_tokens INTEGER,
                accumulated_total_tokens INTEGER,
                accumulated_input_tokens INTEGER,
                accumulated_output_tokens INTEGER,
                accumulated_cache_read_tokens INTEGER,
                accumulated_cache_write_tokens INTEGER,
                accumulated_cost REAL,
                schedule_id TEXT,
                recipe_json TEXT,
                user_recipe_values_json TEXT,
                provider_name TEXT,
                model_config_json TEXT,
                goose_mode TEXT NOT NULL DEFAULT 'auto',
                archived_at TIMESTAMP,
                project_id TEXT,
                parent_session_id TEXT
            );
            CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                message_id TEXT,
                session_id TEXT NOT NULL REFERENCES sessions(id),
                role TEXT NOT NULL,
                content_json TEXT NOT NULL,
                created_timestamp INTEGER NOT NULL,
                timestamp TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                tokens INTEGER,
                metadata_json TEXT
            );
            CREATE TABLE IF NOT EXISTS usage_ledger (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                created_timestamp INTEGER NOT NULL,
                model TEXT,
                input_tokens INTEGER,
                output_tokens INTEGER,
                total_tokens INTEGER,
                cache_read_tokens INTEGER,
                cache_write_tokens INTEGER,
                cost REAL,
                cost_source TEXT,
                is_compaction INTEGER DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id);
            CREATE INDEX IF NOT EXISTS idx_messages_timestamp ON messages(timestamp);
            CREATE INDEX IF NOT EXISTS idx_messages_message_id ON messages(message_id);
            CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions(updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_sessions_type ON sessions(session_type);
            CREATE INDEX IF NOT EXISTS idx_sessions_parent ON sessions(parent_session_id);
            CREATE INDEX IF NOT EXISTS idx_usage_ledger_session ON usage_ledger(session_id);
            "#,
            schema_version = GOOSE_SCHEMA_VERSION,
        )
    }

    /// Resolve the goose session `id` to use for the `sessions` row.
    ///
    /// Prefers the caller-provided [`SessionMetadata::session_id`] when it is
    /// non-empty (the resume harness controls this so it can pass the same id to
    /// `goose run --resume --session-id <id>`). Otherwise derives a
    /// `YYYYMMDD_1` id from the session start time.
    fn resolve_session_id(session_metadata: &SessionMetadata) -> String {
        let candidate = session_metadata.session_id.trim();
        if candidate.is_empty() {
            goose_session_id(session_metadata.started_at, 1)
        } else {
            candidate.to_string()
        }
    }

    /// Convert observed events into ordered SQLite message rows.
    ///
    /// - `UserMessage`            -> `user` role message with a `text` block
    /// - `AgentMessage` (text)    -> `assistant` role message with a `text` block
    /// - `AgentMessage` (thinking)-> skipped (goose replays thinking separately;
    ///   the read watcher also skips it, keeping write->read identity)
    /// - `ToolExecution`          -> an `assistant` message carrying the
    ///   `toolRequest`, followed by a `user` message carrying the matching
    ///   `toolResponse` (goose's native request/response pairing); a dangling
    ///   call is dropped ([`Self::DANGLING_TOOL_CALLS`])
    fn events_to_messages(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        base_ts: i64,
    ) -> Vec<GooseDbMessage> {
        let mut messages: Vec<GooseDbMessage> = Vec::new();
        let mut next_ts = base_ts;

        for event in timeline.events.iter().take(up_to_event_index) {
            match &event.kind {
                ObservedEventKind::UserMessage { content } => {
                    messages.push(GooseDbMessage {
                        role: "user",
                        blocks: vec![text_block(content)],
                        created_timestamp: next_ts,
                    });
                    next_ts += 1;
                }
                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking,
                } => {
                    if *is_thinking {
                        continue;
                    }
                    messages.push(GooseDbMessage {
                        role: "assistant",
                        blocks: vec![text_block(content)],
                        created_timestamp: next_ts,
                    });
                    next_ts += 1;
                }
                ObservedEventKind::ToolExecution { result, .. } if result.is_no_result() => {
                    continue;
                }
                ObservedEventKind::ToolExecution {
                    tool_name,
                    args,
                    result,
                    ..
                } => {
                    let tool_id = generate_tool_call_id();
                    let goose_tool_name = map_tool_name_to_goose(tool_name);
                    messages.push(GooseDbMessage {
                        role: "assistant",
                        blocks: vec![tool_request_block(&tool_id, &goose_tool_name, args)],
                        created_timestamp: next_ts,
                    });
                    next_ts += 1;
                    messages.push(GooseDbMessage {
                        role: "user",
                        blocks: vec![tool_response_block(
                            &tool_id,
                            &result.content,
                            result.is_error,
                        )],
                        created_timestamp: next_ts,
                    });
                    next_ts += 1;
                }
                ObservedEventKind::FileModification { .. }
                | ObservedEventKind::TerminalCommand { .. }
                | ObservedEventKind::SessionInfo { .. }
                | ObservedEventKind::SubAgentStart { .. }
                | ObservedEventKind::SubAgentEnd { .. }
                | ObservedEventKind::LlmRequest { .. } => {
                    continue;
                }
            }
        }

        messages
    }

    /// Build a complete `sessions.db` SQLite database (as bytes) for one session
    /// with the given id, working dir, and ordered messages.
    fn build_database(
        session_id: &str,
        working_dir: &str,
        messages: &[GooseDbMessage],
    ) -> AhResult<Vec<u8>> {
        let temp_dir = tempfile::tempdir().map_err(|e| {
            ah_core::Error::generic(format!("Failed to create temp dir for goose db: {e}"))
        })?;
        let db_path = temp_dir.path().join("sessions.db");

        {
            let conn = Connection::open(&db_path).map_err(|e| {
                ah_core::Error::generic(format!("Failed to open goose sessions.db: {e}"))
            })?;
            conn.execute_batch(&Self::schema_sql()).map_err(|e| {
                ah_core::Error::generic(format!("Failed to create goose schema: {e}"))
            })?;
            // `user_set_name = 1` marks the session as user-named so goose's
            // `maybe_update_name` skips its auto-title `complete_fast` request on
            // resume (see goose `session_manager.rs::maybe_update_name`). Without
            // this, goose fires a title-generation request that would precede the
            // real agent request the resume assertion inspects.
            conn.execute(
                "INSERT INTO sessions (id, name, description, user_set_name, session_type, \
                 working_dir, extension_data, goose_mode) \
                 VALUES (?1, 'ah-resume', 'ah-resume', 1, 'user', ?2, '{}', 'auto')",
                params![session_id, working_dir],
            )
            .map_err(|e| {
                ah_core::Error::generic(format!("Failed to insert goose session row: {e}"))
            })?;

            for message in messages {
                let content_json = serde_json::to_string(&message.blocks).map_err(|e| {
                    ah_core::Error::generic(format!("Failed to serialize goose content_json: {e}"))
                })?;
                let message_id = format!("msg_{session_id}_{}", Uuid::new_v4());
                conn.execute(
                    "INSERT INTO messages (message_id, session_id, role, content_json, \
                     created_timestamp, metadata_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        message_id,
                        session_id,
                        message.role,
                        content_json,
                        message.created_timestamp,
                        "{\"agentVisible\":true,\"userVisible\":true}",
                    ],
                )
                .map_err(|e| {
                    ah_core::Error::generic(format!("Failed to insert goose message row: {e}"))
                })?;
            }
        }

        std::fs::read(&db_path).map_err(|e| {
            ah_core::Error::generic(format!("Failed to read synthesized goose sessions.db: {e}"))
        })
    }

    /// Read the session identifier, working directory, and ordered messages
    /// from a goose `sessions.db`.
    /// Used by [`Self::trim_session_file`] / [`Self::inject_message`] to rebuild
    /// a database from an existing one.
    fn read_database(db_bytes: &[u8]) -> AhResult<GooseDbContents> {
        let temp_dir = tempfile::tempdir().map_err(|e| {
            ah_core::Error::generic(format!("Failed to create temp dir for goose db read: {e}"))
        })?;
        let db_path = temp_dir.path().join("sessions.db");
        std::fs::write(&db_path, db_bytes).map_err(|e| {
            ah_core::Error::generic(format!("Failed to stage goose db for read: {e}"))
        })?;

        // The bytes are an agent's store (or a copy of one), a foreign file:
        // open the private staged copy with the untrusted-database hardening.
        // Only reads follow, so it is opened read-only, and `immutable` because
        // nothing else writes the staged copy (it has no `-wal` to honour).
        let conn =
            open_foreign_sqlite(&db_path, ForeignOpenOptions::new().immutable()).map_err(|e| {
                ah_core::Error::generic(format!("Failed to open goose sessions.db for read: {e}"))
            })?;

        let (session_id, working_dir): (String, String) = conn
            .query_row(
                "SELECT id, working_dir FROM sessions \
                 ORDER BY updated_at DESC, created_at DESC, id DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|e| ah_core::Error::generic(format!("No goose session row to read: {e}")))?;

        let mut stmt = conn
            .prepare(
                "SELECT role, content_json, created_timestamp FROM messages \
                 WHERE session_id = ?1 ORDER BY created_timestamp, id",
            )
            .map_err(|e| ah_core::Error::generic(format!("Failed to prepare goose read: {e}")))?;
        let rows = stmt
            .query_map([&session_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|e| ah_core::Error::generic(format!("Failed to query goose messages: {e}")))?;

        let mut messages = Vec::new();
        for row in rows {
            messages.push(
                row.map_err(|e| ah_core::Error::generic(format!("Failed to read goose row: {e}")))?,
            );
        }

        Ok((session_id, working_dir, messages))
    }
}

impl AgentSessionWriter for GooseSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::Goose
    }

    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> AhResult<SessionFileContent> {
        if up_to_event_index > timeline.len() {
            return Err(ah_core::Error::generic(format!(
                "Event index {} is out of bounds (timeline has {} events)",
                up_to_event_index,
                timeline.len()
            )));
        }

        let session_id = Self::resolve_session_id(session_metadata);
        let working_dir = session_metadata.cwd.to_string_lossy().to_string();
        let base_ts = session_metadata.started_at.timestamp().max(0);
        let messages = self.events_to_messages(timeline, up_to_event_index, base_ts);

        let bytes = Self::build_database(&session_id, &working_dir, &messages)?;
        // goose resumes by this ID (`--resume --session-id <id>`).
        Ok(
            SessionFileContent::with_auto_checksum(bytes, SQLITE_MIME_TYPE)
                .with_native_session_id(session_id),
        )
    }

    fn trim_session_file(
        &self,
        original_path: &Path,
        up_to_event_index: usize,
        _timeline: &ObservedEventTimeline,
    ) -> AhResult<SessionFileContent> {
        let db_bytes = std::fs::read(original_path).map_err(|e| {
            ah_core::Error::generic(format!(
                "Failed to read session file '{}': {}",
                original_path.display(),
                e
            ))
        })?;

        let (session_id, working_dir, rows) = Self::read_database(&db_bytes)?;

        let keep = std::cmp::min(up_to_event_index, rows.len());
        let mut trimmed = Vec::with_capacity(keep);
        for (role, content_json, created_timestamp) in rows.into_iter().take(keep) {
            let blocks: Vec<serde_json::Value> =
                serde_json::from_str(&content_json).map_err(|e| {
                    ah_core::Error::generic(format!("Failed to parse goose content_json: {e}"))
                })?;
            let role: &'static str = if role == "user" { "user" } else { "assistant" };
            trimmed.push(GooseDbMessage {
                role,
                blocks,
                created_timestamp,
            });
        }

        let bytes = Self::build_database(&session_id, &working_dir, &trimmed)?;
        Ok(
            SessionFileContent::with_auto_checksum(bytes, SQLITE_MIME_TYPE)
                .with_native_session_id(session_id),
        )
    }

    fn inject_message(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
    ) -> AhResult<()> {
        Self::append_user_turn(session_content, message, None)
    }

    /// The injection rewrites the database, whose session row records the
    /// session ID and working directory: it records `session`'s, the fork the
    /// forker allocated, rather than the row's it read.
    fn inject_message_for(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
        session: SessionFileIdentity<'_>,
    ) -> AhResult<()> {
        Self::append_user_turn(session_content, message, Some(session))
    }

    fn file_extension(&self) -> &'static str {
        FILE_EXTENSION
    }

    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        // Goose stores its single SQLite session store in a PLATFORM-SPECIFIC
        // directory (`~/.local/share/goose/sessions` on unix,
        // `%APPDATA%\Block\goose\data\sessions` on Windows) — see
        // `ah_core::agent_paths` for goose's own `etcetera` resolution.
        goose_sessions_dir(&dirs_home())
    }
}

impl GooseSessionWriter {
    /// Rebuild the database in `session_content` with the user turn `message`
    /// appended. Its session row names `session` when it is given (a blank
    /// field of it falls back to the row read), else the session the row
    /// read names.
    fn append_user_turn(
        session_content: &mut SessionFileContent,
        message: &str,
        session: Option<SessionFileIdentity<'_>>,
    ) -> AhResult<()> {
        let (recorded_id, recorded_dir, rows) = Self::read_database(&session_content.bytes)?;
        let session_id = session
            .map(|session| session.session_id.trim())
            .filter(|id| !id.is_empty())
            .map_or(recorded_id, str::to_string);
        let working_dir = session
            .map(|session| session.cwd.to_string_lossy().into_owned())
            .filter(|dir| !dir.is_empty())
            .unwrap_or(recorded_dir);

        let mut messages = Vec::with_capacity(rows.len() + 1);
        let mut max_ts = 0i64;
        for (role, content_json, created_timestamp) in rows {
            max_ts = max_ts.max(created_timestamp);
            let blocks: Vec<serde_json::Value> =
                serde_json::from_str(&content_json).map_err(|e| {
                    ah_core::Error::generic(format!("Failed to parse goose content_json: {e}"))
                })?;
            let role: &'static str = if role == "user" { "user" } else { "assistant" };
            messages.push(GooseDbMessage {
                role,
                blocks,
                created_timestamp,
            });
        }

        messages.push(GooseDbMessage {
            role: "user",
            blocks: vec![text_block(message)],
            created_timestamp: max_ts + 1,
        });

        let bytes = Self::build_database(&session_id, &working_dir, &messages)?;
        session_content.bytes = bytes;
        session_content.checksum = SessionFileContent::compute_checksum(&session_content.bytes);
        session_content.native_session_id = Some(session_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::{ObservedEvent, ObservedEventKind, ToolResult as AhToolResult};
    use std::path::PathBuf;

    // ------------------------------------------------------------------ //
    // Helpers
    // ------------------------------------------------------------------ //

    fn create_test_timeline() -> ObservedEventTimeline {
        let metadata = SessionMetadata::new(
            "20260101_1".to_string(),
            PathBuf::from("/home/user/project"),
        )
        .with_git_branch("main")
        .with_model("claude-3-5-sonnet-20241022")
        .with_provider("anthropic");

        let mut timeline = ObservedEventTimeline::new(AgentType::Goose, metadata);

        timeline.push_event(ObservedEvent::new(
            "event-000".to_string(),
            ObservedEventKind::UserMessage {
                content: "List files and read main".to_string(),
            },
            0,
        ));
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I'll help you with that task.".to_string(),
                is_thinking: false,
            },
            50,
        ));
        timeline.push_event(ObservedEvent::new(
            "event-002".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Bash".to_string(),
                args: serde_json::json!({ "command": "ls -la" }),
                result: AhToolResult::success("file1.txt\nfile2.txt"),
                duration_ms: 15,
            },
            100,
        ));
        timeline.push_event(ObservedEvent::new(
            "event-003".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Read".to_string(),
                args: serde_json::json!({ "file_path": "/home/user/project/src/main.rs" }),
                result: AhToolResult::success("fn main() {}"),
                duration_ms: 10,
            },
            200,
        ));
        timeline.push_event(ObservedEvent::new(
            "event-004".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I found the main function in your code.".to_string(),
                is_thinking: false,
            },
            300,
        ));

        timeline
    }

    /// Read back `(role, blocks)` for the single session in the SQLite bytes.
    fn read_back(bytes: &[u8]) -> (String, Vec<(String, Vec<serde_json::Value>)>) {
        let (session_id, _working_dir, rows) =
            GooseSessionWriter::read_database(bytes).expect("read back synthesized db");
        let messages = rows
            .into_iter()
            .map(|(role, content_json, _)| {
                let blocks: Vec<serde_json::Value> =
                    serde_json::from_str(&content_json).expect("parse content_json");
                (role, blocks)
            })
            .collect();
        (session_id, messages)
    }

    // ------------------------------------------------------------------ //
    // Tests
    // ------------------------------------------------------------------ //

    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_type() {
        assert_eq!(GooseSessionWriter::new().agent_type(), AgentType::Goose);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_file_extension_is_db() {
        assert_eq!(GooseSessionWriter::new().file_extension(), "db");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_default_and_clone() {
        let writer: GooseSessionWriter = Default::default();
        let clone = writer.clone();
        assert_eq!(writer.agent_type(), clone.agent_type());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_storage_pattern_points_at_goose_sessions() {
        let writer = GooseSessionWriter::new();
        let pattern = writer.storage_pattern(Path::new("/home/user/project"));
        let pattern_str = pattern.to_string_lossy().replace('\\', "/");
        // Platform-specific tail: goose uses the XDG layout on unix and
        // `%APPDATA%\Block\goose\data\sessions` on Windows.
        let expected_tail = if cfg!(windows) {
            "Block/goose/data/sessions"
        } else {
            ".local/share/goose/sessions"
        };
        assert!(
            pattern_str.ends_with(expected_tail),
            "unexpected storage pattern: {pattern_str} (expected tail {expected_tail})"
        );
    }

    /// Regression: the goose storage pattern must follow the home this process
    /// was told to use.
    ///
    /// `dirs_home()` documented a `HOME` → `USERPROFILE` → `/tmp` precedence, but
    /// the middle step did not exist: it delegated to `dirs::home_dir()`, which
    /// on Windows is `SHGetKnownFolderPath(FOLDERID_Profile)` and reads neither
    /// variable. With `HOME` unset — the normal state on a Windows host, which is
    /// the case the comment was written for — it returned the developer's real
    /// profile instead of the isolated one.
    ///
    /// The `assert_ne!` keeps the fixture honest: `_AH_TEST_HOME` and the ambient
    /// variables name different directories, so the old resolver could return
    /// only the decoy (unix) or the real profile (Windows).
    #[test]
    #[serial_test::serial(env)]
    fn storage_pattern_follows_the_effective_home() {
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        let decoy = tempfile::TempDir::new().expect("create decoy home");

        // Restored on drop: a HOME left pointing at a deleted temp directory
        // would be every later test's HOME in this process.
        let _home = crate::test_support::EnvVarGuard::set("HOME", decoy.path());
        let _userprofile = crate::test_support::EnvVarGuard::set("USERPROFILE", decoy.path());
        let test_home =
            crate::test_support::EnvVarGuard::set(ah_core::AH_TEST_HOME_ENV, isolated.path());

        let unredirected = dirs::home_dir();
        assert_ne!(
            unredirected.as_deref(),
            Some(isolated.path()),
            "fixture is meaningless: dirs::home_dir() already returns the \
             isolated home ({unredirected:?}), so this would pass on the old code"
        );

        let writer = GooseSessionWriter::new();
        let pattern = writer.storage_pattern(Path::new("/home/user/project"));

        drop(test_home);

        assert!(
            pattern.starts_with(isolated.path()),
            "goose sessions resolved to {} — outside the isolated home {}",
            pattern.display(),
            isolated.path().display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_generated_db_has_schema_version_15() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        assert_eq!(content.mime_type, SQLITE_MIME_TYPE);
        assert!(content.verify_checksum());

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("sessions.db");
        std::fs::write(&path, &content.bytes).unwrap();
        let conn = Connection::open(&path).unwrap();
        let version: i32 = conn
            .query_row("SELECT MAX(version) FROM schema_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 15);

        // The session id follows the caller-provided goose id.
        let session_id: String =
            conn.query_row("SELECT id FROM sessions", [], |r| r.get(0)).unwrap();
        assert_eq!(session_id, "20260101_1");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_session_id_derived_when_metadata_blank() {
        let metadata = SessionMetadata::new(String::new(), PathBuf::from("/ws"));
        let id = GooseSessionWriter::resolve_session_id(&metadata);
        // YYYYMMDD_1 shape.
        assert_eq!(id.len(), 10);
        assert!(id.ends_with("_1"));
        assert!(id[..8].chars().all(|c| c.is_ascii_digit()));
    }

    /// The synthesized `content_json` uses the exact serde-tagged shapes the
    /// read watcher/read side round-trips.
    #[test]
    #[serial_test::parallel(env)]
    fn test_content_json_block_shapes() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");

        let (_session_id, messages) = read_back(&content.bytes);

        // Expected order: user text, assistant text, assistant toolRequest,
        // user toolResponse, assistant toolRequest, user toolResponse,
        // assistant text.
        assert_eq!(messages.len(), 7, "messages: {messages:#?}");

        assert_eq!(messages[0].0, "user");
        assert_eq!(messages[0].1[0]["type"], "text");
        assert_eq!(messages[0].1[0]["text"], "List files and read main");

        assert_eq!(messages[1].0, "assistant");
        assert_eq!(messages[1].1[0]["type"], "text");

        // First tool request (Bash -> developer__shell).
        assert_eq!(messages[2].0, "assistant");
        let req = &messages[2].1[0];
        assert_eq!(req["type"], "toolRequest");
        assert_eq!(req["toolCall"]["status"], "success");
        assert_eq!(req["toolCall"]["value"]["name"], "developer__shell");
        assert_eq!(req["toolCall"]["value"]["arguments"]["command"], "ls -la");

        // Matching tool response carries the user role and success shape.
        assert_eq!(messages[3].0, "user");
        let resp = &messages[3].1[0];
        assert_eq!(resp["type"], "toolResponse");
        assert_eq!(resp["id"], req["id"]);
        assert_eq!(resp["toolResult"]["status"], "success");
        assert_eq!(resp["toolResult"]["value"]["isError"], false);
        assert_eq!(
            resp["toolResult"]["value"]["content"][0]["text"],
            "file1.txt\nfile2.txt"
        );

        // Read -> developer__text_editor.
        assert_eq!(
            messages[4].1[0]["toolCall"]["value"]["name"],
            "developer__text_editor"
        );
    }

    /// Write -> read via the production Goose read watcher yields the same
    /// observed events (write->read identity).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_write_read_round_trip_via_watcher() {
        use crate::session_watchers::{GooseSessionWatcher, SessionEntryType, SessionFileWatcher};
        use tokio::time::{Duration, timeout};

        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");

        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("sessions.db");
        std::fs::write(&db_path, &content.bytes).unwrap();

        let mut watcher = GooseSessionWatcher::new(db_path.clone());
        let mut rx = watcher.start(false).await.expect("start watcher");

        let mut entries = Vec::new();
        // Seven messages -> seven content blocks -> seven events.
        for _ in 0..7 {
            match timeout(Duration::from_secs(5), rx.recv()).await {
                Ok(Some(ev)) => entries.push(ev.entry_type),
                Ok(None) => break,
                Err(_) => break,
            }
        }
        watcher.stop().await.expect("stop watcher");

        assert_eq!(entries.len(), 7, "entries: {entries:#?}");

        assert!(
            matches!(&entries[0], SessionEntryType::UserMessage { content } if content == "List files and read main")
        );
        assert!(matches!(&entries[1], SessionEntryType::AgentMessage { .. }));
        assert!(matches!(
            &entries[2],
            SessionEntryType::ToolUse { tool_name, .. } if tool_name == "developer__shell"
        ));
        assert!(matches!(&entries[3], SessionEntryType::ToolResult { is_error, .. } if !*is_error));
        assert!(matches!(
            &entries[4],
            SessionEntryType::ToolUse { tool_name, .. } if tool_name == "developer__text_editor"
        ));
        assert!(matches!(&entries[5], SessionEntryType::ToolResult { .. }));
        assert!(matches!(&entries[6], SessionEntryType::AgentMessage { .. }));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_partial_and_empty() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();

        // Only the first event (user message) -> 1 message.
        let partial =
            writer.generate_session_file(&timeline, 1, &timeline.session).expect("partial");
        let (_, msgs) = read_back(&partial.bytes);
        assert_eq!(msgs.len(), 1);

        // Zero events -> valid db with a session row but no messages.
        let empty = writer.generate_session_file(&timeline, 0, &timeline.session).expect("empty");
        let (_, msgs) = read_back(&empty.bytes);
        assert_eq!(msgs.len(), 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_out_of_bounds() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();
        let err = writer.generate_session_file(&timeline, 100, &timeline.session).unwrap_err();
        assert!(err.to_string().contains("out of bounds"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_thinking_messages_skipped() {
        let metadata = SessionMetadata::new("20260101_1".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::Goose, metadata);
        timeline.push_event(ObservedEvent::new(
            "e0".to_string(),
            ObservedEventKind::AgentMessage {
                content: "let me think".to_string(),
                is_thinking: true,
            },
            0,
        ));
        timeline.push_event(ObservedEvent::new(
            "e1".to_string(),
            ObservedEventKind::AgentMessage {
                content: "here is my response".to_string(),
                is_thinking: false,
            },
            10,
        ));

        let writer = GooseSessionWriter::new();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let (_, msgs) = read_back(&content.bytes);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].1[0]["text"], "here is my response");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_error_tool_result_marks_is_error() {
        let metadata = SessionMetadata::new("20260101_1".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::Goose, metadata);
        timeline.push_event(ObservedEvent::new(
            "e0".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Bash".to_string(),
                args: serde_json::json!({ "command": "cat /nope" }),
                result: AhToolResult::error("No such file or directory"),
                duration_ms: 5,
            },
            0,
        ));

        let writer = GooseSessionWriter::new();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let (_, msgs) = read_back(&content.bytes);
        // toolRequest + toolResponse.
        assert_eq!(msgs.len(), 2);
        let resp = &msgs[1].1[0];
        assert_eq!(resp["toolResult"]["value"]["isError"], true);
        assert_eq!(
            resp["toolResult"]["value"]["content"][0]["text"],
            "No such file or directory"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_trim_session_file() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();
        let full = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate full");

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("sessions.db");
        std::fs::write(&path, &full.bytes).unwrap();

        let trimmed = writer.trim_session_file(&path, 3, &timeline).expect("trim");
        let (_, msgs) = read_back(&trimmed.bytes);
        assert_eq!(msgs.len(), 3);
        assert!(trimmed.verify_checksum());
    }

    /// The forker resumes a goose fork with `--resume --session-id <id>`, so
    /// the content reports the ID the `sessions` row is stored under —
    /// derived when the recorded one is blank — through generate, inject and
    /// trim.
    #[test]
    #[serial_test::parallel(env)]
    fn test_content_reports_the_stored_session_id() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();
        let mut content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        assert_eq!(content.native_session_id.as_deref(), Some("20260101_1"));
        writer.inject_message(&mut content, "continue").expect("inject");
        assert_eq!(content.native_session_id.as_deref(), Some("20260101_1"));

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("sessions.db");
        std::fs::write(&path, &content.bytes).unwrap();
        let trimmed = writer.trim_session_file(&path, 1, &timeline).expect("trim");
        assert_eq!(trimmed.native_session_id.as_deref(), Some("20260101_1"));

        let blank = SessionMetadata::new(String::new(), PathBuf::from("/ws"));
        let derived = writer
            .generate_session_file(&timeline, timeline.len(), &blank)
            .expect("generate under a derived ID");
        let (stored_id, _) = read_back(&derived.bytes);
        assert_eq!(
            derived.native_session_id.as_deref(),
            Some(stored_id.as_str())
        );
        assert!(stored_id.ends_with("_1"), "{stored_id}");
    }

    /// SDS2: trimming and injecting read a stored goose database, a foreign
    /// file, through the hardened open. A non-database file is refused in
    /// `quick_check`, where a plain open would fail later with "file is not a
    /// database". A store left in WAL mode by goose (its header says WAL; no
    /// `-wal` file travels with the bytes) still trims.
    #[test]
    #[serial_test::parallel(env)]
    fn test_trim_and_inject_read_the_stored_database_through_hardened_open() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();
        let temp = tempfile::tempdir().unwrap();

        let not_a_database = b"invented non-database bytes ".repeat(300);
        let path = temp.path().join("not-a-database.db");
        std::fs::write(&path, &not_a_database).unwrap();
        let error = writer
            .trim_session_file(&path, 1, &timeline)
            .expect_err("a non-database store must be refused");
        assert!(error.to_string().contains("quick_check"), "{error}");
        let mut content = SessionFileContent::with_auto_checksum(not_a_database, SQLITE_MIME_TYPE);
        let error = writer
            .inject_message(&mut content, "continue")
            .expect_err("a non-database store must be refused");
        assert!(error.to_string().contains("quick_check"), "{error}");

        let full = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate full");
        let wal = temp.path().join("wal.db");
        std::fs::write(&wal, &full.bytes).unwrap();
        {
            let conn = Connection::open(&wal).unwrap();
            let mode: String =
                conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0)).unwrap();
            assert_eq!(mode, "wal");
        }
        // https://www.sqlite.org/fileformat.html#file_format_version_numbers
        assert_eq!(
            std::fs::read(&wal).unwrap()[18..20],
            [2, 2],
            "the header says WAL mode"
        );
        let trimmed = writer.trim_session_file(&wal, 2, &timeline).expect("trim a WAL-mode store");
        let (_, msgs) = read_back(&trimmed.bytes);
        assert_eq!(msgs.len(), 2);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_trim_nonexistent_file() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();
        assert!(
            writer
                .trim_session_file(Path::new("/nonexistent/sessions.db"), 5, &timeline)
                .is_err()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_inject_message_appends_user_turn() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();
        let mut content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");

        let before = read_back(&content.bytes).1.len();
        let original_checksum = content.checksum.clone();

        writer
            .inject_message(&mut content, "Please continue with the analysis.")
            .expect("inject");

        assert_ne!(content.checksum, original_checksum);
        assert!(content.verify_checksum());

        let (_, msgs) = read_back(&content.bytes);
        assert_eq!(msgs.len(), before + 1);
        let last = msgs.last().unwrap();
        assert_eq!(last.0, "user");
        assert_eq!(last.1[0]["text"], "Please continue with the analysis.");
    }

    // ------------------------------------------------------------------ //
    // Legacy JSONL data-structure tests (types still used by the read watcher)
    // ------------------------------------------------------------------ //

    #[test]
    #[serial_test::parallel(env)]
    fn test_tool_name_mapping() {
        assert_eq!(map_tool_name_to_goose("Bash"), "developer__shell");
        assert_eq!(map_tool_name_to_goose("runCmd"), "developer__shell");
        assert_eq!(map_tool_name_to_goose("Read"), "developer__text_editor");
        assert_eq!(
            map_tool_name_to_goose("writeFile"),
            "developer__text_editor"
        );
        assert_eq!(map_tool_name_to_goose("editFile"), "developer__text_editor");
        assert_eq!(
            map_tool_name_to_goose("CustomTool"),
            "developer__customtool"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_tool_call_id_format() {
        let id1 = generate_tool_call_id();
        let id2 = generate_tool_call_id();
        assert!(id1.starts_with("call_"));
        assert_ne!(id1, id2);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_session_id_format() {
        let day = chrono::DateTime::parse_from_rfc3339("2026-07-18T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(goose_session_id(day, 1), "20260718_1");
        assert_eq!(goose_session_id(day, 7), "20260718_7");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_datetime_to_float() {
        let ts = datetime_to_float(chrono::Utc::now());
        assert!(ts > 1_700_000_000.0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_message_constructors() {
        let ts = chrono::Utc::now();
        assert_eq!(GooseMessage::user_text("hi".into(), ts).role, "user");
        assert_eq!(
            GooseMessage::assistant_text("yo".into(), ts).role,
            "assistant"
        );
        let req = GooseMessage::tool_request(
            "id".into(),
            "developer__shell".into(),
            serde_json::json!({}),
            ts,
        );
        assert!(matches!(
            req.content[0],
            GooseContentBlock::ToolRequest { .. }
        ));
        let resp =
            GooseMessage::tool_response("id".into(), "developer__shell".into(), "out".into(), ts);
        assert!(matches!(
            resp.content[0],
            GooseContentBlock::ToolResponse { .. }
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_content_block_serialization() {
        let block = GooseContentBlock::Text { text: "hi".into() };
        let json = serde_json::to_string(&block).unwrap();
        assert!(json.contains("\"type\":\"text\""));
        let round: GooseContentBlock = serde_json::from_str(&json).unwrap();
        assert_eq!(block, round);

        let req = GooseContentBlock::ToolRequest {
            id: "tc".into(),
            tool_name: "developer__shell".into(),
            arguments: serde_json::json!({"command": "ls"}),
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains("\"type\":\"toolRequest\""));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_header_serialization() {
        let header = GooseHeader {
            working_dir: "/ws".into(),
            description: "d".into(),
            message_count: 1,
            total_tokens: 2,
            model: "m".into(),
            provider: "p".into(),
            session_id: "s".into(),
            created: 1.0,
        };
        let json = serde_json::to_string(&header).unwrap();
        let round: GooseHeader = serde_json::from_str(&json).unwrap();
        assert_eq!(header, round);
    }

    /// The injection rewrites the database, whose session row a turn injected
    /// for a session (`inject_message_for`) makes name that session and its
    /// working directory; goose resumes by the ID it reports.
    #[test]
    #[serial_test::parallel(env)]
    fn an_injected_turn_names_the_session_it_is_injected_for() {
        let writer = GooseSessionWriter::new();
        let timeline = create_test_timeline();
        let session = SessionFileIdentity::new("20261210_1234567890", Path::new("/srv/fork"));
        let mut content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let (_, _, before) = GooseSessionWriter::read_database(&content.bytes).expect("read");

        writer
            .inject_message_for(&mut content, "Please continue.", session)
            .expect("inject");
        let (session_id, working_dir, rows) =
            GooseSessionWriter::read_database(&content.bytes).expect("read");
        assert_eq!(session_id, "20261210_1234567890");
        assert_eq!(working_dir, "/srv/fork");
        assert_eq!(rows.len(), before.len() + 1);
        assert_eq!(rows.last().expect("the turn").0, "user");
        assert_eq!(
            content.native_session_id.as_deref(),
            Some("20261210_1234567890")
        );
        assert!(content.verify_checksum());
    }
}
