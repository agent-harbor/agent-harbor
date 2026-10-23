// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cursor Session File Watcher
//!
//! [`CursorSessionWatcher`] reads Cursor's sessions (the CLI `cursor-agent`
//! and the Cursor IDE) from any of their three sources
//! ([`crate::cursor_session`]):
//!
//! - a CLI conversation store, `~/.cursor/chats/<md5(cwd)>/<id>/store.db`,
//!   rendered as records by [`crate::cursor_session::cli_store`];
//! - one conversation of the IDE store
//!   (`<Cursor user dir>/globalStorage/state.vscdb`), pinned by its
//!   `composerId` ([`CursorSessionWatcher::new_pinned`]), rendered by
//!   [`crate::cursor_session::ide_store`];
//! - an agent transcript, `~/.cursor/projects/<slug>/agent-transcripts/<id>/<id>.jsonl`,
//!   read line by line.
//!
//! # Record conversion
//!
//! A store record of type `message` holds one model message (the AI SDK
//! `CoreMessage` shape, [`crate::cursor_session::message`]):
//!
//! | message | converts to |
//! |-|-|
//! | `user` | `UserMessage` with the prompt (`<user_query>`, injected context set aside, attachments as markers) |
//! | `assistant` `text` / `reasoning` parts | `AgentMessage` (reasoning as thinking) |
//! | `assistant` `tool-call` part | `ToolUse` (`toolName`, `toolCallId`, `args`) |
//! | `tool` `tool-result` part | `ToolResult` for its `toolCallId` |
//! | `system` | nothing: Cursor's instructions (`instructions`) |
//! | a compaction summary (`providerOptions.cursor.isSummary`) | nothing: the archived messages it summarizes are read (`compaction-summary`) |
//! | `origin: "unreferenced"` | nothing: a superseded copy no checkpoint reaches (`superseded`) |
//! | a user message of injected context only | nothing (`injected-context`) |
//! | `redacted-reasoning` only | nothing (`unreadable-reasoning`) |
//!
//! A `session` record converts to a `SessionHeader` (the conversation id, the
//! working directory, and the model, title and mode as metadata). A
//! `subagent` record names a sub-agent conversation (`session-metadata`); its
//! messages' events carry the sub-agent's parent tool call as
//! `sub_agent_id`. An IDE `bubble` converts like a message: `type` 1 is the
//! user's `text`, `type` 2 the assistant's `text`, `thinking.text` and
//! `toolFormerData` (a call with its result). A transcript line
//! (`{"role", "message": {"content": [text | tool_use]}}`) converts the same
//! way, its calls without results (the transcript has none);
//! `{"type": "turn_ended"}` is a `turn-boundary`.
//!
//! Records not converted by design are handed on as `Unknown` events with
//! their raw record, under the reason [`CursorSessionWatcher::no_event_reason`]
//! names; a `missing_blob`, `undecodable_blob` or `missing_bubble` record (a
//! store that lost part of its conversation) is `Unknown` with no reason.
//! Records without a time of their own (the model messages record none; a
//! user message takes its turn's start time when the store has one) take the
//! time of the latest record that has one; a transcript's records, which have
//! none, the time the transcript was last written.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IgnoredRecordReason, IncrementalJsonlParser,
    SessionEntryType, SessionFileEvent, SessionFileWatcher, SessionWatcherError,
    SessionWatcherResult, SqliteStoreSession,
};
use crate::cursor_session::{
    self, CliReadMode, CursorRecord, CursorSourceKind, CursorStoreError, message,
};

/// What one record converts to.
#[derive(Debug, Clone, PartialEq)]
struct Conversion {
    entries: Vec<SessionEntryType>,
    /// Why the record converts to no event, when that is by design.
    reason: Option<IgnoredRecordReason>,
}

impl Conversion {
    fn events(entries: Vec<SessionEntryType>) -> Self {
        Self {
            entries,
            reason: None,
        }
    }

    /// A record not converted by design: one `Unknown` event keeps it.
    fn ignored(reason: IgnoredRecordReason) -> Self {
        Self {
            entries: vec![SessionEntryType::Unknown {
                description: format!("cursor record not converted: {}", reason.as_str()),
            }],
            reason: Some(reason),
        }
    }

    /// A record the reader does not convert, without a reason.
    fn unknown(description: impl Into<String>) -> Self {
        Self {
            entries: vec![SessionEntryType::Unknown {
                description: description.into(),
            }],
            reason: None,
        }
    }

    /// `entries`, or `reason` when there are none.
    fn or_ignored(entries: Vec<SessionEntryType>, reason: IgnoredRecordReason) -> Self {
        if entries.is_empty() {
            Self::ignored(reason)
        } else {
            Self::events(entries)
        }
    }
}

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.trim().is_empty())
}

/// A JSON value that may be a JSON document in a string (tool arguments and
/// results are both, depending on the release).
fn json_or_text(value: Option<&Value>) -> Value {
    match value {
        Some(Value::String(text)) => {
            serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.clone()))
        }
        Some(other) => other.clone(),
        None => json!({}),
    }
}

/// The text of a tool result value: a string as it is, anything else as JSON.
fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Convert one model message.
fn convert_message(message: &Value) -> Conversion {
    let role = message.get("role").and_then(Value::as_str).unwrap_or_default();
    if role == "system" {
        return Conversion::ignored(IgnoredRecordReason::Instructions);
    }
    if message::is_summary(message) {
        return Conversion::ignored(IgnoredRecordReason::CompactionSummary);
    }
    match role {
        "user" => {
            let text = message::user_text(message);
            if text.only_injected_context {
                return Conversion::ignored(IgnoredRecordReason::InjectedContext);
            }
            if text.text.trim().is_empty() {
                return Conversion::ignored(IgnoredRecordReason::EmptyContent);
            }
            Conversion::events(vec![SessionEntryType::UserMessage { content: text.text }])
        }
        "assistant" => convert_assistant_content(message.get("content")),
        "tool" => {
            let mut entries = Vec::new();
            for part in message.get("content").and_then(Value::as_array).into_iter().flatten() {
                if part.get("type").and_then(Value::as_str) != Some("tool-result") {
                    continue;
                }
                let content = match part.get("output") {
                    // AI SDK 5 names it `output` (`{type: "text", value}`).
                    Some(output) if part.get("result").is_none() => {
                        output.get("value").map(value_text).unwrap_or_else(|| value_text(output))
                    }
                    _ => message::tool_result_text(part),
                };
                entries.push(SessionEntryType::ToolResult {
                    tool_id: text_of(part, "toolCallId").unwrap_or_default().to_string(),
                    content,
                    is_error: message::tool_result_is_error(message, part),
                });
            }
            Conversion::or_ignored(entries, IgnoredRecordReason::EmptyContent)
        }
        _ => Conversion::unknown(format!("cursor message with role {role:?}")),
    }
}

/// Convert an assistant message's content, in part order.
fn convert_assistant_content(content: Option<&Value>) -> Conversion {
    let parts = match content {
        Some(Value::String(text)) if !text.trim().is_empty() => {
            return Conversion::events(vec![SessionEntryType::AgentMessage {
                content: text.clone(),
                is_thinking: false,
            }]);
        }
        Some(Value::Array(parts)) => parts.as_slice(),
        _ => &[],
    };
    let mut entries = Vec::new();
    let mut redacted = false;
    for part in parts {
        match part.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = text_of(part, "text") {
                    entries.push(SessionEntryType::AgentMessage {
                        content: text.to_string(),
                        is_thinking: false,
                    });
                }
            }
            Some("reasoning") => match text_of(part, "text") {
                Some(text) => entries.push(SessionEntryType::AgentMessage {
                    content: text.to_string(),
                    is_thinking: true,
                }),
                None => redacted = true,
            },
            Some("redacted-reasoning") => redacted = true,
            Some("tool-call") => entries.push(SessionEntryType::ToolUse {
                tool_name: text_of(part, "toolName").unwrap_or("unknown").to_string(),
                tool_id: text_of(part, "toolCallId").map(str::to_string),
                // AI SDK 4 names the arguments `args`, AI SDK 5 `input`.
                args: json_or_text(part.get("args").or_else(|| part.get("input"))),
            }),
            _ => {}
        }
    }
    if entries.is_empty() && redacted {
        return Conversion::ignored(IgnoredRecordReason::UnreadableReasoning);
    }
    Conversion::or_ignored(entries, IgnoredRecordReason::EmptyContent)
}

/// Convert an IDE bubble (see the module docs).
fn convert_bubble(bubble: &Value) -> Conversion {
    match bubble.get("type").and_then(Value::as_i64) {
        Some(1) => {
            let entries = text_of(bubble, "text")
                .map(|text| SessionEntryType::UserMessage {
                    content: text.to_string(),
                })
                .into_iter()
                .collect();
            Conversion::or_ignored(entries, IgnoredRecordReason::EmptyContent)
        }
        Some(2) => {
            let mut entries = Vec::new();
            if let Some(thinking) = bubble.pointer("/thinking/text").and_then(Value::as_str) {
                if !thinking.trim().is_empty() {
                    entries.push(SessionEntryType::AgentMessage {
                        content: thinking.to_string(),
                        is_thinking: true,
                    });
                }
            }
            if let Some(text) = text_of(bubble, "text") {
                entries.push(SessionEntryType::AgentMessage {
                    content: text.to_string(),
                    is_thinking: false,
                });
            }
            if let Some(tool) = bubble.get("toolFormerData").filter(|tool| tool.is_object()) {
                let tool_id = text_of(tool, "toolCallId").map(str::to_string);
                entries.push(SessionEntryType::ToolUse {
                    tool_name: text_of(tool, "name")
                        .map(str::to_string)
                        .or_else(|| tool.get("tool").map(value_text))
                        .unwrap_or_else(|| "unknown".to_string()),
                    tool_id: tool_id.clone(),
                    args: json_or_text(tool.get("rawArgs").or_else(|| tool.get("params"))),
                });
                if let Some(result) = tool.get("result").filter(|result| !result.is_null()) {
                    let status = text_of(tool, "status").unwrap_or_default();
                    entries.push(SessionEntryType::ToolResult {
                        tool_id: tool_id.unwrap_or_default(),
                        content: value_text(&json_or_text(Some(result))),
                        is_error: matches!(status, "error" | "failed" | "cancelled"),
                    });
                }
            }
            Conversion::or_ignored(entries, IgnoredRecordReason::EmptyContent)
        }
        other => Conversion::unknown(format!("cursor bubble of type {other:?}")),
    }
}

/// Convert an agent transcript line (`{"role", "message": {"content"}}`).
fn convert_transcript_line(record: &Value) -> Conversion {
    let role = record.get("role").and_then(Value::as_str).unwrap_or_default();
    let content = record.pointer("/message/content");
    match role {
        "user" => {
            let text =
                message::user_text(&json!({"content": content.cloned().unwrap_or(Value::Null)}));
            if text.only_injected_context {
                return Conversion::ignored(IgnoredRecordReason::InjectedContext);
            }
            let entries = (!text.text.trim().is_empty())
                .then(|| SessionEntryType::UserMessage { content: text.text })
                .into_iter()
                .collect();
            Conversion::or_ignored(entries, IgnoredRecordReason::EmptyContent)
        }
        "assistant" => {
            let mut entries = Vec::new();
            for part in content.and_then(Value::as_array).into_iter().flatten() {
                match part.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = text_of(part, "text") {
                            entries.push(SessionEntryType::AgentMessage {
                                content: text.to_string(),
                                is_thinking: false,
                            });
                        }
                    }
                    Some("tool_use") => entries.push(SessionEntryType::ToolUse {
                        tool_name: text_of(part, "name").unwrap_or("unknown").to_string(),
                        tool_id: text_of(part, "id").map(str::to_string),
                        args: part.get("input").cloned().unwrap_or_else(|| json!({})),
                    }),
                    _ => {}
                }
            }
            Conversion::or_ignored(entries, IgnoredRecordReason::EmptyContent)
        }
        _ => Conversion::unknown(format!("cursor transcript line with role {role:?}")),
    }
}

/// Convert one record (a rendered store record, or a transcript line).
fn convert_record(record: &Value) -> Conversion {
    match record.get("type").and_then(Value::as_str) {
        Some("session") => {
            let mut metadata = serde_json::Map::new();
            for key in [
                "model",
                "title",
                "mode",
                "store",
                "agent_type",
                "cwd_source",
                "gitBranch",
            ] {
                if let Some(value) = record.get(key) {
                    metadata.insert(key.to_string(), value.clone());
                }
            }
            if let Some(uris) = record.get("workspace_uris") {
                metadata.insert("workspace_uris".to_string(), uris.clone());
            }
            Conversion::events(vec![SessionEntryType::SessionHeader {
                session_id: text_of(record, "session_id").unwrap_or_default().to_string(),
                cwd: text_of(record, "cwd").unwrap_or_default().to_string(),
                metadata: Value::Object(metadata),
            }])
        }
        Some("message") => {
            if record.get("origin").and_then(Value::as_str) == Some("unreferenced") {
                return Conversion::ignored(IgnoredRecordReason::Superseded);
            }
            match record.get("message") {
                Some(message) => convert_message(message),
                None => Conversion::unknown("cursor message record without a message"),
            }
        }
        Some("bubble") => match record.get("bubble") {
            Some(bubble) => convert_bubble(bubble),
            None => Conversion::unknown("cursor bubble record without a bubble"),
        },
        Some("subagent") => Conversion::ignored(IgnoredRecordReason::SessionMetadata),
        Some("turn_ended") => Conversion::ignored(IgnoredRecordReason::TurnBoundary),
        Some(kind @ ("missing_blob" | "undecodable_blob" | "missing_bubble")) => {
            Conversion::unknown(format!(
                "cursor store lost part of the conversation: {kind}"
            ))
        }
        Some(kind) => Conversion::unknown(format!("unknown cursor record type {kind:?}")),
        None if record.get("role").is_some() => convert_transcript_line(record),
        None => Conversion::unknown("cursor record without a type"),
    }
}

/// Which source the watcher reads.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    Transcript,
    CliStore,
    /// One composer of the IDE store; `None` reads the most recently updated
    /// one with messages.
    IdeStore(Option<String>),
}

/// State the parse of consecutive records shares.
#[derive(Debug, Default)]
struct ParseState {
    /// The time of the latest record that had one.
    last_time: Option<DateTime<Utc>>,
}

/// Cursor session watcher (see the module docs).
#[derive(Debug)]
pub struct CursorSessionWatcher {
    session_path: PathBuf,
    source: Source,
    running: Arc<AtomicBool>,
    /// A transcript's byte offset; a store's count of records emitted.
    offset: Arc<AtomicU64>,
    /// A store watcher has read everything the store held once; a
    /// transcript watcher has reached the end of the file with nothing left
    /// to turn into a record (a partial last line that does not parse is a
    /// record still being written, and is not waited for).
    store_read: Arc<AtomicBool>,
    parse_failures: Arc<EntryParseFailures>,
    parse_state: Arc<Mutex<ParseState>>,
    /// The source is read once, completely
    /// ([`SessionFileWatcher::prepare_complete_read`]).
    complete_read: bool,
    shutdown_tx: Option<mpsc::Sender<()>>,
}

impl CursorSessionWatcher {
    /// A watcher for one Cursor source; an IDE store reads its most recently
    /// updated conversation.
    pub fn new(session_path: PathBuf) -> Self {
        let source = match CursorSourceKind::of_path(&session_path) {
            Some(CursorSourceKind::CliStore) => Source::CliStore,
            Some(CursorSourceKind::IdeStore) => Source::IdeStore(None),
            _ => Source::Transcript,
        };
        Self::with_source(session_path, source)
    }

    /// A watcher for conversation `composer_id` of the IDE store at
    /// `session_path`.
    pub fn new_pinned(session_path: PathBuf, composer_id: String) -> Self {
        Self::with_source(session_path, Source::IdeStore(Some(composer_id)))
    }

    fn with_source(session_path: PathBuf, source: Source) -> Self {
        Self {
            session_path,
            source,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            store_read: Arc::new(AtomicBool::new(false)),
            parse_failures: EntryParseFailures::new(),
            parse_state: Arc::new(Mutex::new(ParseState::default())),
            complete_read: false,
            shutdown_tx: None,
        }
    }

    /// Why the converter does not convert `record`, when that is a
    /// documented decision (see the module docs); `None` when it converts
    /// the record or does not know it. Depends only on the record.
    pub fn no_event_reason(record: &Value) -> Option<IgnoredRecordReason> {
        convert_record(record).reason
    }

    /// The sessions of an IDE store, for a reader that covers whole stores.
    ///
    /// # Errors
    ///
    /// [`CursorStoreError`] when the store cannot be read.
    pub fn list_sqlite_sessions(path: &Path) -> Result<Vec<SqliteStoreSession>, CursorStoreError> {
        Ok(cursor_session::list_ide_composers(path)?
            .into_iter()
            .map(|composer| SqliteStoreSession {
                id: composer.id,
                cwd: composer.cwd,
                message_count: composer.message_count,
                recorded_times_ms: composer.updated_at_ms.into_iter().collect(),
            })
            .collect())
    }

    /// The records of a store source, rendered (see
    /// [`crate::cursor_session::conversation`]).
    ///
    /// # Errors
    ///
    /// [`CursorStoreError`] when the store cannot be read; a transcript is no
    /// store ([`CursorStoreError::NotAStore`]).
    pub fn read_store_records(
        path: &Path,
        composer_id: Option<&str>,
        complete: bool,
    ) -> Result<Vec<CursorRecord>, CursorStoreError> {
        match CursorSourceKind::of_path(path) {
            Some(CursorSourceKind::CliStore) => {
                let mode = if complete {
                    CliReadMode::Complete
                } else {
                    CliReadMode::Poll
                };
                Ok(cursor_session::read_cli_store(path, mode)?.records)
            }
            Some(CursorSourceKind::IdeStore) => {
                Ok(cursor_session::read_ide_composer(path, composer_id, !complete)?.records)
            }
            _ => Err(CursorStoreError::NotAStore(path.display().to_string())),
        }
    }

    /// Parse one record (a rendered store record or a transcript line) into
    /// zero or more events.
    fn parse_record(
        &self,
        offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let record: Value =
            serde_json::from_str(json_line).map_err(|error| SessionWatcherError::JsonParse {
                offset,
                message: format!("Failed to parse Cursor record: {error}"),
            })?;
        if !record.is_object() {
            return Err(SessionWatcherError::JsonParse {
                offset,
                message: "Cursor record is not a JSON object".to_string(),
            });
        }
        let own_time = record
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
            .map(|stamp| stamp.with_timezone(&Utc));
        let time = {
            let mut state = self.parse_state.lock().unwrap_or_else(|poison| poison.into_inner());
            if own_time.is_some() {
                state.last_time = own_time;
            }
            state.last_time
        };
        let sub_agent_id = record.get("subagent_id").and_then(Value::as_str).map(str::to_string);
        let mut events: Vec<SessionFileEvent> = convert_record(&record)
            .entries
            .into_iter()
            .map(|entry| {
                let mut event = SessionFileEvent::new(
                    format!("cursor-{}", Uuid::new_v4()),
                    entry,
                    offset,
                    AgentType::Cursor,
                );
                event.raw_json = Some(json_line.to_string());
                if let Some(time) = time {
                    event.detected_at = time;
                }
                if let Some(id) = &sub_agent_id {
                    event.sub_agent_id = Some(id.clone());
                }
                event
            })
            .collect();
        super::number_record_parts(&mut events);
        Ok(events)
    }

    /// A second handle on this watcher's state, for its watch task.
    fn sibling(&self) -> Self {
        Self {
            session_path: self.session_path.clone(),
            source: self.source.clone(),
            running: Arc::clone(&self.running),
            offset: Arc::clone(&self.offset),
            store_read: Arc::clone(&self.store_read),
            parse_failures: Arc::clone(&self.parse_failures),
            parse_state: Arc::clone(&self.parse_state),
            complete_read: self.complete_read,
            shutdown_tx: None,
        }
    }

    /// Convert and send `records` whose keys are not in `emitted`. `false`
    /// when the receiver is gone.
    async fn emit_store_records(
        &self,
        records: Vec<CursorRecord>,
        emitted: &mut HashSet<String>,
        skip: bool,
        event_tx: &mpsc::Sender<SessionFileEvent>,
    ) -> bool {
        // The byte offset each record has in the records rendered as JSONL,
        // which is how `ah session-file audit` scans them.
        let mut offset = 0u64;
        for record in records {
            let record_offset = offset;
            offset += record.json.len() as u64 + 1;
            if !emitted.insert(record.key.clone()) {
                continue;
            }
            self.offset.fetch_add(1, Ordering::Relaxed);
            if skip {
                continue;
            }
            match self.parse_record(record_offset, &record.json) {
                Ok(events) => {
                    for event in events {
                        if event_tx.send(event).await.is_err() {
                            return false;
                        }
                    }
                }
                Err(error) => {
                    self.parse_failures.record("CursorSessionWatcher", Some(record_offset), &error);
                }
            }
        }
        true
    }

    /// The watch loop of a store: render it, emit the records not emitted
    /// yet, and mark the store read once a poll found nothing new.
    async fn watch_store_loop(
        watcher: CursorSessionWatcher,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let running = Arc::clone(&watcher.running);
        let composer_id = match &watcher.source {
            Source::IdeStore(id) => id.clone(),
            _ => None,
        };
        let mut emitted: HashSet<String> = HashSet::new();
        let mut skip = start_from_end;
        loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }
            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }
            let path = watcher.session_path.clone();
            let id = composer_id.clone();
            let complete = watcher.complete_read;
            let read = tokio::task::spawn_blocking(move || {
                Self::read_store_records(&path, id.as_deref(), complete)
            })
            .await;
            match read {
                Ok(Ok(records)) => {
                    let new = records.iter().any(|record| !emitted.contains(&record.key));
                    if new
                        && !watcher.emit_store_records(records, &mut emitted, skip, &event_tx).await
                    {
                        running.store(false, Ordering::Relaxed);
                        return;
                    }
                    skip = false;
                    if !new || complete {
                        watcher.store_read.store(true, Ordering::Release);
                    }
                    if complete {
                        // A complete store is read once.
                        while running.load(Ordering::Relaxed) && shutdown_rx.try_recv().is_err() {
                            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                        }
                        running.store(false, Ordering::Relaxed);
                        return;
                    }
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Ok(Err(error)) if watcher.complete_read => {
                    // Nobody writes a complete store, so the read would fail
                    // again: count it, and end the read, which the reader
                    // reports as incomplete.
                    watcher.parse_failures.record("CursorSessionWatcher", None, &error);
                    watcher.store_read.store(true, Ordering::Release);
                    running.store(false, Ordering::Relaxed);
                    return;
                }
                Ok(Err(error)) => {
                    // A live store may be mid-write or locked: retry.
                    warn!(
                        "CursorSessionWatcher: cannot read store {}: {error}",
                        watcher.session_path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Err(join_error) => {
                    warn!("CursorSessionWatcher: store read task failed: {join_error}");
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        }
    }

    /// The watch loop of a transcript: read new lines as they are appended.
    async fn watch_transcript_loop(
        watcher: CursorSessionWatcher,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let running = Arc::clone(&watcher.running);
        let offset = Arc::clone(&watcher.offset);
        let path = watcher.session_path.clone();
        let mut parser = IncrementalJsonlParser::new(0);
        let mut buffer = vec![0u8; 8192];
        let mut file = loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }
            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }
            match File::open(&path).await {
                Ok(file) => break file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    trace!("CursorSessionWatcher: waiting for {}", path.display());
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Err(error) => {
                    warn!(
                        "CursorSessionWatcher: cannot open {}: {error}",
                        path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        };
        // A transcript records no times: its records take the time Cursor
        // last wrote it, an upper bound of every one, rather than the time
        // they are read.
        if let Ok(modified) = file.metadata().await.and_then(|metadata| metadata.modified()) {
            let mut state = watcher.parse_state.lock().unwrap_or_else(|poison| poison.into_inner());
            state.last_time.get_or_insert_with(|| DateTime::<Utc>::from(modified));
        }
        if start_from_end {
            if let Ok(end) = file.seek(SeekFrom::End(0)).await {
                offset.store(end, Ordering::Relaxed);
                parser.reset(end);
            }
        }
        // The parser's offset is where the next read starts; the progress
        // marker (`offset`) stops before a buffered partial line, so that a
        // complete read waits for its last record (see below) to be sent.
        loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }
            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }
            let position = parser.offset();
            if let Err(error) = file.seek(SeekFrom::Start(position)).await {
                warn!(
                    "CursorSessionWatcher: cannot seek {}: {error}",
                    path.display()
                );
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }
            let lines = match file.read(&mut buffer).await {
                Ok(0) => {
                    // Cursor writes a whole transcript without a trailing
                    // newline, so its last record ends the file unterminated.
                    if let Some(line) = parser.take_complete_partial_line() {
                        vec![line]
                    } else {
                        watcher.store_read.store(true, Ordering::Release);
                        // An atomically replaced or truncated transcript is
                        // reopened at the last safe offset.
                        match super::reopen_session_file_if_size_changed(&path, &file, position)
                            .await
                        {
                            Ok(Some((reopened, resume))) => {
                                file = reopened;
                                parser.reset(resume);
                                offset.store(resume, Ordering::Relaxed);
                            }
                            Ok(None) | Err(_) => tokio::time::sleep(DEFAULT_POLL_INTERVAL).await,
                        }
                        continue;
                    }
                }
                Ok(read) => {
                    watcher.store_read.store(false, Ordering::Release);
                    parser.parse_new_content(&buffer[..read])
                }
                Err(error) => {
                    warn!(
                        "CursorSessionWatcher: cannot read {}: {error}",
                        path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                    continue;
                }
            };
            for (line_offset, line) in lines {
                match watcher.parse_record(line_offset, &line) {
                    Ok(events) => {
                        for event in events {
                            if event_tx.send(event).await.is_err() {
                                running.store(false, Ordering::Relaxed);
                                return;
                            }
                        }
                    }
                    Err(error) => watcher.parse_failures.record(
                        "CursorSessionWatcher",
                        Some(line_offset),
                        &error,
                    ),
                }
            }
            offset.store(parser.complete_offset(), Ordering::Relaxed);
        }
    }
}

/// Dropping a running watcher ends its watch task; see
/// [`super::signal_watch_task_stop`].
impl Drop for CursorSessionWatcher {
    fn drop(&mut self) {
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for CursorSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Cursor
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
        let watcher = self.sibling();
        match self.source {
            Source::Transcript => {
                tokio::spawn(Self::watch_transcript_loop(
                    watcher,
                    event_tx,
                    shutdown_rx,
                    start_from_end,
                ));
            }
            Source::CliStore | Source::IdeStore(_) => {
                tokio::spawn(Self::watch_store_loop(
                    watcher,
                    event_tx,
                    shutdown_rx,
                    start_from_end,
                ));
            }
        }
        debug!(
            "CursorSessionWatcher: started watching {}",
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
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    fn current_offset(&self) -> u64 {
        self.offset.load(Ordering::Relaxed)
    }

    /// A transcript is caught up at its end byte; a store once a poll found
    /// no record it had not emitted (its offset counts records, not bytes).
    fn is_caught_up(&self) -> bool {
        match self.source {
            Source::Transcript => {
                super::byte_offset_reached_end(&self.session_path, self.current_offset())
            }
            Source::CliStore | Source::IdeStore(_) => self.store_read.load(Ordering::Acquire),
        }
    }

    /// A store as [`Self::is_caught_up`]; a transcript once it is caught up,
    /// or once the watcher reached its end with only an unfinished partial
    /// line left, which a complete read does not wait for.
    fn has_read_to_end(&self) -> bool {
        match self.source {
            Source::Transcript => self.is_caught_up() || self.store_read.load(Ordering::Acquire),
            Source::CliStore | Source::IdeStore(_) => self.is_caught_up(),
        }
    }

    fn entry_parse_failures(&self) -> Option<Arc<EntryParseFailures>> {
        Some(Arc::clone(&self.parse_failures))
    }

    fn prepare_complete_read(&mut self) {
        self.complete_read = true;
    }
}

#[cfg(test)]
#[path = "cursor_tests.rs"]
mod tests;
