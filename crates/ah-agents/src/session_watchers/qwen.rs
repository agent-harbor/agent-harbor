// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Qwen Code Session File Watcher
//!
//! This module provides [`QwenSessionWatcher`] for monitoring Qwen Code session
//! files and parsing new entries as they are written.
//!
//! # Session File Location
//!
//! Qwen Code (a Gemini CLI fork) DIVERGED from gemini's auto-session scheme (see
//! the [`crate::qwen_session`] module docs and its STEP-0 finding). It now
//! persists a claude-code-style parentUuid-chained record log at:
//!
//! ```text
//! ~/.qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl
//! ```
//!
//! `sanitize(cwd)` replaces every non-alphanumeric char with `-` (identical to
//! claude-code's `encode_project_path`), and the filename is a UUID matching
//! qwen's `SESSION_FILE_PATTERN = /^[0-9a-fA-F-]{32,36}\.jsonl$/`. The read
//! watcher does not need to compute the directory; it watches whatever concrete
//! `<sessionId>.jsonl` path it is handed.
//!
//! # Entry Format (empirically confirmed against Qwen Code 0.16.0 / 0.19.9)
//!
//! Each line is a record with `uuid`, `parentUuid`, `sessionId`, `timestamp`,
//! `type`, `cwd`, `version`, and `message`:
//!
//! - `{"type":"user","message":{"role":"user","parts":[{"text":"…"}]}}`
//! - `{"type":"assistant","message":{"role":"model","parts":[{"text":"…"},
//!    {"functionCall":{"id":"…","name":"run_shell_command","args":{…}}}]}}`
//! - `{"type":"tool_result","message":{"role":"user","parts":[{"functionResponse":
//!    {"id":"…","name":"…","response":{"output":"…"}}}]}}`
//! - `{"type":"system","subtype":"ui_telemetry"|"attribution_snapshot",…}` —
//!   non-conversational, skipped: `ui_telemetry` (`systemPayload.uiEvent`,
//!   seen in 0.10.5 and 0.23.4) is telemetry about an API response or a tool
//!   call that are records of their own, and `attribution_snapshot`
//!   (`systemPayload.snapshot` with `fileStates` and prompt counts) the
//!   checkpoint Qwen Code keeps to attribute file edits to the agent.
//!   [`QwenSessionWatcher::no_event_reason`] names both reasons, so the
//!   import audit counts them as `ignored`; any other record type or
//!   subtype that yields no event names none.
//!
//! `message.parts[]` is a Google `Content`-style parts array; this is the same
//! record shape a [`crate::qwen_session::QwenSessionWriter`]-synthesized file
//! round-trips.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::open_session_file_async;
use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IgnoredRecordReason, IncrementalJsonlParser,
    SessionEntryType, SessionFileEvent, SessionFileWatcher, SessionWatcherResult, TailWake,
};

/// Flatten a single Google `Content` part object into plain text. Only `text`
/// parts contribute; `functionCall`/`functionResponse` parts are handled by the
/// caller and are not folded into the text.
pub(crate) fn part_object_to_text(part: &serde_json::Value) -> String {
    match part {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Object(_) => {
            part.get("text").and_then(|t| t.as_str()).unwrap_or_default().to_string()
        }
        _ => String::new(),
    }
}

/// Extract text from a `message.parts[]` array, concatenating `text` parts.
fn parts_to_text(parts: &[serde_json::Value]) -> String {
    parts.iter().map(part_object_to_text).collect::<Vec<_>>().join("")
}

/// Flatten a `functionResponse.response` value into plain text.
fn function_response_to_text(response: &serde_json::Value) -> (String, bool) {
    if let Some(err) = response.get("error").and_then(|v| v.as_str()) {
        return (err.to_string(), true);
    }
    if let Some(output) = response.get("output").and_then(|v| v.as_str()) {
        return (output.to_string(), false);
    }
    if response.is_null() {
        (String::new(), false)
    } else {
        (response.to_string(), false)
    }
}

/// Qwen Code session file watcher.
///
/// Monitors a Qwen Code `<sessionId>.jsonl` record log and emits
/// [`SessionFileEvent`]s as new entries are written. Uses polling-based file
/// monitoring and an [`IncrementalJsonlParser`] to track the file offset —
/// structurally the same loop as the other watchers.
#[derive(Debug)]
pub struct QwenSessionWatcher {
    /// Path to the session file being watched.
    session_path: PathBuf,
    /// Whether the watcher is currently running.
    running: Arc<AtomicBool>,
    /// Current byte offset in the file.
    offset: Arc<AtomicU64>,
    /// How the watch loop waits at the end of the file for more
    /// ([`SessionFileWatcher::set_tail_wake`]).
    tail_wake: TailWake,
    /// Entries that failed to parse; see [`EntryParseFailures`]. A line that
    /// is not JSON converts to nothing and is counted by the import's own
    /// scan, so this counts only the lines the framing skipped for being
    /// longer than [`super::JsonlFramingLimits::max_line_bytes`]: the scan reads
    /// such a line as valid JSON, and would not report it.
    parse_failures: Arc<EntryParseFailures>,
    /// Shutdown signal sender.
    shutdown_tx: Option<mpsc::Sender<()>>,
}

/// How a watch loop reads: where it starts, how it waits for more, and
/// where it counts the lines it skips.
struct LoopMode {
    start_from_end: bool,
    tail_wake: TailWake,
    parse_failures: Arc<EntryParseFailures>,
}

impl QwenSessionWatcher {
    /// Create a new Qwen session watcher.
    pub fn new(session_path: PathBuf) -> Self {
        Self {
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            tail_wake: TailWake::polling(),
            parse_failures: EntryParseFailures::new(),
            shutdown_tx: None,
        }
    }

    /// Expand one JSONL record line into zero or more [`SessionEntryType`]s.
    ///
    /// `_is_first_line` is accepted for signature parity with the other
    /// watchers; qwen has no metadata header line (the first record is a `user`
    /// turn), so it is ignored.
    pub fn parse_line(json_line: &str, _is_first_line: bool) -> Vec<SessionEntryType> {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(json_line) else {
            return Vec::new();
        };
        Self::record_to_entries(&value)
    }

    /// Why this reader deliberately produces no event for `record`, one
    /// parsed line, or `None` when it converts the record or does not know
    /// it.
    ///
    /// Only the two `system` subtypes the module docs describe are decided:
    /// `ui_telemetry` is [`IgnoredRecordReason::Telemetry`] and
    /// `attribution_snapshot` [`IgnoredRecordReason::FileHistory`]. An
    /// undecided type or subtype names none, so that the import audit
    /// (`specs/Fleet-Session-Archive.md` §6) keeps counting it as
    /// `no-event` until it is decided (`specs/Native-Session-Migration.md`
    /// R2, "Records not converted by design").
    pub fn no_event_reason(record: &serde_json::Value) -> Option<IgnoredRecordReason> {
        if record.get("type").and_then(serde_json::Value::as_str) != Some("system") {
            return None;
        }
        match record.get("subtype").and_then(serde_json::Value::as_str)? {
            "ui_telemetry" => Some(IgnoredRecordReason::Telemetry),
            "attribution_snapshot" => Some(IgnoredRecordReason::FileHistory),
            _ => None,
        }
    }

    /// Convert a single record JSON object into observed entries.
    fn record_to_entries(value: &serde_json::Value) -> Vec<SessionEntryType> {
        let mut entries = Vec::new();
        let msg_type = value.get("type").and_then(|t| t.as_str()).unwrap_or_default();
        let parts = value.get("message").and_then(|m| m.get("parts")).and_then(|p| p.as_array());

        match msg_type {
            "user" => {
                if let Some(parts) = parts {
                    let text = parts_to_text(parts);
                    if !text.is_empty() {
                        entries.push(SessionEntryType::UserMessage { content: text });
                    }
                }
            }
            "assistant" => {
                if let Some(parts) = parts {
                    let text = parts_to_text(parts);
                    if !text.is_empty() {
                        entries.push(SessionEntryType::AgentMessage {
                            content: text,
                            is_thinking: false,
                        });
                    }
                    for part in parts {
                        let Some(fc) = part.get("functionCall") else {
                            continue;
                        };
                        let tool_id =
                            fc.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                        let tool_name =
                            fc.get("name").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                        let args = fc.get("args").cloned().unwrap_or_else(|| serde_json::json!({}));
                        entries.push(SessionEntryType::ToolUse {
                            tool_name,
                            tool_id: Some(tool_id),
                            args,
                        });
                    }
                }
            }
            "tool_result" => {
                if let Some(parts) = parts {
                    for part in parts {
                        let Some(fr) = part.get("functionResponse") else {
                            continue;
                        };
                        let tool_id =
                            fr.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                        let (content, is_error) =
                            fr.get("response").map(function_response_to_text).unwrap_or_default();
                        entries.push(SessionEntryType::ToolResult {
                            tool_id,
                            content,
                            is_error,
                        });
                    }
                }
            }
            // "system" and any unknown record types are non-conversational.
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
        mode: LoopMode,
    ) {
        let LoopMode {
            start_from_end,
            tail_wake,
            parse_failures,
        } = mode;
        let mut parser = IncrementalJsonlParser::new(0)
            .counting_skipped_lines_in(parse_failures, "QwenSessionWatcher");
        let mut buffer = vec![0u8; 8192];
        let mut line_count: u64 = 0;
        let mut event_index: u64 = 0;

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
                        "QwenSessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                    tail_wake.wait().await;
                }
                Err(e) => {
                    warn!(
                        "QwenSessionWatcher: Error opening file: {} - {}",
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
                // The lines already written are not read. All the count
                // decides is whether an appended line is the file's first,
                // and it is not when anything came before it: the prefix is
                // not read to count its lines.
                line_count = u64::from(pos > 0);
                debug!(
                    "QwenSessionWatcher: Starting from end at offset {}, after a first line: {}",
                    pos,
                    pos > 0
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
                warn!("QwenSessionWatcher: Error seeking: {}", e);
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            match file.read(&mut buffer).await {
                Ok(0) => {
                    tail_wake.wait().await;
                }
                Ok(bytes_read) => {
                    let data = &buffer[..bytes_read];
                    let lines = parser.parse_new_content(data);

                    for (line_offset, json_line) in lines {
                        let is_first_line = line_count == 0;
                        line_count += 1;

                        for entry_type in Self::parse_line(&json_line, is_first_line) {
                            let mut event = SessionFileEvent::new(
                                format!("qwen-{}", Uuid::new_v4()),
                                entry_type,
                                line_offset,
                                AgentType::Qwen,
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
                    warn!("QwenSessionWatcher: Error reading file: {}", e);
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;

                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("QwenSessionWatcher: File truncated, resetting");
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
impl Drop for QwenSessionWatcher {
    fn drop(&mut self) {
        if self.shutdown_tx.is_some() {
            self.tail_wake.interrupt();
        }
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for QwenSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Qwen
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
        let mode = LoopMode {
            start_from_end,
            tail_wake: self.tail_wake.clone(),
            parse_failures: Arc::clone(&self.parse_failures),
        };

        tokio::spawn(async move {
            Self::watch_loop(session_path, running, offset, event_tx, shutdown_rx, mode).await;
        });

        debug!(
            "QwenSessionWatcher: Started watching {}",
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
            "QwenSessionWatcher: Stopped watching {}",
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

    fn set_tail_wake(&mut self, wake: TailWake) {
        self.tail_wake = wake;
    }

    fn entry_parse_failures(&self) -> Option<Arc<EntryParseFailures>> {
        Some(Arc::clone(&self.parse_failures))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use tokio::fs;
    use tokio::time::{Duration, timeout};

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_user_record() {
        let line = r#"{"uuid":"u1","parentUuid":null,"sessionId":"s","type":"user","cwd":"/w","version":"0.19.9","message":{"role":"user","parts":[{"text":"Hello Qwen"}]}}"#;
        let entries = QwenSessionWatcher::parse_line(line, true);
        assert_eq!(entries.len(), 1);
        assert!(
            matches!(&entries[0], SessionEntryType::UserMessage { content } if content == "Hello Qwen")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_assistant_with_function_call() {
        let line = r#"{"uuid":"u2","parentUuid":"u1","sessionId":"s","type":"assistant","message":{"role":"model","parts":[{"text":"Running command"},{"functionCall":{"id":"call_1","name":"run_shell_command","args":{"command":"ls -la"}}}]}}"#;
        let entries = QwenSessionWatcher::parse_line(line, false);
        // agent message + tool use
        assert_eq!(entries.len(), 2, "entries: {entries:#?}");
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
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tool_result_record() {
        let line = r#"{"uuid":"u3","parentUuid":"u2","sessionId":"s","type":"tool_result","message":{"role":"user","parts":[{"functionResponse":{"id":"call_1","name":"run_shell_command","response":{"output":"file1.txt\nfile2.txt"}}}]}}"#;
        let entries = QwenSessionWatcher::parse_line(line, false);
        assert_eq!(entries.len(), 1);
        assert!(matches!(
            &entries[0],
            SessionEntryType::ToolResult { tool_id, content, is_error }
                if tool_id == "call_1" && content.contains("file1.txt") && !*is_error
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_tool_result_error() {
        let line = r#"{"type":"tool_result","message":{"role":"user","parts":[{"functionResponse":{"id":"c1","name":"run_shell_command","response":{"error":"boom"}}}]}}"#;
        let entries = QwenSessionWatcher::parse_line(line, false);
        assert_eq!(entries.len(), 1);
        assert!(
            matches!(&entries[0], SessionEntryType::ToolResult { is_error, content, .. } if *is_error && content == "boom")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_system_records_are_skipped() {
        let line = r#"{"type":"system","subtype":"ui_telemetry","systemPayload":{"uiEvent":{}}}"#;
        assert!(QwenSessionWatcher::parse_line(line, false).is_empty());
    }

    /// FSA2m residual (m4, Qwen Code 0.10.5): a `system/ui_telemetry`
    /// record yields no event and the audit counted it as `no-event`
    /// without a reason. The two `system` subtypes the reader skips by
    /// design now name their reason; a `system` record of another subtype,
    /// a record of an unknown type and a converted record name none.
    #[test]
    #[serial_test::parallel(env)]
    fn fsa2m_system_records_without_an_event_name_their_reason() {
        let telemetry = serde_json::json!({"type": "system", "subtype": "ui_telemetry",
            "systemPayload": {"uiEvent": {"event.name": "qwen-code.api_response",
                "duration_ms": 1, "input_token_count": 1}}});
        let attribution = serde_json::json!({"type": "system", "subtype": "attribution_snapshot",
            "systemPayload": {"snapshot": {"version": 1, "fileStates": {}, "promptCount": 1}}});
        for (record, reason) in [
            (&telemetry, IgnoredRecordReason::Telemetry),
            (&attribution, IgnoredRecordReason::FileHistory),
        ] {
            assert!(
                QwenSessionWatcher::parse_line(&record.to_string(), false).is_empty(),
                "{record}"
            );
            assert_eq!(QwenSessionWatcher::no_event_reason(record), Some(reason));
        }
        assert_eq!(IgnoredRecordReason::Telemetry.as_str(), "telemetry");
        for undecided in [
            serde_json::json!({"type": "system", "subtype": "a_later_subtype"}),
            serde_json::json!({"type": "system"}),
            serde_json::json!({"type": "a_later_type"}),
            serde_json::json!({"type": "user", "message": {"role": "user", "parts": [{"text": "hi"}]}}),
        ] {
            assert_eq!(
                QwenSessionWatcher::no_event_reason(&undecided),
                None,
                "{undecided}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_watcher_creation() {
        let path = PathBuf::from("/tmp/d9ba2ef0-c85a-42c5-a352-9b5f15ac946c.jsonl");
        let watcher = QwenSessionWatcher::new(path.clone());
        assert_eq!(watcher.session_path(), path.as_path());
        assert_eq!(watcher.agent_type(), AgentType::Qwen);
        assert!(!watcher.is_running());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_watcher_reads_full_session() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("d9ba2ef0-c85a-42c5-a352-9b5f15ac946c.jsonl");
        let lines = [
            r#"{"type":"user","message":{"role":"user","parts":[{"text":"Create a utils module"}]}}"#,
            r#"{"type":"assistant","message":{"role":"model","parts":[{"text":"On it."},{"functionCall":{"id":"c1","name":"run_shell_command","args":{"command":"cat project.toml"}}}]}}"#,
            r#"{"type":"tool_result","message":{"role":"user","parts":[{"functionResponse":{"id":"c1","name":"run_shell_command","response":{"output":"ok"}}}]}}"#,
        ];
        fs::write(&path, lines.join("\n") + "\n").await.unwrap();

        let mut watcher = QwenSessionWatcher::new(path.clone());
        let mut rx = watcher.start(false).await.unwrap();

        let mut got = Vec::new();
        // user + agent + tooluse + toolresult = 4
        for _ in 0..4 {
            match timeout(Duration::from_secs(5), rx.recv()).await {
                Ok(Some(ev)) => got.push(ev.entry_type),
                _ => break,
            }
        }
        watcher.stop().await.unwrap();

        assert_eq!(got.len(), 4, "got: {got:#?}");
        assert!(matches!(&got[0], SessionEntryType::UserMessage { .. }));
        assert!(matches!(&got[1], SessionEntryType::AgentMessage { .. }));
        assert!(matches!(&got[2], SessionEntryType::ToolUse { .. }));
        assert!(matches!(&got[3], SessionEntryType::ToolResult { .. }));
    }
}
