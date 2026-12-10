// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenCode session writer implementation.
//!
//! This module provides [`OpenCodeSessionWriter`], which synthesizes an OpenCode
//! `opencode.db` SQLite database from an observed event timeline so a real
//! opencode binary can RESUME from it.
//!
//! # On-disk format (empirically determined, 2026-07)
//!
//! Every in-window opencode release (1.14.x .. 1.17.x) persists sessions into a
//! single SQLite database at:
//!
//! ```text
//! <XDG_DATA_HOME>/opencode/opencode.db   (default, every platform: ~/.local/share/opencode/opencode.db)
//! ```
//!
//! The pre-1.2 multi-file JSON layout (`storage/{session,message,part}/*.json`)
//! is NOT used by any in-window release — opencode migrates it into `opencode.db`
//! on first launch ("Performing one time database migration"). The read watcher
//! ([`crate::session_watchers::OpenCodeSessionWatcher`]) still understands both,
//! but the writer only targets the SQLite format the installed range resumes
//! from.
//!
//! ## Schema tables that matter for resume
//!
//! - `project(id, worktree, …)` — one row, `id = "global"`.
//! - `session(id, project_id, slug, directory, title, version, time_created,
//!   time_updated, …)`.
//! - `message(id, session_id, time_created, time_updated, data)` — `data` is a
//!   JSON `MessageV2.Info` (role + timing; the id/sessionID live in columns).
//! - `part(id, message_id, session_id, time_created, time_updated, data)` —
//!   `data` is a JSON `MessageV2.Part` (text / tool; ids live in columns).
//!
//! ## `data` JSON shapes (captured from a real opencode session)
//!
//! - user message:  `{"role":"user","time":{"created":<ms>}, …}`
//! - assistant msg:  `{"role":"assistant","parentID":"<user msg id>", …,
//!                     "time":{"created":<ms>,"completed":<ms>}}`
//! - text part:      `{"type":"text","text":"…"}`
//! - tool part:      `{"type":"tool","tool":"bash","callID":"…",
//!                     "state":{"status":"completed","input":{…},
//!                              "output":"…","time":{"start":…,"end":…}}}`
//! - failed tool:    `{"type":"tool",…,"state":{"status":"error","input":{…},
//!                     "error":"…","time":{…}}}` (no `output`; `ToolStateError`)
//!
//! # Version-exact schema via template
//!
//! The migration bookkeeping and auxiliary tables DIFFER across the range
//! (1.14.x records applied migrations in `__drizzle_migrations`; 1.17.x uses a
//! `migration` table plus new `session_input` / `session_context_epoch` /
//! `project_directory` tables). Hand-maintaining every generation's DDL would be
//! brittle, so the resume harness supplies a *schema template*: a real,
//! freshly-migrated (but empty) `opencode.db` produced by the exact opencode
//! binary under test. [`OpenCodeSessionWriter::with_schema_template`] copies that
//! template, cascade-deletes any stale session rows, and re-inserts the
//! synthesized `session` / `message` / `part` rows — so the migration
//! bookkeeping and every runtime table are always correct for the installed
//! version.
//!
//! When no template is supplied ([`OpenCodeSessionWriter::new`]), the writer
//! falls back to a minimal `session`/`message`/`part` schema. That is sufficient
//! for the read watcher round-trip and for production session forking, but a real
//! opencode binary resumes only from a template-backed database.
//!
//! # References
//!
//! - OpenCode project: https://github.com/sst/opencode

use crate::session_writer_registry::{DanglingCallHandling, WriterLoss};
use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventKind, ObservedEventTimeline, Result as AhResult,
    SessionFileContent, SessionFileIdentity, SessionMetadata,
};
use ah_foreign_sqlite::{
    ForeignOpenOptions, ForeignWriteOptions, open_foreign_sqlite, open_foreign_sqlite_read_write,
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

use super::identifier::{self, IdOrder};

/// MIME type for the SQLite session database.
const SQLITE_MIME_TYPE: &str = "application/x-sqlite3";

/// File extension for the OpenCode native session store.
const FILE_EXTENSION: &str = "db";

/// Default provider embedded when the session metadata does not carry one.
///
/// Only a FALLBACK. A resuming opencode binary resolves the model of a session
/// it is continuing from the `providerID`/`modelID` recorded on that session's
/// own messages — its `--model` / `-m` flag does NOT override them (verified
/// against opencode 1.14.51 … 1.17.18). Writing a provider the caller never
/// asked for therefore makes the resumed session unusable: opencode raises
/// `ProviderModelNotFoundError` and exits(1) before issuing a single request.
/// Always propagate [`SessionMetadata::provider`] when the caller supplied one.
const DEFAULT_PROVIDER: &str = "openai";

/// Default model embedded when the session metadata does not carry one.
/// Same caveat as [`DEFAULT_PROVIDER`]: a fallback, never an override.
#[cfg(test)]
const DEFAULT_MODEL: &str = ah_domain_types::model_defaults::OPENAI;

// ============================================================================
// Legacy (pre-1.1.x) JSON structures — retained ONLY for the read watcher and
// its backwards-compatibility unit tests. The SQLite writer below does not use
// them.
// ============================================================================

/// Legacy OpenCode session (pre-1.1.x single-JSON format).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeSession {
    /// Unique session identifier.
    pub session_id: String,
    /// Session creation timestamp (ISO 8601).
    pub created_at: String,
    /// Last update timestamp (ISO 8601).
    pub updated_at: String,
    /// Model identifier.
    pub model: String,
    /// Array of messages in the session.
    pub messages: Vec<OpenCodeMessage>,
    /// Session metadata.
    pub metadata: OpenCodeMetadata,
}

/// Legacy OpenCode message (pre-1.1.x single-JSON format).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeMessage {
    /// Message role: "user", "assistant", or "tool".
    pub role: String,
    /// Message content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Timestamp of the message (ISO 8601).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    /// Tool calls requested by the assistant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<OpenCodeToolCall>>,
    /// ID of the tool call this message responds to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

/// Legacy OpenCode tool call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeToolCall {
    /// Unique identifier for this tool call.
    pub id: String,
    /// Type of call (always "function").
    #[serde(rename = "type")]
    pub call_type: String,
    /// Function details.
    pub function: OpenCodeFunction,
}

impl OpenCodeToolCall {
    /// Create a new legacy tool call.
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
    /// Function/tool name.
    pub name: String,
    /// JSON-encoded arguments string.
    pub arguments: String,
}

/// Legacy OpenCode metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeMetadata {
    /// Current working directory.
    pub cwd: String,
    /// Agent identifier.
    pub agent: String,
    /// Provider identifier.
    pub provider: String,
}

// ============================================================================
// Helpers
// ============================================================================

/// Get the user's home directory (falls back to /tmp).
fn dirs_home() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
}

/// An ascending opencode ID with `prefix` (`msg`/`prt`) for a row created at
/// `created_ms`. opencode reads parts back `ORDER BY part.id`, so the IDs
/// must sort in the order the rows were written (see [`identifier`]).
fn opencode_id(prefix: &str, created_ms: i64) -> String {
    identifier::new_id(prefix, IdOrder::Ascending, created_ms)
}

/// Generate a tool `callID` (`call_<hex>`), matching the id shape opencode's
/// providers emit.
fn generate_call_id() -> String {
    let hex = Uuid::new_v4().as_simple().to_string();
    format!("call_{}", &hex[..24])
}

/// Map an Agent Harbor tool name to the opencode native tool name.
///
/// opencode's built-in tools are lower-case (`bash`, `read`, `write`, `edit`,
/// `grep`, `glob`, `list`, …).
pub fn map_tool_name_to_opencode(tool_name: &str) -> String {
    match tool_name {
        "Bash" | "bash" | "runCmd" => "bash".to_string(),
        "Read" | "read" | "readFile" => "read".to_string(),
        "Write" | "write" | "writeFile" => "write".to_string(),
        "Edit" | "edit" | "editFile" => "edit".to_string(),
        "Grep" | "grep" => "grep".to_string(),
        "Glob" | "glob" => "glob".to_string(),
        "listDir" | "list" | "ls" => "list".to_string(),
        other => other.to_lowercase(),
    }
}

// ============================================================================
// Internal message/part model
// ============================================================================

/// One message destined for the `message` table plus its ordered `part` rows.
#[derive(Debug, Clone)]
struct OcMessage {
    /// "user" or "assistant".
    role: &'static str,
    /// Ordered `part.data` JSON blocks for this message.
    parts: Vec<serde_json::Value>,
}

/// Everything [`OpenCodeSessionWriter::read_database`] recovers from an
/// existing `opencode.db` so a rebuild can reproduce it faithfully.
#[derive(Debug, Clone)]
struct OcStoredSession {
    /// `session.id` of the most recently updated session row.
    session_id: String,
    /// `session.directory` (opencode's POSIX-slash worktree spelling).
    directory: String,
    /// `session.version` — the opencode release that wrote the store.
    version: String,
    /// Provider recorded on the session's messages. A rebuild MUST preserve it:
    /// a resuming opencode binary takes the session's model from these fields
    /// and `--model` does not override them (see [`DEFAULT_PROVIDER`]).
    provider: String,
    /// Model recorded on the session's messages. Same caveat as `provider`.
    model: String,
    /// The session's messages with their ordered parts.
    messages: Vec<OcMessage>,
}

/// Build a `text` part block.
fn text_part(text: &str) -> serde_json::Value {
    serde_json::json!({ "type": "text", "text": text })
}

/// Build a finished `tool` part block in opencode's shape: `completed` with
/// its `output`, or, for a failed call, `error` with the message in `error`
/// and no `output` (`ToolStateError` in opencode's `message-v2.ts`, which
/// opencode validates a stored part against). A dangling call
/// (`ToolResult::no_result`) is closed as opencode closes a call its turn
/// ended before: `error` with [`OpenCodeSessionWriter::ABORTED_TOOL_ERROR`]
/// and `metadata.interrupted`.
fn tool_part(
    call_id: &str,
    tool_name: &str,
    input: &serde_json::Value,
    result: &ah_core::ToolResult,
    start_ms: i64,
    end_ms: i64,
) -> serde_json::Value {
    let state = if result.is_no_result() {
        serde_json::json!({
            "status": "error",
            "input": input,
            "error": OpenCodeSessionWriter::ABORTED_TOOL_ERROR,
            "metadata": { "interrupted": true },
            "time": { "start": start_ms, "end": end_ms },
        })
    } else if result.is_error {
        let output = &result.content;
        serde_json::json!({
            "status": "error",
            "input": input,
            "error": output,
            "metadata": {},
            "time": { "start": start_ms, "end": end_ms },
        })
    } else {
        let output = &result.content;
        serde_json::json!({
            "status": "completed",
            "input": input,
            "output": output,
            "metadata": {},
            "title": "",
            "time": { "start": start_ms, "end": end_ms },
        })
    };
    serde_json::json!({
        "type": "tool",
        "tool": tool_name,
        "callID": call_id,
        "state": state,
    })
}

// ============================================================================
// OpenCode Session Writer Implementation
// ============================================================================

/// OpenCode session writer that synthesizes a resumable `opencode.db` SQLite
/// database from an observed event timeline.
///
/// # Example
///
/// ```rust
/// use ah_agents::opencode_session::OpenCodeSessionWriter;
/// use ah_core::{AgentSessionWriter, AgentType};
///
/// let writer = OpenCodeSessionWriter::new();
/// assert_eq!(writer.agent_type(), AgentType::OpenCode);
/// assert_eq!(writer.file_extension(), "db");
/// ```
#[derive(Debug, Clone, Default)]
pub struct OpenCodeSessionWriter {
    /// A real, freshly-migrated (empty) `opencode.db` produced by the exact
    /// opencode binary under test. When present, the writer clones it so the
    /// synthesized database carries the version-correct schema and migration
    /// bookkeeping; when absent, a minimal fallback schema is built.
    schema_template: Option<Vec<u8>>,
}

impl OpenCodeSessionWriter {
    /// What this writer loses of the history the model receives
    /// ([`crate::session_writer_registry::production_writer_fidelity`]): it skips thinking and
    /// the observed side effects that map to no part.
    pub const HISTORY_LOSSES: &'static [WriterLoss] = &[
        WriterLoss::Thinking,
        WriterLoss::FileModification,
        WriterLoss::TerminalCommand,
        WriterLoss::SubAgentBoundary,
        WriterLoss::LlmRequest,
    ];

    /// The error opencode itself records on a tool part its turn ended
    /// before: when a turn stops, `SessionProcessor.cleanup` sets every
    /// unfinished tool part to `{"status":"error","error":"Tool execution
    /// aborted","metadata":{"interrupted":true}}` (opencode 1.14.31, the
    /// bundled `SessionProcessor.cleanup`; the TypeScript source is not
    /// checked out). Its `toModelMessage` sends such a part as the call
    /// with an error result of this text.
    pub const ABORTED_TOOL_ERROR: &'static str = "Tool execution aborted";

    /// How this writer handles a dangling tool call (`ToolResult::no_result`):
    /// the registry declares that a dangling call corrupts an opencode session
    /// (`SessionCorrupts`: a call without a result reaches the provider
    /// unanswered, anomalyco/opencode#21326), so the writer never leaves one
    /// open and closes it as opencode itself closes an interrupted call
    /// ([`Self::ABORTED_TOOL_ERROR`]). It never writes a result the tool did
    /// not produce.
    pub const DANGLING_TOOL_CALLS: DanglingCallHandling =
        DanglingCallHandling::ClosedAsInterrupted {
            native_form: "a tool part in state `error` with \"Tool execution aborted\" and \
                      `metadata.interrupted` (opencode 1.14.31 SessionProcessor.cleanup)",
        };

    /// Create a new OpenCode session writer with the minimal fallback schema.
    pub fn new() -> Self {
        Self {
            schema_template: None,
        }
    }

    /// Create a writer that clones `template_db_bytes` (a real migrated-empty
    /// `opencode.db` from the exact installed opencode version) as the schema
    /// base. This is how the resume harness guarantees a version-exact,
    /// resumable database without hand-maintaining per-version DDL.
    pub fn with_schema_template(template_db_bytes: Vec<u8>) -> Self {
        Self {
            schema_template: Some(template_db_bytes),
        }
    }

    /// Rebuild the database in `session_content` with the user turn
    /// `message` appended. Its session names `session` when it is given,
    /// except a session ID opencode would refuse (one without the `ses`
    /// prefix, [`identifier::is_session_id`]) or a blank directory, for which
    /// the stored ones stay; else the stored session.
    fn append_user_turn(
        session_content: &mut SessionFileContent,
        message: &str,
        session: Option<SessionFileIdentity<'_>>,
    ) -> AhResult<()> {
        let mut stored = Self::read_database(&session_content.bytes)?;
        if let Some(session) = session {
            let session_id = session.session_id.trim();
            if identifier::is_session_id(session_id) {
                stored.session_id = session_id.to_string();
            }
            let directory = session.cwd.to_string_lossy();
            if !directory.is_empty() {
                stored.directory = directory.into_owned();
            }
        }
        stored.messages.push(OcMessage {
            role: "user",
            parts: vec![text_part(message)],
        });

        let writer = OpenCodeSessionWriter::with_schema_template(session_content.bytes.clone());
        let bytes = writer.build_database(
            &stored.session_id,
            &stored.directory,
            &stored.version,
            &stored.provider,
            &stored.model,
            0,
            &stored.messages,
        )?;
        session_content.bytes = bytes;
        session_content.checksum = SessionFileContent::compute_checksum(&session_content.bytes);
        session_content.native_session_id = Some(stored.session_id);
        Ok(())
    }

    /// Resolve the opencode session id: prefer a caller-provided
    /// [`SessionMetadata::session_id`] (the resume harness passes the same id to
    /// `opencode run --session <id>`), otherwise generate a `ses_…` id.
    ///
    /// opencode refuses a session ID without the `ses` prefix
    /// ([`identifier::is_session_id`]), so a caller ID that does not fit is
    /// replaced too, with a warning. Callers that must report the ID they
    /// wrote (`ah session-file convert`, `export`, `migrate`) resolve it
    /// first with [`crate::session_identity::resolve_identity`], whose OpenCode
    /// rule already hands over a fitting one.
    fn resolve_session_id(session_metadata: &SessionMetadata) -> String {
        let candidate = session_metadata.session_id.trim();
        if identifier::is_session_id(candidate) {
            return candidate.to_string();
        }
        let fresh = identifier::new_session_id();
        if !candidate.is_empty() {
            tracing::warn!(
                session_id = candidate,
                replacement = %fresh,
                "opencode session IDs start with `ses_`; writing the session under a fresh ID"
            );
        }
        fresh
    }

    /// Fold observed events into ordered opencode messages. Consecutive
    /// assistant text and tool executions are grouped into a single assistant
    /// message (opencode attaches tool parts to an assistant turn); each user
    /// message is standalone.
    fn events_to_messages(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        base_ms: i64,
    ) -> Vec<OcMessage> {
        let mut messages: Vec<OcMessage> = Vec::new();
        let mut tool_clock = base_ms;

        // Ensure the last message is an assistant message we can append to.
        fn ensure_assistant(messages: &mut Vec<OcMessage>) -> &mut OcMessage {
            if !matches!(messages.last(), Some(m) if m.role == "assistant") {
                messages.push(OcMessage {
                    role: "assistant",
                    parts: Vec::new(),
                });
            }
            messages.last_mut().expect("assistant message just ensured")
        }

        for event in timeline.events.iter().take(up_to_event_index) {
            match &event.kind {
                ObservedEventKind::UserMessage { content } => {
                    messages.push(OcMessage {
                        role: "user",
                        parts: vec![text_part(content)],
                    });
                }
                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking,
                } => {
                    if *is_thinking {
                        continue;
                    }
                    ensure_assistant(&mut messages).parts.push(text_part(content));
                }
                ObservedEventKind::ToolExecution {
                    tool_name,
                    args,
                    result,
                    duration_ms,
                } => {
                    let call_id = generate_call_id();
                    let oc_tool = map_tool_name_to_opencode(tool_name);
                    let start = tool_clock;
                    let end = tool_clock + (*duration_ms as i64).max(0);
                    tool_clock = end + 1;
                    ensure_assistant(&mut messages)
                        .parts
                        .push(tool_part(&call_id, &oc_tool, args, result, start, end));
                }
                ObservedEventKind::FileModification { .. }
                | ObservedEventKind::TerminalCommand { .. }
                | ObservedEventKind::SessionInfo { .. }
                | ObservedEventKind::SubAgentStart { .. }
                | ObservedEventKind::SubAgentEnd { .. }
                | ObservedEventKind::LlmRequest { .. } => continue,
            }
        }

        messages
    }

    /// Build `message.data` JSON for the given role.
    fn message_data(
        role: &str,
        parent_id: Option<&str>,
        directory: &str,
        provider: &str,
        model: &str,
        created_ms: i64,
    ) -> serde_json::Value {
        if role == "user" {
            serde_json::json!({
                "role": "user",
                "agent": "build",
                "model": { "providerID": provider, "modelID": model },
                "time": { "created": created_ms },
            })
        } else {
            serde_json::json!({
                "role": "assistant",
                "parentID": parent_id.unwrap_or_default(),
                "mode": "build",
                "agent": "build",
                "path": { "cwd": directory, "root": directory },
                "cost": 0,
                "tokens": {
                    "input": 0, "output": 0, "reasoning": 0,
                    "cache": { "read": 0, "write": 0 },
                },
                "modelID": model,
                "providerID": provider,
                "time": { "created": created_ms, "completed": created_ms },
                "finish": "stop",
            })
        }
    }

    /// Create the minimal fallback schema (`session`/`message`/`part`) that the
    /// read watcher round-trips. Used only when no schema template is supplied.
    fn create_minimal_schema(conn: &Connection) -> AhResult<()> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS project (
                id TEXT PRIMARY KEY,
                worktree TEXT NOT NULL,
                time_created INTEGER NOT NULL DEFAULT 0,
                time_updated INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS session (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL DEFAULT 'global',
                slug TEXT NOT NULL DEFAULT '',
                directory TEXT NOT NULL DEFAULT '',
                title TEXT NOT NULL DEFAULT '',
                version TEXT NOT NULL DEFAULT '',
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL DEFAULT 0,
                data TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS part (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL DEFAULT 0,
                data TEXT NOT NULL
            );
            "#,
        )
        .map_err(|e| ah_core::Error::generic(format!("Failed to create opencode schema: {e}")))
    }

    /// Populate `project`/`session`/`message`/`part` rows for the session.
    #[allow(clippy::too_many_arguments)]
    fn insert_session(
        conn: &Connection,
        session_id: &str,
        directory: &str,
        version: &str,
        provider: &str,
        model: &str,
        base_ms: i64,
        messages: &[OcMessage],
    ) -> AhResult<()> {
        let map_err =
            |ctx: &str, e: rusqlite::Error| ah_core::Error::generic(format!("{ctx}: {e}"));

        // opencode stores and internally compares the session's worktree with
        // POSIX-style forward slashes on EVERY platform (verified against a real
        // 1.17.x `opencode.db`: `session.directory` / `project.worktree` are
        // `C:/Users/…`). If these carry Windows backslashes, opencode cannot
        // match the resumed session to the current worktree and stalls before
        // the agent loop ever issues an LLM request — so `--resume` reconstructs
        // no history. Normalize the worktree path for the `session`/`project`
        // rows here (the `message.data` path fields keep the raw form, matching
        // opencode's own persisted shape). On unix a real cwd holds no
        // backslashes, so this is a byte-identical no-op there.
        let worktree = directory.replace('\\', "/");

        // Resolve the project row the session will reference (session.project_id
        // FK). A real template already carries opencode's own project row (with
        // all its version-specific NOT NULL columns populated); reuse its id and
        // realign the worktree to this session's directory. On the minimal
        // fallback schema no project exists yet, so create the `global` one.
        let project_id: String = match conn.query_row(
            "SELECT id FROM project ORDER BY time_created LIMIT 1",
            [],
            |row| row.get::<_, String>(0),
        ) {
            Ok(id) => id,
            Err(rusqlite::Error::QueryReturnedNoRows) => {
                conn.execute(
                    "INSERT INTO project (id, worktree, time_created, time_updated) \
                     VALUES ('global', ?1, ?2, ?2)",
                    params![worktree, base_ms],
                )
                .map_err(|e| map_err("insert opencode project row", e))?;
                "global".to_string()
            }
            Err(e) => return Err(map_err("read opencode project row", e)),
        };
        conn.execute(
            "UPDATE project SET worktree = ?1 WHERE id = ?2",
            params![worktree, project_id],
        )
        .map_err(|e| map_err("update opencode project worktree", e))?;

        conn.execute(
            "INSERT INTO session (id, project_id, slug, directory, title, version, \
             time_created, time_updated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![
                session_id,
                project_id,
                "ah-resume",
                worktree,
                "ah-resume",
                version,
                base_ms,
            ],
        )
        .map_err(|e| map_err("insert opencode session row", e))?;

        let mut clock = base_ms + 1;
        let mut last_user_id: Option<String> = None;

        for message in messages {
            let created = clock;
            let message_id = opencode_id("msg", created);
            clock += 1;

            let data = Self::message_data(
                message.role,
                last_user_id.as_deref(),
                directory,
                provider,
                model,
                created,
            );
            conn.execute(
                "INSERT INTO message (id, session_id, time_created, time_updated, data) \
                 VALUES (?1, ?2, ?3, ?3, ?4)",
                params![
                    message_id,
                    session_id,
                    created,
                    serde_json::to_string(&data).map_err(|e| ah_core::Error::generic(format!(
                        "serialize opencode message.data: {e}"
                    )))?,
                ],
            )
            .map_err(|e| map_err("insert opencode message row", e))?;

            if message.role == "user" {
                last_user_id = Some(message_id.clone());
            }

            for part in &message.parts {
                let created = clock;
                let part_id = opencode_id("prt", created);
                clock += 1;
                conn.execute(
                    "INSERT INTO part (id, message_id, session_id, time_created, \
                     time_updated, data) VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
                    params![
                        part_id,
                        message_id,
                        session_id,
                        created,
                        serde_json::to_string(part).map_err(|e| ah_core::Error::generic(
                            format!("serialize opencode part.data: {e}")
                        ))?,
                    ],
                )
                .map_err(|e| map_err("insert opencode part row", e))?;
            }
        }

        Ok(())
    }

    /// Build a complete `opencode.db` (bytes) for one session.
    #[allow(clippy::too_many_arguments)]
    fn build_database(
        &self,
        session_id: &str,
        directory: &str,
        version: &str,
        provider: &str,
        model: &str,
        base_ms: i64,
        messages: &[OcMessage],
    ) -> AhResult<Vec<u8>> {
        let temp_dir = tempfile::tempdir().map_err(|e| {
            ah_core::Error::generic(format!("Failed to create temp dir for opencode db: {e}"))
        })?;
        let db_path = temp_dir.path().join("opencode.db");

        let conn = if let Some(template) = &self.schema_template {
            std::fs::write(&db_path, template).map_err(|e| {
                ah_core::Error::generic(format!("Failed to stage opencode schema template: {e}"))
            })?;
            // The template is an opencode store (the agent's own, or a copy of
            // one), a foreign file, and the rows below are written into it:
            // open the staged copy read-write with the untrusted-database
            // hardening, so it passes `quick_check` before the first write and
            // its triggers cannot call a function that is not innocuous.
            open_foreign_sqlite_read_write(&db_path, ForeignWriteOptions::new())
                .map_err(|e| ah_core::Error::generic(format!("Failed to open opencode.db: {e}")))?
        } else {
            // A fresh database this function creates: not foreign.
            Connection::open(&db_path)
                .map_err(|e| ah_core::Error::generic(format!("Failed to open opencode.db: {e}")))?
        };

        {
            conn.pragma_update(None, "foreign_keys", true).map_err(|e| {
                ah_core::Error::generic(format!("Failed to enable opencode FKs: {e}"))
            })?;

            if self.schema_template.is_some() {
                // Clean any stale session rows so only the synthesized history
                // remains; the version-exact schema + migration bookkeeping from
                // the template are preserved. Delete children first (the minimal
                // fallback schema declares no cascade FKs), then the session row
                // (which cascade-clears the remaining session-scoped tables in a
                // real template).
                for table in ["part", "message", "session"] {
                    conn.execute(&format!("DELETE FROM {table}"), []).map_err(|e| {
                        ah_core::Error::generic(format!("Failed to clean opencode {table}: {e}"))
                    })?;
                }
            } else {
                Self::create_minimal_schema(&conn)?;
            }

            Self::insert_session(
                &conn, session_id, directory, version, provider, model, base_ms, messages,
            )?;
            // Collapse the WAL so the returned bytes are a single self-contained
            // file the harness can drop in place.
            let _ = conn.pragma_update(None, "wal_checkpoint", "TRUNCATE");
        }
        drop(conn);

        std::fs::read(&db_path).map_err(|e| {
            ah_core::Error::generic(format!("Failed to read synthesized opencode.db: {e}"))
        })
    }

    /// Read an [`OcStoredSession`] back out of an `opencode.db`. Used by
    /// [`Self::trim_session_file`] and [`Self::inject_message`] to rebuild from
    /// an existing database while preserving its (version-exact) schema.
    ///
    /// The provider/model pair is read back — rather than reset to
    /// [`DEFAULT_PROVIDER`]/[`DEFAULT_MODEL`] — because a resuming opencode
    /// binary takes the session's model from these very fields (see
    /// [`DEFAULT_PROVIDER`]). Rebuilding a trimmed or extended database under a
    /// different provider would silently retarget the session at a model its
    /// owner never selected, and typically at one no configured provider serves.
    fn read_database(db_bytes: &[u8]) -> AhResult<OcStoredSession> {
        let temp_dir = tempfile::tempdir().map_err(|e| {
            ah_core::Error::generic(format!("Failed to create temp dir for opencode read: {e}"))
        })?;
        let db_path = temp_dir.path().join("opencode.db");
        std::fs::write(&db_path, db_bytes).map_err(|e| {
            ah_core::Error::generic(format!("Failed to stage opencode db for read: {e}"))
        })?;

        // The bytes are an opencode store (or a copy of one), a foreign file:
        // open the private staged copy with the untrusted-database hardening.
        // Only reads follow, so it is opened read-only, and `immutable` because
        // nothing else writes the staged copy (it has no `-wal` to honour).
        let conn =
            open_foreign_sqlite(&db_path, ForeignOpenOptions::new().immutable()).map_err(|e| {
                ah_core::Error::generic(format!("Failed to open opencode.db for read: {e}"))
            })?;

        let (session_id, directory, version): (String, String, String) = conn
            .query_row(
                "SELECT id, directory, version FROM session \
                 ORDER BY time_updated DESC, time_created DESC, id DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|e| {
                ah_core::Error::generic(format!("No opencode session row to read: {e}"))
            })?;

        let mut msg_stmt = conn
            .prepare("SELECT id, data FROM message WHERE session_id = ?1 ORDER BY time_created, id")
            .map_err(|e| ah_core::Error::generic(format!("prepare opencode message read: {e}")))?;
        let msg_rows = msg_stmt
            .query_map([&session_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| ah_core::Error::generic(format!("query opencode messages: {e}")))?;

        let mut messages = Vec::new();
        // The provider/model the stored session actually runs on. Assistant rows
        // carry them at the top level, user rows under `model`; the first row
        // that names one wins, and the constants are only a last resort for a
        // database that records neither.
        let mut provider = DEFAULT_PROVIDER.to_string();
        let mut model = ah_domain_types::model_defaults::provider_model("openai");
        let mut model_seen = false;
        for row in msg_rows {
            let (message_id, data) =
                row.map_err(|e| ah_core::Error::generic(format!("read opencode message: {e}")))?;
            let role_json: serde_json::Value = serde_json::from_str(&data).map_err(|e| {
                ah_core::Error::generic(format!("parse opencode message.data: {e}"))
            })?;
            let role: &'static str = if role_json["role"].as_str() == Some("user") {
                "user"
            } else {
                "assistant"
            };
            if !model_seen {
                let (found_provider, found_model) = (
                    role_json["providerID"]
                        .as_str()
                        .or_else(|| role_json["model"]["providerID"].as_str()),
                    role_json["modelID"]
                        .as_str()
                        .or_else(|| role_json["model"]["modelID"].as_str()),
                );
                if let (Some(found_provider), Some(found_model)) = (found_provider, found_model) {
                    provider = found_provider.to_string();
                    model = found_model.to_string();
                    model_seen = true;
                }
            }

            let mut part_stmt = conn
                .prepare("SELECT data FROM part WHERE message_id = ?1 ORDER BY time_created, id")
                .map_err(|e| ah_core::Error::generic(format!("prepare opencode part read: {e}")))?;
            let part_rows = part_stmt
                .query_map([&message_id], |row| row.get::<_, String>(0))
                .map_err(|e| ah_core::Error::generic(format!("query opencode parts: {e}")))?;
            let mut parts = Vec::new();
            for p in part_rows {
                let data =
                    p.map_err(|e| ah_core::Error::generic(format!("read opencode part: {e}")))?;
                parts.push(serde_json::from_str(&data).map_err(|e| {
                    ah_core::Error::generic(format!("parse opencode part.data: {e}"))
                })?);
            }

            messages.push(OcMessage { role, parts });
        }

        Ok(OcStoredSession {
            session_id,
            directory,
            version,
            provider,
            model,
            messages,
        })
    }
}

impl AgentSessionWriter for OpenCodeSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::OpenCode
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
        let directory = session_metadata.cwd.to_string_lossy().to_string();
        // Propagate BOTH halves of the caller's model reference. Dropping the
        // provider (as this used to, hardcoding `openai`) makes the synthesized
        // session name a provider/model pair the caller never selected, and a
        // resuming opencode binary reads its model from exactly these fields —
        // see [`DEFAULT_PROVIDER`].
        let provider = session_metadata
            .provider
            .clone()
            .unwrap_or_else(|| DEFAULT_PROVIDER.to_string());
        let model = session_metadata
            .model
            .clone()
            .unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("openai"));
        let version = "0.0.0";
        let base_ms = session_metadata.started_at.timestamp_millis().max(0);
        let messages = self.events_to_messages(timeline, up_to_event_index, base_ms);

        let bytes = self.build_database(
            &session_id,
            &directory,
            version,
            &provider,
            &model,
            base_ms,
            &messages,
        )?;
        // opencode resumes by this ID (`--session <id>`), which may be a fresh
        // one rather than the caller's (see `resolve_session_id`).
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

        let stored = Self::read_database(&db_bytes)?;
        let keep = std::cmp::min(up_to_event_index, stored.messages.len());
        let trimmed = &stored.messages[..keep];

        // Reuse the original database as the schema template so trimming
        // preserves the version-exact schema, and its own provider/model so the
        // trimmed session still resumes against the model it was recorded on.
        let writer = OpenCodeSessionWriter::with_schema_template(db_bytes);
        let bytes = writer.build_database(
            &stored.session_id,
            &stored.directory,
            &stored.version,
            &stored.provider,
            &stored.model,
            0,
            trimmed,
        )?;
        Ok(
            SessionFileContent::with_auto_checksum(bytes, SQLITE_MIME_TYPE)
                .with_native_session_id(stored.session_id),
        )
    }

    fn inject_message(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
    ) -> AhResult<()> {
        Self::append_user_turn(session_content, message, None)
    }

    /// The injection rewrites the database, whose session records its ID and
    /// directory: it records `session`'s, the fork the forker allocated (the
    /// `ses_…` ID this writer stored the fork under), rather than the ones it
    /// read.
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
        // OpenCode stores its SQLite session store at
        // `<data dir>/opencode.db`, the data dir being `$XDG_DATA_HOME/opencode`
        // on every platform (default `~/.local/share/opencode`); see
        // `ah_core::agent_paths`.
        ah_core::agent_paths::opencode_data_dir_for_current_env(&dirs_home())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::{ObservedEvent, ObservedEventKind, ToolResult as AhToolResult};
    use std::path::PathBuf;

    fn create_test_timeline() -> ObservedEventTimeline {
        let metadata = SessionMetadata::new(
            "ses_test001".to_string(),
            PathBuf::from("/home/user/project"),
        )
        .with_git_branch("main")
        .with_model("gpt-4")
        .with_provider("openai");

        let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);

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
                args: serde_json::json!({ "filePath": "/home/user/project/src/main.rs" }),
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

    /// Read back `(session_id, Vec<(role, parts)>)` from the SQLite bytes.
    fn read_back(bytes: &[u8]) -> (String, Vec<(&'static str, Vec<serde_json::Value>)>) {
        let stored = OpenCodeSessionWriter::read_database(bytes).expect("read back synthesized db");
        let mapped = stored.messages.into_iter().map(|m| (m.role, m.parts)).collect();
        (stored.session_id, mapped)
    }

    /// Every `providerID`/`modelID` pair recorded on the messages of a
    /// synthesized database.
    fn message_model_refs(bytes: &[u8]) -> Vec<(String, String)> {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("opencode.db");
        std::fs::write(&path, bytes).expect("stage db");
        let conn = Connection::open(&path).expect("open db");
        let mut stmt = conn.prepare("SELECT data FROM message").expect("prepare");
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .expect("query")
            .map(|row| {
                let data: serde_json::Value =
                    serde_json::from_str(&row.expect("row")).expect("parse message.data");
                let provider = data["providerID"]
                    .as_str()
                    .or_else(|| data["model"]["providerID"].as_str())
                    .expect("message carries a providerID")
                    .to_string();
                let model = data["modelID"]
                    .as_str()
                    .or_else(|| data["model"]["modelID"].as_str())
                    .expect("message carries a modelID")
                    .to_string();
                (provider, model)
            })
            .collect::<Vec<_>>();
        rows
    }

    /// Regression: the caller's provider must reach the synthesized messages.
    ///
    /// This used to hardcode `openai`, so a session recorded on any other
    /// provider was written out claiming a provider its owner never selected.
    /// A resuming opencode binary reads the session's model from exactly these
    /// fields and does NOT let `--model` override them, so the mismatch aborts
    /// the resume with `ProviderModelNotFoundError` before the first request.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generated_db_carries_metadata_provider_and_model() {
        let metadata = SessionMetadata::new(
            "ses_provider01".to_string(),
            PathBuf::from("/home/user/project"),
        )
        .with_model("test-model")
        .with_provider("test-proxy");
        let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata.clone());
        timeline.push_event(ObservedEvent::new(
            "event-000".to_string(),
            ObservedEventKind::UserMessage {
                content: "hello".to_string(),
            },
            0,
        ));
        timeline.push_event(ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::AgentMessage {
                content: "hi".to_string(),
                is_thinking: false,
            },
            10,
        ));

        let writer = OpenCodeSessionWriter::new();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &metadata)
            .expect("generate session file");

        let refs = message_model_refs(&content.bytes);
        assert!(!refs.is_empty(), "expected synthesized messages");
        for (provider, model) in &refs {
            assert_eq!(
                (provider.as_str(), model.as_str()),
                ("test-proxy", "test-model"),
                "synthesized message must carry the metadata provider/model, not a hardcoded default"
            );
        }

        // A rebuild (trim / inject) must preserve that pair rather than reset it
        // to the fallback constants.
        let staging = tempfile::tempdir().expect("temp dir");
        let staged = staging.path().join("opencode.db");
        std::fs::write(&staged, &content.bytes).expect("stage db for trim");
        let trimmed = writer
            .trim_session_file(&staged, timeline.len(), &timeline)
            .expect("trim rebuild");
        for (provider, model) in message_model_refs(&trimmed.bytes) {
            assert_eq!(
                (provider.as_str(), model.as_str()),
                ("test-proxy", "test-model"),
                "rebuilding a database must preserve its provider/model"
            );
        }
    }

    /// Falls back to the documented defaults only when metadata carries none.
    #[test]
    #[serial_test::parallel(env)]
    fn test_generated_db_falls_back_to_default_provider_when_metadata_has_none() {
        let metadata = SessionMetadata::new(
            "ses_provider02".to_string(),
            PathBuf::from("/home/user/project"),
        );
        let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata.clone());
        timeline.push_event(ObservedEvent::new(
            "event-000".to_string(),
            ObservedEventKind::UserMessage {
                content: "hello".to_string(),
            },
            0,
        ));

        let content = OpenCodeSessionWriter::new()
            .generate_session_file(&timeline, timeline.len(), &metadata)
            .expect("generate session file");
        for (provider, model) in message_model_refs(&content.bytes) {
            assert_eq!(
                (provider.as_str(), model.as_str()),
                (DEFAULT_PROVIDER, DEFAULT_MODEL)
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_type() {
        assert_eq!(
            OpenCodeSessionWriter::new().agent_type(),
            AgentType::OpenCode
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_file_extension_is_db() {
        assert_eq!(OpenCodeSessionWriter::new().file_extension(), "db");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_default_and_clone() {
        let writer: OpenCodeSessionWriter = Default::default();
        let clone = writer.clone();
        assert_eq!(writer.agent_type(), clone.agent_type());
    }

    /// The writer targets the data directory OpenCode itself would use in
    /// this environment: `$XDG_DATA_HOME/opencode` when that is set (as on a
    /// Windows host that sets it to `%LOCALAPPDATA%`), else
    /// `~/.local/share/opencode`, on every platform.
    #[test]
    #[serial_test::parallel(env)]
    fn test_storage_pattern_points_at_opencode_db_dir() {
        let writer = OpenCodeSessionWriter::new();
        let pattern = writer.storage_pattern(Path::new("/home/user/project"));
        let pattern_str = pattern.to_string_lossy().replace('\\', "/");
        let expected_tail = match ah_core::agent_paths::rooted_env_dir(
            std::env::var_os("XDG_DATA_HOME").as_deref(),
        ) {
            Some(data_home) => format!(
                "{}/opencode",
                data_home.to_string_lossy().replace('\\', "/").trim_end_matches('/')
            ),
            None => ".local/share/opencode".to_string(),
        };
        assert!(
            pattern_str.ends_with(&expected_tail),
            "unexpected storage pattern: {pattern_str} (expected ...{expected_tail})"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_tool_name_mapping() {
        assert_eq!(map_tool_name_to_opencode("Bash"), "bash");
        assert_eq!(map_tool_name_to_opencode("runCmd"), "bash");
        assert_eq!(map_tool_name_to_opencode("Read"), "read");
        assert_eq!(map_tool_name_to_opencode("writeFile"), "write");
        assert_eq!(map_tool_name_to_opencode("editFile"), "edit");
        assert_eq!(map_tool_name_to_opencode("listDir"), "list");
        assert_eq!(map_tool_name_to_opencode("CustomTool"), "customtool");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_generated_db_message_and_part_shapes() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        assert_eq!(content.mime_type, SQLITE_MIME_TYPE);
        assert!(content.verify_checksum());

        let (session_id, messages) = read_back(&content.bytes);
        assert_eq!(session_id, "ses_test001");

        // user message + one assistant message grouping text+tool+tool+text.
        assert_eq!(messages.len(), 2, "messages: {messages:#?}");
        assert_eq!(messages[0].0, "user");
        assert_eq!(messages[0].1[0]["type"], "text");
        assert_eq!(messages[0].1[0]["text"], "List files and read main");

        assert_eq!(messages[1].0, "assistant");
        let parts = &messages[1].1;
        // text, tool(bash), tool(read), text
        assert_eq!(parts.len(), 4, "parts: {parts:#?}");
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[1]["type"], "tool");
        assert_eq!(parts[1]["tool"], "bash");
        assert_eq!(parts[1]["state"]["status"], "completed");
        assert_eq!(parts[1]["state"]["input"]["command"], "ls -la");
        assert_eq!(parts[1]["state"]["output"], "file1.txt\nfile2.txt");
        assert_eq!(parts[2]["tool"], "read");
        assert_eq!(parts[3]["type"], "text");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_error_tool_result_marks_error_state() {
        let metadata = SessionMetadata::new("ses_x".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);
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

        let writer = OpenCodeSessionWriter::new();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let (_, messages) = read_back(&content.bytes);
        assert_eq!(messages.len(), 1);
        let part = &messages[0].1[0];
        assert_eq!(part["type"], "tool");
        assert_eq!(part["state"]["status"], "error");
        // OpenCode's `ToolStateError` (`message-v2.ts`) keeps the failure
        // message in `error` and has no `output`; OpenCode validates a part
        // against that schema when it loads the session (FSA2 round C2).
        assert_eq!(part["state"]["error"], "No such file or directory");
        assert!(part["state"].get("output").is_none(), "{part:#}");
    }

    /// FSA2 round C2: a failed call written by this writer and read back by
    /// the production reader is a failed result with its message, paired
    /// with its call.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn c2_a_failed_call_round_trips_as_a_failed_result() {
        use crate::session_watchers::{OpenCodeSessionWatcher, SessionEntryType};

        let metadata = SessionMetadata::new("ses_x".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);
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
        let content = OpenCodeSessionWriter::new()
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let temp = tempfile::tempdir().expect("temp dir");
        let db_path = temp.path().join("opencode.db");
        std::fs::write(&db_path, &content.bytes).expect("write db");

        let mut watcher = OpenCodeSessionWatcher::new(db_path);
        let events = crate::session_watchers::read_complete_session_file(&mut watcher)
            .await
            .expect("read back");
        let entries: Vec<_> = events.into_iter().map(|event| event.entry_type).collect();

        // The watcher names the session first (its `SessionHeader`).
        assert!(
            matches!(
                entries.as_slice(),
                [
                    SessionEntryType::SessionHeader { session_id, .. },
                    SessionEntryType::ToolUse { tool_id: Some(call), .. },
                    SessionEntryType::ToolResult { tool_id, content, is_error: true },
                ] if session_id == "ses_x" && tool_id == call && content == "No such file or directory"
            ),
            "{entries:#?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_thinking_messages_skipped() {
        let metadata = SessionMetadata::new("ses_t".to_string(), PathBuf::from("/workspace"));
        let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);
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

        let writer = OpenCodeSessionWriter::new();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let (_, messages) = read_back(&content.bytes);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].0, "assistant");
        assert_eq!(messages[0].1.len(), 1);
        assert_eq!(messages[0].1[0]["text"], "here is my response");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_partial_and_empty() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();

        // Only the first event (user message) -> 1 message.
        let partial =
            writer.generate_session_file(&timeline, 1, &timeline.session).expect("partial");
        let (_, msgs) = read_back(&partial.bytes);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].0, "user");

        // Zero events -> valid db with a session row but no messages.
        let empty = writer.generate_session_file(&timeline, 0, &timeline.session).expect("empty");
        let (session_id, msgs) = read_back(&empty.bytes);
        assert_eq!(session_id, "ses_test001");
        assert_eq!(msgs.len(), 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_generate_out_of_bounds() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();
        let err = writer.generate_session_file(&timeline, 100, &timeline.session).unwrap_err();
        assert!(err.to_string().contains("out of bounds"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_session_id_generated_when_metadata_blank() {
        let metadata = SessionMetadata::new(String::new(), PathBuf::from("/ws"));
        let id = OpenCodeSessionWriter::resolve_session_id(&metadata);
        assert!(identifier::is_session_id(&id), "{id}");
    }

    /// opencode reads a message's parts back `ORDER BY part.id` (and messages
    /// by `time_created, id`), so every written ID must sort in the order the
    /// rows were written; random IDs shuffled text and tool parts.
    #[test]
    #[serial_test::parallel(env)]
    fn test_message_and_part_ids_sort_in_written_order() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("opencode.db");
        std::fs::write(&path, &content.bytes).expect("stage db");
        let conn = Connection::open(&path).expect("open db");
        for table in ["message", "part"] {
            let ids = |order: &str| -> Vec<String> {
                let mut stmt = conn
                    .prepare(&format!("SELECT id FROM {table} ORDER BY {order}"))
                    .expect("prepare");
                stmt.query_map([], |row| row.get::<_, String>(0))
                    .expect("query")
                    .map(|row| row.expect("row"))
                    .collect()
            };
            let by_write_order = ids("time_created");
            assert!(by_write_order.len() > 1, "{table}: {by_write_order:?}");
            assert_eq!(ids("id"), by_write_order, "{table} IDs out of write order");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_session_id_kept_when_valid_and_replaced_when_not_prefixed() {
        let kept = SessionMetadata::new("ses_test001".to_string(), PathBuf::from("/ws"));
        assert_eq!(
            OpenCodeSessionWriter::resolve_session_id(&kept),
            "ses_test001"
        );

        // opencode throws `ID <id> does not start with ses` for a UUID.
        let uuid = "0b6e8d8e-2a43-4b59-9d0c-5b6f5f0f2a11";
        let foreign = SessionMetadata::new(uuid.to_string(), PathBuf::from("/ws"));
        let id = OpenCodeSessionWriter::resolve_session_id(&foreign);
        assert_ne!(id, uuid);
        assert!(identifier::is_session_id(&id), "{id}");
    }

    /// The forker resumes an opencode fork with `--session <id>`, so the
    /// content reports the ID it is actually stored under — the fresh one
    /// when the recorded ID does not fit — through generate, inject and trim.
    #[test]
    #[serial_test::parallel(env)]
    fn test_content_reports_the_stored_session_id() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();
        let mut content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        assert_eq!(content.native_session_id.as_deref(), Some("ses_test001"));
        writer.inject_message(&mut content, "continue").expect("inject");
        assert_eq!(content.native_session_id.as_deref(), Some("ses_test001"));

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("opencode.db");
        std::fs::write(&path, &content.bytes).unwrap();
        let trimmed = writer.trim_session_file(&path, 1, &timeline).expect("trim");
        assert_eq!(trimmed.native_session_id.as_deref(), Some("ses_test001"));

        let foreign = SessionMetadata::new(
            "0b6e8d8e-2a43-4b59-9d0c-5b6f5f0f2a11".to_string(),
            PathBuf::from("/ws"),
        );
        let fresh = writer
            .generate_session_file(&timeline, timeline.len(), &foreign)
            .expect("generate under a fresh ID");
        let (stored_id, _) = read_back(&fresh.bytes);
        assert_eq!(fresh.native_session_id.as_deref(), Some(stored_id.as_str()));
        assert!(identifier::is_session_id(&stored_id), "{stored_id}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_trim_session_file() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();
        let full = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate full");

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("opencode.db");
        std::fs::write(&path, &full.bytes).unwrap();

        // Keep only the first message (the user turn).
        let trimmed = writer.trim_session_file(&path, 1, &timeline).expect("trim");
        let (_, msgs) = read_back(&trimmed.bytes);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].0, "user");
        assert!(trimmed.verify_checksum());
    }

    /// SDS2: trimming rebuilds from a stored opencode database, a foreign
    /// file, through the hardened opens. Reading it (`read_database`) refuses a
    /// non-database file in `quick_check`, where a plain open would fail later
    /// with "file is not a database". Writing into it as the schema template
    /// (`build_database`) refuses a planted trigger on `part` that calls
    /// `sqlcipher_export()`, which a plain open would fire (see
    /// [`crate::test_support::plant_unsafe_trigger`]). A store left in WAL mode
    /// by the agent (its header says WAL; no `-wal` file travels with the
    /// bytes) still trims.
    #[test]
    #[serial_test::parallel(env)]
    fn test_trim_uses_hardened_opens_for_the_stored_database() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();
        let full = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate full");
        let temp = tempfile::tempdir().unwrap();

        let not_a_database = temp.path().join("not-a-database.db");
        std::fs::write(&not_a_database, b"invented non-database bytes ".repeat(300)).unwrap();
        let error = writer
            .trim_session_file(&not_a_database, 1, &timeline)
            .expect_err("a non-database store must be refused");
        assert!(error.to_string().contains("quick_check"), "{error}");

        let planted = temp.path().join("planted.db");
        std::fs::write(&planted, &full.bytes).unwrap();
        crate::test_support::plant_unsafe_trigger(&planted, "part", "INSERT");
        let error = writer
            .trim_session_file(&planted, 1, &timeline)
            .expect_err("the planted trigger must be refused");
        assert!(
            error.to_string().contains("unsafe use of sqlcipher_export"),
            "{error}"
        );

        let wal = temp.path().join("wal.db");
        std::fs::write(&wal, &full.bytes).unwrap();
        {
            let conn = Connection::open(&wal).unwrap();
            let mode: String =
                conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0)).unwrap();
            assert_eq!(mode, "wal");
        }
        let wal_bytes = std::fs::read(&wal).unwrap();
        // https://www.sqlite.org/fileformat.html#file_format_version_numbers
        assert_eq!(wal_bytes[18..20], [2, 2], "the header says WAL mode");
        let trimmed = writer.trim_session_file(&wal, 1, &timeline).expect("trim a WAL-mode store");
        let (_, msgs) = read_back(&trimmed.bytes);
        assert_eq!(msgs.len(), 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_trim_nonexistent_file() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();
        assert!(
            writer
                .trim_session_file(Path::new("/nonexistent/opencode.db"), 5, &timeline)
                .is_err()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_inject_message_appends_user_turn() {
        let writer = OpenCodeSessionWriter::new();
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

    /// Write -> read via the production OpenCode read watcher (SQLite path)
    /// yields the observed events. A completed OpenCode tool row retains both
    /// its call input and result, so the watcher recovers `ToolUse` followed by
    /// `ToolResult`. A user turn + an assistant turn of text/tool/tool/text
    /// therefore replays as UserMessage, AgentMessage, two use/result pairs,
    /// and AgentMessage. Each result names its call by the call's own ID, so
    /// a conversion pairs them and keeps the output (FSA2 class 8).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_write_read_round_trip_via_watcher() {
        use crate::session_watchers::{
            OpenCodeSessionWatcher, SessionEntryType, SessionFileWatcher,
        };
        use tokio::time::{Duration, timeout};

        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();
        let content = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");

        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("opencode.db");
        std::fs::write(&db_path, &content.bytes).unwrap();

        let mut watcher = OpenCodeSessionWatcher::new(db_path.clone());
        let mut rx = watcher.start(false).await.expect("start watcher");

        // The watcher names the session first; then the seven entries.
        let header = timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("the session's header in time")
            .expect("the channel is open");
        assert!(
            matches!(&header.entry_type, SessionEntryType::SessionHeader { .. }),
            "{header:?}"
        );
        let mut entries = Vec::new();
        for _ in 0..7 {
            match timeout(Duration::from_secs(5), rx.recv()).await {
                Ok(Some(ev)) => entries.push(ev.entry_type),
                Ok(None) => break,
                Err(_) => break,
            }
        }
        watcher.stop().await.expect("stop watcher");

        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/opencode-session-writer");
        std::fs::create_dir_all(&log_dir).expect("create round-trip test log dir");
        let log_path = log_dir.join(format!("write-read-round-trip-{}.log", Uuid::new_v4()));
        std::fs::write(
            &log_path,
            format!("db_path={db_path:?}\nentries={entries:#?}\n"),
        )
        .expect("write round-trip test log");
        let failure_hint = format!("full log: {}", log_path.display());

        assert_eq!(entries.len(), 7, "{failure_hint}");
        assert!(
            matches!(&entries[0], SessionEntryType::UserMessage { content } if content == "List files and read main"),
            "{failure_hint}"
        );
        assert!(
            matches!(&entries[1], SessionEntryType::AgentMessage { .. }),
            "{failure_hint}"
        );
        let bash_call_id = match &entries[2] {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id: Some(tool_id),
                ..
            } if tool_name == "bash" => tool_id,
            other => panic!("expected bash ToolUse, got {other:?}; {failure_hint}"),
        };
        assert!(
            matches!(
                &entries[3],
                SessionEntryType::ToolResult { tool_id, is_error, .. }
                    if tool_id == bash_call_id && !*is_error
            ),
            "{failure_hint}"
        );
        let read_call_id = match &entries[4] {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id: Some(tool_id),
                ..
            } if tool_name == "read" => tool_id,
            other => panic!("expected read ToolUse, got {other:?}; {failure_hint}"),
        };
        assert!(
            matches!(
                &entries[5],
                SessionEntryType::ToolResult { tool_id, .. }
                    if tool_id == read_call_id
            ),
            "{failure_hint}"
        );
        assert!(
            matches!(&entries[6], SessionEntryType::AgentMessage { .. }),
            "{failure_hint}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_legacy_types_still_serialize() {
        // The read watcher and its fixtures still depend on these types.
        let call = OpenCodeToolCall::new("id".into(), "shell".into(), "{}".into());
        assert_eq!(call.call_type, "function");
        let json = serde_json::to_string(&call).unwrap();
        assert!(json.contains("\"type\":\"function\""));
    }

    /// The injection rewrites the database, whose session a turn injected for
    /// a session (`inject_message_for`) makes name that session's `ses_…` ID
    /// and directory. An ID opencode would refuse is not taken: the stored
    /// one stays.
    #[test]
    #[serial_test::parallel(env)]
    fn an_injected_turn_names_the_session_it_is_injected_for() {
        let writer = OpenCodeSessionWriter::new();
        let timeline = create_test_timeline();
        let generated = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let stored_id =
            OpenCodeSessionWriter::read_database(&generated.bytes).expect("read").session_id;
        let fork_id = identifier::new_session_id();
        assert_ne!(fork_id, stored_id);

        let mut content = generated.clone();
        writer
            .inject_message_for(
                &mut content,
                "Please continue.",
                SessionFileIdentity::new(&fork_id, Path::new("/srv/fork")),
            )
            .expect("inject");
        let stored = OpenCodeSessionWriter::read_database(&content.bytes).expect("read");
        assert_eq!(stored.session_id, fork_id);
        assert_eq!(stored.directory, "/srv/fork");
        assert_eq!(content.native_session_id.as_deref(), Some(fork_id.as_str()));
        assert!(content.verify_checksum());

        let mut content = generated;
        writer
            .inject_message_for(
                &mut content,
                "Please continue.",
                SessionFileIdentity::new("not-an-opencode-id", Path::new("/srv/fork")),
            )
            .expect("inject");
        let stored = OpenCodeSessionWriter::read_database(&content.bytes).expect("read");
        assert_eq!(stored.session_id, stored_id);
        assert_eq!(
            content.native_session_id.as_deref(),
            Some(stored_id.as_str())
        );
    }
}
