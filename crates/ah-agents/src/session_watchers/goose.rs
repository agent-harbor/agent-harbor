// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Goose Session File Watcher
//!
//! This module provides [`GooseSessionWatcher`] for monitoring Goose
//! session files and parsing new entries as they're written.
//!
//! # Session File Location
//!
//! Goose session files are stored in goose's PLATFORM-SPECIFIC sessions
//! directory (see [`ah_core::agent_paths::goose_sessions_dir`], which documents
//! goose's own `etcetera` resolution):
//! ```text
//! unix:    ~/.local/share/goose/sessions/YYYYMMDD_HHMMSS.jsonl
//! Windows: %APPDATA%\Block\goose\data\sessions\YYYYMMDD_HHMMSS.jsonl
//! ```
//!
//! The filename includes the session start timestamp.
//!
//! # Entry Format
//!
//! The first line is a header with session metadata (working_dir, model, provider,
//! session_id, etc.). Subsequent lines are messages with role and content blocks.
//!
//! # Usage
//!
//! ```rust,ignore
//! use ah_agents::session_watchers::GooseSessionWatcher;
//! use std::path::PathBuf;
//!
//! let path = PathBuf::from("/home/user/.local/share/goose/sessions/20250115_120000.jsonl");
//! let mut watcher = GooseSessionWatcher::new(path);
//!
//! let mut rx = watcher.start(true).await?;
//! while let Some(event) = rx.recv().await {
//!     println!("New entry: {:?}", event.entry_type);
//! }
//! ```

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use rusqlite::{Connection, OpenFlags};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::{
    DEFAULT_POLL_INTERVAL, IncrementalJsonlParser, SessionEntryType, SessionFileEvent,
    SessionFileWatcher, SessionWatcherError, SessionWatcherResult,
};

// Re-export Goose session entry types for parsing
use crate::goose::{GooseContentBlock, GooseHeader, GooseMessage};

/// Goose session file watcher.
///
/// This watcher monitors a Goose session file (JSONL format) and emits
/// [`SessionFileEvent`]s as new entries are written by Goose.
///
/// # Implementation Details
///
/// Like other watchers, this uses polling-based file monitoring. The watcher
/// tracks whether the header has been read (first line) to distinguish between
/// header and message entries.
#[derive(Debug)]
pub struct GooseSessionWatcher {
    /// Path to the session file being watched
    session_path: PathBuf,
    /// Session selected by launch ownership checks for a shared SQLite store.
    session_id: Option<String>,
    /// Whether the watcher is currently running
    running: Arc<AtomicBool>,
    /// Current byte offset in the file
    offset: Arc<AtomicU64>,
    /// Whether the latest complete SQLite scan found no new events.
    caught_up: Arc<AtomicBool>,
    /// Shutdown signal sender
    shutdown_tx: Option<mpsc::Sender<()>>,
}

#[derive(Clone)]
struct GooseSqliteWatchState {
    running: Arc<AtomicBool>,
    events_seen: Arc<AtomicU64>,
    caught_up: Arc<AtomicBool>,
}

impl GooseSessionWatcher {
    /// Create a new Goose session watcher.
    ///
    /// # Arguments
    ///
    /// * `session_path` - Path to the session JSONL file to watch
    pub fn new(session_path: PathBuf) -> Self {
        Self::new_with_session_id(session_path, None)
    }

    /// Create a watcher pinned to one session in Goose's shared SQLite store.
    pub fn new_pinned(session_path: PathBuf, session_id: String) -> Self {
        Self::new_with_session_id(session_path, Some(session_id))
    }

    fn new_with_session_id(session_path: PathBuf, session_id: Option<String>) -> Self {
        Self {
            session_path,
            session_id,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            caught_up: Arc::new(AtomicBool::new(false)),
            shutdown_tx: None,
        }
    }

    /// Parse a Goose session entry into a SessionFileEvent.
    ///
    /// This method tries to parse the line as either a header or a message.
    fn parse_entry(
        &self,
        line_offset: u64,
        json_line: &str,
        is_first_line: bool,
    ) -> SessionWatcherResult<SessionFileEvent> {
        let entry_type = if is_first_line {
            // First line should be the header
            self.try_parse_header(line_offset, json_line)?
        } else {
            // Subsequent lines are messages
            self.try_parse_message(line_offset, json_line)?
        };

        let event_id = format!("goose-{}", Uuid::new_v4());
        let mut event = SessionFileEvent::new(event_id, entry_type, line_offset, AgentType::Goose);
        event.raw_json = Some(json_line.to_string());

        // Detect sub-agent activity: Goose can delegate to sub-agents via specific
        // tool names. Check for known sub-agent dispatch patterns in ToolUse events.
        if let SessionEntryType::ToolUse {
            ref tool_name,
            ref tool_id,
            ..
        } = event.entry_type
        {
            if Self::is_sub_agent_tool(tool_name) {
                if let Some(id) = tool_id {
                    event.sub_agent_id = Some(id.clone());
                }
            }
        }

        Ok(event)
    }

    /// Check whether a tool name indicates a sub-agent dispatch.
    ///
    /// Goose extensions can spawn sub-agents. Known patterns include:
    /// - "Task" (shared protocol with Claude Code / OpenCode)
    /// - "dispatch_agent" (generic agent dispatch)
    /// - Tool names containing "agent" in the Goose extension namespace
    ///
    /// TODO: Goose sub-agent delegation may also appear as separate entries
    /// marked with a different agent context, or via extension-specific tool
    /// names not yet known. Update this list as Goose sub-agent patterns are
    /// discovered in real session files.
    fn is_sub_agent_tool(tool_name: &str) -> bool {
        tool_name == "Task"
            || tool_name == "dispatch_agent"
            || tool_name.ends_with("__agent")
            || tool_name.ends_with("__delegate")
    }

    /// Try to parse a line as a Goose header.
    fn try_parse_header(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<SessionEntryType> {
        let header: GooseHeader =
            serde_json::from_str(json_line).map_err(|e| SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse GooseHeader: {}", e),
            })?;

        Ok(SessionEntryType::SessionHeader {
            session_id: header.session_id,
            cwd: header.working_dir,
            metadata: serde_json::json!({
                "description": header.description,
                "message_count": header.message_count,
                "total_tokens": header.total_tokens,
                "model": header.model,
                "provider": header.provider,
                "created": header.created,
            }),
        })
    }

    /// Try to parse a line as a Goose message.
    fn try_parse_message(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<SessionEntryType> {
        let message: GooseMessage =
            serde_json::from_str(json_line).map_err(|e| SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse GooseMessage: {}", e),
            })?;

        self.convert_message(&message)
    }

    /// Convert a GooseMessage into a SessionEntryType.
    fn convert_message(&self, message: &GooseMessage) -> SessionWatcherResult<SessionEntryType> {
        // Check if this is a tool request or response
        for block in &message.content {
            match block {
                GooseContentBlock::ToolRequest {
                    id,
                    tool_name,
                    arguments,
                } => {
                    return Ok(SessionEntryType::ToolUse {
                        tool_name: tool_name.clone(),
                        tool_id: Some(id.clone()),
                        args: arguments.clone(),
                    });
                }
                GooseContentBlock::ToolResponse {
                    id,
                    tool_name: _,
                    content,
                } => {
                    return Ok(SessionEntryType::ToolResult {
                        tool_id: id.clone(),
                        content: content.clone(),
                        is_error: false, // Goose doesn't have explicit error flag
                    });
                }
                _ => {}
            }
        }

        // Extract text content
        let text = message
            .content
            .iter()
            .filter_map(|b| {
                if let GooseContentBlock::Text { text } = b {
                    Some(text.as_str())
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n");

        if message.role == "user" {
            Ok(SessionEntryType::UserMessage { content: text })
        } else {
            Ok(SessionEntryType::AgentMessage {
                content: text,
                is_thinking: false, // Goose doesn't have thinking blocks
            })
        }
    }

    /// Convert a single Goose SQLite `messages.content_json` block into a
    /// `SessionEntryType`.
    ///
    /// Current Goose persists sessions to a SQLite `sessions.db` (not the
    /// reverse-engineered JSONL format the [`GooseHeader`]/[`GooseMessage`]
    /// types model). Each `messages.content_json` is a JSON array of tagged
    /// blocks:
    ///
    /// - text:         `{"type":"text","text":"..."}`
    /// - toolRequest:  `{"type":"toolRequest","id":"call_1",
    ///                    "toolCall":{"status":"success",
    ///                                "value":{"name":"developer__shell",
    ///                                         "arguments":{...}}}}`
    /// - toolResponse: `{"type":"toolResponse","id":"call_1",
    ///                    "toolResult":{"status":"success",
    ///                                  "value":{"content":[...],"isError":false}}}`
    ///
    /// Tool-response messages carry the `user` role in the DB, but we classify
    /// by block type first so they surface as `ToolResult`, not `UserMessage`.
    fn sqlite_content_block_to_entry(
        block: &serde_json::Value,
        role: &str,
    ) -> Option<SessionEntryType> {
        match block.get("type").and_then(|t| t.as_str()).unwrap_or_default() {
            "text" => {
                let text =
                    block.get("text").and_then(|t| t.as_str()).unwrap_or_default().to_string();
                if role == "user" {
                    Some(SessionEntryType::UserMessage { content: text })
                } else {
                    Some(SessionEntryType::AgentMessage {
                        content: text,
                        is_thinking: false,
                    })
                }
            }
            "toolRequest" => {
                let id = block.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                let call = block.get("toolCall");
                let value = call.and_then(|c| c.get("value")).or(call);
                let tool_name = value
                    .and_then(|v| v.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                let args = value
                    .and_then(|v| v.get("arguments"))
                    .cloned()
                    .unwrap_or(serde_json::json!({}));
                Some(SessionEntryType::ToolUse {
                    tool_name,
                    tool_id: Some(id),
                    args,
                })
            }
            "toolResponse" => {
                let id = block.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                let result = block.get("toolResult");
                let status = result.and_then(|r| r.get("status")).and_then(|v| v.as_str());
                let is_error_flag = result
                    .and_then(|r| r.get("value"))
                    .and_then(|v| v.get("isError"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let is_error = matches!(status, Some("error")) || is_error_flag;
                let content =
                    result.and_then(|r| r.get("value")).map(|v| v.to_string()).unwrap_or_default();
                Some(SessionEntryType::ToolResult {
                    tool_id: id,
                    content,
                    is_error,
                })
            }
            _ => None,
        }
    }

    /// Read the most recently updated session's messages from a Goose SQLite
    /// `sessions.db`, emitting only blocks not seen in a previous poll.
    fn read_latest_sqlite_events(
        db_path: &Path,
        pinned_session_id: Option<&str>,
        seen_blocks: &mut HashSet<String>,
        start_from_end: bool,
        event_index: &mut u64,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;

        let session_id = match pinned_session_id {
            Some(session_id) => session_id.to_owned(),
            None => match conn.query_row(
                "SELECT id FROM sessions ORDER BY updated_at DESC, created_at DESC, id DESC LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            ) {
                Ok(id) => id,
                Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(Vec::new()),
                Err(e) => return Err(SessionWatcherError::Io(std::io::Error::other(e))),
            },
        };

        let mut stmt = conn
            .prepare(
                "SELECT id, role, content_json FROM messages \
                 WHERE session_id = ?1 \
                 ORDER BY created_timestamp, id",
            )
            .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
        let mut rows = stmt
            .query([&session_id])
            .map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;

        let mut events = Vec::new();
        while let Some(row) =
            rows.next().map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?
        {
            let message_row_id: i64 =
                row.get(0).map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
            let role: String =
                row.get(1).map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
            let content_json: String =
                row.get(2).map_err(|e| SessionWatcherError::Io(std::io::Error::other(e)))?;
            let blocks: serde_json::Value = serde_json::from_str(&content_json).map_err(|e| {
                SessionWatcherError::JsonParse {
                    offset: *event_index,
                    message: format!("Failed to parse Goose SQLite content_json: {e}"),
                }
            })?;
            let Some(array) = blocks.as_array() else {
                continue;
            };
            for (block_idx, block) in array.iter().enumerate() {
                let block_key = format!("{message_row_id}:{block_idx}");
                if !seen_blocks.insert(block_key) {
                    continue;
                }
                if start_from_end {
                    continue;
                }
                if let Some(entry_type) = Self::sqlite_content_block_to_entry(block, &role) {
                    let mut event = SessionFileEvent::new(
                        format!("goose-sqlite-{}", Uuid::new_v4()),
                        entry_type,
                        *event_index,
                        AgentType::Goose,
                    );
                    event.raw_json = Some(block.to_string());
                    events.push(event);
                    *event_index += 1;
                }
            }
        }

        Ok(events)
    }

    /// Poll a Goose SQLite `sessions.db`, forwarding newly-appended message
    /// blocks as [`SessionFileEvent`]s. Mirrors the OpenCode SQLite watch loop.
    async fn watch_loop_sqlite(
        db_path: PathBuf,
        pinned_session_id: Option<String>,
        state: GooseSqliteWatchState,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let mut seen_blocks: HashSet<String> = HashSet::new();
        let mut event_index = state.events_seen.load(Ordering::Relaxed);
        let mut first_read = true;

        loop {
            if !state.running.load(Ordering::Relaxed) {
                return;
            }
            if shutdown_rx.try_recv().is_ok() {
                state.running.store(false, Ordering::Relaxed);
                return;
            }
            if !db_path.exists() {
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            let skip_existing = start_from_end && first_read;
            state.caught_up.store(false, Ordering::Relaxed);
            match Self::read_latest_sqlite_events(
                &db_path,
                pinned_session_id.as_deref(),
                &mut seen_blocks,
                skip_existing,
                &mut event_index,
            ) {
                Ok(events) => {
                    first_read = false;
                    let emitted = events.len();
                    for event in events {
                        if event_tx.send(event).await.is_err() {
                            state.running.store(false, Ordering::Relaxed);
                            return;
                        }
                        state.events_seen.store(event_index, Ordering::Relaxed);
                    }
                    state.caught_up.store(emitted == 0, Ordering::Relaxed);
                }
                Err(e) => {
                    trace!(
                        "GooseSessionWatcher: SQLite read failed for {}: {}",
                        db_path.display(),
                        e
                    );
                }
            }

            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
        }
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
        let watcher = GooseSessionWatcher {
            session_path: session_path.clone(),
            session_id: None,
            running: running.clone(),
            offset: offset.clone(),
            caught_up: Arc::new(AtomicBool::new(false)),
            shutdown_tx: None,
        };

        let mut parser = IncrementalJsonlParser::new(0);
        let mut buffer = vec![0u8; 8192];
        let mut line_count: u64 = 0; // Track line number for header detection

        // Wait for file to exist
        let mut file = loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }

            match File::open(&session_path).await {
                Ok(f) => {
                    break f;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    trace!(
                        "GooseSessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Err(e) => {
                    warn!(
                        "GooseSessionWatcher: Error opening file: {} - {}",
                        session_path.display(),
                        e
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        };

        // Seek to end if requested
        if start_from_end {
            if let Ok(pos) = file.seek(SeekFrom::End(0)).await {
                offset.store(pos, Ordering::Relaxed);
                parser.reset(pos);
                // If starting from end, we've "missed" existing lines
                // Count them for line_count tracking
                if let Ok(content) = tokio::fs::read_to_string(&session_path).await {
                    line_count = content.lines().count() as u64;
                }
                debug!(
                    "GooseSessionWatcher: Starting from end at offset {}, line_count={}",
                    pos, line_count
                );
            }
        }

        // Main watch loop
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
                warn!("GooseSessionWatcher: Error seeking: {}", e);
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
                        "GooseSessionWatcher: Read {} bytes at offset {}",
                        bytes_read, current_offset
                    );

                    let lines = parser.parse_new_content(data);

                    for (line_offset, json_line) in lines {
                        let is_first_line = line_count == 0;
                        line_count += 1;

                        match watcher.parse_entry(line_offset, &json_line, is_first_line) {
                            Ok(event) => {
                                if event_tx.send(event).await.is_err() {
                                    running.store(false, Ordering::Relaxed);
                                    return;
                                }
                            }
                            Err(e) => {
                                warn!(
                                    "GooseSessionWatcher: Error parsing entry at offset {}: {}",
                                    line_offset, e
                                );
                            }
                        }
                    }

                    offset.store(parser.offset(), Ordering::Relaxed);
                }
                Err(e) => {
                    warn!("GooseSessionWatcher: Error reading file: {}", e);
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;

                    // Check for file truncation
                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("GooseSessionWatcher: File truncated, resetting");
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

#[async_trait]
impl SessionFileWatcher for GooseSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::Goose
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
        let session_id = self.session_id.clone();
        let running = self.running.clone();
        let offset = self.offset.clone();
        let caught_up = self.caught_up.clone();

        // Current Goose persists a SQLite `sessions.db`; older releases used
        // per-session JSONL files. Dispatch on the extension so both formats are
        // supported (the JSONL path preserves backwards compatibility with
        // existing fixtures and tests).
        let is_sqlite = session_path.extension().is_some_and(|ext| ext == "db");

        tokio::spawn(async move {
            if is_sqlite {
                Self::watch_loop_sqlite(
                    session_path,
                    session_id,
                    GooseSqliteWatchState {
                        running,
                        events_seen: offset,
                        caught_up,
                    },
                    event_tx,
                    shutdown_rx,
                    start_from_end,
                )
                .await;
            } else {
                Self::watch_loop(
                    session_path,
                    running,
                    offset,
                    event_tx,
                    shutdown_rx,
                    start_from_end,
                )
                .await;
            }
        });

        debug!(
            "GooseSessionWatcher: Started watching {}",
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
            "GooseSessionWatcher: Stopped watching {}",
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

    fn is_caught_up(&self) -> bool {
        if self.session_path.extension().is_some_and(|ext| ext == "db") {
            return self.caught_up.load(Ordering::Relaxed);
        }
        match std::fs::metadata(&self.session_path) {
            Ok(metadata) => self.current_offset() >= metadata.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use tokio::fs;
    use tokio::io::AsyncWriteExt;
    use tokio::time::{Duration, timeout};

    /// Helper to create a Goose header.
    fn make_header(session_id: &str) -> String {
        format!(
            r#"{{"working_dir":"/workspace","description":"Test session","message_count":0,"total_tokens":0,"model":"claude-3-5-sonnet","provider":"anthropic","session_id":"{}","created":1705320000.0}}"#,
            session_id
        )
    }

    /// Helper to create a Goose user message.
    fn make_user_message(content: &str) -> String {
        format!(
            r#"{{"role":"user","content":[{{"type":"text","text":"{}"}}],"created":1705320001.0}}"#,
            content
        )
    }

    /// Helper to create a Goose assistant message.
    fn make_assistant_message(content: &str) -> String {
        format!(
            r#"{{"role":"assistant","content":[{{"type":"text","text":"{}"}}],"created":1705320002.0}}"#,
            content
        )
    }

    /// Helper to create a Goose tool request message.
    fn make_tool_request(tool_name: &str, tool_id: &str) -> String {
        format!(
            r#"{{"role":"assistant","content":[{{"type":"toolRequest","id":"{}","tool_name":"{}","arguments":{{"command":"ls -la"}}}}],"created":1705320003.0}}"#,
            tool_id, tool_name
        )
    }

    /// Helper to create a Goose tool response message.
    fn make_tool_response(tool_id: &str, content: &str) -> String {
        format!(
            r#"{{"role":"assistant","content":[{{"type":"toolResponse","id":"{}","tool_name":"developer__shell","content":"{}"}}],"created":1705320004.0}}"#,
            tool_id, content
        )
    }

    // ========================================================================
    // Basic Tests
    // ========================================================================

    #[test]
    fn test_watcher_creation() {
        let path = PathBuf::from("/tmp/20250115_120000.jsonl");
        let watcher = GooseSessionWatcher::new(path.clone());

        assert_eq!(watcher.session_path(), path.as_path());
        assert_eq!(watcher.agent_type(), AgentType::Goose);
        assert!(!watcher.is_running());
    }

    #[test]
    fn test_parse_header() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_header("test-session-001");

        let event = watcher.parse_entry(0, &json, true).expect("Should parse");

        match event.entry_type {
            SessionEntryType::SessionHeader {
                session_id,
                cwd,
                metadata,
            } => {
                assert_eq!(session_id, "test-session-001");
                assert_eq!(cwd, "/workspace");
                assert!(metadata.get("model").is_some());
            }
            _ => panic!("Expected SessionHeader, got {:?}", event.entry_type),
        }
    }

    #[test]
    fn test_parse_user_message() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_user_message("Hello, Goose!");

        let event = watcher.parse_entry(100, &json, false).expect("Should parse");

        match event.entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Hello, Goose!");
            }
            _ => panic!("Expected UserMessage, got {:?}", event.entry_type),
        }
    }

    #[test]
    fn test_parse_assistant_message() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_assistant_message("I'll help you!");

        let event = watcher.parse_entry(100, &json, false).expect("Should parse");

        match event.entry_type {
            SessionEntryType::AgentMessage {
                content,
                is_thinking,
            } => {
                assert_eq!(content, "I'll help you!");
                assert!(!is_thinking);
            }
            _ => panic!("Expected AgentMessage, got {:?}", event.entry_type),
        }
    }

    #[test]
    fn test_parse_tool_request() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_tool_request("developer__shell", "tc_abc123");

        let event = watcher.parse_entry(200, &json, false).expect("Should parse");

        match event.entry_type {
            SessionEntryType::ToolUse {
                tool_name,
                tool_id,
                args,
            } => {
                assert_eq!(tool_name, "developer__shell");
                assert_eq!(tool_id, Some("tc_abc123".to_string()));
                assert!(args.get("command").is_some());
            }
            _ => panic!("Expected ToolUse, got {:?}", event.entry_type),
        }
    }

    #[test]
    fn test_parse_tool_response() {
        let watcher = GooseSessionWatcher::new(PathBuf::from("/tmp/test.jsonl"));
        let json = make_tool_response("tc_abc123", "file1.txt\\nfile2.txt");

        let event = watcher.parse_entry(300, &json, false).expect("Should parse");

        match event.entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(tool_id, "tc_abc123");
                assert!(content.contains("file1.txt"));
                assert!(!is_error);
            }
            _ => panic!("Expected ToolResult, got {:?}", event.entry_type),
        }
    }

    // ========================================================================
    // Integration Tests
    // ========================================================================

    #[tokio::test]
    async fn test_watcher_detects_writes() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("20250115_120000.jsonl");

        // Create initial file with header
        let header = make_header("test-session");
        fs::write(&session_path, format!("{}\n", header))
            .await
            .expect("Failed to write");

        let mut watcher = GooseSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start");

        // Should receive header
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::SessionHeader { .. }
        ));

        // Append message
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&session_path)
            .await
            .expect("Failed to open");

        let message = make_assistant_message("Hello!");
        file.write_all(format!("{}\n", message).as_bytes())
            .await
            .expect("Failed to write");
        file.flush().await.expect("Failed to flush");

        // Should receive message
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::AgentMessage { .. }
        ));

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    async fn test_watcher_batched_writes() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("20250115_120000.jsonl");

        fs::write(&session_path, "").await.expect("Failed to create");

        let mut watcher = GooseSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start");

        // Write multiple entries at once
        let entries = [
            make_header("test-session"),
            make_user_message("Message 1"),
            make_assistant_message("Response 1"),
            make_tool_request("developer__shell", "tc_001"),
            make_tool_response("tc_001", "output"),
        ];

        let content = entries.join("\n") + "\n";
        fs::write(&session_path, content).await.expect("Failed to write");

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
    async fn test_watcher_start_from_end() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("20250115_120000.jsonl");

        // Create file with existing entries
        let entries = [
            make_header("test-session"),
            make_user_message("Old message"),
        ];
        fs::write(&session_path, entries.join("\n") + "\n")
            .await
            .expect("Failed to write");

        let mut watcher = GooseSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(true).await.expect("Failed to start");

        // Give watcher time to seek
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Append new entry
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&session_path)
            .await
            .expect("Failed to open");

        let new_message = make_assistant_message("New response");
        file.write_all(format!("{}\n", new_message).as_bytes())
            .await
            .expect("Failed to write");
        file.flush().await.expect("Failed to flush");

        // Should only receive the new entry (not treated as header since line_count was set)
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        match &event.entry_type {
            SessionEntryType::AgentMessage { content, .. } => {
                assert_eq!(content, "New response");
            }
            _ => panic!("Expected AgentMessage, got {:?}", event.entry_type),
        }

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    async fn test_watcher_tool_request_and_response() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_path = temp_dir.path().join("20250115_120000.jsonl");

        // Create file with tool request and response
        let entries = [
            make_header("test-session"),
            make_tool_request("developer__shell", "tc_test"),
            make_tool_response("tc_test", "command output"),
        ];
        fs::write(&session_path, entries.join("\n") + "\n")
            .await
            .expect("Failed to write");

        let mut watcher = GooseSessionWatcher::new(session_path.clone());
        let mut rx = watcher.start(false).await.expect("Failed to start");

        // Receive header
        let _ = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        // Receive tool request
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(event.entry_type, SessionEntryType::ToolUse { .. }));

        // Receive tool response
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::ToolResult { .. }
        ));

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    async fn test_sqlite_watcher_pins_session_across_concurrent_updates() {
        let temp_dir = TempDir::new().expect("create Goose SQLite fixture");
        let db_path = temp_dir.path().join("sessions.db");
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/goose-session-watcher");
        std::fs::create_dir_all(&log_dir).expect("create Goose watcher log directory");
        let log_path = log_dir.join(format!(
            "sqlite-pinning-{}-{}.log",
            std::process::id(),
            Uuid::new_v4()
        ));
        std::fs::write(&log_path, "test=sqlite-pinning\n").expect("initialize Goose watcher log");

        let conn = Connection::open(&db_path).expect("create Goose database");
        conn.execute_batch(
            "CREATE TABLE sessions (\
                 id TEXT PRIMARY KEY, working_dir TEXT NOT NULL, \
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL\
             );\
             CREATE TABLE messages (\
                 id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, role TEXT NOT NULL, \
                 content_json TEXT NOT NULL, created_timestamp INTEGER NOT NULL\
             );",
        )
        .expect("create Goose schema");
        conn.execute(
            "INSERT INTO sessions (id, working_dir, created_at, updated_at) \
             VALUES ('target', '/workspace', '2026-08-01 12:00:00', '2026-08-01 12:00:00'), \
                    ('foreign', '/foreign', '2026-08-01 12:00:01', '2026-08-01 12:00:02')",
            [],
        )
        .expect("insert Goose sessions");
        conn.execute(
            "INSERT INTO messages (id, session_id, role, content_json, created_timestamp) \
             VALUES (1, 'target', 'assistant', ?1, 1), \
                    (2, 'foreign', 'assistant', ?2, 2)",
            rusqlite::params![
                r#"[{"type":"text","text":"TARGET_INITIAL"}]"#,
                r#"[{"type":"text","text":"FOREIGN_INITIAL"}]"#,
            ],
        )
        .expect("insert initial Goose messages");

        let mut watcher = GooseSessionWatcher::new_pinned(db_path, "target".to_string());
        let mut rx = watcher.start(false).await.expect("start pinned Goose watcher");
        let first = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("target initial event timeout")
            .expect("Goose watcher closed");

        conn.execute(
            "UPDATE sessions SET updated_at = '2026-08-01 12:00:03' WHERE id = 'foreign'",
            [],
        )
        .expect("make foreign session newest");
        conn.execute(
            "INSERT INTO messages (id, session_id, role, content_json, created_timestamp) \
             VALUES (3, 'foreign', 'assistant', ?1, 3), \
                    (4, 'target', 'assistant', ?2, 4)",
            rusqlite::params![
                r#"[{"type":"text","text":"FOREIGN_NEWEST"}]"#,
                r#"[{"type":"text","text":"TARGET_APPENDED"}]"#,
            ],
        )
        .expect("insert concurrent Goose updates");
        let second = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("target appended event timeout")
            .expect("Goose watcher closed");
        timeout(Duration::from_secs(2), async {
            while !watcher.is_caught_up() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("pinned Goose watcher did not report caught up");
        watcher.stop().await.expect("stop pinned Goose watcher");

        let rendered = format!(
            "first={first:?}\nsecond={second:?}\ncaught_up={}\n",
            watcher.is_caught_up()
        );
        std::fs::write(&log_path, &rendered).expect("write Goose watcher log");
        assert!(
            rendered.contains("TARGET_INITIAL") && rendered.contains("TARGET_APPENDED"),
            "pinned target events were not preserved; log={}",
            log_path.display()
        );
        assert!(
            !rendered.contains("FOREIGN"),
            "a newer foreign Goose session took over the pinned watcher; log={}",
            log_path.display()
        );
    }
}
