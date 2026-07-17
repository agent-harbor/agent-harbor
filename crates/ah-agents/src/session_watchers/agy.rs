// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AntiGravity CLI Session File Watcher
//!
//! This module provides [`AntiGravitySessionWatcher`] for monitoring AntiGravity CLI
//! session files and parsing new entries as they're written.
//!
//! # Session File Location
//!
//! AntiGravity session files are stored at:
//! ```text
//! ~/.antigravity/sessions/<session-id>/transcript.jsonl
//! ```
//!
//! # Entry Format
//!
//! Each line in `transcript.jsonl` is a JSON object with a `type` field:
//! - `{"type": "user", "content": "..."}`
//! - `{"type": "assistant", "content": "...", "tool_calls": [{"id": "call_123", "name": "edit_file", "args": {...}}]}`
//! - `{"type": "tool_result", "tool_use_id": "call_123", "output": "..."}`

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use serde_json::Value;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::{
    DEFAULT_POLL_INTERVAL, IncrementalJsonlParser, SessionEntryType, SessionFileEvent,
    SessionFileWatcher, SessionWatcherError, SessionWatcherResult,
};

/// AntiGravity CLI session file watcher.
///
/// Monitors `transcript.jsonl` and emits [`SessionFileEvent`]s for user
/// messages, assistant text, tool calls, and tool results.
#[derive(Debug)]
pub struct AntiGravitySessionWatcher {
    session_path: PathBuf,
    running: Arc<AtomicBool>,
    offset: Arc<AtomicU64>,
    shutdown_tx: Option<mpsc::Sender<()>>,
}

impl AntiGravitySessionWatcher {
    /// Create a new AntiGravity session watcher for `transcript.jsonl`.
    pub fn new(session_path: PathBuf) -> Self {
        Self {
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            shutdown_tx: None,
        }
    }

    /// Parse a transcript line into one or more events.
    fn parse_entry(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let value: Value =
            serde_json::from_str(json_line).map_err(|e| SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse AntiGravity transcript entry: {e}"),
            })?;

        let entry_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("unknown");

        let events = match entry_type {
            "user" => {
                if let Some(content) = value.get("content").and_then(|v| v.as_str()) {
                    vec![SessionEntryType::UserMessage {
                        content: content.to_string(),
                    }]
                } else {
                    Vec::new()
                }
            }
            "assistant" => {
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
                        let tool_name = tool_call
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        let tool_id =
                            tool_call.get("id").and_then(|v| v.as_str()).map(str::to_string);
                        let args = tool_call
                            .get("args")
                            .cloned()
                            .unwrap_or_else(|| Value::Object(serde_json::Map::new()));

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
            "tool_result" => {
                if let Some(tool_id) = value.get("tool_use_id").and_then(|v| v.as_str()) {
                    let content = value
                        .get("output")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let is_error = value.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false);

                    vec![SessionEntryType::ToolResult {
                        tool_id: tool_id.to_string(),
                        content,
                        is_error,
                    }]
                } else {
                    Vec::new()
                }
            }
            other => vec![SessionEntryType::Unknown {
                description: format!("Unknown AntiGravity transcript type: {other}"),
            }],
        };

        let mut file_events = Vec::with_capacity(events.len());
        for entry in events {
            let event_id = format!("agy-{}", Uuid::new_v4());
            let mut event =
                SessionFileEvent::new(event_id, entry, line_offset, AgentType::AntiGravity);
            event.raw_json = Some(json_line.to_string());
            file_events.push(event);
        }

        Ok(file_events)
    }

    async fn watch_loop(
        session_path: PathBuf,
        running: Arc<AtomicBool>,
        offset: Arc<AtomicU64>,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let watcher = AntiGravitySessionWatcher {
            session_path: session_path.clone(),
            running: running.clone(),
            offset: offset.clone(),
            shutdown_tx: None,
        };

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

            match File::open(&session_path).await {
                Ok(f) => break f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    trace!(
                        "AntiGravitySessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Err(e) => {
                    warn!(
                        "AntiGravitySessionWatcher: Error opening file: {} - {}",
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
                debug!("AntiGravitySessionWatcher: Starting from end at offset {pos}");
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
                warn!("AntiGravitySessionWatcher: Error seeking: {e}");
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
                        "AntiGravitySessionWatcher: Read {bytes_read} bytes at offset {current_offset}"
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
                                warn!(
                                    "AntiGravitySessionWatcher: Error parsing entry at offset {line_offset}: {e}"
                                );
                            }
                        }
                    }

                    offset.store(parser.offset(), Ordering::Relaxed);
                }
                Err(e) => {
                    warn!("AntiGravitySessionWatcher: Error reading file: {e}");
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;

                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("AntiGravitySessionWatcher: File truncated, resetting");
                            offset.store(0, Ordering::Relaxed);
                            parser.reset(0);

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

#[async_trait]
impl SessionFileWatcher for AntiGravitySessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::AntiGravity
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
            "AntiGravitySessionWatcher: Started watching {}",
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
            "AntiGravitySessionWatcher: Stopped watching {}",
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

    #[test]
    fn test_antigravity_parse_user_message() {
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("/tmp/transcript.jsonl"));
        let json = r#"{"type": "user", "content": "hello world"}"#;

        let events = watcher.parse_entry(0, json).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].agent_type, AgentType::AntiGravity);
        match &events[0].entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "hello world");
            }
            other => panic!("Expected UserMessage, got {:?}", other),
        }
    }

    #[test]
    fn test_antigravity_parse_assistant_message_and_tools() {
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("/tmp/transcript.jsonl"));
        let json = r#"{"type": "assistant", "content": "thinking...", "tool_calls": [{"id": "call_1", "name": "edit_file", "args": {"path": "main.rs"}}]}"#;

        let events = watcher.parse_entry(0, json).unwrap();
        assert_eq!(events.len(), 2);

        match &events[0].entry_type {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => {
                assert_eq!(content, "thinking...");
                assert!(!is_thinking);
            }
            other => panic!("Expected AgentMessage, got {:?}", other),
        }

        match &events[1].entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "edit_file");
                assert_eq!(tool_id.as_deref(), Some("call_1"));
                assert_eq!(args["path"], "main.rs");
            }
            other => panic!("Expected ToolUse, got {:?}", other),
        }
    }

    #[test]
    fn test_antigravity_parse_tool_result() {
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("/tmp/transcript.jsonl"));
        let json = r#"{"type": "tool_result", "tool_use_id": "call_1", "output": "success", "is_error": false}"#;

        let events = watcher.parse_entry(0, json).unwrap();
        assert_eq!(events.len(), 1);

        match &events[0].entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_id, "call_1");
                assert_eq!(content, "success");
                assert!(!is_error);
            }
            other => panic!("Expected ToolResult, got {:?}", other),
        }
    }
}
