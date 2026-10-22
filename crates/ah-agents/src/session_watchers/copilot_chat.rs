// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VS Code Copilot Chat Session File Watcher
//!
//! [`CopilotChatSessionWatcher`] reads one VS Code chat session
//! (`workspaceStorage/<id>/chatSessions/<session>.json` or `.jsonl`, or the
//! global `emptyWindowChatSessions/`; see [`crate::copilot_chat_session`]),
//! rendered as records by [`crate::copilot_chat_session::render`], and
//! converts them:
//!
//! | record | converts to |
//! |-|-|
//! | `session` | `SessionHeader` (the session id, the workspace folder; title, model, store as metadata) |
//! | `request` | `UserMessage`: the prompt, then one `[attachment: <kind> <name> <file>]` line per attachment |
//! | `markdown` | `AgentMessage` |
//! | `thinking` | `AgentMessage` (thinking) |
//! | `tool_call` | `ToolUse` (`tool_id`, `tool_call_id`, `args`), then `ToolResult` when it has a result |
//! | `references` | nothing: the files given to the model as context (`injected-context`) |
//! | `error` | nothing: the error the view showed (`error-notice`) |
//! | `response_part` | nothing, for the kinds [`crate::copilot_chat_session::render::ignored_part_reason`] names; else `Unknown` |
//! | `rejected_log_entries` | `Unknown`, with no reason: log lines that did not apply, whose content is lost |
//!
//! Records not converted by design are handed on as `Unknown` events with
//! their raw record, under the reason [`CopilotChatSessionWatcher::no_event_reason`]
//! names; a response part of a kind the reader does not know is `Unknown`
//! with no reason. A record takes its own time (`timestamp`), else that of
//! the latest record that had one.
//!
//! VS Code rewrites a flat session file whole and appends to a log, so a
//! live watcher renders the file again whenever its size or modification
//! time changes, and emits the records it has not emitted yet (by
//! [`crate::copilot_chat_session::CopilotChatRecord::key`]). A record that
//! changed since it was emitted emits what it converts to that was not
//! emitted for it yet ([`newly_converted`]): a markdown run that streamed
//! more text is emitted again whole, as the Gemini CLI watcher re-emits a
//! message appended again with more in it; a tool call whose result arrived
//! emits its `ToolResult` once, and never its `ToolUse` again. A complete
//! read sees every record once, in its final form.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tracing::{debug, warn};
use uuid::Uuid;

use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IgnoredRecordReason, SessionEntryType,
    SessionFileEvent, SessionFileWatcher, SessionWatcherError, SessionWatcherResult,
};
use crate::copilot_chat_session::{self, CopilotChatError, CopilotChatRecord, render};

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
                description: format!("copilot chat record not converted: {}", reason.as_str()),
            }],
            reason: Some(reason),
        }
    }

    fn unknown(description: impl Into<String>) -> Self {
        Self {
            entries: vec![SessionEntryType::Unknown {
                description: description.into(),
            }],
            reason: None,
        }
    }

    /// `entry`, or empty content when there is none.
    fn one_or_empty(entry: Option<SessionEntryType>) -> Self {
        match entry {
            Some(entry) => Self::events(vec![entry]),
            None => Self::ignored(IgnoredRecordReason::EmptyContent),
        }
    }
}

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.trim().is_empty())
}

/// The user message of a `request` record: the prompt, then a marker per
/// attachment (its content is not in the session; only what it was).
fn user_message(record: &Value) -> Option<String> {
    let mut content = record.get("text").and_then(Value::as_str).unwrap_or_default().to_string();
    for attachment in record.get("attachments").and_then(Value::as_array).into_iter().flatten() {
        let words: Vec<&str> = ["kind", "name", "uri"]
            .into_iter()
            .filter_map(|key| text_of(attachment, key))
            .collect();
        if words.is_empty() {
            continue;
        }
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(&format!("[attachment: {}]", words.join(" ")));
    }
    (!content.trim().is_empty()).then_some(content)
}

/// Convert one rendered record (see the module docs).
fn convert_record(record: &Value) -> Conversion {
    match record.get("type").and_then(Value::as_str) {
        Some("session") => {
            let mut metadata = Map::new();
            for key in [
                "title",
                "model",
                "workspace_uri",
                "responder",
                "initial_location",
                "store",
                "store_format",
                "format_version",
            ] {
                if let Some(value) = record.get(key).filter(|value| !value.is_null()) {
                    metadata.insert(key.to_string(), value.clone());
                }
            }
            Conversion::events(vec![SessionEntryType::SessionHeader {
                session_id: text_of(record, "session_id").unwrap_or_default().to_string(),
                cwd: text_of(record, "cwd").unwrap_or_default().to_string(),
                metadata: Value::Object(metadata),
            }])
        }
        Some("request") => Conversion::one_or_empty(
            user_message(record).map(|content| SessionEntryType::UserMessage { content }),
        ),
        Some("markdown") => Conversion::one_or_empty(text_of(record, "text").map(|text| {
            SessionEntryType::AgentMessage {
                content: text.to_string(),
                is_thinking: false,
            }
        })),
        Some("thinking") => Conversion::one_or_empty(text_of(record, "text").map(|text| {
            SessionEntryType::AgentMessage {
                content: text.to_string(),
                is_thinking: true,
            }
        })),
        Some("tool_call") => {
            let tool_id = text_of(record, "tool_call_id")
                .or_else(|| text_of(record, "model_call_id"))
                .map(str::to_string);
            let mut entries = vec![SessionEntryType::ToolUse {
                tool_name: text_of(record, "tool_id").unwrap_or("unknown").to_string(),
                tool_id: tool_id.clone(),
                args: record.get("args").cloned().unwrap_or_else(|| json!({})),
            }];
            if let Some(result) = record.get("result").and_then(Value::as_str) {
                entries.push(SessionEntryType::ToolResult {
                    tool_id: tool_id.unwrap_or_default(),
                    content: result.to_string(),
                    is_error: record.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                });
            }
            Conversion::events(entries)
        }
        Some("references") => Conversion::ignored(IgnoredRecordReason::InjectedContext),
        Some("error") => Conversion::ignored(IgnoredRecordReason::ErrorNotice),
        Some("response_part") => {
            let kind = record.get("kind").and_then(Value::as_str).unwrap_or("<none>");
            match render::ignored_part_reason(kind) {
                Some(reason) => Conversion::ignored(reason),
                None => Conversion::unknown(format!("copilot chat response part of kind {kind:?}")),
            }
        }
        Some("rejected_log_entries") => Conversion::unknown(format!(
            "{} copilot chat session log entries did not apply; their content is lost",
            record.get("count").and_then(Value::as_u64).unwrap_or_default()
        )),
        Some(kind) => Conversion::unknown(format!("unknown copilot chat record type {kind:?}")),
        None => Conversion::unknown("copilot chat record without a type"),
    }
}

/// What a live watcher emitted for one record key: the record as it was
/// last rendered, and every entry emitted for it.
#[derive(Debug, Default)]
struct EmittedRecord {
    json: String,
    entries: Vec<SessionEntryType>,
}

/// Whether `entry`, converted from a record that changed since it was
/// emitted, is news: a message whose text differs from every text emitted
/// for that record (a streaming markdown run grown, emitted again whole),
/// or a call, result or header of which none was emitted for it (a result
/// that arrived after its call). A call whose arguments changed (the model
/// rounds a finished turn records) is the same call, not a second one.
fn newly_converted(entry: &SessionEntryType, emitted: &[SessionEntryType]) -> bool {
    let same_variant =
        |other: &SessionEntryType| std::mem::discriminant(other) == std::mem::discriminant(entry);
    match entry {
        SessionEntryType::ToolUse { .. }
        | SessionEntryType::ToolResult { .. }
        | SessionEntryType::SessionHeader { .. } => !emitted.iter().any(same_variant),
        _ => !emitted.contains(entry),
    }
}

/// State the parse of consecutive records shares.
#[derive(Debug, Default)]
struct ParseState {
    /// The time of the latest record that had one.
    last_time: Option<DateTime<Utc>>,
}

/// VS Code Copilot Chat session watcher (see the module docs).
#[derive(Debug)]
pub struct CopilotChatSessionWatcher {
    session_path: PathBuf,
    running: Arc<AtomicBool>,
    /// The number of records emitted.
    offset: Arc<AtomicU64>,
    /// The file has been read once and every record of it emitted.
    read_once: Arc<AtomicBool>,
    parse_failures: Arc<EntryParseFailures>,
    parse_state: Arc<Mutex<ParseState>>,
    /// The file is read once, completely
    /// ([`SessionFileWatcher::prepare_complete_read`]).
    complete_read: bool,
    shutdown_tx: Option<mpsc::Sender<()>>,
}

impl CopilotChatSessionWatcher {
    /// A watcher for one session file.
    pub fn new(session_path: PathBuf) -> Self {
        Self {
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            read_once: Arc::new(AtomicBool::new(false)),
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

    /// The records of the session file at `path`, rendered.
    ///
    /// # Errors
    ///
    /// [`CopilotChatError`] when the file cannot be read or is no session.
    pub fn read_records(path: &Path) -> Result<Vec<CopilotChatRecord>, CopilotChatError> {
        Ok(copilot_chat_session::read_session(path)?.records)
    }

    /// Parse one rendered record into zero or more events.
    fn parse_record(
        &self,
        offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let record: Value =
            serde_json::from_str(json_line).map_err(|error| SessionWatcherError::JsonParse {
                offset,
                message: format!("Failed to parse Copilot Chat record: {error}"),
            })?;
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
        let mut events: Vec<SessionFileEvent> = convert_record(&record)
            .entries
            .into_iter()
            .map(|entry| {
                let mut event = SessionFileEvent::new(
                    format!("copilot-chat-{}", Uuid::new_v4()),
                    entry,
                    offset,
                    AgentType::CopilotChat,
                );
                event.raw_json = Some(json_line.to_string());
                if let Some(time) = time {
                    event.detected_at = time;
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
            running: Arc::clone(&self.running),
            offset: Arc::clone(&self.offset),
            read_once: Arc::clone(&self.read_once),
            parse_failures: Arc::clone(&self.parse_failures),
            parse_state: Arc::clone(&self.parse_state),
            complete_read: self.complete_read,
            shutdown_tx: None,
        }
    }

    /// Convert and send the `records` not emitted yet, and of those that
    /// changed since they were emitted what they newly convert to
    /// ([`newly_converted`]); when `skip`, only note them as emitted.
    /// `false` when the receiver is gone.
    async fn emit_records(
        &self,
        records: Vec<CopilotChatRecord>,
        emitted: &mut HashMap<String, EmittedRecord>,
        skip: bool,
        event_tx: &mpsc::Sender<SessionFileEvent>,
    ) -> bool {
        // The byte offset each record has in the records rendered as JSONL,
        // which is how `ah session-file audit` scans them.
        let mut offset = 0u64;
        for record in records {
            let record_offset = offset;
            offset += record.json.len() as u64 + 1;
            let previous = emitted.entry(record.key.clone()).or_default();
            if previous.json == record.json {
                continue;
            }
            if previous.json.is_empty() {
                self.offset.fetch_add(1, Ordering::Relaxed);
            }
            previous.json = record.json.clone();
            match self.parse_record(record_offset, &record.json) {
                Ok(events) => {
                    for event in events {
                        if !newly_converted(&event.entry_type, &previous.entries) {
                            continue;
                        }
                        previous.entries.push(event.entry_type.clone());
                        if !skip && event_tx.send(event).await.is_err() {
                            return false;
                        }
                    }
                }
                Err(error) => {
                    self.parse_failures.record(
                        "CopilotChatSessionWatcher",
                        Some(record_offset),
                        &error,
                    );
                }
            }
        }
        true
    }

    /// The file's size and modification time, which change whenever VS Code
    /// writes it.
    fn file_stamp(path: &Path) -> Option<(u64, SystemTime)> {
        let metadata = std::fs::metadata(path).ok()?;
        Some((metadata.len(), metadata.modified().ok()?))
    }

    /// The watch loop: render the file whenever it changed, emit the records
    /// not emitted yet.
    async fn watch_loop(
        watcher: CopilotChatSessionWatcher,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let running = Arc::clone(&watcher.running);
        let mut emitted: HashMap<String, EmittedRecord> = HashMap::new();
        let mut skip = start_from_end;
        let mut last_stamp = None;
        loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }
            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }
            let stamp = Self::file_stamp(&watcher.session_path);
            if stamp.is_some() && stamp == last_stamp {
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }
            let path = watcher.session_path.clone();
            let read = tokio::task::spawn_blocking(move || Self::read_records(&path)).await;
            match read {
                Ok(Ok(records)) => {
                    last_stamp = stamp;
                    if !watcher.emit_records(records, &mut emitted, skip, &event_tx).await {
                        running.store(false, Ordering::Relaxed);
                        return;
                    }
                    skip = false;
                    watcher.read_once.store(true, Ordering::Release);
                    if watcher.complete_read {
                        // A complete file is read once.
                        while running.load(Ordering::Relaxed) && shutdown_rx.try_recv().is_err() {
                            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                        }
                        running.store(false, Ordering::Relaxed);
                        return;
                    }
                }
                Ok(Err(error)) if watcher.complete_read => {
                    // Nobody writes a complete file, so the read would fail
                    // again: count it, and end the read, which the reader
                    // reports as incomplete.
                    watcher.parse_failures.record("CopilotChatSessionWatcher", None, &error);
                    watcher.read_once.store(true, Ordering::Release);
                    running.store(false, Ordering::Relaxed);
                    return;
                }
                Ok(Err(error)) => {
                    // A file VS Code is rewriting may be cut short: retry.
                    warn!(
                        "CopilotChatSessionWatcher: cannot read {}: {error}",
                        watcher.session_path.display()
                    );
                }
                Err(join_error) => {
                    warn!("CopilotChatSessionWatcher: read task failed: {join_error}");
                }
            }
            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
        }
    }
}

/// Dropping a running watcher ends its watch task; see
/// [`super::signal_watch_task_stop`].
impl Drop for CopilotChatSessionWatcher {
    fn drop(&mut self) {
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for CopilotChatSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::CopilotChat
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
        tokio::spawn(Self::watch_loop(
            self.sibling(),
            event_tx,
            shutdown_rx,
            start_from_end,
        ));
        debug!(
            "CopilotChatSessionWatcher: started watching {}",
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

    /// Caught up once the file was read and every record emitted (the
    /// offset counts records, not bytes).
    fn is_caught_up(&self) -> bool {
        self.read_once.load(Ordering::Acquire)
    }

    fn has_read_to_end(&self) -> bool {
        self.is_caught_up()
    }

    fn entry_parse_failures(&self) -> Option<Arc<EntryParseFailures>> {
        Some(Arc::clone(&self.parse_failures))
    }

    fn prepare_complete_read(&mut self) {
        self.complete_read = true;
    }
}

#[cfg(test)]
#[path = "copilot_chat_tests.rs"]
mod tests;
