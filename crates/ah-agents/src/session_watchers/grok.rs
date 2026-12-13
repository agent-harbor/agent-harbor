// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Grok Build CLI Session File Watcher
//!
//! This module provides [`GrokSessionWatcher`] for monitoring Grok Build CLI
//! session files and parsing new entries as they're written.
//!
//! # Session File Location
//!
//! Grok session files are stored at:
//! ```text
//! ~/.grok/sessions/<url-encoded-cwd>/<session-uuid>/chat_history.jsonl
//! ```
//!
//! # Entry Format
//!
//! Each line in `chat_history.jsonl` is a JSON object with a `type` field:
//! `system`, `user`, `reasoning`, `assistant`, `tool_result`, or
//! `backend_tool_call` (a tool the xAI API ran on the server side).
//!
//! Tool call IDs in `assistant.tool_calls[].id` and `tool_result.tool_call_id`
//! are the correlation keys for AHR event fusion.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::open_session_file_async;
use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IgnoredRecordReason, IncrementalJsonlParser,
    SessionEntryType, SessionFileEvent, SessionFileWatcher, SessionWatcherError,
    SessionWatcherResult, TailWake,
};

/// Grok Build CLI session file watcher.
///
/// Monitors `chat_history.jsonl` and emits [`SessionFileEvent`]s for user
/// messages, assistant text, reasoning blocks, tool calls, and tool results.
#[derive(Debug)]
pub struct GrokSessionWatcher {
    session_path: PathBuf,
    running: Arc<AtomicBool>,
    offset: Arc<AtomicU64>,
    /// Entries that failed to parse; see [`EntryParseFailures`].
    parse_failures: Arc<EntryParseFailures>,
    /// How the watch loop waits at the end of the file for more
    /// ([`SessionFileWatcher::set_tail_wake`]).
    tail_wake: TailWake,
    shutdown_tx: Option<mpsc::Sender<()>>,
}

/// How a watch loop reads: where it starts and how it waits for more.
struct LoopMode {
    start_from_end: bool,
    tail_wake: TailWake,
}

impl GrokSessionWatcher {
    /// Create a new Grok session watcher for `chat_history.jsonl`.
    pub fn new(session_path: PathBuf) -> Self {
        Self {
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            parse_failures: EntryParseFailures::new(),
            tail_wake: TailWake::polling(),
            shutdown_tx: None,
        }
    }

    /// Parse a Grok `chat_history.jsonl` line into one or more events.
    ///
    /// `assistant` entries with both text and `tool_calls` may produce multiple
    /// events (AgentMessage + ToolUse per call).
    /// Parse a single `chat_history.jsonl` line into session file events.
    pub fn parse_entry(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let value: Value =
            serde_json::from_str(json_line).map_err(|e| SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse Grok chat_history entry: {e}"),
            })?;

        let entry_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("unknown");

        let events = match entry_type {
            "system" => Vec::new(),
            "user" => match user_record_kind(&value) {
                UserRecordKind::Prompt => self.convert_user_entry(&value).into_iter().collect(),
                UserRecordKind::NoEvent(_) => Vec::new(),
                UserRecordKind::UnknownSynthetic(reason) => vec![SessionEntryType::Unknown {
                    description: format!(
                        "Grok synthetic user record of an unknown reason: {reason}"
                    ),
                }],
            },
            "reasoning" => {
                if let Some(entry) = self.convert_reasoning_entry(&value) {
                    vec![entry]
                } else {
                    Vec::new()
                }
            }
            "assistant" => self.convert_assistant_entry(&value),
            "backend_tool_call" => Self::convert_backend_tool_call(&value, line_offset),
            "tool_result" => {
                if let Some(entry) = self.convert_tool_result_entry(&value) {
                    vec![entry]
                } else {
                    Vec::new()
                }
            }
            other => vec![SessionEntryType::Unknown {
                description: format!("Unknown Grok chat_history type: {other}"),
            }],
        };

        let mut file_events = Vec::with_capacity(events.len());
        for entry in events {
            let event_id = format!("grok-{}", Uuid::new_v4());
            let mut event = SessionFileEvent::new(event_id, entry, line_offset, AgentType::Grok);
            event.raw_json = Some(json_line.to_string());
            file_events.push(event);
        }
        super::number_record_parts(&mut file_events);

        Ok(file_events)
    }

    /// Why this reader deliberately converts `record`, one parsed
    /// `chat_history.jsonl` line, to no event, or `None` when it converts
    /// the record or does not know its type
    /// (`docs/research/Grok-Session-File-Format.md` § "Entry types"). The
    /// import audit counts such a record as `ignored` under the reason.
    pub fn no_event_reason(record: &Value) -> Option<IgnoredRecordReason> {
        let text_of = |key: &str| extract_text_blocks(record.get(key).unwrap_or(&Value::Null));
        match record.get("type").and_then(Value::as_str)? {
            "system" => Some(IgnoredRecordReason::Instructions),
            "reasoning" if text_of("summary").is_empty() => {
                Some(IgnoredRecordReason::UnreadableReasoning)
            }
            "user" => match user_record_kind(record) {
                UserRecordKind::NoEvent(reason) => Some(reason),
                UserRecordKind::Prompt | UserRecordKind::UnknownSynthetic(_) => None,
            },
            _ => None,
        }
    }

    /// A tool the xAI API ran itself (Grok 1.0.52 writes `web_search`):
    /// `{"type": "backend_tool_call", "kind": {"tool_type", "id", "status",
    /// "action": {"type", "query", "sources": [{"type", "url"}]}}}`, one
    /// record written when the tool has finished. The record is both the
    /// call and its completion, so it becomes both events, as Codex's hosted
    /// `web_search_call` does: a call of `tool_type` whose arguments are the
    /// action without its sources, and its result, the sources' URLs one per
    /// line (the status when there are none). A record without a
    /// `tool_type` is handed on as `Unknown`.
    fn convert_backend_tool_call(value: &Value, line_offset: u64) -> Vec<SessionEntryType> {
        let kind = value.get("kind");
        let Some(tool_name) = kind
            .and_then(|kind| kind.get("tool_type"))
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
        else {
            return vec![SessionEntryType::Unknown {
                description: "Grok backend_tool_call without a tool_type".to_string(),
            }];
        };
        let field = |key: &str| kind.and_then(|kind| kind.get(key)).and_then(Value::as_str);
        let tool_id = field("id")
            .filter(|id| !id.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("grok-backend-{line_offset}"));
        let mut args = kind
            .and_then(|kind| kind.get("action"))
            .cloned()
            .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
        let sources = args.as_object_mut().and_then(|action| action.remove("sources"));
        let urls: Vec<&str> = sources
            .as_ref()
            .and_then(Value::as_array)
            .map(|sources| {
                sources
                    .iter()
                    .filter_map(|source| source.get("url").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();
        let status = field("status").unwrap_or_default();
        let content = if urls.is_empty() {
            status.to_string()
        } else {
            urls.join("\n")
        };
        vec![
            SessionEntryType::ToolUse {
                tool_name: tool_name.to_string(),
                tool_id: Some(tool_id.clone()),
                args,
            },
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error: matches!(status, "failed" | "error"),
            },
        ]
    }

    fn convert_user_entry(&self, value: &Value) -> Option<SessionEntryType> {
        let content = extract_text_blocks(value.get("content")?);
        if content.is_empty() {
            return None;
        }
        Some(SessionEntryType::UserMessage { content })
    }

    fn convert_reasoning_entry(&self, value: &Value) -> Option<SessionEntryType> {
        let summary = value.get("summary")?;
        let content = extract_text_blocks(summary);
        if content.is_empty() {
            return None;
        }
        Some(SessionEntryType::AgentMessage {
            content,
            is_thinking: true,
        })
    }

    fn convert_assistant_entry(&self, value: &Value) -> Vec<SessionEntryType> {
        let mut entries = Vec::new();

        if let Some(content) = value.get("content").and_then(|v| v.as_str()) {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                entries.push(SessionEntryType::AgentMessage {
                    content: content.to_string(),
                    is_thinking: false,
                });
            }
        }

        if let Some(tool_calls) = value.get("tool_calls").and_then(|v| v.as_array()) {
            for tool_call in tool_calls {
                let tool_name =
                    tool_call.get("name").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
                let tool_id = tool_call.get("id").and_then(|v| v.as_str()).map(str::to_string);
                let args = parse_tool_arguments(tool_call.get("arguments"));

                entries.push(SessionEntryType::ToolUse {
                    tool_name,
                    tool_id,
                    args,
                });
            }
        }

        if entries.is_empty() {
            entries.push(SessionEntryType::Unknown {
                description: "Assistant entry with no text or tool_calls".to_string(),
            });
        }

        entries
    }

    fn convert_tool_result_entry(&self, value: &Value) -> Option<SessionEntryType> {
        let tool_id = value.get("tool_call_id")?.as_str()?.to_string();
        let content = value.get("content").and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let is_error = value.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false);

        Some(SessionEntryType::ToolResult {
            tool_id,
            content,
            is_error,
        })
    }

    async fn watch_loop(
        session_path: PathBuf,
        running: Arc<AtomicBool>,
        offset: Arc<AtomicU64>,
        parse_failures: Arc<EntryParseFailures>,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        mode: LoopMode,
    ) {
        let LoopMode {
            start_from_end,
            tail_wake,
        } = mode;
        let watcher = GrokSessionWatcher {
            session_path: session_path.clone(),
            running: running.clone(),
            offset: offset.clone(),
            parse_failures: Arc::clone(&parse_failures),
            tail_wake: tail_wake.clone(),
            shutdown_tx: None,
        };

        let mut parser = IncrementalJsonlParser::new(0)
            .counting_skipped_lines_in(Arc::clone(&parse_failures), "GrokSessionWatcher");
        let mut buffer = vec![0u8; 8192];

        let mut file = loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }

            match open_session_file_async(&session_path).await {
                Ok(f) => break f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    trace!(
                        "GrokSessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                    tail_wake.wait().await;
                }
                Err(e) => {
                    warn!(
                        "GrokSessionWatcher: Error opening file: {} - {}",
                        session_path.display(),
                        e
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        };

        // The header names the conversation whether or not the file's
        // existing lines are skipped.
        if let Some(header) = session_header_event(&session_path) {
            if event_tx.send(header).await.is_err() {
                running.store(false, Ordering::Relaxed);
                return;
            }
        }

        if start_from_end {
            if let Ok(pos) = file.seek(SeekFrom::End(0)).await {
                offset.store(pos, Ordering::Relaxed);
                parser.reset(pos);
                debug!("GrokSessionWatcher: Starting from end at offset {pos}");
            }
        }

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
                warn!("GrokSessionWatcher: Error seeking: {e}");
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            match file.read(&mut buffer).await {
                Ok(0) => {
                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("GrokSessionWatcher: File truncated, resetting");
                            offset.store(0, Ordering::Relaxed);
                            parser.reset(0);

                            if let Ok(f) = open_session_file_async(&session_path).await {
                                file = f;
                            }
                        } else if metadata.len() > current_offset {
                            debug!(
                                path = %session_path.display(),
                                path_len = metadata.len(),
                                current_offset,
                                "GrokSessionWatcher: path grew while open handle was at EOF, reopening"
                            );

                            if let Ok(f) = open_session_file_async(&session_path).await {
                                file = f;
                            }
                        }
                    }

                    tail_wake.wait().await;
                }
                Ok(bytes_read) => {
                    let data = &buffer[..bytes_read];
                    trace!(
                        "GrokSessionWatcher: Read {bytes_read} bytes at offset {current_offset}"
                    );

                    let lines = parser.parse_new_content(data);

                    for (line_offset, json_line) in lines {
                        match watcher.parse_entry(line_offset, &json_line) {
                            Ok(events) => {
                                for event in events {
                                    if event_tx.send(event).await.is_err() {
                                        running.store(false, Ordering::Relaxed);
                                        return;
                                    }
                                }
                            }
                            Err(e) => {
                                parse_failures.record("GrokSessionWatcher", Some(line_offset), &e);
                            }
                        }
                    }

                    offset.store(parser.offset(), Ordering::Relaxed);
                }
                Err(e) => {
                    warn!("GrokSessionWatcher: Error reading file: {e}");
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;

                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("GrokSessionWatcher: File truncated, resetting");
                            offset.store(0, Ordering::Relaxed);
                            parser.reset(0);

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

/// The `SessionHeader` for the session a `chat_history.jsonl` path names
/// (`.../<session-uuid>/chat_history.jsonl`): Grok writes no header line, and
/// `grok --resume <id>` / `--continue` reopen the same `<session-uuid>`
/// directory (only `--fork-session` copies the history to a new id;
/// `docs/research/Grok-Session-File-Format.md` § "Resume Semantics"), so the
/// directory name identifies the conversation across launches, for the cost
/// lineage of `specs/LLM-Request-Capture.md` LRC-AREQ2. `None` when the
/// directory name is not a UUID.
fn session_header_event(session_path: &Path) -> Option<SessionFileEvent> {
    let session_id = session_path.parent()?.file_name()?.to_str()?;
    Uuid::parse_str(session_id).ok()?;
    Some(SessionFileEvent::new(
        format!("grok-session-{session_id}-{}", Uuid::new_v4()),
        SessionEntryType::SessionHeader {
            session_id: session_id.to_string(),
            cwd: String::new(),
            metadata: serde_json::json!({}),
        },
        0,
        AgentType::Grok,
    ))
}

/// What a `user` record of `chat_history.jsonl` is
/// ([`user_record_kind`]).
#[derive(Debug, Clone, PartialEq, Eq)]
enum UserRecordKind {
    /// Something the user said: converts to a `UserMessage`.
    Prompt,
    /// A record the reader knows and does not convert, for the reason.
    NoEvent(IgnoredRecordReason),
    /// A record Grok wrote itself (`synthetic_reason`) for a reason the
    /// reader does not know: handed on as `Unknown`, so the drift shows.
    UnknownSynthetic(String),
}

/// The opening tag of the block Grok 1.0.77 renders the user's environment
/// and rules into (`<user_info>…</user_info>`, then `<rules>` and
/// `<user_rule>` blocks), sent as a `user` record of its own before the
/// first prompt and again after a compaction. The prompt itself follows in
/// a separate record (`<user_query>…</user_query>`).
const GROK_USER_INFO_TAG: &str = "<user_info>";

/// The opening tag of the user's prompt in Grok 1.0.77 (`<user_query>`).
/// A `<user_info>` record that also holds one is the user's input with its
/// context in front (as Cursor writes it), so it converts: dropping it would
/// lose the prompt.
const GROK_USER_QUERY_TAG: &str = "<user_query>";

/// Tell a `user` record that holds the user's input from one Grok wrote for
/// the model (`docs/research/Grok-Session-File-Format.md` § "Synthetic user
/// records"):
///
/// - no text: `empty-content`;
/// - `synthetic_reason` `system_reminder` (a `<system-reminder>` block,
///   such as the skill or memory listing written right after the system
///   prompt) and `task_completed` (a background task's completion notice):
///   `injected-context`; `project_instructions` (the project's instruction
///   files): `instructions`;
/// - a record whose text opens with `<user_info>` and holds no
///   `<user_query>`: the user's environment and rules, `injected-context`,
///   whatever its `synthetic_reason` (a `compaction_meta` record can be one
///   too);
/// - `synthetic_reason` `compaction_meta` otherwise: the summary that stands
///   in for the compacted history, which converts as written, since the
///   messages it replaces are gone from the file;
/// - any other `synthetic_reason`: unknown.
fn user_record_kind(record: &Value) -> UserRecordKind {
    let text = extract_text_blocks(record.get("content").unwrap_or(&Value::Null));
    if text.trim().is_empty() {
        return UserRecordKind::NoEvent(IgnoredRecordReason::EmptyContent);
    }
    if text.trim_start().starts_with(GROK_USER_INFO_TAG) && !text.contains(GROK_USER_QUERY_TAG) {
        return UserRecordKind::NoEvent(IgnoredRecordReason::InjectedContext);
    }
    match record.get("synthetic_reason") {
        None | Some(Value::Null) => UserRecordKind::Prompt,
        Some(reason) => match reason.as_str().unwrap_or_default() {
            "system_reminder" | "task_completed" => {
                UserRecordKind::NoEvent(IgnoredRecordReason::InjectedContext)
            }
            "project_instructions" => UserRecordKind::NoEvent(IgnoredRecordReason::Instructions),
            "compaction_meta" => UserRecordKind::Prompt,
            other => UserRecordKind::UnknownSynthetic(other.to_string()),
        },
    }
}

/// Extract joined text from Grok content blocks (`[{type, text}, ...]`).
fn extract_text_blocks(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| {
                if block.get("type").and_then(|v| v.as_str()) == Some("text") {
                    block.get("text").and_then(|v| v.as_str())
                } else if block.get("type").and_then(|v| v.as_str()) == Some("summary_text") {
                    block.get("text").and_then(|v| v.as_str())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Parse Grok tool `arguments` which may be a JSON string or object.
fn parse_tool_arguments(arguments: Option<&Value>) -> Value {
    match arguments {
        Some(Value::String(raw)) => crate::session_watchers::parse_embedded_json(raw)
            .unwrap_or_else(|| Value::String(raw.clone())),
        Some(other) => other.clone(),
        None => Value::Object(serde_json::Map::new()),
    }
}

/// Dropping a running watcher ends its watch task; see
/// [`super::signal_watch_task_stop`].
impl Drop for GrokSessionWatcher {
    fn drop(&mut self) {
        if self.shutdown_tx.is_some() {
            self.tail_wake.interrupt();
        }
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for GrokSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Grok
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
        let running = self.running.clone();
        let offset = self.offset.clone();
        let parse_failures = self.parse_failures.clone();
        let mode = LoopMode {
            start_from_end,
            tail_wake: self.tail_wake.clone(),
        };

        tokio::spawn(async move {
            Self::watch_loop(
                session_path,
                running,
                offset,
                parse_failures,
                event_tx,
                shutdown_rx,
                mode,
            )
            .await;
        });

        debug!(
            "GrokSessionWatcher: Started watching {}",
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
        self.tail_wake.interrupt();

        debug!(
            "GrokSessionWatcher: Stopped watching {}",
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

    fn set_tail_wake(&mut self, wake: TailWake) {
        self.tail_wake = wake;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use tempfile::TempDir;
    use tokio::fs;
    use tokio::time::{Duration, timeout};

    const FIXTURE: &str = include_str!("../../tests/fixtures/grok/chat_history.jsonl");

    #[test]
    fn session_header_is_named_by_the_session_uuid_directory() {
        let path = Path::new(
            "/h/.grok/sessions/%2Fp/019f139d-fb6a-7000-9a7e-c72159670611/chat_history.jsonl",
        );
        let event = session_header_event(path).expect("a header");
        let SessionEntryType::SessionHeader { session_id, .. } = event.entry_type else {
            panic!("not a session header");
        };
        assert_eq!(session_id, "019f139d-fb6a-7000-9a7e-c72159670611");
        assert!(session_header_event(Path::new("/h/not-a-uuid/chat_history.jsonl")).is_none());
    }

    fn fixture_line(index: usize) -> String {
        FIXTURE.lines().nth(index).expect("fixture line").to_string()
    }

    /// A Grok 1.0.52 `backend_tool_call` record, synthetic: a web search the
    /// xAI API ran itself, with its two sources.
    const BACKEND_WEB_SEARCH: &str = r#"{"type":"backend_tool_call","kind":{"tool_type":"web_search","id":"ws_demo_1","status":"completed","action":{"type":"search","query":"demo query","sources":[{"type":"url","url":"https://example.invalid/a"},{"type":"url","url":"https://example.invalid/b"}]}}}"#;

    /// FSA2 round E (FSA1 class 10): a server-side tool call converts to the
    /// call (the action without its sources) and its result (the sources'
    /// URLs), paired by the record's id. Before this round it was an
    /// `Unknown` event, and the search and its sources were lost.
    #[test]
    #[serial_test::parallel(env)]
    fn class10_backend_tool_call_converts_to_a_call_and_its_result() {
        let watcher = GrokSessionWatcher::new(PathBuf::from("chat_history.jsonl"));
        let events = watcher.parse_entry(40, BACKEND_WEB_SEARCH).expect("parses");
        let entries: Vec<&SessionEntryType> =
            events.iter().map(|event| &event.entry_type).collect();
        assert!(
            matches!(
                entries.as_slice(),
                [
                    SessionEntryType::ToolUse { tool_name, tool_id: Some(call), args },
                    SessionEntryType::ToolResult { tool_id, content, is_error: false },
                ] if tool_name == "web_search"
                    && call == "ws_demo_1"
                    && tool_id == "ws_demo_1"
                    && *args == serde_json::json!({"type": "search", "query": "demo query"})
                    && content == "https://example.invalid/a\nhttps://example.invalid/b"
            ),
            "{entries:?}"
        );
        assert!(events.iter().all(|event| event.raw_json.as_deref() == Some(BACKEND_WEB_SEARCH)));

        // Without sources the result is the status, a failure when it failed;
        // without an id the call still pairs with its result.
        let failed = r#"{"type":"backend_tool_call","kind":{"tool_type":"web_search","status":"failed","action":{"type":"search","query":"q"}}}"#;
        let events = watcher.parse_entry(7, failed).expect("parses");
        assert!(
            matches!(
                events.iter().map(|event| &event.entry_type).collect::<Vec<_>>().as_slice(),
                [
                    SessionEntryType::ToolUse { tool_id: Some(call), .. },
                    SessionEntryType::ToolResult { tool_id, content, is_error: true },
                ] if call == "grok-backend-7" && tool_id == call && content == "failed"
            ),
            "{events:?}"
        );
        let untyped = r#"{"type":"backend_tool_call","kind":{"status":"completed"}}"#;
        assert!(matches!(
            watcher.parse_entry(0, untyped).expect("parses")[0].entry_type,
            SessionEntryType::Unknown { .. }
        ));
    }

    /// FSA2 round E: the records that convert to no event name their reason
    /// (the audit's `ignored`); records that convert, and types the reader
    /// does not know, name none.
    #[test]
    #[serial_test::parallel(env)]
    fn class10_records_without_an_event_name_their_reason() {
        let reason = |line: &str| {
            GrokSessionWatcher::no_event_reason(&serde_json::from_str(line).expect("JSON"))
                .map(IgnoredRecordReason::as_str)
        };
        assert_eq!(
            reason(r#"{"type":"system","content":"x"}"#),
            Some("instructions")
        );
        assert_eq!(
            reason(r#"{"type":"reasoning","summary":[],"encrypted_content":"x"}"#),
            Some("unreadable-reasoning")
        );
        assert_eq!(
            reason(r#"{"type":"user","content":[]}"#),
            Some("empty-content")
        );
        assert_eq!(
            reason(r#"{"type":"reasoning","summary":[{"type":"summary_text","text":"t"}]}"#),
            None
        );
        assert_eq!(reason(r#"{"type":"user","content":"hi"}"#), None);
        assert_eq!(reason(BACKEND_WEB_SEARCH), None);
        assert_eq!(reason(r#"{"type":"future_record"}"#), None);
    }

    /// FSA2m, m1-mini (Grok 1.0.77, invented content in the structural
    /// shapes the audit found): the `user` records Grok writes itself for
    /// the model are not the user's prompts. A `synthetic_reason` of
    /// `system_reminder` or `task_completed` is injected context,
    /// `project_instructions` instructions, and a `<user_info>` block (the
    /// user's environment and rules) injected context; a `compaction_meta`
    /// summary still converts, and the user's own `<user_query>` record is a
    /// prompt. An unknown `synthetic_reason` is `Unknown`. Before the fix
    /// every one of them converted to a `UserMessage`.
    #[test]
    #[serial_test::parallel(env)]
    fn fsa2m_synthetic_user_records_are_not_prompts() {
        let watcher = GrokSessionWatcher::new(PathBuf::from("/tmp/chat_history.jsonl"));
        let user = |text: &str, synthetic: Option<&str>| {
            let mut record = serde_json::json!({
                "type": "user", "content": [{"type": "text", "text": text}]});
            if let Some(reason) = synthetic {
                record["synthetic_reason"] = Value::from(reason);
            }
            record.to_string()
        };
        let cases = [
            (
                user(
                    "<system-reminder>\ninvented skills\n</system-reminder>",
                    Some("system_reminder"),
                ),
                Some("injected-context"),
            ),
            (
                user(
                    "<system-reminder>invented task done</system-reminder>",
                    Some("task_completed"),
                ),
                Some("injected-context"),
            ),
            (
                user(
                    "<system-reminder>invented AGENTS.md</system-reminder>",
                    Some("project_instructions"),
                ),
                Some("instructions"),
            ),
            (
                user(
                    "<user_info>\nOS: invented\n</user_info>\n<rules>\n<user_rule>x</user_rule>\n</rules>",
                    None,
                ),
                Some("injected-context"),
            ),
            (
                user(
                    "<user_info>\nOS: invented\n</user_info>",
                    Some("compaction_meta"),
                ),
                Some("injected-context"),
            ),
        ];
        for (line, expected) in &cases {
            let reason =
                GrokSessionWatcher::no_event_reason(&serde_json::from_str(line).expect("JSON"))
                    .map(IgnoredRecordReason::as_str);
            assert_eq!(reason, *expected, "{line}");
            let events = watcher.parse_entry(0, line).expect("parses");
            assert!(events.is_empty(), "{line}: {events:?}");
        }

        for (line, expected) in [
            (
                user(
                    "invented summary of the earlier turns",
                    Some("compaction_meta"),
                ),
                "invented summary of the earlier turns",
            ),
            (
                user("<user_query>\ninvented prompt\n</user_query>", None),
                "<user_query>\ninvented prompt\n</user_query>",
            ),
            // The environment block and the prompt in one record: the
            // prompt must not be lost with the context in front of it.
            (
                user(
                    "<user_info>\nOS: invented\n</user_info>\n<user_query>\ninvented prompt\n</user_query>",
                    None,
                ),
                "<user_info>\nOS: invented\n</user_info>\n<user_query>\ninvented prompt\n</user_query>",
            ),
        ] {
            assert_eq!(
                GrokSessionWatcher::no_event_reason(&serde_json::from_str(&line).expect("JSON")),
                None,
                "{line}"
            );
            let events = watcher.parse_entry(0, &line).expect("parses");
            assert!(
                matches!(&events[..], [event] if matches!(&event.entry_type,
                    SessionEntryType::UserMessage { content } if content == expected)),
                "{line}: {events:?}"
            );
        }

        let future = user("invented", Some("a_future_reason"));
        assert_eq!(
            GrokSessionWatcher::no_event_reason(&serde_json::from_str(&future).expect("JSON")),
            None
        );
        let events = watcher.parse_entry(0, &future).expect("parses");
        assert!(
            matches!(&events[..], [event] if matches!(event.entry_type, SessionEntryType::Unknown { .. })),
            "{events:?}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_reopens_after_atomic_replacement_at_eof() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("chat_history.jsonl");

        fs::write(&session_path, "").await.expect("Failed to create empty session file");

        let mut watcher = GrokSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");

        tokio::time::sleep(DEFAULT_POLL_INTERVAL * 3).await;

        let replacement_path = temp_dir.path().join("chat_history.replacement.jsonl");
        fs::write(&replacement_path, format!("{}\n", fixture_line(3)))
            .await
            .expect("Failed to write replacement session file");
        fs::rename(&replacement_path, &session_path)
            .await
            .expect("Failed to replace session file");

        let mut saw_tool_use = false;
        for _ in 0..3 {
            let event = timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("Timeout waiting for replaced-file event")
                .expect("Watcher channel closed");
            if matches!(event.entry_type, SessionEntryType::ToolUse { .. }) {
                saw_tool_use = true;
                break;
            }
        }

        assert!(
            saw_tool_use,
            "Grok watcher should reopen an EOF handle when the session path is atomically replaced"
        );

        watcher.stop().await.expect("Failed to stop watcher");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_parse_assistant_message() {
        let watcher = GrokSessionWatcher::new(PathBuf::from("/tmp/chat_history.jsonl"));
        let json = fixture_line(3);

        let events = watcher.parse_entry(0, &json).expect("Should parse");
        assert!(!events.is_empty());

        let message = events
            .iter()
            .find(|event| {
                matches!(
                    event.entry_type,
                    SessionEntryType::AgentMessage {
                        is_thinking: false,
                        ..
                    }
                )
            })
            .expect("Expected AgentMessage event");

        match &message.entry_type {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => {
                assert!(content.contains("exploring the workspace"));
                assert!(!is_thinking);
            }
            other => panic!("Expected AgentMessage, got {other:?}"),
        }
    }

    /// An entry with text and a call yields several events at its offset,
    /// numbered by their place in it, so a consumer that de-duplicates by
    /// offset and place keeps all of them (FSA2 round C2).
    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_numbers_the_events_of_one_entry() {
        let watcher = GrokSessionWatcher::new(PathBuf::from("/tmp/chat_history.jsonl"));
        let events = watcher.parse_entry(100, &fixture_line(3)).expect("Should parse");

        assert!(events.len() > 1, "{events:#?}");
        let places: Vec<_> =
            events.iter().map(|event| (event.file_offset, event.record_part)).collect();
        let expected: Vec<_> = (0..events.len()).map(|part| (100, part as u32)).collect();
        assert_eq!(places, expected);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_parse_tool_use() {
        let watcher = GrokSessionWatcher::new(PathBuf::from("/tmp/chat_history.jsonl"));
        let json = fixture_line(3);

        let events = watcher.parse_entry(100, &json).expect("Should parse");

        let tool_use = events
            .iter()
            .find(|event| matches!(event.entry_type, SessionEntryType::ToolUse { .. }))
            .expect("Expected ToolUse event");

        match &tool_use.entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "Glob");
                assert_eq!(
                    tool_id.as_deref(),
                    Some("call-ff49ed4c-61e2-4612-8ddf-46cb8b331e4a-composer_call_MimB9")
                );
                assert_eq!(args["glob_pattern"], "**/*Grok*");
            }
            other => panic!("Expected ToolUse, got {other:?}"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_parse_tool_result() {
        let watcher = GrokSessionWatcher::new(PathBuf::from("/tmp/chat_history.jsonl"));
        let json = fixture_line(4);

        let events = watcher.parse_entry(200, &json).expect("Should parse");
        assert_eq!(events.len(), 1);

        match &events[0].entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(
                    tool_id,
                    "call-ff49ed4c-61e2-4612-8ddf-46cb8b331e4a-composer_call_MimB9"
                );
                assert!(content.contains("Grok-Build.md"));
                assert!(!is_error);
            }
            other => panic!("Expected ToolResult, got {other:?}"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_parse_reasoning() {
        let watcher = GrokSessionWatcher::new(PathBuf::from("/tmp/chat_history.jsonl"));
        let json = fixture_line(2);

        let events = watcher.parse_entry(50, &json).expect("Should parse");
        assert_eq!(events.len(), 1);

        match &events[0].entry_type {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => {
                assert!(content.contains("session file format"));
                assert!(*is_thinking);
            }
            other => panic!("Expected thinking AgentMessage, got {other:?}"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_parse_user_message() {
        let watcher = GrokSessionWatcher::new(PathBuf::from("/tmp/chat_history.jsonl"));
        let json = fixture_line(1);

        let events = watcher.parse_entry(10, &json).expect("Should parse");
        assert_eq!(events.len(), 1);

        match &events[0].entry_type {
            SessionEntryType::UserMessage { content } => {
                assert!(content.contains("Document the Grok session file format"));
            }
            other => panic!("Expected UserMessage, got {other:?}"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_infer_agent_type_from_path() {
        use crate::session_watchers::infer_agent_type_from_path;

        let paths = [
            "/home/user/.grok/sessions/%2Fhome%2Fuser%2Fproject/019f139d-fb6a-7000-9a7e-c72159670611/chat_history.jsonl",
            "/Users/dev/.grok/sessions/%2Ftmp%2Fworkspace/019f1370-7842-7850-84e5-068818ecf3b7/chat_history.jsonl",
        ];

        for path in paths {
            let result = infer_agent_type_from_path(Path::new(path));
            assert_eq!(result, AgentType::Grok, "Failed for path: {path}");
        }
    }
}
