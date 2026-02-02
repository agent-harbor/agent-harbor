// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenCode Session File Watcher
//!
//! This module provides [`OpenCodeSessionWatcher`] for monitoring OpenCode
//! session files and parsing new entries as they're written.
//!
//! # Session File Location
//!
//! OpenCode session files are stored at:
//! ```text
//! ~/.local/share/opencode/sessions/<session-id>.json
//! ```
//!
//! # Session Format
//!
//! Unlike Claude Code, Codex, and Goose which use JSONL format, OpenCode uses
//! a single JSON object containing the entire session. The file is rewritten
//! on each update (not appended to), so the watcher tracks which messages have
//! been previously seen to emit only new entries.
//!
//! ```json
//! {
//!   "session_id": "abc123",
//!   "created_at": "2025-09-09T23:36:16.000Z",
//!   "updated_at": "2025-09-10T00:15:32.000Z",
//!   "model": "openai/gpt-4",
//!   "messages": [
//!     {"role": "user", "content": "Create a file", "timestamp": "..."},
//!     {"role": "assistant", "content": "I'll create the file.", "tool_calls": [...]},
//!     {"role": "tool", "tool_call_id": "call_abc123", "content": "File created"}
//!   ],
//!   "metadata": {"cwd": "/workspace", "agent": "default", "provider": "openai"}
//! }
//! ```
//!
//! # Message Types
//!
//! - `user`: User messages -> [`SessionEntryType::UserMessage`]
//! - `assistant`: Assistant messages -> [`SessionEntryType::AgentMessage`] or [`SessionEntryType::ToolUse`]
//! - `tool`: Tool results -> [`SessionEntryType::ToolResult`]
//!
//! # Usage
//!
//! ```rust,ignore
//! use ah_agents::session_watchers::OpenCodeSessionWatcher;
//! use std::path::PathBuf;
//!
//! let path = PathBuf::from("/home/user/.local/share/opencode/sessions/session.json");
//! let mut watcher = OpenCodeSessionWatcher::new(path);
//!
//! let mut rx = watcher.start(true).await?;
//! while let Some(event) = rx.recv().await {
//!     println!("New entry: {:?}", event.entry_type);
//! }
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use tokio::fs::File;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::{
    DEFAULT_POLL_INTERVAL, SessionEntryType, SessionFileEvent, SessionFileWatcher,
    SessionWatcherError, SessionWatcherResult,
};

// Re-export OpenCode session types for parsing
use crate::opencode_session::{OpenCodeMessage, OpenCodeSession};

/// OpenCode session file watcher.
///
/// This watcher monitors an OpenCode session file (JSON format) and emits
/// [`SessionFileEvent`]s as new entries are written by OpenCode.
///
/// # Implementation Details
///
/// Unlike JSONL-based watchers, this watcher:
/// 1. Re-parses the entire JSON file on each change
/// 2. Tracks the number of messages already seen
/// 3. Emits only messages beyond the tracked position
///
/// This is necessary because OpenCode rewrites the entire file on each update
/// rather than appending new lines.
///
/// The watcher uses polling-based file monitoring by checking the file's
/// modification time and re-reading when it changes.
#[derive(Debug)]
pub struct OpenCodeSessionWatcher {
    /// Path to the session file being watched
    session_path: PathBuf,
    /// Whether the watcher is currently running
    running: Arc<AtomicBool>,
    /// Number of messages already processed (used as offset tracking)
    messages_seen: Arc<AtomicU64>,
    /// Shutdown signal sender (used to stop the background task)
    shutdown_tx: Option<mpsc::Sender<()>>,
}

impl OpenCodeSessionWatcher {
    /// Create a new OpenCode session watcher.
    ///
    /// # Arguments
    ///
    /// * `session_path` - Path to the session JSON file to watch
    ///
    /// # Note
    ///
    /// The file does not need to exist when the watcher is created. The
    /// watcher will wait for the file to be created if it doesn't exist.
    pub fn new(session_path: PathBuf) -> Self {
        Self {
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            messages_seen: Arc::new(AtomicU64::new(0)),
            shutdown_tx: None,
        }
    }

    /// Parse an OpenCode session file and return new events.
    ///
    /// # Arguments
    ///
    /// * `content` - The raw JSON content of the session file
    /// * `messages_seen` - Number of messages already processed
    ///
    /// # Returns
    ///
    /// A vector of new [`SessionFileEvent`]s for messages beyond `messages_seen`.
    fn parse_new_entries(
        content: &[u8],
        messages_seen: usize,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let session: OpenCodeSession =
            serde_json::from_slice(content).map_err(|e| SessionWatcherError::JsonParse {
                offset: 0,
                message: format!("Failed to parse OpenCode session JSON: {}", e),
            })?;

        let mut events = Vec::new();

        // Process only messages beyond what we've already seen
        for (idx, message) in session.messages.iter().enumerate().skip(messages_seen) {
            let entry_type = Self::convert_message_to_entry_type(message);
            let event_id = format!("opencode-{}-{}", idx, Uuid::new_v4());

            let mut event = SessionFileEvent::new(
                event_id,
                entry_type,
                idx as u64, // Use message index as offset
                AgentType::OpenCode,
            );

            // Include raw JSON for debugging
            if let Ok(raw) = serde_json::to_string(message) {
                event.raw_json = Some(raw);
            }

            events.push(event);
        }

        Ok(events)
    }

    /// Convert an OpenCode message to a SessionEntryType.
    fn convert_message_to_entry_type(message: &OpenCodeMessage) -> SessionEntryType {
        match message.role.as_str() {
            "user" => SessionEntryType::UserMessage {
                content: message.content.clone().unwrap_or_default(),
            },

            "assistant" => {
                // Check if this is a tool call or a text message
                if let Some(tool_calls) = &message.tool_calls {
                    if let Some(first_call) = tool_calls.first() {
                        // Parse arguments from JSON string
                        let args: serde_json::Value =
                            serde_json::from_str(&first_call.function.arguments)
                                .unwrap_or(serde_json::Value::Null);

                        return SessionEntryType::ToolUse {
                            tool_name: first_call.function.name.clone(),
                            tool_id: Some(first_call.id.clone()),
                            args,
                        };
                    }
                }

                // Regular assistant message
                SessionEntryType::AgentMessage {
                    content: message.content.clone().unwrap_or_default(),
                    is_thinking: false,
                }
            }

            "tool" => SessionEntryType::ToolResult {
                tool_id: message.tool_call_id.clone().unwrap_or_default(),
                content: message.content.clone().unwrap_or_default(),
                is_error: false, // OpenCode doesn't have explicit error flag in standard format
            },

            other => SessionEntryType::Unknown {
                description: format!("Unknown message role: {}", other),
            },
        }
    }

    /// Watch the file and emit events on the channel.
    ///
    /// This is the main loop that runs in a background task.
    async fn watch_loop(
        session_path: PathBuf,
        running: Arc<AtomicBool>,
        messages_seen: Arc<AtomicU64>,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let mut last_modified: Option<std::time::SystemTime>;
        let mut buffer = Vec::new();
        let mut need_initial_read = true;

        // Wait for file to exist or be created
        loop {
            if !running.load(Ordering::Relaxed) {
                debug!("OpenCodeSessionWatcher: Shutdown requested before file found");
                return;
            }

            // Check for shutdown signal
            if shutdown_rx.try_recv().is_ok() {
                debug!("OpenCodeSessionWatcher: Shutdown signal received");
                running.store(false, Ordering::Relaxed);
                return;
            }

            match tokio::fs::metadata(&session_path).await {
                Ok(metadata) => {
                    // File exists, check if we should start from end
                    if start_from_end {
                        // Read file to count existing messages
                        if let Ok(mut file) = File::open(&session_path).await {
                            buffer.clear();
                            if file.read_to_end(&mut buffer).await.is_ok() {
                                if let Ok(session) =
                                    serde_json::from_slice::<OpenCodeSession>(&buffer)
                                {
                                    messages_seen
                                        .store(session.messages.len() as u64, Ordering::Relaxed);
                                    debug!(
                                        "OpenCodeSessionWatcher: Starting from end, {} messages seen",
                                        session.messages.len()
                                    );
                                }
                            }
                        }
                        need_initial_read = false;
                    }
                    last_modified = metadata.modified().ok();
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    trace!(
                        "OpenCodeSessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Err(e) => {
                    warn!(
                        "OpenCodeSessionWatcher: Error checking file: {} - {}",
                        session_path.display(),
                        e
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        }

        // Main watch loop
        loop {
            if !running.load(Ordering::Relaxed) {
                debug!("OpenCodeSessionWatcher: Shutdown requested");
                return;
            }

            // Check for shutdown signal
            if shutdown_rx.try_recv().is_ok() {
                debug!("OpenCodeSessionWatcher: Shutdown signal received");
                running.store(false, Ordering::Relaxed);
                return;
            }

            // Check if file was modified (or if we need initial read)
            let should_read = if need_initial_read {
                need_initial_read = false;
                true
            } else {
                let current_modified = match tokio::fs::metadata(&session_path).await {
                    Ok(meta) => meta.modified().ok(),
                    Err(e) => {
                        if e.kind() != std::io::ErrorKind::NotFound {
                            warn!(
                                "OpenCodeSessionWatcher: Error checking file: {} - {}",
                                session_path.display(),
                                e
                            );
                        }
                        tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                        continue;
                    }
                };

                // If modification time hasn't changed, skip
                if current_modified == last_modified {
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                    continue;
                }

                last_modified = current_modified;
                true
            };

            if !should_read {
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            // Read and parse the file
            let mut file = match File::open(&session_path).await {
                Ok(f) => f,
                Err(e) => {
                    warn!(
                        "OpenCodeSessionWatcher: Error opening file: {} - {}",
                        session_path.display(),
                        e
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                    continue;
                }
            };

            buffer.clear();
            if let Err(e) = file.read_to_end(&mut buffer).await {
                warn!(
                    "OpenCodeSessionWatcher: Error reading file: {} - {}",
                    session_path.display(),
                    e
                );
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            let seen = messages_seen.load(Ordering::Relaxed) as usize;
            trace!(
                "OpenCodeSessionWatcher: Read {} bytes, {} messages seen",
                buffer.len(),
                seen
            );

            match Self::parse_new_entries(&buffer, seen) {
                Ok(events) => {
                    let new_count = events.len();
                    for event in events {
                        if event_tx.send(event).await.is_err() {
                            debug!("OpenCodeSessionWatcher: Event channel closed");
                            running.store(false, Ordering::Relaxed);
                            return;
                        }
                    }

                    // Update messages seen count
                    if new_count > 0 {
                        messages_seen.fetch_add(new_count as u64, Ordering::Relaxed);
                        trace!(
                            "OpenCodeSessionWatcher: Emitted {} new events, total seen: {}",
                            new_count,
                            messages_seen.load(Ordering::Relaxed)
                        );
                    }
                }
                Err(e) => {
                    warn!("OpenCodeSessionWatcher: Error parsing session: {}", e);
                }
            }

            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
        }
    }
}

#[async_trait]
impl SessionFileWatcher for OpenCodeSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::OpenCode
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
        let messages_seen = self.messages_seen.clone();

        tokio::spawn(async move {
            Self::watch_loop(
                session_path,
                running,
                messages_seen,
                event_tx,
                shutdown_rx,
                start_from_end,
            )
            .await;
        });

        debug!(
            "OpenCodeSessionWatcher: Started watching {}",
            self.session_path.display()
        );
        Ok(event_rx)
    }

    async fn stop(&mut self) -> SessionWatcherResult<()> {
        if !self.running.load(Ordering::Relaxed) {
            return Ok(());
        }

        self.running.store(false, Ordering::Relaxed);

        // Send shutdown signal
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(()).await;
        }

        debug!(
            "OpenCodeSessionWatcher: Stopped watching {}",
            self.session_path.display()
        );
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    fn current_offset(&self) -> u64 {
        // For OpenCode, offset represents number of messages seen
        self.messages_seen.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencode_session::{OpenCodeMetadata, OpenCodeToolCall};
    use tempfile::TempDir;
    use tokio::fs;
    use tokio::time::{Duration, timeout};

    // ========================================================================
    // Test Helpers
    // ========================================================================

    /// Create a minimal OpenCode session JSON.
    fn make_session(messages: Vec<OpenCodeMessage>) -> String {
        let session = OpenCodeSession {
            session_id: "test-session-001".to_string(),
            created_at: "2025-01-15T12:00:00.000Z".to_string(),
            updated_at: "2025-01-15T12:30:00.000Z".to_string(),
            model: "openai/gpt-4".to_string(),
            messages,
            metadata: OpenCodeMetadata {
                cwd: "/workspace".to_string(),
                agent: "default".to_string(),
                provider: "openai".to_string(),
            },
        };
        serde_json::to_string_pretty(&session).expect("Failed to serialize session")
    }

    fn make_user_message(content: &str) -> OpenCodeMessage {
        OpenCodeMessage {
            role: "user".to_string(),
            content: Some(content.to_string()),
            timestamp: Some("2025-01-15T12:00:00.000Z".to_string()),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    fn make_assistant_message(content: &str) -> OpenCodeMessage {
        OpenCodeMessage {
            role: "assistant".to_string(),
            content: Some(content.to_string()),
            timestamp: Some("2025-01-15T12:00:01.000Z".to_string()),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    fn make_tool_call_message(tool_name: &str, call_id: &str) -> OpenCodeMessage {
        OpenCodeMessage {
            role: "assistant".to_string(),
            content: None,
            timestamp: Some("2025-01-15T12:00:02.000Z".to_string()),
            tool_calls: Some(vec![OpenCodeToolCall::new(
                call_id.to_string(),
                tool_name.to_string(),
                r#"{"command": "ls -la"}"#.to_string(),
            )]),
            tool_call_id: None,
        }
    }

    fn make_tool_result_message(call_id: &str, content: &str) -> OpenCodeMessage {
        OpenCodeMessage {
            role: "tool".to_string(),
            content: Some(content.to_string()),
            timestamp: None,
            tool_calls: None,
            tool_call_id: Some(call_id.to_string()),
        }
    }

    // ========================================================================
    // Basic Tests
    // ========================================================================

    #[test]
    fn test_watcher_creation() {
        let path = PathBuf::from("/tmp/test-session.json");
        let watcher = OpenCodeSessionWatcher::new(path.clone());

        assert_eq!(watcher.session_path(), path.as_path());
        assert_eq!(watcher.agent_type(), AgentType::OpenCode);
        assert!(!watcher.is_running());
        assert_eq!(watcher.current_offset(), 0);
    }

    #[test]
    fn test_parse_user_message() {
        let messages = vec![make_user_message("Hello, OpenCode!")];
        let session_json = make_session(messages);

        let events = OpenCodeSessionWatcher::parse_new_entries(session_json.as_bytes(), 0)
            .expect("Should parse");

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].agent_type, AgentType::OpenCode);

        match &events[0].entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Hello, OpenCode!");
            }
            _ => panic!("Expected UserMessage, got {:?}", events[0].entry_type),
        }
    }

    #[test]
    fn test_parse_assistant_message() {
        let messages = vec![make_assistant_message("I'll help you with that.")];
        let session_json = make_session(messages);

        let events = OpenCodeSessionWatcher::parse_new_entries(session_json.as_bytes(), 0)
            .expect("Should parse");

        assert_eq!(events.len(), 1);
        match &events[0].entry_type {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => {
                assert_eq!(content, "I'll help you with that.");
                assert!(!is_thinking);
            }
            _ => panic!("Expected AgentMessage, got {:?}", events[0].entry_type),
        }
    }

    #[test]
    fn test_parse_tool_use() {
        let messages = vec![make_tool_call_message("shell", "call_abc123")];
        let session_json = make_session(messages);

        let events = OpenCodeSessionWatcher::parse_new_entries(session_json.as_bytes(), 0)
            .expect("Should parse");

        assert_eq!(events.len(), 1);
        match &events[0].entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "shell");
                assert_eq!(tool_id, &Some("call_abc123".to_string()));
                assert!(args.get("command").is_some());
            }
            _ => panic!("Expected ToolUse, got {:?}", events[0].entry_type),
        }
    }

    #[test]
    fn test_parse_tool_result() {
        let messages = vec![make_tool_result_message(
            "call_abc123",
            "file1.txt\nfile2.txt",
        )];
        let session_json = make_session(messages);

        let events = OpenCodeSessionWatcher::parse_new_entries(session_json.as_bytes(), 0)
            .expect("Should parse");

        assert_eq!(events.len(), 1);
        match &events[0].entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_id, "call_abc123");
                assert!(content.contains("file1.txt"));
                assert!(!is_error);
            }
            _ => panic!("Expected ToolResult, got {:?}", events[0].entry_type),
        }
    }

    #[test]
    fn test_parse_only_new_messages() {
        let messages = vec![
            make_user_message("First message"),
            make_assistant_message("First response"),
            make_user_message("Second message"),
            make_assistant_message("Second response"),
        ];
        let session_json = make_session(messages);

        // Parse with 2 messages already seen
        let events = OpenCodeSessionWatcher::parse_new_entries(session_json.as_bytes(), 2)
            .expect("Should parse");

        assert_eq!(events.len(), 2, "Should only return 2 new messages");

        match &events[0].entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Second message");
            }
            _ => panic!("Expected UserMessage"),
        }
    }

    #[test]
    fn test_parse_invalid_json() {
        let invalid_json = "{ invalid json }";
        let result = OpenCodeSessionWatcher::parse_new_entries(invalid_json.as_bytes(), 0);

        assert!(result.is_err());
        match result {
            Err(SessionWatcherError::JsonParse { message, .. }) => {
                assert!(message.contains("Failed to parse"));
            }
            _ => panic!("Expected JsonParse error"),
        }
    }

    // ========================================================================
    // Integration Tests (with actual file I/O)
    // ========================================================================

    #[tokio::test]
    async fn test_watcher_detects_writes() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.json");

        // Create initial session with one message
        let initial = make_session(vec![make_user_message("First message")]);
        fs::write(&session_path, &initial).await.expect("Failed to write initial file");

        let mut watcher = OpenCodeSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");

        // Wait for initial entry to be detected
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout waiting for first event")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::UserMessage { .. }
        ));

        // Update the file with more messages
        let updated = make_session(vec![
            make_user_message("First message"),
            make_assistant_message("First response"),
        ]);

        // Brief delay to ensure different modification time
        tokio::time::sleep(Duration::from_millis(100)).await;
        fs::write(&session_path, &updated).await.expect("Failed to update file");

        // Wait for second entry
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout waiting for second event")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::AgentMessage { .. }
        ));

        watcher.stop().await.expect("Failed to stop watcher");
        assert!(!watcher.is_running());
    }

    #[tokio::test]
    async fn test_watcher_start_from_end() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.json");

        // Create file with multiple messages
        let initial = make_session(vec![
            make_user_message("Old message 1"),
            make_assistant_message("Old message 2"),
        ]);
        fs::write(&session_path, &initial).await.expect("Failed to write initial file");

        let mut watcher = OpenCodeSessionWatcher::new(session_path.clone());

        // Start from end - should not receive existing entries
        let mut rx = watcher.start(true).await.expect("Failed to start watcher");

        // Give watcher time to start and count existing messages
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Update file with new message
        let updated = make_session(vec![
            make_user_message("Old message 1"),
            make_assistant_message("Old message 2"),
            make_user_message("New message"),
        ]);

        // Brief delay to ensure different modification time
        tokio::time::sleep(Duration::from_millis(100)).await;
        fs::write(&session_path, &updated).await.expect("Failed to update file");

        // Should only receive the new entry
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        match &event.entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "New message");
            }
            _ => panic!("Expected UserMessage, got {:?}", event.entry_type),
        }

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    async fn test_watcher_batched_writes() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.json");

        // Start with empty session
        let empty = make_session(vec![]);
        fs::write(&session_path, &empty).await.expect("Failed to create file");

        let mut watcher = OpenCodeSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");

        // Give watcher time to start
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Write multiple messages at once
        let updated = make_session(vec![
            make_user_message("Message 1"),
            make_assistant_message("Response 1"),
            make_user_message("Message 2"),
            make_assistant_message("Response 2"),
            make_user_message("Message 3"),
        ]);
        fs::write(&session_path, &updated).await.expect("Failed to write");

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
    async fn test_watcher_waits_for_file() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("nonexistent.json");

        let mut watcher = OpenCodeSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");

        // Give watcher time to start waiting
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Now create the file with an entry
        let session = make_session(vec![make_user_message("Created after start")]);
        fs::write(&session_path, &session).await.expect("Failed to write file");

        // Should receive the entry
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        match &event.entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Created after start");
            }
            _ => panic!("Expected UserMessage"),
        }

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    async fn test_watcher_stop_and_restart() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.json");

        let session = make_session(vec![make_user_message("Test message")]);
        fs::write(&session_path, &session).await.expect("Failed to write");

        let mut watcher = OpenCodeSessionWatcher::new(session_path);

        // Start
        let mut rx1 = watcher.start(false).await.expect("Failed to start");
        assert!(watcher.is_running());

        // Receive entry
        timeout(Duration::from_secs(2), rx1.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        // Stop
        watcher.stop().await.expect("Failed to stop");
        assert!(!watcher.is_running());

        // Restart
        let _ = watcher.start(true).await.expect("Failed to restart");
        assert!(watcher.is_running());

        watcher.stop().await.expect("Failed to stop again");
    }

    #[tokio::test]
    async fn test_watcher_tool_call_sequence() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("session.json");

        // Create session with a complete tool call sequence
        let session = make_session(vec![
            make_user_message("Run ls command"),
            make_tool_call_message("shell", "call_123"),
            make_tool_result_message("call_123", "file1.txt\nfile2.txt"),
            make_assistant_message("The directory contains file1.txt and file2.txt"),
        ]);
        fs::write(&session_path, &session).await.expect("Failed to write");

        let mut watcher = OpenCodeSessionWatcher::new(session_path);
        let mut rx = watcher.start(false).await.expect("Failed to start");

        // Collect all events
        let mut events = Vec::new();
        for _ in 0..4 {
            let event = timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("Timeout")
                .expect("Channel closed");
            events.push(event);
        }

        // Verify the sequence
        assert!(matches!(
            events[0].entry_type,
            SessionEntryType::UserMessage { .. }
        ));
        assert!(matches!(
            events[1].entry_type,
            SessionEntryType::ToolUse { .. }
        ));
        assert!(matches!(
            events[2].entry_type,
            SessionEntryType::ToolResult { .. }
        ));
        assert!(matches!(
            events[3].entry_type,
            SessionEntryType::AgentMessage { .. }
        ));

        watcher.stop().await.expect("Failed to stop");
    }
}
