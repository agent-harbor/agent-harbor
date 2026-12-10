// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`ZcodeSessionWriter`]: a resumable ZCode session store from an observed
//! timeline, or a trimmed copy of a recorded one.
//!
//! # Rows written (ZCode 0.18.0, measured 2026-11-24)
//!
//! - `session(id = sess_<uuid>, project_id = proj_<slug of directory>, slug =
//!   id, directory, path = directory, title, version, time_created,
//!   time_updated, task_type = interactive, title_source = first_input,
//!   last_outcome = completed)`.
//! - One `message` per user prompt, `data = {role: "user", agent,
//!   modelSelection, semantics: {origin: real_user, kind: user_prompt, …}}`
//!   with one `text` part.
//! - One `message` per model step, `data = {role: "assistant", parentID,
//!   modelId, providerId, mode, path, finish, semantics: {origin:
//!   agent_runtime, kind: assistant_response, …}}` with parts `step-start`,
//!   its `text` parts, at most one `tool` part, and `step-finish` (`reason`
//!   `tool-calls` or `stop`).
//! - `message.sequence` / `part.sequence` give the order. ZCode's triggers fill
//!   them when an insert leaves them null; the writer sets them itself, so the
//!   minimal schema (which has no triggers) orders the same way.
//!
//! ZCode rebuilds the provider history from these rows on `--resume`
//! (`packages/core/src/agent/session-history-hydrator.ts`): each assistant
//! step becomes an assistant message whose `tool` parts are `tool_use`
//! blocks, and each tool part's `state` becomes the `tool_result` that follows
//! (`completed` → `output`; `error` → `error`, `is_error`). A part left
//! `pending` or `running` is closed with `[Tool execution was interrupted before
//! resume]` (`INTERRUPTED_TOOL_RESULT`); the writer writes that result itself
//! for a dangling call ([`ZcodeSessionWriter::DANGLING_TOOL_CALLS`]). The
//! model-only reminder messages ZCode adds to a live turn are not written: a
//! resumed turn adds its own.
//!
//! One step holds at most one tool call, and text after a tool result starts a
//! new step, so the model sees every result before the text that answers it.
//!
//! # Trimming
//!
//! [`AgentSessionWriter::trim_session_file`] works on a **copy** of the
//! recorded store, which keeps ZCode's own rows (runtime entries, prompt
//! snapshot, migrations) intact: it keeps the forked session alone, then deletes
//! the parts and messages past the fork point. The copy is taken with SQLite's
//! online backup API over a read-only connection, so a store ZCode is still
//! writing is copied as one state of it, `-wal` included
//! (`ZcodeSessionWriter::back_up_recorded_store`). Deleting a message cascades
//! to its parts (`on delete cascade`, measured with `foreign_keys = on`). A
//! resume of the same session id then continues from the cut (M4 measurement,
//! `docs/research/ZCode-Session-File-Format.md` § Trimming for forking).

use std::path::{Path, PathBuf};

use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventKind, ObservedEventTimeline, Result as AhResult,
    SessionFileContent, SessionMetadata,
};
use ah_foreign_sqlite::{
    ForeignOpenOptions, ForeignWriteOptions, open_foreign_sqlite, open_foreign_sqlite_read_write,
};
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::session_writer_registry::{DanglingCallHandling, WriterLoss};

/// MIME type of the session store.
const SQLITE_MIME_TYPE: &str = "application/x-sqlite3";

/// The store's extension (`db.sqlite`).
const FILE_EXTENSION: &str = "sqlite";

/// The provider a written session names when the metadata carries none: the
/// provider the adapter writes into `provider_config.json`
/// ([`crate::zcode::AH_PROVIDER_ID`]). ZCode resolves a resumed session's
/// model through its `modelSelection`, so a provider no configuration declares
/// would leave the fork without a model.
const DEFAULT_PROVIDER: &str = crate::zcode::AH_PROVIDER_ID;

/// ZCode's agent name on messages (`agent: "zcode-agent"`).
const AGENT_NAME: &str = "zcode-agent";

/// The permission mode recorded on assistant steps. Agent Harbor launches
/// ZCode in `yolo` (`--mode yolo`); a resumed session takes its mode from the
/// launch, not from these rows.
const STEP_MODE: &str = "yolo";

/// The reasoning level a synthesized session's model selection names. ZCode
/// restores a resumed session's model only from its `runtime/model_selection`
/// entry, and refuses one without a reasoning level
/// (`reasoning-level-missing`, `provider-registry-selection.ts`); a session
/// with no entry sends nothing ("Select a model before sending a message").
/// `max` is the level ZCode itself recorded for an Agent Harbor provider model
/// (measured 2026-11-24, 0.18.0). A trimmed fork keeps the recorded entry.
const REASONING_LEVEL: &str = "max";

/// The version recorded on a synthesized session when the metadata carries no
/// agent version.
const UNKNOWN_VERSION: &str = "0.0.0";

/// The result ZCode gives a tool call that never finished
/// (`INTERRUPTED_TOOL_RESULT` in `session-history-hydrator.ts`, 0.18.0).
pub const INTERRUPTED_TOOL_RESULT: &str = "[Tool execution was interrupted before resume]";

/// Map an Agent Harbor tool name to ZCode's. ZCode's first-party tools carry
/// Claude Code's names (`Bash`, `Read`, `Edit`, …; the declared list is
/// `llm_api_proxy::scenario::tool_profiles::ZCODE_TOOLS`).
pub fn map_tool_name_to_zcode(tool_name: &str) -> String {
    match tool_name {
        "bash" | "runCmd" | "run_shell_command" | "shell" => "Bash",
        "read" | "readFile" | "read_file" => "Read",
        "write" | "writeFile" | "write_file" => "Write",
        "edit" | "editFile" | "replace" => "Edit",
        "webfetch" | "web_fetch" => "WebFetch",
        "todowrite" | "todo_write" => "TodoWrite",
        "task" => "Agent",
        other => other,
    }
    .to_string()
}

/// Writes ZCode session stores.
#[derive(Debug, Clone, Default)]
pub struct ZcodeSessionWriter {
    /// An empty store migrated by the ZCode binary that will resume the
    /// session ([`super::schema_template_from_binary`]); `None` writes the
    /// minimal schema.
    schema_template: Option<Vec<u8>>,
}

/// A message to write, with its parts' `data`.
#[derive(Debug, Clone)]
struct ZMessage {
    role: Role,
    parts: Vec<Value>,
    /// The assistant step called a tool (its `finish` is `tool-calls`).
    called_tool: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    User,
    Assistant,
}

/// Where [`ZcodeSessionWriter::with_staged_store`] takes its store from.
enum StoreSource<'a> {
    Bytes(&'a [u8]),
    Recorded(&'a Path),
    Fresh,
}

/// What the rows of a session need besides its messages.
struct SessionRow<'a> {
    id: &'a str,
    directory: &'a str,
    title: &'a str,
    version: &'a str,
    provider: &'a str,
    model: &'a str,
    base_ms: i64,
}

fn generic(context: &str, error: impl std::fmt::Display) -> ah_core::Error {
    ah_core::Error::generic(format!("{context}: {error}"))
}

#[cfg(test)]
thread_local! {
    /// Test seam: a closure that the next copy of a recorded store on this
    /// thread runs once it holds its snapshot of the store, before it copies a
    /// page ([`ZcodeSessionWriter::back_up_recorded_store`]). There a running
    /// ZCode's write and checkpoint would fall between the two files of a copy
    /// taken file by file. A test runs that write there, deterministically,
    /// instead of racing a writer thread.
    static WHILE_STAGING: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

/// Run the closure a test left in [`WHILE_STAGING`], once.
#[cfg(test)]
fn while_staging() {
    if let Some(write) = WHILE_STAGING.with(std::cell::Cell::take) {
        write();
    }
}

/// Outside tests there is no seam.
#[cfg(not(test))]
fn while_staging() {}

/// Whether the `-wal` beside the store at `store` can hold a frame: it is
/// longer than a write-ahead log's 32-byte header
/// (<https://www.sqlite.org/fileformat.html#the_write_ahead_log>), or it is
/// not a plain file.
fn wal_holds_frames(store: &Path) -> bool {
    let mut wal = store.as_os_str().to_owned();
    wal.push("-wal");
    std::fs::symlink_metadata(PathBuf::from(wal))
        .is_ok_and(|meta| !meta.is_file() || meta.len() > 32)
}

/// The message of a failed backup step. SQLite leaves a step's error on
/// neither connection (`sqlite3_backup_finish` stores it on the destination,
/// <https://www.sqlite.org/c3ref/backup_finish.html>), so the message rusqlite
/// reads with it is the destination's previous one, often "not an error":
/// name the result code instead.
fn backup_step_error(error: rusqlite::Error) -> String {
    match error {
        rusqlite::Error::SqliteFailure(code, _) => code.to_string(),
        other => other.to_string(),
    }
}

/// `<prefix>_<base-36 milliseconds>_<uuid>`, ZCode's message and part id form
/// (`msg_mwv8exsk_4895f423-…`): ids sort by creation time.
fn zcode_row_id(prefix: &str, created_ms: i64) -> String {
    let mut value = created_ms.max(0) as u64;
    let mut digits = Vec::new();
    loop {
        digits.push(char::from_digit((value % 36) as u32, 36).unwrap_or('0'));
        value /= 36;
        if value == 0 {
            break;
        }
    }
    let base36: String = digits.into_iter().rev().collect();
    format!("{prefix}_{base36}_{}", Uuid::new_v4())
}

/// A tool call id in the provider's form, for a call the timeline names no id
/// for.
fn tool_call_id() -> String {
    format!("toolu_ah_{}", Uuid::new_v4().as_simple())
}

/// `proj_<slug>`, as ZCode derives a session's project from its directory
/// (`projectIdFromDirectory` in `core/src/runtime/helpers/project.ts`).
fn project_id(directory: &str) -> String {
    let lowered = directory.to_lowercase();
    let mut slug = String::with_capacity(lowered.len());
    let mut in_gap = false;
    for c in lowered.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-') {
            slug.push(c);
            in_gap = false;
        } else if !in_gap {
            slug.push('-');
            in_gap = true;
        }
    }
    let slug: String = slug.trim_matches('-').chars().take(80).collect();
    let slug = if slug.is_empty() {
        "default".to_string()
    } else {
        slug
    };
    format!("proj_{slug}")
}

/// ZCode's session title for a first input (`titleFromInput`).
fn title_from_input(input: &str) -> String {
    let compact = input.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() {
        return "Untitled session".to_string();
    }
    if compact.chars().count() <= 60 {
        return compact;
    }
    format!("{}...", compact.chars().take(57).collect::<String>())
}

/// A stored message, as [`ZcodeSessionWriter::cut_session`] needs it.
struct StoredMessage {
    id: String,
    is_assistant: bool,
    model_only: bool,
    time_created: i64,
    /// Each part's id and whether it stands for a timeline event.
    parts: Vec<(String, bool)>,
}

/// The `step-finish` part closing an assistant step.
fn step_finish(called_tool: bool) -> Value {
    json!({
        "type": "step-finish",
        "reason": if called_tool { "tool-calls" } else { "stop" },
        "cost": 0,
        "tokens": {"total": 0, "input": 0, "output": 0, "reasoning": 0,
                   "cache": {"read": 0, "write": 0}},
    })
}

fn visible_semantics(origin: &str, kind: &str) -> Value {
    json!({
        "origin": origin,
        "kind": kind,
        "uiVisibility": "visible",
        "providerVisibility": "visible",
        "transcriptVisibility": "visible",
    })
}

fn text_part(text: &str, time_ms: i64) -> Value {
    json!({"type": "text", "text": text, "time": {"start": time_ms, "end": time_ms}})
}

/// A finished `tool` part in ZCode's shape (`ToolState*` in
/// `contracts/src/interfaces/session-store.port.ts`).
fn tool_part(
    call_id: &str,
    tool: &str,
    input: &Value,
    result: &ah_core::ToolResult,
    start_ms: i64,
    end_ms: i64,
) -> Value {
    // ZCode's tool input is a JSON object; a non-object argument is wrapped
    // so the stored state stays valid.
    let input = if input.is_object() {
        input.clone()
    } else {
        json!({ "input": input })
    };
    let time = json!({"start": start_ms, "end": end_ms});
    let state = if result.is_no_result() {
        json!({
            "status": "error",
            "input": input,
            "error": INTERRUPTED_TOOL_RESULT,
            "metadata": {"interrupted": true},
            "time": time,
        })
    } else if result.is_error {
        json!({
            "status": "error",
            "input": input,
            "error": result.content,
            "metadata": {},
            "time": time,
        })
    } else {
        json!({
            "status": "completed",
            "input": input,
            "output": result.content,
            "title": tool,
            "metadata": {},
            "time": time,
        })
    };
    json!({"type": "tool", "callID": call_id, "tool": tool, "metadata": {}, "state": state})
}

impl ZcodeSessionWriter {
    /// What a written session loses of the history: thinking, and the
    /// observed side effects that map to no part.
    pub const HISTORY_LOSSES: &'static [WriterLoss] = &[
        WriterLoss::Thinking,
        WriterLoss::FileModification,
        WriterLoss::TerminalCommand,
        WriterLoss::SubAgentBoundary,
        WriterLoss::LlmRequest,
    ];

    /// A dangling call is written as ZCode's own interrupted result.
    pub const DANGLING_TOOL_CALLS: DanglingCallHandling =
        DanglingCallHandling::ClosedAsInterrupted {
            native_form: "a tool part in state `error` with \"[Tool execution was interrupted before \
                      resume]\", the result ZCode's session-history-hydrator gives a part left \
                      pending or running (INTERRUPTED_TOOL_RESULT, ZCode 0.18.0)",
        };

    /// A writer with the minimal fallback schema (read by Agent Harbor, not
    /// opened by ZCode).
    pub fn new() -> Self {
        Self::default()
    }

    /// A writer that fills `template_db_bytes`, an empty store migrated by
    /// the ZCode binary that will resume the session.
    pub fn with_schema_template(template_db_bytes: Vec<u8>) -> Self {
        Self {
            schema_template: Some(template_db_bytes),
        }
    }

    /// The caller's id when it has ZCode's `sess_<uuid>` form, else a fresh
    /// one (ZCode resumes by this id).
    fn resolve_session_id(metadata: &SessionMetadata) -> String {
        let candidate = metadata.session_id.trim();
        let fits = candidate
            .strip_prefix("sess_")
            .is_some_and(|rest| Uuid::parse_str(rest).is_ok());
        if fits {
            return candidate.to_string();
        }
        let fresh = format!("sess_{}", Uuid::new_v4());
        if !candidate.is_empty() {
            tracing::warn!(
                session_id = candidate,
                replacement = %fresh,
                "ZCode session ids are sess_<uuid>; writing the session under a fresh id"
            );
        }
        fresh
    }

    /// Fold the timeline into ZCode messages (see the module documentation).
    fn events_to_messages(
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        base_ms: i64,
    ) -> Vec<ZMessage> {
        let mut messages: Vec<ZMessage> = Vec::new();
        let mut clock = base_ms;
        // The open assistant step, if text may still join it.
        fn open_step(messages: &mut Vec<ZMessage>) -> &mut ZMessage {
            let reusable = matches!(
                messages.last(),
                Some(ZMessage {
                    role: Role::Assistant,
                    called_tool: false,
                    ..
                })
            );
            if !reusable {
                messages.push(ZMessage {
                    role: Role::Assistant,
                    parts: vec![json!({"type": "step-start"})],
                    called_tool: false,
                });
            }
            messages.last_mut().expect("an open step was just ensured")
        }
        for event in timeline.events.iter().take(up_to_event_index) {
            clock += 1;
            match &event.kind {
                ObservedEventKind::UserMessage { content } => messages.push(ZMessage {
                    role: Role::User,
                    parts: vec![text_part(content, clock)],
                    called_tool: false,
                }),
                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking,
                } => {
                    if !is_thinking {
                        open_step(&mut messages).parts.push(text_part(content, clock));
                    }
                }
                ObservedEventKind::ToolExecution {
                    tool_name,
                    args,
                    result,
                    duration_ms,
                } => {
                    let start = clock;
                    clock += (*duration_ms as i64).max(0);
                    let step = open_step(&mut messages);
                    step.parts.push(tool_part(
                        &tool_call_id(),
                        &map_tool_name_to_zcode(tool_name),
                        args,
                        result,
                        start,
                        clock,
                    ));
                    step.called_tool = true;
                }
                ObservedEventKind::FileModification { .. }
                | ObservedEventKind::TerminalCommand { .. }
                | ObservedEventKind::SessionInfo { .. }
                | ObservedEventKind::SubAgentStart { .. }
                | ObservedEventKind::SubAgentEnd { .. }
                | ObservedEventKind::LlmRequest { .. } => {}
            }
        }
        for message in &mut messages {
            if message.role == Role::Assistant {
                message.parts.push(step_finish(message.called_tool));
            }
        }
        messages
    }

    /// The minimal schema: ZCode's `session` / `message` / `part` columns the
    /// writer fills, without ZCode's other tables, triggers or migrations.
    fn create_minimal_schema(conn: &Connection) -> AhResult<()> {
        conn.execute_batch(
            "CREATE TABLE session (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, parent_id TEXT,
                slug TEXT NOT NULL, directory TEXT NOT NULL, path TEXT, title TEXT NOT NULL,
                version TEXT NOT NULL, time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL, task_type TEXT NOT NULL DEFAULT 'interactive',
                title_source TEXT NOT NULL DEFAULT 'first_input', last_outcome TEXT);
             CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
                time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL,
                data TEXT NOT NULL, sequence INTEGER);
             CREATE TABLE part (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL REFERENCES message(id) ON DELETE CASCADE,
                session_id TEXT NOT NULL, time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL, data TEXT NOT NULL, sequence INTEGER);
             CREATE TABLE session_entry (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
                type TEXT NOT NULL, time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL, data TEXT NOT NULL);",
        )
        .map_err(|e| generic("create the ZCode session schema", e))
    }

    /// Insert the session row and its messages.
    fn insert_session(
        conn: &Connection,
        row: &SessionRow<'_>,
        messages: &[ZMessage],
    ) -> AhResult<()> {
        conn.execute(
            "INSERT INTO session (id, project_id, slug, directory, path, title, version, \
             time_created, time_updated, task_type, title_source, last_outcome) \
             VALUES (?1, ?2, ?1, ?3, ?3, ?4, ?5, ?6, ?6, 'interactive', 'first_input', 'completed')",
            params![
                row.id,
                project_id(row.directory),
                row.directory,
                row.title,
                row.version,
                row.base_ms
            ],
        )
        .map_err(|e| generic("insert the ZCode session row", e))?;
        // The model a resume runs on (see `REASONING_LEVEL`), in the row
        // ZCode writes (`<session>:runtime-model-selection`).
        let selection = json!({"modelSelection": {
            "providerId": row.provider,
            "modelId": row.model,
            "options": {"reasoningLevel": REASONING_LEVEL},
        }});
        conn.execute(
            "INSERT INTO session_entry (id, session_id, type, time_created, time_updated, data) \
             VALUES (?1, ?2, 'runtime/model_selection', ?3, ?3, ?4)",
            params![
                format!("{}:runtime-model-selection", row.id),
                row.id,
                row.base_ms,
                selection.to_string()
            ],
        )
        .map_err(|e| generic("insert the ZCode model selection", e))?;
        let mut clock = row.base_ms;
        let mut parent: Option<String> = None;
        for (sequence, message) in messages.iter().enumerate() {
            clock += 1;
            let message_id = zcode_row_id("msg", clock);
            let selection = json!({"providerId": row.provider, "modelId": row.model});
            let data = match message.role {
                Role::User => json!({
                    "role": "user",
                    "time": {"created": clock},
                    "agent": AGENT_NAME,
                    "modelSelection": selection,
                    "semantics": visible_semantics("real_user", "user_prompt"),
                }),
                Role::Assistant => json!({
                    "role": "assistant",
                    "time": {"created": clock, "completed": clock},
                    "parentID": parent.clone().unwrap_or_default(),
                    "modelId": row.model,
                    "providerId": row.provider,
                    "mode": STEP_MODE,
                    "planEnabled": false,
                    "agent": AGENT_NAME,
                    "path": {"cwd": row.directory, "root": row.directory},
                    "cost": 0,
                    "tokens": {"total": 0, "input": 0, "output": 0, "reasoning": 0,
                               "cache": {"read": 0, "write": 0}},
                    "finish": if message.called_tool { "tool-calls" } else { "stop" },
                    "semantics": visible_semantics("agent_runtime", "assistant_response"),
                }),
            };
            Self::insert_message(conn, row.id, &message_id, clock, sequence as i64, &data)?;
            if message.role == Role::User {
                parent = Some(message_id.clone());
            }
            for (part_sequence, part) in message.parts.iter().enumerate() {
                clock += 1;
                Self::insert_part(conn, row.id, &message_id, clock, part_sequence as i64, part)?;
            }
        }
        Ok(())
    }

    fn insert_message(
        conn: &Connection,
        session_id: &str,
        message_id: &str,
        created_ms: i64,
        sequence: i64,
        data: &Value,
    ) -> AhResult<()> {
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, time_updated, data, sequence) \
             VALUES (?1, ?2, ?3, ?3, ?4, ?5)",
            params![
                message_id,
                session_id,
                created_ms,
                data.to_string(),
                sequence
            ],
        )
        .map(|_| ())
        .map_err(|e| generic("insert a ZCode message row", e))
    }

    fn insert_part(
        conn: &Connection,
        session_id: &str,
        message_id: &str,
        created_ms: i64,
        sequence: i64,
        data: &Value,
    ) -> AhResult<()> {
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data, \
             sequence) VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6)",
            params![
                zcode_row_id("part", created_ms),
                message_id,
                session_id,
                created_ms,
                data.to_string(),
                sequence
            ],
        )
        .map(|_| ())
        .map_err(|e| generic("insert a ZCode part row", e))
    }

    /// Copy the recorded store at `original` to the new file `staged` with
    /// SQLite's online backup API (<https://www.sqlite.org/backup.html>), over
    /// a read-only connection to `original`, as the spec requires: "WAL mode
    /// implies readers must use a read-only connection and copies need the
    /// SQLite backup API" (`specs/3rd-Party-Agents/Zai-ZCode.md`, "Where are
    /// chat sessions stored?").
    ///
    /// The store may be live. A running ZCode keeps its recent rows in
    /// `db.sqlite-wal` and checkpoints them into `db.sqlite` when it likes, so
    /// copying the two files one after the other can pair a main file and a
    /// `-wal` from different moments: a state the store never had, with rows
    /// missing, or with pages of one moment pointing at pages of another. The
    /// backup copies the pages that one read transaction sees, which are one
    /// state of the store, its committed `-wal` frames included. ZCode can keep
    /// writing meanwhile: its later frames are not in that snapshot, and while
    /// the snapshot is open no checkpoint copies frames past it into
    /// `db.sqlite` or overwrites the frames it reads
    /// (<https://www.sqlite.org/wal.html#concurrency>). The read transaction is
    /// begun before the copy and held across it, so the snapshot does not
    /// depend on how many steps the copy takes.
    ///
    /// The connection is the open every reader of a third-party agent's store
    /// uses ([`ForeignOpenOptions::without_side_files`]): read-only, hardened
    /// for an untrusted file and scanned with `quick_check`, and creating or
    /// writing no file beside the store. It reads a live store's `-wal`
    /// through ZCode's `-shm`, and a store ZCode closed (no `-wal`) as its main
    /// file. Where the `-shm` of a `-wal` is missing or unusable, that open
    /// reads the main file alone
    /// ([`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`]), which would leave
    /// out the rows of that `-wal` without a word: such a store is refused
    /// while its `-wal` holds frames. The copy is opened with the same
    /// hardening, and scanned, before anything parses it
    /// ([`Self::with_staged_store`]).
    fn back_up_recorded_store(original: &Path, staged: &Path) -> AhResult<()> {
        let context = || format!("back up the ZCode store {}", original.display());
        let mut source =
            open_foreign_sqlite(original, ForeignOpenOptions::new().without_side_files())
                .map_err(|e| generic(&context(), e))?;
        let mut copy =
            Connection::open(staged).map_err(|e| generic("create the staged ZCode store", e))?;
        // A deferred transaction reads nothing until its first statement: read
        // the schema cookie, which takes the read transaction (the snapshot)
        // and parses nothing.
        let snapshot = source
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(|e| generic(&context(), e))?;
        snapshot
            .query_row("PRAGMA schema_version", [], |row| row.get::<_, i64>(0))
            .map_err(|e| generic(&context(), e))?;
        // `wal` when the snapshot reads the `-wal`, through the `-shm`; any
        // other mode reads the main file alone.
        let journal_mode = snapshot
            .query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
            .map_err(|e| generic(&context(), e))?;
        if !journal_mode.eq_ignore_ascii_case("wal") && wal_holds_frames(original) {
            return Err(generic(
                &context(),
                "its -wal holds rows that a read-only open cannot read, the -shm beside it \
                 being missing or unusable (ZCode recovers them when it next opens the store)",
            ));
        }
        while_staging();
        // Every page in one step, within the read transaction `snapshot`
        // holds: a step opens a read transaction of its own only when its
        // source connection has none (`sqlite3_backup_step`,
        // <https://sqlite.org/src/file?name=src/backup.c>).
        let backup = Backup::new(&snapshot, &mut copy).map_err(|e| generic(&context(), e))?;
        let step = backup.step(-1).map_err(|e| generic(&context(), backup_step_error(e)))?;
        drop(backup);
        if step != StepResult::Done {
            return Err(generic(
                &context(),
                format!("the copy stopped before its last page ({step:?})"),
            ));
        }
        // End the snapshot. It wrote nothing, so this changes nothing.
        snapshot.rollback().map_err(|e| generic(&context(), e))
    }

    /// Run `edit` on a private, writable store and return it as one
    /// self-contained file (write-ahead log folded in). `source` is the bytes
    /// of a ZCode store, a recorded store on disk (copied as one state of the
    /// store, `-wal` included, while ZCode may still be writing it:
    /// [`Self::back_up_recorded_store`]), or nothing for a fresh database.
    fn with_staged_store(
        source: StoreSource<'_>,
        edit: impl FnOnce(&Connection) -> AhResult<()>,
    ) -> AhResult<Vec<u8>> {
        let dir = tempfile::tempdir().map_err(|e| generic("create a staging directory", e))?;
        let path = dir.path().join("db.sqlite");
        let foreign = match source {
            StoreSource::Bytes(bytes) => {
                std::fs::write(&path, bytes).map_err(|e| generic("stage the ZCode store", e))?;
                true
            }
            StoreSource::Recorded(original) => {
                Self::back_up_recorded_store(original, &path)?;
                true
            }
            StoreSource::Fresh => false,
        };
        let conn = if foreign {
            // A ZCode store (or a copy of one) is a foreign file: open it with
            // the untrusted-database hardening before writing.
            open_foreign_sqlite_read_write(&path, ForeignWriteOptions::new())
                .map_err(|e| generic("open the staged ZCode store", e))?
        } else {
            Connection::open(&path).map_err(|e| generic("create a ZCode store", e))?
        };
        conn.pragma_update(None, "foreign_keys", true)
            .map_err(|e| generic("enable foreign keys", e))?;
        edit(&conn)?;
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .map_err(|e| generic("checkpoint the ZCode store", e))?;
        drop(conn);
        std::fs::read(&path).map_err(|e| generic("read the written ZCode store", e))
    }

    /// The session a recorded store holds for `preferred` (the timeline's
    /// session id), else its most recently updated one.
    fn stored_session_id(conn: &Connection, preferred: &str) -> AhResult<String> {
        let found: Option<String> = conn
            .query_row("SELECT id FROM session WHERE id = ?1", [preferred], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|e| generic("look up the ZCode session", e))?;
        if let Some(id) = found {
            return Ok(id);
        }
        conn.query_row(
            "SELECT id FROM session ORDER BY time_updated DESC, time_created DESC, id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .map_err(|e| generic("the ZCode store holds no session", e))
    }

    /// Delete every session but `keep`, so a fork carries no other session
    /// of the recorded home. Cascades take their messages, parts and entries.
    fn keep_only_session(conn: &Connection, keep: &str) -> AhResult<()> {
        conn.execute("DELETE FROM session WHERE id <> ?1", [keep])
            .map(|_| ())
            .map_err(|e| generic("remove the other ZCode sessions", e))
    }

    /// The number of timeline events, among the first `up_to`, that a stored
    /// part stands for: a user prompt, a non-thinking assistant text or a tool
    /// call.
    fn part_events(timeline: &ObservedEventTimeline, up_to: usize) -> usize {
        timeline
            .events
            .iter()
            .take(up_to)
            .filter(|event| match &event.kind {
                ObservedEventKind::UserMessage { .. } | ObservedEventKind::ToolExecution { .. } => {
                    true
                }
                ObservedEventKind::AgentMessage { is_thinking, .. } => !is_thinking,
                _ => false,
            })
            .count()
    }

    /// The session's messages in order, each with its parts in order.
    fn stored_messages(conn: &Connection, session_id: &str) -> AhResult<Vec<StoredMessage>> {
        let rows: Vec<(String, String, i64)> = {
            let mut statement = conn
                .prepare(
                    "SELECT id, data, time_created FROM message WHERE session_id = ?1 \
                     ORDER BY sequence, time_created, id",
                )
                .map_err(|e| generic("read the ZCode messages", e))?;
            let rows = statement
                .query_map([session_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .map_err(|e| generic("read the ZCode messages", e))?;
            rows.collect::<Result<_, _>>().map_err(|e| generic("read a ZCode message", e))?
        };
        let mut statement = conn
            .prepare(
                "SELECT id, data FROM part WHERE message_id = ?1 \
                 ORDER BY sequence, time_created, id",
            )
            .map_err(|e| generic("read the ZCode parts", e))?;
        let mut messages = Vec::with_capacity(rows.len());
        for (id, data, time_created) in rows {
            let data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
            let parts = statement
                .query_map([&id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|e| generic("read the ZCode parts", e))?
                .map(|row| {
                    row.map(|(part_id, part)| {
                        let kind = serde_json::from_str::<Value>(&part)
                            .ok()
                            .and_then(|part| part["type"].as_str().map(str::to_string));
                        (part_id, matches!(kind.as_deref(), Some("text" | "tool")))
                    })
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| generic("read a ZCode part", e))?;
            messages.push(StoredMessage {
                is_assistant: data["role"] == "assistant",
                // Model-only reminders stand for no timeline event.
                model_only: data["metadata"]["visibility"] == "model-only",
                id,
                time_created,
                parts,
            });
        }
        Ok(messages)
    }

    /// Cut `session_id` before its event-bearing part number `keep` (a user
    /// prompt, an assistant text or a tool call; counted from zero): that part
    /// and every later row of the session are deleted. A message left with no
    /// event-bearing part is deleted (its parts cascade); an assistant step
    /// cut short gets a closing `step-finish`. A `keep` at or past the
    /// session's event count cuts nothing.
    fn cut_session(conn: &Connection, session_id: &str, keep: usize) -> AhResult<()> {
        let messages = Self::stored_messages(conn, session_id)?;
        let mut seen = 0usize;
        let mut cut: Option<(usize, usize)> = None;
        'find: for (message_index, message) in messages.iter().enumerate() {
            if message.model_only {
                continue;
            }
            for (part_index, (_, bears_event)) in message.parts.iter().enumerate() {
                if *bears_event {
                    if seen == keep {
                        cut = Some((message_index, part_index));
                        break 'find;
                    }
                    seen += 1;
                }
            }
        }
        let Some((message_index, part_index)) = cut else {
            return Ok(());
        };
        let delete_message = |id: &str| {
            conn.execute("DELETE FROM message WHERE id = ?1", [id])
                .map(|_| ())
                .map_err(|e| generic("delete a ZCode message past the fork", e))
        };
        let message = &messages[message_index];
        let keeps_events = message.parts[..part_index].iter().any(|(_, bears)| *bears);
        if keeps_events {
            for (part_id, _) in &message.parts[part_index..] {
                conn.execute("DELETE FROM part WHERE id = ?1", [part_id])
                    .map_err(|e| generic("delete a ZCode part past the fork", e))?;
            }
            if message.is_assistant {
                Self::insert_part(
                    conn,
                    session_id,
                    &message.id,
                    message.time_created,
                    part_index as i64,
                    &step_finish(false),
                )?;
            }
        } else {
            delete_message(&message.id)?;
        }
        for later in &messages[message_index + 1..] {
            delete_message(&later.id)?;
        }
        Ok(())
    }

    /// Read the id of the session a written or trimmed store holds.
    fn read_session_id(bytes: &[u8]) -> AhResult<String> {
        let dir = tempfile::tempdir().map_err(|e| generic("create a staging directory", e))?;
        let path = dir.path().join("db.sqlite");
        std::fs::write(&path, bytes).map_err(|e| generic("stage the ZCode store", e))?;
        let conn = open_foreign_sqlite(&path, ForeignOpenOptions::new().immutable())
            .map_err(|e| generic("open the ZCode store", e))?;
        Self::stored_session_id(&conn, "")
    }
}

impl AgentSessionWriter for ZcodeSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::Zcode
    }

    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> AhResult<SessionFileContent> {
        if up_to_event_index > timeline.len() {
            return Err(ah_core::Error::generic(format!(
                "Event index {up_to_event_index} is out of bounds (timeline has {} events)",
                timeline.len()
            )));
        }
        let session_id = Self::resolve_session_id(session_metadata);
        let directory = session_metadata.cwd.to_string_lossy().to_string();
        let base_ms = session_metadata.started_at.timestamp_millis().max(0);
        let messages = Self::events_to_messages(timeline, up_to_event_index, base_ms);
        let first_input = timeline.events.iter().find_map(|event| match &event.kind {
            ObservedEventKind::UserMessage { content } => Some(content.as_str()),
            _ => None,
        });
        let title = title_from_input(first_input.unwrap_or_default());
        let provider = session_metadata.provider.as_deref().unwrap_or(DEFAULT_PROVIDER);
        let model = session_metadata.model.as_deref().unwrap_or_default();
        let version = session_metadata.agent_version.as_deref().unwrap_or(UNKNOWN_VERSION);
        let row = SessionRow {
            id: &session_id,
            directory: &directory,
            title: &title,
            version,
            provider,
            model,
            base_ms,
        };
        let template = self.schema_template.as_deref();
        let source = template.map_or(StoreSource::Fresh, StoreSource::Bytes);
        let bytes = Self::with_staged_store(source, |conn| {
            if template.is_some() {
                // A template is empty, but a template made from a used store
                // must not carry its sessions into the fork.
                conn.execute("DELETE FROM session", [])
                    .map_err(|e| generic("clear the template's sessions", e))?;
            } else {
                Self::create_minimal_schema(conn)?;
            }
            Self::insert_session(conn, &row, &messages)
        })?;
        Ok(
            SessionFileContent::with_auto_checksum(bytes, SQLITE_MIME_TYPE)
                .with_native_session_id(session_id),
        )
    }

    fn trim_session_file(
        &self,
        original_path: &Path,
        up_to_event_index: usize,
        timeline: &ObservedEventTimeline,
    ) -> AhResult<SessionFileContent> {
        if up_to_event_index > timeline.len() {
            return Err(ah_core::Error::generic(format!(
                "Event index {up_to_event_index} is out of bounds (timeline has {} events)",
                timeline.len()
            )));
        }
        let keep = Self::part_events(timeline, up_to_event_index);
        let preferred = timeline.session.session_id.clone();
        let mut session_id = String::new();
        let trimmed = Self::with_staged_store(StoreSource::Recorded(original_path), |conn| {
            session_id = Self::stored_session_id(conn, &preferred)?;
            Self::keep_only_session(conn, &session_id)?;
            Self::cut_session(conn, &session_id, keep)
        })?;
        Ok(
            SessionFileContent::with_auto_checksum(trimmed, SQLITE_MIME_TYPE)
                .with_native_session_id(session_id),
        )
    }

    fn inject_message(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
    ) -> AhResult<()> {
        let session_id = Self::read_session_id(&session_content.bytes)?;
        let bytes = Self::with_staged_store(StoreSource::Bytes(&session_content.bytes), |conn| {
            let (sequence, last_ms, selection): (i64, i64, Option<String>) = conn
                .query_row(
                    "SELECT coalesce(max(sequence), -1) + 1, coalesce(max(time_created), 0), \
                     (SELECT json_extract(data, '$.modelSelection') FROM message \
                      WHERE session_id = ?1 AND json_extract(data, '$.role') = 'user' \
                      ORDER BY sequence DESC LIMIT 1) \
                     FROM message WHERE session_id = ?1",
                    [&session_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .map_err(|e| generic("read the ZCode session's last message", e))?;
            let created = last_ms + 1;
            let mut data = json!({
                "role": "user",
                "time": {"created": created},
                "agent": AGENT_NAME,
                "semantics": visible_semantics("real_user", "user_prompt"),
            });
            if let Some(selection) = selection.and_then(|s| serde_json::from_str::<Value>(&s).ok())
            {
                data["modelSelection"] = selection;
            }
            let message_id = zcode_row_id("msg", created);
            Self::insert_message(conn, &session_id, &message_id, created, sequence, &data)?;
            Self::insert_part(
                conn,
                &session_id,
                &message_id,
                created,
                0,
                &text_part(message, created),
            )
        })?;
        session_content.bytes = bytes;
        session_content.checksum = SessionFileContent::compute_checksum(&session_content.bytes);
        session_content.native_session_id = Some(session_id);
        Ok(())
    }

    fn file_extension(&self) -> &'static str {
        FILE_EXTENSION
    }

    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        // The store is `<data root>/.zcode/cli/db/`, the data root being
        // ZCODE_DATA_BASE_DIR, else HOME (USERPROFILE on Windows).
        let root = std::env::var_os("ZCODE_DATA_BASE_DIR")
            .or_else(|| std::env::var_os("HOME"))
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        root.join(".zcode/cli/db")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_watchers::zcode::zcode_session_watcher_pinned;
    use crate::session_watchers::{SessionEntryType, SessionFileEvent, read_complete_session_file};
    use ah_core::{ObservedEvent, ToolResult};

    const SESSION_ID: &str = "sess_8d1c3a6e-5b0f-4c55-9f1e-2a7d6c0e4b11";
    const MODEL: &str = "glm-5.3";

    /// A per-test log file under `target/test-logs/`.
    fn test_log(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-agents");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        dir.join(format!("{name}-{}.log", std::process::id()))
    }

    fn event(index: usize, kind: ObservedEventKind) -> ObservedEvent {
        ObservedEvent::new(format!("event-{index:03}"), kind, index as u64 * 10)
    }

    /// Two turns: a prompt, a reply, a `Read` call, a reply after its result,
    /// then a second prompt and reply. Event 1 is thinking, which the writer
    /// leaves out.
    fn timeline(cwd: &Path) -> ObservedEventTimeline {
        let metadata = SessionMetadata::new(SESSION_ID.to_string(), cwd.to_path_buf())
            .with_model(MODEL)
            .with_provider(crate::zcode::AH_PROVIDER_ID);
        let mut timeline = ObservedEventTimeline::new(AgentType::Zcode, metadata);
        let notes = cwd.join("notes.txt").to_string_lossy().into_owned();
        let kinds = [
            ObservedEventKind::UserMessage {
                content: "What is the code word in notes.txt?".to_string(),
            },
            ObservedEventKind::AgentMessage {
                content: "thinking about the file".to_string(),
                is_thinking: true,
            },
            ObservedEventKind::AgentMessage {
                content: "I'll read the file.".to_string(),
                is_thinking: false,
            },
            ObservedEventKind::ToolExecution {
                tool_name: "Read".to_string(),
                args: json!({"file_path": notes}),
                result: ToolResult::success("1\tThe code word is marigold.\n"),
                duration_ms: 5,
            },
            ObservedEventKind::AgentMessage {
                content: "The code word is marigold.".to_string(),
                is_thinking: false,
            },
            ObservedEventKind::UserMessage {
                content: "Spell it backwards.".to_string(),
            },
            ObservedEventKind::AgentMessage {
                content: "dlogiram".to_string(),
                is_thinking: false,
            },
        ];
        for (index, kind) in kinds.into_iter().enumerate() {
            timeline.push_event(event(index, kind));
        }
        timeline
    }

    fn summary(event: &SessionFileEvent) -> String {
        match &event.entry_type {
            SessionEntryType::SessionHeader { session_id, .. } => format!("header {session_id}"),
            SessionEntryType::UserMessage { content } => format!("user {content}"),
            SessionEntryType::AgentMessage { content, .. } => format!("agent {content}"),
            SessionEntryType::ToolUse { tool_name, .. } => format!("use {tool_name}"),
            SessionEntryType::ToolResult {
                is_error, content, ..
            } => format!("result error={is_error} {}", content.trim_end()),
            other => format!("{other:?}"),
        }
    }

    /// Write `bytes` as the store of a ZCode home and read it back through
    /// the ZCode watcher.
    async fn read_back(bytes: &[u8], session_id: &str, log: &Path) -> Vec<String> {
        let home = tempfile::tempdir().expect("tempdir");
        let path = home.path().join(super::super::schema_template::STORE_RELATIVE);
        std::fs::create_dir_all(path.parent().expect("store directory")).expect("mkdir");
        std::fs::write(&path, bytes).expect("write the store");
        let mut watcher = zcode_session_watcher_pinned(path, session_id.to_string());
        let events = read_complete_session_file(&mut watcher).await.expect("read the store");
        let summaries: Vec<String> = events.iter().map(summary).collect();
        std::fs::write(log, format!("{summaries:#?}\n{events:#?}\n")).expect("write test log");
        summaries
    }

    fn full_history() -> Vec<String> {
        [
            format!("header {SESSION_ID}"),
            "user What is the code word in notes.txt?".to_string(),
            "agent I'll read the file.".to_string(),
            "use Read".to_string(),
            "result error=false 1\tThe code word is marigold.".to_string(),
            "agent The code word is marigold.".to_string(),
            "user Spell it backwards.".to_string(),
            "agent dlogiram".to_string(),
        ]
        .to_vec()
    }

    /// A generated store reads back, through the ZCode watcher, as the
    /// timeline it was written from (thinking left out), in order.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn zcode_writer_round_trips_through_the_watcher() {
        let log = test_log("zcode_writer_round_trips_through_the_watcher");
        let work = tempfile::tempdir().expect("tempdir");
        let timeline = timeline(work.path());
        let content = ZcodeSessionWriter::new()
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        assert_eq!(content.native_session_id.as_deref(), Some(SESSION_ID));
        let summaries = read_back(&content.bytes, SESSION_ID, &log).await;
        assert_eq!(summaries, full_history(), "log: {}", log.display());
    }

    /// The rows carry ZCode's shapes: a `step-start`/`step-finish` around each
    /// step, one tool per step, text after a tool result in a new step, the
    /// provider and model on the user's `modelSelection`, the step's
    /// `parentID`, and the session's `proj_` project.
    #[test]
    #[serial_test::parallel(env)]
    fn zcode_writer_rows_have_zcode_shapes() {
        let work = tempfile::tempdir().expect("tempdir");
        let timeline = timeline(work.path());
        let content = ZcodeSessionWriter::new()
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("db.sqlite");
        std::fs::write(&path, &content.bytes).expect("write");
        let conn = Connection::open(&path).expect("open");
        let (project, title): (String, String) = conn
            .query_row("SELECT project_id, title FROM session", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .expect("session row");
        assert_eq!(project, project_id(&work.path().to_string_lossy()));
        let selection: String = conn
            .query_row(
                "SELECT data FROM session_entry WHERE type = 'runtime/model_selection'",
                [],
                |r| r.get(0),
            )
            .expect("the model selection entry");
        let selection: Value = serde_json::from_str(&selection).expect("selection JSON");
        assert_eq!(selection["modelSelection"]["modelId"], MODEL);
        assert_eq!(
            selection["modelSelection"]["options"]["reasoningLevel"],
            REASONING_LEVEL
        );
        assert_eq!(title, "What is the code word in notes.txt?");
        let mut statement = conn
            .prepare(
                "SELECT m.id, m.data, group_concat(json_extract(p.data, '$.type'), ' ') \
                 FROM message m JOIN part p ON p.message_id = m.id \
                 GROUP BY m.id ORDER BY m.sequence",
            )
            .expect("prepare");
        let rows: Vec<(String, Value, String)> = statement
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    serde_json::from_str(&r.get::<_, String>(1)?).unwrap(),
                    r.get(2)?,
                ))
            })
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        let kinds: Vec<&str> = rows.iter().map(|(_, _, kinds)| kinds.as_str()).collect();
        assert_eq!(
            kinds,
            [
                "text",
                "step-start text tool step-finish",
                "step-start text step-finish",
                "text",
                "step-start text step-finish",
            ]
        );
        let (first_user, user, _) = &rows[0];
        assert_eq!(user["modelSelection"]["modelId"], MODEL);
        assert_eq!(user["semantics"]["kind"], "user_prompt");
        let (_, step, _) = &rows[1];
        assert_eq!(step["parentID"], first_user.as_str());
        assert_eq!(step["finish"], "tool-calls");
        assert_eq!(step["providerId"], crate::zcode::AH_PROVIDER_ID);
        assert_eq!(rows[2].1["finish"], "stop");
        assert!(first_user.starts_with("msg_"), "{first_user}");
    }

    /// A call whose result was never recorded is written as ZCode's own
    /// interrupted result, and a failed call as an `error` state.
    #[test]
    #[serial_test::parallel(env)]
    fn zcode_writer_closes_dangling_and_failed_calls_natively() {
        let call = |result| {
            let part = tool_part("toolu_x", "Bash", &json!({"command": "ls"}), &result, 1, 2);
            part["state"].clone()
        };
        let dangling = call(ToolResult::no_result());
        assert_eq!(dangling["status"], "error");
        assert_eq!(dangling["error"], INTERRUPTED_TOOL_RESULT);
        let failed = call(ToolResult::error("boom"));
        assert_eq!(
            (failed["status"].as_str(), failed["error"].as_str()),
            (Some("error"), Some("boom"))
        );
        let done = call(ToolResult::success("ok"));
        assert_eq!(
            (done["status"].as_str(), done["output"].as_str()),
            (Some("completed"), Some("ok"))
        );
        // A non-object argument is wrapped, as ZCode's input is an object.
        let wrapped = tool_part("t", "Bash", &json!("ls"), &ToolResult::success(""), 0, 0);
        assert_eq!(wrapped["state"]["input"], json!({"input": "ls"}));
    }

    /// Trimming a recorded store keeps the forked session only, cuts it at
    /// the timeline's event index (an assistant step cut short is closed),
    /// keeps its id, and reads its `-wal` (where a running ZCode keeps
    /// recent rows).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn zcode_writer_trims_a_recorded_store_at_the_fork_point() {
        let log = test_log("zcode_writer_trims_a_recorded_store_at_the_fork_point");
        let work = tempfile::tempdir().expect("tempdir");
        let timeline = timeline(work.path());
        let full = ZcodeSessionWriter::new()
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let home = tempfile::tempdir().expect("tempdir");
        let store = home.path().join("db.sqlite");
        std::fs::write(&store, &full.bytes).expect("write");
        {
            // Another session in the same store, written through the WAL.
            let conn = Connection::open(&store).expect("open");
            let mode: String =
                conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0)).expect("wal");
            assert_eq!(mode, "wal");
            conn.execute(
                "INSERT INTO session (id, project_id, slug, directory, title, version, \
                 time_created, time_updated) VALUES ('sess_other', 'p', 's', '/', 't', 'v', 0, 0)",
                [],
            )
            .expect("insert another session");
            // Keep the WAL: do not checkpoint on close.
            conn.query_row("PRAGMA wal_autocheckpoint = 0", [], |_| Ok(()))
                .expect("no autocheckpoint");
            std::mem::forget(conn);
        }
        let writer = ZcodeSessionWriter::new();
        // Cut before the reply that follows the tool result (event 4).
        let trimmed = writer.trim_session_file(&store, 4, &timeline).expect("trim");
        assert_eq!(trimmed.native_session_id.as_deref(), Some(SESSION_ID));
        let summaries = read_back(&trimmed.bytes, SESSION_ID, &log).await;
        assert_eq!(
            summaries,
            full_history()[..5].to_vec(),
            "log: {}",
            log.display()
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("db.sqlite");
        std::fs::write(&path, &trimmed.bytes).expect("write");
        let conn = Connection::open(&path).expect("open");
        let sessions: i64 =
            conn.query_row("SELECT count(*) FROM session", [], |r| r.get(0)).expect("count");
        assert_eq!(sessions, 1, "only the forked session is kept");
        let last_part: String = conn
            .query_row(
                "SELECT json_extract(p.data, '$.type') FROM part p JOIN message m \
                 ON p.message_id = m.id ORDER BY m.sequence DESC, p.sequence DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .expect("last part");
        assert_eq!(last_part, "step-finish", "the cut step is closed");

        // Cutting inside a step: before the `Read` call (event 3) keeps the
        // step's text and closes it.
        let in_step = writer.trim_session_file(&store, 3, &timeline).expect("trim in a step");
        let summaries = read_back(&in_step.bytes, SESSION_ID, &log).await;
        assert_eq!(
            summaries,
            full_history()[..3].to_vec(),
            "log: {}",
            log.display()
        );
        // An index past the end cuts nothing.
        let all = writer.trim_session_file(&store, timeline.len(), &timeline).expect("trim");
        assert_eq!(
            read_back(&all.bytes, SESSION_ID, &log).await,
            full_history()
        );
        assert!(writer.trim_session_file(&store, timeline.len() + 1, &timeline).is_err());
    }

    /// Insert an empty session row with `id`, as another ZCode session would.
    fn insert_other_session(conn: &Connection, id: &str) {
        conn.execute(
            "INSERT INTO session (id, project_id, slug, directory, title, version, \
             time_created, time_updated) VALUES (?1, 'p', ?1, '/', 't', 'v', 0, 0)",
            [id],
        )
        .expect("insert a session");
    }

    /// Every row of a store: each table by name, with its rows (each the
    /// debug form of its values) sorted. Two stores that hold the same rows
    /// give the same value, whatever their pages.
    type StoreRows = Vec<(String, Vec<String>)>;

    /// The rows of every table of the store `conn` reads ([`StoreRows`]).
    fn store_rows(conn: &Connection) -> StoreRows {
        let mut tables = conn
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
            .expect("prepare");
        let names = tables
            .query_map([], |row| row.get::<_, String>(0))
            .expect("list the tables")
            .collect::<Result<Vec<_>, _>>()
            .expect("a table name");
        names
            .into_iter()
            .map(|table| {
                let mut statement = conn
                    .prepare(&format!("SELECT * FROM \"{}\"", table.replace('"', "\"\"")))
                    .expect("prepare");
                let width = statement.column_count();
                let mut rows = statement
                    .query_map([], |row| {
                        (0..width)
                            .map(|column| row.get::<_, rusqlite::types::Value>(column))
                            .collect::<Result<Vec<_>, _>>()
                            .map(|values| format!("{values:?}"))
                    })
                    .expect("read a table")
                    .collect::<Result<Vec<_>, _>>()
                    .expect("a row");
                rows.sort();
                (table, rows)
            })
            .collect()
    }

    /// How many rows each table of `rows` holds: a short failure message,
    /// the rows themselves being in the test's log.
    fn row_counts(rows: &StoreRows) -> Vec<(&str, usize)> {
        rows.iter().map(|(table, rows)| (table.as_str(), rows.len())).collect()
    }

    /// `PRAGMA integrity_check` (its rows joined) and the rows
    /// ([`store_rows`]) of a staged store.
    fn integrity_and_rows(bytes: &[u8]) -> (String, StoreRows) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("db.sqlite");
        std::fs::write(&path, bytes).expect("write the staged store");
        let conn = Connection::open(&path).expect("open the staged store");
        let mut statement = conn.prepare("PRAGMA integrity_check").expect("prepare");
        let rows = statement.query_map([], |row| row.get::<_, String>(0)).expect("integrity_check");
        let integrity = rows.collect::<Result<Vec<_>, _>>().expect("a row").join("; ");
        drop(statement);
        (integrity, store_rows(&conn))
    }

    /// A recorded store, `db.sqlite` in `dir`, as the writer generates it.
    fn recorded_store(dir: &Path) -> PathBuf {
        let timeline = timeline(dir);
        let full = ZcodeSessionWriter::new()
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let store = dir.join("db.sqlite");
        std::fs::write(&store, &full.bytes).expect("write the store");
        store
    }

    /// Make `zcode` the connection of a running ZCode: WAL mode, automatic
    /// checkpoints off, and three sessions committed only to the `-wal`. It
    /// does not wait on a busy lock: a checkpoint a reader blocks returns at
    /// once.
    fn run_as_zcode(zcode: &Connection) {
        let mode: String = zcode
            .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
            .expect("WAL mode");
        assert_eq!(mode, "wal");
        zcode
            .query_row("PRAGMA wal_autocheckpoint = 0", [], |_| Ok(()))
            .expect("no automatic checkpoints");
        zcode.busy_timeout(std::time::Duration::ZERO).expect("no busy wait");
        for index in 0..3 {
            insert_other_session(zcode, &format!("sess_wal_{index}"));
        }
    }

    /// ZCode writes a session, then runs `PRAGMA wal_checkpoint(TRUNCATE)`.
    /// The checkpoint's row: (busy, frames in the `-wal`, frames
    /// checkpointed).
    fn write_and_checkpoint(zcode: &Connection) -> (i64, i64, i64) {
        insert_other_session(zcode, "sess_written_while_staging");
        zcode
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .expect("checkpoint")
    }

    /// A recorded store as a running ZCode keeps it ([`run_as_zcode`]), with
    /// ZCode's connection still open (returned), so the `-wal` and `-shm`
    /// stay beside the store.
    fn live_store(dir: &Path) -> (PathBuf, Connection) {
        let store = recorded_store(dir);
        let zcode = Connection::open(&store).expect("ZCode's connection");
        run_as_zcode(&zcode);
        let mut wal = store.as_os_str().to_owned();
        wal.push("-wal");
        let wal_len = std::fs::metadata(PathBuf::from(wal)).map(|m| m.len()).unwrap_or(0);
        assert!(wal_len > 0, "the new sessions live in the -wal");
        (store, zcode)
    }

    /// A running ZCode writes a session and runs `PRAGMA
    /// wal_checkpoint(TRUNCATE)` while its store is being staged (through the
    /// [`WHILE_STAGING`] seam). The staged copy must still be one state the
    /// store had: it passes `PRAGMA integrity_check`, and every table of it
    /// holds the rows the store held either before that write or after it,
    /// those still only in the `-wal` included.
    ///
    /// A copy taken file by file (`db.sqlite`, then `db.sqlite-wal`) gets the
    /// main file from before the checkpoint and the `-wal` from after it, a
    /// pair that never existed together: here, a main file without the rows
    /// of the `-wal` and an empty `-wal`.
    #[test]
    #[serial_test::parallel(env)]
    fn zcode_writer_stages_one_snapshot_of_a_store_written_meanwhile() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let log = test_log("zcode_writer_stages_one_snapshot_of_a_store_written_meanwhile");
        let home = tempfile::tempdir().expect("tempdir");
        let (store, zcode) = live_store(home.path());
        let zcode = Rc::new(zcode);
        let before = store_rows(&zcode);
        type During = Option<(StoreRows, (i64, i64, i64))>;
        let during: Rc<RefCell<During>> = Rc::default();
        {
            let zcode = Rc::clone(&zcode);
            let during = Rc::clone(&during);
            let write = move || {
                let checkpoint = write_and_checkpoint(&zcode);
                *during.borrow_mut() = Some((store_rows(&zcode), checkpoint));
            };
            WHILE_STAGING.with(|seam| seam.set(Some(Box::new(write))));
        }
        let staged =
            ZcodeSessionWriter::with_staged_store(StoreSource::Recorded(&store), |_| Ok(()));
        // Clear the seam even if staging never reached it.
        WHILE_STAGING.with(|seam| seam.set(None));
        let ran = during.borrow_mut().take();
        let staged = staged.map(|bytes| integrity_and_rows(&bytes));
        std::fs::write(
            &log,
            format!(
                "before: {before:#?}\nwhile staging (rows, (busy, log, checkpointed)): \
                 {ran:#?}\nstaged (integrity_check, rows): {staged:#?}\n"
            ),
        )
        .expect("write test log");
        let (after, checkpoint) = ran.expect("the write ran while the store was staged");
        assert!(
            after != before,
            "the write added a session; log: {}",
            log.display()
        );
        let (integrity, staged) = staged.expect("stage the store");
        assert_eq!(integrity, "ok", "log: {}", log.display());
        assert!(
            staged == before || staged == after,
            "the staged copy holds the rows of no moment of the store (rows per table: staged \
             {:?}, before the write {:?}, after it {:?}); log: {}",
            row_counts(&staged),
            row_counts(&before),
            row_counts(&after),
            log.display()
        );
        // The seam runs inside the copy's snapshot, so the moment is the one
        // before the write, and the checkpoint could not take the `-wal` past
        // it (busy).
        assert_eq!(
            checkpoint.0,
            1,
            "the checkpoint ran while the copy held its snapshot; log: {}",
            log.display()
        );
        assert!(
            staged == before,
            "the staged copy is the store before the write; log: {}",
            log.display()
        );
    }

    /// The control of the test above: with no write while it is staged, the
    /// staged copy of a live store holds the store's rows, every table's,
    /// those still only in its `-wal` included, and staging leaves the
    /// store's rows as they were.
    #[test]
    #[serial_test::parallel(env)]
    fn zcode_writer_stages_a_live_store_with_its_wal_rows() {
        let log = test_log("zcode_writer_stages_a_live_store_with_its_wal_rows");
        let home = tempfile::tempdir().expect("tempdir");
        let (store, zcode) = live_store(home.path());
        let source = store_rows(&zcode);
        let staged =
            ZcodeSessionWriter::with_staged_store(StoreSource::Recorded(&store), |_| Ok(()))
                .map(|bytes| integrity_and_rows(&bytes));
        let after = store_rows(&zcode);
        std::fs::write(
            &log,
            format!("store: {source:#?}\nstaged (integrity_check, rows): {staged:#?}\n"),
        )
        .expect("write test log");
        let (integrity, staged) = staged.expect("stage the store");
        assert_eq!(integrity, "ok", "log: {}", log.display());
        assert!(
            staged == source,
            "the staged copy's rows are not the store's (rows per table: staged {:?}, store \
             {:?}); log: {}",
            row_counts(&staged),
            row_counts(&source),
            log.display()
        );
        assert!(
            after == source,
            "staging changed the store's rows; log: {}",
            log.display()
        );
    }

    /// Staging opens the recorded store read-only and creates or writes no
    /// file beside it, whether ZCode closed it or left empty side files.
    #[test]
    #[serial_test::parallel(env)]
    fn zcode_writer_staging_leaves_the_recorded_store_untouched() {
        let home = tempfile::tempdir().expect("tempdir");
        let timeline = timeline(home.path());
        let writer = ZcodeSessionWriter::new();
        let full = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let store = home.path().join("db.sqlite");
        std::fs::write(&store, &full.bytes).expect("write the store");
        crate::test_support::assert_reads_leave_store_untouched(
            "zcode_recorded_store",
            &store,
            |store| {
                let trimmed =
                    writer.trim_session_file(store, timeline.len(), &timeline).expect("trim");
                assert_eq!(trimmed.native_session_id.as_deref(), Some(SESSION_ID));
            },
        );
    }

    /// The variable that makes [`zcode_store_writer_process`] the running
    /// ZCode of the store it names.
    const ZCODE_STORE_VARIABLE: &str = "AH_ZCODE_TEST_WRITER_STORE";

    /// What each answer of [`zcode_store_writer_process`] starts with.
    const ZCODE_SAYS: &str = "ah-zcode-test-writer:";

    /// ZCode running on a store in another process: this test binary, re-run
    /// as [`zcode_store_writer_process`]. SQLite shares one `-shm` mapping
    /// among the connections of a process (the unix VFS keeps one
    /// shared-memory node per file), so a writer in the test's own process
    /// would hand the copy its writable mapping. ZCode is another process;
    /// the copy then reads the `-wal` through a read-only `-shm`, and its
    /// snapshot holds against ZCode's checkpoint through the locks on it.
    struct ZcodeProcess {
        child: std::process::Child,
        requests: Option<std::process::ChildStdin>,
        answers: std::io::Lines<std::io::BufReader<std::process::ChildStdout>>,
    }

    impl ZcodeProcess {
        /// Start ZCode on `store` ([`run_as_zcode`]), once it has committed
        /// its sessions to the `-wal`.
        fn start(store: &Path) -> Self {
            use std::io::BufRead as _;
            let mut child =
                std::process::Command::new(std::env::current_exe().expect("the test binary"))
                    .args([
                        "zcode_session::session_writer::tests::zcode_store_writer_process",
                        "--exact",
                        "--nocapture",
                        "--test-threads=1",
                    ])
                    .env(ZCODE_STORE_VARIABLE, store)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .spawn()
                    .expect("start ZCode's process");
            let requests = child.stdin.take();
            let answers = std::io::BufReader::new(child.stdout.take().expect("ZCode's stdout"));
            let mut zcode = Self {
                child,
                requests,
                answers: answers.lines(),
            };
            assert_eq!(zcode.answer(), "ready");
            zcode
        }

        /// ZCode's next answer, without [`ZCODE_SAYS`].
        fn answer(&mut self) -> String {
            self.answers
                .by_ref()
                .map_while(Result::ok)
                // libtest prints the test's name first, on the same line.
                .find_map(|line| Some(line.split_once(ZCODE_SAYS)?.1.trim().to_string()))
                .expect("ZCode's process answered")
        }

        /// [`write_and_checkpoint`] in ZCode's process.
        fn write_and_checkpoint(&mut self) -> (i64, i64, i64) {
            use std::io::Write as _;
            let requests = self.requests.as_mut().expect("ZCode's stdin");
            writeln!(requests, "write")
                .and_then(|()| requests.flush())
                .expect("ask ZCode to write");
            let answer = self.answer();
            let row: Vec<i64> = answer
                .split_whitespace()
                .map(|number| number.parse().expect("a checkpoint number"))
                .collect();
            match row[..] {
                [busy, log, checkpointed] => (busy, log, checkpointed),
                _ => panic!("ZCode answered {answer:?}, not a checkpoint row"),
            }
        }
    }

    impl Drop for ZcodeProcess {
        fn drop(&mut self) {
            // Closing its stdin ends ZCode, which closes the store.
            drop(self.requests.take());
            let _ = self.child.wait();
        }
    }

    /// The ZCode of [`ZcodeProcess`]; without [`ZCODE_STORE_VARIABLE`], it
    /// does nothing. It runs on the store ([`run_as_zcode`]), says `ready`,
    /// answers each `write` line with the row of [`write_and_checkpoint`],
    /// and closes the store when its stdin closes.
    #[test]
    #[serial_test::parallel(env)]
    fn zcode_store_writer_process() {
        use std::io::{BufRead as _, Write as _};
        let Some(store) = std::env::var_os(ZCODE_STORE_VARIABLE) else {
            return;
        };
        let say = |said: &str| {
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "{ZCODE_SAYS} {said}")
                .and_then(|()| stdout.flush())
                .expect("answer");
        };
        let zcode = Connection::open(&store).expect("ZCode's connection");
        run_as_zcode(&zcode);
        say("ready");
        for request in std::io::stdin().lock().lines().map_while(Result::ok) {
            if request.trim() == "write" {
                let (busy, log, checkpointed) = write_and_checkpoint(&zcode);
                say(&format!("{busy} {log} {checkpointed}"));
            }
        }
    }

    /// [`zcode_writer_stages_one_snapshot_of_a_store_written_meanwhile`] with
    /// ZCode in its own process, as it runs ([`ZcodeProcess`]): the copy reads
    /// the `-wal` through a read-only `-shm`, and ZCode's checkpoint comes
    /// from another process.
    #[test]
    #[serial_test::parallel(env)]
    fn zcode_writer_stages_one_snapshot_of_a_store_another_process_writes() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let log = test_log("zcode_writer_stages_one_snapshot_of_a_store_another_process_writes");
        let home = tempfile::tempdir().expect("tempdir");
        let store = recorded_store(home.path());
        let zcode = Rc::new(RefCell::new(ZcodeProcess::start(&store)));
        // Read without side files, as the copy does, so that this process
        // maps no writable `-shm` the copy would share.
        let read = || {
            let conn = open_foreign_sqlite(&store, ForeignOpenOptions::new().without_side_files())
                .expect("read the store");
            store_rows(&conn)
        };
        let before = read();
        let checkpoint: Rc<RefCell<Option<(i64, i64, i64)>>> = Rc::default();
        {
            let zcode = Rc::clone(&zcode);
            let checkpoint = Rc::clone(&checkpoint);
            let write = move || {
                *checkpoint.borrow_mut() = Some(zcode.borrow_mut().write_and_checkpoint());
            };
            WHILE_STAGING.with(|seam| seam.set(Some(Box::new(write))));
        }
        let staged =
            ZcodeSessionWriter::with_staged_store(StoreSource::Recorded(&store), |_| Ok(()));
        // Clear the seam even if staging never reached it.
        WHILE_STAGING.with(|seam| seam.set(None));
        let after = read();
        drop(zcode);
        let checkpoint = checkpoint.borrow_mut().take();
        let staged = staged.map(|bytes| integrity_and_rows(&bytes));
        std::fs::write(
            &log,
            format!(
                "before: {before:#?}\nafter: {after:#?}\ncheckpoint (busy, log, \
                 checkpointed): {checkpoint:?}\nstaged (integrity_check, rows): {staged:#?}\n"
            ),
        )
        .expect("write test log");
        let checkpoint = checkpoint.expect("ZCode wrote while the store was staged");
        assert!(
            after != before,
            "the write added a session; log: {}",
            log.display()
        );
        let (integrity, staged) = staged.expect("stage the store");
        assert_eq!(integrity, "ok", "log: {}", log.display());
        assert!(
            staged == before || staged == after,
            "the staged copy holds the rows of no moment of the store (rows per table: staged \
             {:?}, before the write {:?}, after it {:?}); log: {}",
            row_counts(&staged),
            row_counts(&before),
            row_counts(&after),
            log.display()
        );
        assert_eq!(
            checkpoint.0,
            1,
            "the checkpoint ran while the copy held its snapshot; log: {}",
            log.display()
        );
        assert!(
            staged == before,
            "the staged copy is the store before the write; log: {}",
            log.display()
        );
    }

    /// A store whose `-wal` lost its `-shm` (deleted, or left out of a copy)
    /// cannot have that `-wal` read by an open that writes nothing beside it.
    /// Staging it must not leave out the rows of that `-wal` without a word:
    /// the staged copy holds them, or staging fails, naming the `-wal`.
    #[test]
    #[serial_test::parallel(env)]
    fn zcode_writer_never_stages_a_store_without_the_rows_of_its_wal() {
        let log = test_log("zcode_writer_never_stages_a_store_without_the_rows_of_its_wal");
        let home = tempfile::tempdir().expect("tempdir");
        let (live, zcode) = live_store(home.path());
        let rows = store_rows(&zcode);
        // ZCode is idle: its main file and its `-wal` are one state of the
        // store. Copy them without the `-shm`.
        let without_shm = home.path().join("without-shm");
        std::fs::create_dir_all(&without_shm).expect("create the copy's directory");
        for name in ["db.sqlite", "db.sqlite-wal"] {
            std::fs::copy(live.with_file_name(name), without_shm.join(name))
                .expect("copy a store file");
        }
        drop(zcode);
        let store = without_shm.join("db.sqlite");
        let staged =
            ZcodeSessionWriter::with_staged_store(StoreSource::Recorded(&store), |_| Ok(()))
                .map(|bytes| integrity_and_rows(&bytes));
        std::fs::write(
            &log,
            format!("store: {rows:#?}\nstaged (integrity_check, rows): {staged:#?}\n"),
        )
        .expect("write test log");
        match staged {
            Ok((integrity, staged)) => {
                assert_eq!(integrity, "ok", "log: {}", log.display());
                assert!(
                    staged == rows,
                    "the staged copy left out rows (rows per table: staged {:?}, store {:?}); \
                     log: {}",
                    row_counts(&staged),
                    row_counts(&rows),
                    log.display()
                );
            }
            Err(error) => assert!(
                error.to_string().contains("-wal"),
                "staging failed without naming the -wal: {error}; log: {}",
                log.display()
            ),
        }
    }

    /// A failed backup step is reported by its result code, not by the
    /// message rusqlite reads with it (the destination's previous one).
    #[test]
    #[serial_test::parallel(env)]
    fn zcode_writer_reports_a_failed_backup_step_by_its_code() {
        let message = backup_step_error(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
            Some("not an error".to_string()),
        ));
        assert!(message.contains("full"), "{message}");
        assert!(!message.contains("not an error"), "{message}");
    }

    /// An injected message is the session's last user prompt.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn zcode_writer_injects_a_user_message() {
        let log = test_log("zcode_writer_injects_a_user_message");
        let work = tempfile::tempdir().expect("tempdir");
        let timeline = timeline(work.path());
        let writer = ZcodeSessionWriter::new();
        let mut content =
            writer.generate_session_file(&timeline, 3, &timeline.session).expect("generate");
        writer.inject_message(&mut content, "Carry on.").expect("inject");
        assert!(content.verify_checksum());
        let summaries = read_back(&content.bytes, SESSION_ID, &log).await;
        let mut expected = full_history()[..3].to_vec();
        expected.push("user Carry on.".to_string());
        assert_eq!(summaries, expected, "log: {}", log.display());
    }

    /// Ids, titles and projects follow ZCode's forms.
    #[test]
    #[serial_test::parallel(env)]
    fn zcode_writer_ids_follow_zcode_forms() {
        // ZCode's own `msg_mwv8exsk_…` was made at 1795557230228 ms.
        let id = zcode_row_id("msg", 1_795_557_230_228);
        assert!(id.starts_with("msg_mwv8exsk_"), "{id}");
        let time = id.split('_').nth(1).expect("a time field");
        assert_eq!(i64::from_str_radix(time, 36).ok(), Some(1_795_557_230_228));
        assert_eq!(project_id("/tmp/A b//c"), "proj_tmp-a-b-c");
        assert_eq!(project_id("///"), "proj_default");
        assert_eq!(title_from_input("  say \n ok "), "say ok");
        assert_eq!(
            title_from_input(&"x".repeat(70)),
            format!("{}...", "x".repeat(57))
        );
        let mut metadata = SessionMetadata::new("ses_wrong".to_string(), PathBuf::from("/"));
        let fresh = ZcodeSessionWriter::resolve_session_id(&metadata);
        assert!(
            fresh.starts_with("sess_") && fresh != "ses_wrong",
            "{fresh}"
        );
        metadata.session_id = SESSION_ID.to_string();
        assert_eq!(
            ZcodeSessionWriter::resolve_session_id(&metadata),
            SESSION_ID
        );
        assert_eq!(map_tool_name_to_zcode("read_file"), "Read");
        assert_eq!(map_tool_name_to_zcode("Bash"), "Bash");
    }

    /// The ZCode M10 verification test `zcode_session_fork_resume`.
    ///
    /// The real binary resumes a trimmed copy of a written store: the store
    /// is built on the binary's own schema template, trimmed before the second
    /// turn, and `zcode --resume <id> --prompt …` sends the model the first
    /// turn (prompt, `Read` call, its result and the reply) followed by the new
    /// prompt, and not the trimmed turn. Tracked skip without a binary.
    #[cfg(feature = "zcode")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn zcode_session_fork_resume() {
        use crate::zcode::test_support::{
            AnthropicSseResponder, TestLog, base_config, zcode_binary,
        };
        use crate::zcode::{ZcodeAgent, ZcodeLaunchMode};

        let log = TestLog::new("zcode_session_fork_resume");
        let Some((binary, _pinned)) = zcode_binary() else {
            ci_skip_tracker::skip_void!(
                "`zcode` (Z.ai ZCode) is not on PATH and AH_ZCODE_BINARY is unset; it is built \
                 from source until the ZCode campaign's M15 packages it"
            );
        };
        let template = match super::super::schema_template_from_binary(
            &binary,
            super::super::SCHEMA_TEMPLATE_TIMEOUT,
        ) {
            Ok(template) => template,
            Err(e) => ci_skip_tracker::skip_void!(&format!(
                "{} built no ZCode schema template ({e:#}); set AH_ZCODE_BINARY to a CLI built \
                 from source",
                binary.display()
            )),
        };
        let home = tempfile::tempdir().expect("tempdir");
        let work = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            work.path().join("notes.txt"),
            "The code word is marigold.\n",
        )
        .expect("notes");
        let timeline = timeline(work.path());
        let writer = ZcodeSessionWriter::with_schema_template(template);
        let full = writer
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("generate");
        let store = home.path().join(super::super::schema_template::STORE_RELATIVE);
        std::fs::create_dir_all(store.parent().expect("store directory")).expect("mkdir");
        std::fs::write(&store, &full.bytes).expect("write the recorded store");
        // Fork before the second prompt (event 5).
        let trimmed = writer.trim_session_file(&store, 5, &timeline).expect("trim");
        std::fs::write(&store, &trimmed.bytes).expect("write the fork");

        let responder = AnthropicSseResponder::start();
        let config = base_config(home.path(), work.path())
            .prompt("Carry on from the fork.")
            .model(MODEL)
            .api_server(responder.url.clone());
        let agent = ZcodeAgent::with_binary(binary.to_string_lossy());
        let mut cmd = agent
            .prepare_launch_mode(
                config,
                ZcodeLaunchMode::Prompt {
                    resume: Some(SESSION_ID.to_string()),
                },
            )
            .await
            .expect("prepare the resume");
        cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);
        let output =
            match tokio::time::timeout(std::time::Duration::from_secs(180), cmd.output()).await {
                Ok(Ok(output)) => output,
                Ok(Err(e)) => log.fail(&format!("spawn zcode: {e}")),
                Err(_) => log.fail("zcode did not finish within 180 s"),
            };
        log.record("status", &format!("{:?}", output.status));
        log.record("stdout", &String::from_utf8_lossy(&output.stdout));
        log.record("stderr", &String::from_utf8_lossy(&output.stderr));
        log.check(output.status.success(), "the resumed turn succeeds");
        let requests = responder.requests.lock().expect("requests").clone();
        log.check(!requests.is_empty(), "the endpoint saw a model request");
        let body: Value = serde_json::from_str(&requests[0].1).unwrap_or_default();
        log.record(
            "request",
            &serde_json::to_string_pretty(&body["messages"]).unwrap_or_default(),
        );
        // The provider history, flattened to its text, call and result blocks.
        let mut blocks = Vec::new();
        for message in body["messages"].as_array().into_iter().flatten() {
            let role = message["role"].as_str().unwrap_or_default();
            let content = match &message["content"] {
                Value::String(text) => vec![json!({"type": "text", "text": text})],
                Value::Array(blocks) => blocks.clone(),
                _ => Vec::new(),
            };
            for block in content {
                match block["type"].as_str() {
                    Some("text") => blocks.push(format!(
                        "{role} text {}",
                        block["text"].as_str().unwrap_or("")
                    )),
                    Some("tool_use") => blocks.push(format!("{role} tool_use {}", block["name"])),
                    Some("tool_result") => {
                        blocks.push(format!("{role} tool_result {}", block["content"]))
                    }
                    _ => {}
                }
            }
        }
        log.record("blocks", &format!("{blocks:#?}"));
        let position = |needle: &str| blocks.iter().position(|b| b.contains(needle));
        let order = [
            position("user text What is the code word in notes.txt?"),
            position("assistant tool_use \"Read\""),
            position("tool_result"),
            position("assistant text The code word is marigold."),
            position("user text Carry on from the fork."),
        ];
        log.check(
            order.iter().all(Option::is_some) && order.windows(2).all(|w| w[0] < w[1]),
            &format!("the fork's history precedes the new prompt, in order: {order:?}"),
        );
        log.check(
            position("marigold").is_some_and(|i| {
                blocks[i].contains("tool_result") || blocks[i].contains("assistant")
            }),
            "the tool result carries the file",
        );
        log.check(
            position("Spell it backwards.").is_none(),
            "the trimmed turn is not sent",
        );
    }
}
