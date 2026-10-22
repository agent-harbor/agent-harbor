// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Gemini CLI Session File Watcher
//!
//! This module provides [`GeminiSessionWatcher`] for monitoring Gemini CLI
//! session files and parsing new entries as they are written.
//!
//! # Session File Location
//!
//! Gemini CLI persists a full, resumable conversation record (the "auto
//! session") as JSONL at:
//!
//! ```text
//! ~/.gemini/tmp/<projId>/chats/session-<ts>-<id>.jsonl
//! ```
//!
//! `<projId>` is a per-project identifier under the global gemini temp dir
//! (`~/.gemini/tmp`). The read watcher does not need to compute `<projId>`; it
//! watches whatever concrete `session-*.jsonl` path it is handed.
//!
//! # Entry Format (empirically confirmed against Gemini CLI 0.43.0 / 0.47.0 /
//! 0.50.0, plus the `third-party/gemini-cli` source)
//!
//! The first line is a metadata object (a partial `ConversationRecord`:
//! `sessionId`, `projectHash`, `startTime`, `lastUpdated`, …). Each subsequent
//! line is a `MessageRecord`:
//!
//! - `{"id":"…","type":"user","content":<PartListUnion>,"timestamp":"…"}`
//! - `{"id":"…","type":"gemini","content":<PartListUnion>,
//!    "toolCalls":[{"id":"…","name":"run_shell_command","args":{…},
//!                  "result":<PartListUnion|string>,"status":"success",…}],
//!    "timestamp":"…"}`
//! - `{"id":"…","type":"info"|"error"|"warning",…}` — non-conversational, skipped.
//!
//! `content` is a `@google/genai` `PartListUnion`: a bare string, a single
//! `Part`, or an array of `Part`s. A gemini message can carry BOTH text
//! (`content`) and `toolCalls[]`, so a single line can expand into an agent
//! message, one or more tool uses, and their tool results — exactly the events a
//! [`crate::gemini_session::GeminiSessionWriter`]-synthesized file round-trips.
//!
//! This is the same native record Gemini CLI reconstructs on
//! `gemini --resume <session-id>` (its
//! `convertSessionToClientHistory` rebuilds `functionCall`/`functionResponse`
//! parts from `toolCalls[]`), so the format the watcher reads is the format the
//! agent actually resumes from.
//!
//! # References
//!
//! - Gemini CLI: https://github.com/google-gemini/gemini-cli
//!   (`packages/core/src/services/chatRecordingService.ts`,
//!   `packages/core/src/utils/sessionUtils.ts`)

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::{
    DEFAULT_POLL_INTERVAL, IncrementalJsonlParser, SessionEntryType, SessionFileEvent,
    SessionFileWatcher, SessionWatcherResult,
};

/// Flatten a `@google/genai` `PartListUnion` value into plain text.
///
/// Handles the three shapes gemini persists: a bare string, a single `Part`
/// object (`{"text":"…"}`), or an array of parts. Only `text` parts contribute;
/// `functionCall`/`functionResponse`/`thought` parts are handled by the caller
/// (via `toolCalls[]`) and are not folded into the text.
pub(crate) fn part_list_to_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(items) => items
            .iter()
            .filter_map(|item| match item {
                serde_json::Value::String(s) => Some(s.clone()),
                serde_json::Value::Object(_) => {
                    item.get("text").and_then(|t| t.as_str()).map(|s| s.to_string())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(""),
        serde_json::Value::Object(_) => {
            value.get("text").and_then(|t| t.as_str()).unwrap_or_default().to_string()
        }
        _ => String::new(),
    }
}

/// Flatten a `toolCall.result` value (a `PartListUnion`, a string, or an object
/// with `response.output`) into plain text for the [`SessionEntryType::ToolResult`].
fn tool_result_to_text(value: &serde_json::Value) -> String {
    // A structured functionResponse-style object: `{response:{output:"…"}}`.
    if let Some(output) =
        value.get("response").and_then(|r| r.get("output")).and_then(|o| o.as_str())
    {
        return output.to_string();
    }
    let text = part_list_to_text(value);
    if text.is_empty() && !value.is_null() {
        // Fall back to the compact JSON so non-text results are not silently lost.
        value.to_string()
    } else {
        text
    }
}

/// Gemini CLI session file watcher.
///
/// Monitors a Gemini CLI `session-*.jsonl` file and emits [`SessionFileEvent`]s
/// as new entries are written. Like the other watchers this uses polling-based
/// file monitoring and an [`IncrementalJsonlParser`] to track the file offset.
#[derive(Debug)]
pub struct GeminiSessionWatcher {
    /// Path to the session file being watched.
    session_path: PathBuf,
    /// Whether the watcher is currently running.
    running: Arc<AtomicBool>,
    /// Current byte offset in the file.
    offset: Arc<AtomicU64>,
    /// Shutdown signal sender.
    shutdown_tx: Option<mpsc::Sender<()>>,
}

impl GeminiSessionWatcher {
    /// Create a new Gemini session watcher.
    ///
    /// # Arguments
    ///
    /// * `session_path` - Path to the `session-*.jsonl` file to watch.
    pub fn new(session_path: PathBuf) -> Self {
        Self {
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            shutdown_tx: None,
        }
    }

    /// Expand one JSONL line into zero or more [`SessionEntryType`]s.
    ///
    /// The first line is the session metadata header. Every other line is a
    /// `MessageRecord` that may expand into an agent/user message followed by
    /// `(ToolUse, ToolResult)` pairs for each `toolCall`.
    pub(crate) fn parse_line(json_line: &str, is_first_line: bool) -> Vec<SessionEntryType> {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(json_line) else {
            return Vec::new();
        };

        if is_first_line && value.get("type").is_none() && value.get("sessionId").is_some() {
            // Metadata header line.
            let session_id =
                value.get("sessionId").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            let cwd = value
                .get("cwd")
                .or_else(|| value.get("projectRoot"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            return vec![SessionEntryType::SessionHeader {
                session_id,
                cwd,
                metadata: value,
            }];
        }

        Self::message_record_to_entries(&value)
    }

    /// Convert a single `MessageRecord` JSON object into observed entries.
    fn message_record_to_entries(value: &serde_json::Value) -> Vec<SessionEntryType> {
        let mut entries = Vec::new();
        let msg_type = value.get("type").and_then(|t| t.as_str()).unwrap_or_default();
        let content = value.get("content");

        match msg_type {
            "user" => {
                let text = content.map(part_list_to_text).unwrap_or_default();
                if !text.is_empty() {
                    entries.push(SessionEntryType::UserMessage { content: text });
                }
            }
            "gemini" => {
                let text = content.map(part_list_to_text).unwrap_or_default();
                if !text.is_empty() {
                    entries.push(SessionEntryType::AgentMessage {
                        content: text,
                        is_thinking: false,
                    });
                }
                if let Some(tool_calls) = value.get("toolCalls").and_then(|t| t.as_array()) {
                    for call in tool_calls {
                        let tool_id =
                            call.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                        let tool_name = call
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string();
                        let args =
                            call.get("args").cloned().unwrap_or_else(|| serde_json::json!({}));
                        entries.push(SessionEntryType::ToolUse {
                            tool_name,
                            tool_id: Some(tool_id.clone()),
                            args,
                        });

                        if let Some(result) = call.get("result").filter(|r| !r.is_null()) {
                            let status =
                                call.get("status").and_then(|s| s.as_str()).unwrap_or_default();
                            let is_error = status.eq_ignore_ascii_case("error")
                                || status.eq_ignore_ascii_case("failed");
                            entries.push(SessionEntryType::ToolResult {
                                tool_id,
                                content: tool_result_to_text(result),
                                is_error,
                            });
                        }
                    }
                }
            }
            // "info" / "error" / "warning" and any unknown record types are
            // non-conversational and skipped (mirrors gemini's own resume filter).
            _ => {}
        }

        entries
    }

    /// Watch the file and emit events on the channel.
    async fn watch_loop(
        session_path: PathBuf,
        running: Arc<AtomicBool>,
        offset: Arc<AtomicU64>,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let mut parser = IncrementalJsonlParser::new(0);
        let mut buffer = vec![0u8; 8192];
        let mut line_count: u64 = 0;
        let mut event_index: u64 = 0;

        // Wait for the file to exist.
        let mut file = loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }
            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }
            match File::open(&session_path).await {
                Ok(f) => break f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    trace!(
                        "GeminiSessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Err(e) => {
                    warn!(
                        "GeminiSessionWatcher: Error opening file: {} - {}",
                        session_path.display(),
                        e
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        };

        if start_from_end {
            if let Ok(pos) = file.seek(SeekFrom::End(0)).await {
                offset.store(pos, Ordering::Relaxed);
                parser.reset(pos);
                if let Ok(content) = tokio::fs::read_to_string(&session_path).await {
                    line_count = content.lines().count() as u64;
                }
                debug!(
                    "GeminiSessionWatcher: Starting from end at offset {}, line_count={}",
                    pos, line_count
                );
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
                warn!("GeminiSessionWatcher: Error seeking: {}", e);
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            match file.read(&mut buffer).await {
                Ok(0) => {
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Ok(bytes_read) => {
                    let data = &buffer[..bytes_read];
                    let lines = parser.parse_new_content(data);

                    for (line_offset, json_line) in lines {
                        let is_first_line = line_count == 0;
                        line_count += 1;

                        for entry_type in Self::parse_line(&json_line, is_first_line) {
                            let mut event = SessionFileEvent::new(
                                format!("gemini-{}", Uuid::new_v4()),
                                entry_type,
                                line_offset,
                                AgentType::Gemini,
                            );
                            event.raw_json = Some(json_line.clone());
                            event.file_offset = event_index;
                            event_index += 1;
                            if event_tx.send(event).await.is_err() {
                                running.store(false, Ordering::Relaxed);
                                return;
                            }
                        }
                    }

                    offset.store(parser.offset(), Ordering::Relaxed);
                }
                Err(e) => {
                    warn!("GeminiSessionWatcher: Error reading file: {}", e);
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;

                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("GeminiSessionWatcher: File truncated, resetting");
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
impl Drop for GeminiSessionWatcher {
    fn drop(&mut self) {
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for GeminiSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Gemini
    }

    fn session_path(&self) -> &Path {
        &self.session_path
    }

    async fn start(
        &mut self,
        start_from_end: bool,
    ) -> SessionWatcherResult<mpsc::Receiver<SessionFileEvent>> {
        if self.running.load(Ordering::Relaxed) {
            return Err(super::SessionWatcherError::Io(std::io::Error::new(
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

        tokio::spawn(async move {
            Self::watch_loop(
                session_path,
                running,
                offset,
                event_tx,
                shutdown_rx,
                start_from_end,
            )
            .await;
        });

        debug!(
            "GeminiSessionWatcher: Started watching {}",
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
            "GeminiSessionWatcher: Stopped watching {}",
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use tokio::fs;
    use tokio::time::{Duration, timeout};

    fn metadata_line(session_id: &str) -> String {
        format!(
            r#"{{"sessionId":"{session_id}","projectHash":"deadbeef","startTime":"2026-07-18T10:00:00.000Z","lastUpdated":"2026-07-18T10:01:00.000Z","kind":"main"}}"#
        )
    }

    #[test]
    fn test_parse_metadata_header() {
        let entries = GeminiSessionWatcher::parse_line(&metadata_line("sess-1"), true);
        assert_eq!(entries.len(), 1);
        match &entries[0] {
            SessionEntryType::SessionHeader { session_id, .. } => {
                assert_eq!(session_id, "sess-1");
            }
            other => panic!("expected SessionHeader, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_user_message_string_content() {
        let line = r#"{"id":"m1","type":"user","content":"Hello Gemini","timestamp":"t"}"#;
        let entries = GeminiSessionWatcher::parse_line(line, false);
        assert_eq!(entries.len(), 1);
        assert!(
            matches!(&entries[0], SessionEntryType::UserMessage { content } if content == "Hello Gemini")
        );
    }

    #[test]
    fn test_parse_user_message_part_array_content() {
        let line = r#"{"id":"m1","type":"user","content":[{"text":"Hello "},{"text":"world"}],"timestamp":"t"}"#;
        let entries = GeminiSessionWatcher::parse_line(line, false);
        assert_eq!(entries.len(), 1);
        assert!(
            matches!(&entries[0], SessionEntryType::UserMessage { content } if content == "Hello world")
        );
    }

    #[test]
    fn test_parse_gemini_message_with_tool_call() {
        let line = r#"{"id":"m2","type":"gemini","content":"Running command","toolCalls":[{"id":"call_1","name":"run_shell_command","args":{"command":"ls -la"},"result":"file1.txt\nfile2.txt","status":"success","timestamp":"t"}],"timestamp":"t"}"#;
        let entries = GeminiSessionWatcher::parse_line(line, false);
        // agent message + tool use + tool result
        assert_eq!(entries.len(), 3, "entries: {entries:#?}");
        assert!(
            matches!(&entries[0], SessionEntryType::AgentMessage { content, .. } if content == "Running command")
        );
        assert!(matches!(
            &entries[1],
            SessionEntryType::ToolUse { tool_name, tool_id, args }
                if tool_name == "run_shell_command"
                    && tool_id.as_deref() == Some("call_1")
                    && args["command"] == "ls -la"
        ));
        assert!(matches!(
            &entries[2],
            SessionEntryType::ToolResult { tool_id, content, is_error }
                if tool_id == "call_1" && content.contains("file1.txt") && !*is_error
        ));
    }

    #[test]
    fn test_parse_gemini_tool_call_error_status() {
        let line = r#"{"id":"m2","type":"gemini","content":"","toolCalls":[{"id":"c1","name":"run_shell_command","args":{},"result":"boom","status":"error","timestamp":"t"}],"timestamp":"t"}"#;
        let entries = GeminiSessionWatcher::parse_line(line, false);
        // no text -> just tool use + tool result
        assert_eq!(entries.len(), 2);
        assert!(matches!(&entries[0], SessionEntryType::ToolUse { .. }));
        assert!(matches!(&entries[1], SessionEntryType::ToolResult { is_error, .. } if *is_error));
    }

    #[test]
    fn test_parse_gemini_structured_result() {
        let line = r#"{"id":"m2","type":"gemini","content":"x","toolCalls":[{"id":"c1","name":"read_file","args":{},"result":{"response":{"output":"fn main() {}"}},"status":"success","timestamp":"t"}],"timestamp":"t"}"#;
        let entries = GeminiSessionWatcher::parse_line(line, false);
        assert!(matches!(
            entries.last().unwrap(),
            SessionEntryType::ToolResult { content, .. } if content == "fn main() {}"
        ));
    }

    #[test]
    fn test_info_records_are_skipped() {
        let line = r#"{"id":"i1","type":"info","content":"Imported session","timestamp":"t"}"#;
        assert!(GeminiSessionWatcher::parse_line(line, false).is_empty());
    }

    #[test]
    fn test_watcher_creation() {
        let path = PathBuf::from("/tmp/session-1.jsonl");
        let watcher = GeminiSessionWatcher::new(path.clone());
        assert_eq!(watcher.session_path(), path.as_path());
        assert_eq!(watcher.agent_type(), AgentType::Gemini);
        assert!(!watcher.is_running());
    }

    #[tokio::test]
    async fn test_watcher_reads_full_session() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("session-123.jsonl");
        let lines = [
            metadata_line("sess-abc"),
            r#"{"id":"m1","type":"user","content":"Create a utils module","timestamp":"t"}"#.to_string(),
            r#"{"id":"m2","type":"gemini","content":"On it.","toolCalls":[{"id":"c1","name":"run_shell_command","args":{"command":"cat project.toml"},"result":"ok","status":"success","timestamp":"t"}],"timestamp":"t"}"#.to_string(),
        ];
        fs::write(&path, lines.join("\n") + "\n").await.unwrap();

        let mut watcher = GeminiSessionWatcher::new(path.clone());
        let mut rx = watcher.start(false).await.unwrap();

        let mut got = Vec::new();
        // header + user + agent + tooluse + toolresult = 5
        for _ in 0..5 {
            match timeout(Duration::from_secs(5), rx.recv()).await {
                Ok(Some(ev)) => got.push(ev.entry_type),
                _ => break,
            }
        }
        watcher.stop().await.unwrap();

        assert_eq!(got.len(), 5, "got: {got:#?}");
        assert!(matches!(&got[0], SessionEntryType::SessionHeader { .. }));
        assert!(matches!(&got[1], SessionEntryType::UserMessage { .. }));
        assert!(matches!(&got[2], SessionEntryType::AgentMessage { .. }));
        assert!(matches!(&got[3], SessionEntryType::ToolUse { .. }));
        assert!(matches!(&got[4], SessionEntryType::ToolResult { .. }));
    }
}
