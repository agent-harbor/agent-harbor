// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenCode Session File Watcher (1.1.x Multi-File Format)
//!
//! This module provides [`OpenCodeSessionWatcher`] for monitoring OpenCode
//! session files and parsing new entries as they're written.
//!
//! # OpenCode 1.1.x Session File Format
//!
//! OpenCode 1.1.x uses a multi-file storage format where data is split across
//! multiple directories:
//!
//! ```text
//! ~/.local/share/opencode/storage/
//! ├── session/{projectID}/ses_*.json    # Session metadata (no messages)
//! ├── message/{sessionID}/msg_*.json    # Message metadata (role, timestamps)
//! └── part/{messageID}/prt_*.json       # Message content (text, tools, etc.)
//! ```
//!
//! ## Session File Example
//!
//! ```json
//! {
//!   "id": "ses_abc123",
//!   "slug": "quick-canyon",
//!   "version": "1.1.23",
//!   "projectID": "global",
//!   "directory": "/workspace",
//!   "title": "New session",
//!   "time": {"created": 1770034882037, "updated": 1770034882126},
//!   "summary": {"additions": 0, "deletions": 0, "files": 0}
//! }
//! ```
//!
//! ## Message File Example
//!
//! ```json
//! {
//!   "id": "msg_abc123",
//!   "sessionID": "ses_abc123",
//!   "role": "user",
//!   "time": {"created": 1770033710660},
//!   "agent": "build"
//! }
//! ```
//!
//! ## Part File Examples
//!
//! Text content:
//! ```json
//! {"id": "prt_abc", "type": "text", "text": "Hello, how can I help?"}
//! ```
//!
//! Tool call with result:
//! ```json
//! {
//!   "id": "prt_xyz",
//!   "type": "tool",
//!   "callID": "call_123",
//!   "tool": "bash",
//!   "state": {
//!     "status": "completed",
//!     "input": {"command": "ls -la"},
//!     "output": "file1.txt\nfile2.txt"
//!   }
//! }
//! ```
//!
//! # Usage
//!
//! ```rust,ignore
//! use ah_agents::session_watchers::OpenCodeSessionWatcher;
//! use std::path::PathBuf;
//!
//! // Watch a session file (watcher extracts session ID and monitors related dirs)
//! let path = PathBuf::from("/home/user/.local/share/opencode/storage/session/global/ses_abc.json");
//! let mut watcher = OpenCodeSessionWatcher::new(path);
//!
//! let mut rx = watcher.start(true).await?;
//! while let Some(event) = rx.recv().await {
//!     println!("New entry: {:?}", event.entry_type);
//! }
//! ```
//!
//! # References
//!
//! - OpenCode project: https://github.com/sst/opencode
//! - Storage format based on analysis of OpenCode 1.1.x source code

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::fs;
use tokio::sync::mpsc;
use tracing::{debug, trace};
use uuid::Uuid;

use super::{
    DEFAULT_POLL_INTERVAL, SessionEntryType, SessionFileEvent, SessionFileWatcher,
    SessionWatcherError, SessionWatcherResult,
};

// ============================================================================
// OpenCode 1.1.x Format Types
// ============================================================================

/// OpenCode 1.1.x session metadata (stored in session files).
///
/// Session files only contain metadata about the session, not the actual
/// messages. Messages are stored in separate files under `storage/message/`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenCode11xSession {
    /// Session ID (e.g., "ses_abc123")
    pub id: String,
    /// Human-readable slug
    #[serde(default)]
    pub slug: String,
    /// OpenCode version
    #[serde(default)]
    pub version: String,
    /// Project ID (hash of working directory, or "global")
    #[serde(rename = "projectID", default)]
    pub project_id: String,
    /// Working directory
    #[serde(default)]
    pub directory: String,
    /// Session title
    #[serde(default)]
    pub title: String,
    /// Timestamps
    #[serde(default)]
    pub time: OpenCode11xTime,
    /// Summary statistics
    #[serde(default)]
    pub summary: OpenCode11xSummary,
}

/// OpenCode 1.1.x message metadata (stored in message files).
///
/// Message files contain metadata about each message but not the actual
/// content. Content is stored in part files under `storage/part/`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenCode11xMessage {
    /// Message ID (e.g., "msg_abc123")
    pub id: String,
    /// Session ID this message belongs to
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// Message role: "user" or "assistant"
    pub role: String,
    /// Timestamps
    #[serde(default)]
    pub time: OpenCode11xTime,
    /// Parent message ID (for threading)
    #[serde(rename = "parentID", default)]
    pub parent_id: Option<String>,
    /// Model ID used for this message
    #[serde(rename = "modelID", default)]
    pub model_id: Option<String>,
    /// Provider ID
    #[serde(rename = "providerID", default)]
    pub provider_id: Option<String>,
    /// Agent name
    #[serde(default)]
    pub agent: Option<String>,
}

/// OpenCode 1.1.x part (stored in part files).
///
/// Parts contain the actual message content. A single message may have
/// multiple parts (e.g., text + tool calls).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenCode11xPart {
    /// Part ID (e.g., "prt_abc123")
    pub id: String,
    /// Session ID
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// Message ID this part belongs to
    #[serde(rename = "messageID")]
    pub message_id: String,
    /// Part type: "text", "tool", "step-start", "step-finish", "reasoning", etc.
    #[serde(rename = "type")]
    pub part_type: String,

    // Fields for "text" type
    /// Text content (for "text" type)
    #[serde(default)]
    pub text: Option<String>,

    // Fields for "tool" type
    /// Tool call ID (for "tool" type)
    #[serde(rename = "callID", default)]
    pub call_id: Option<String>,
    /// Tool name (for "tool" type)
    #[serde(default)]
    pub tool: Option<String>,
    /// Tool state including input/output (for "tool" type)
    #[serde(default)]
    pub state: Option<OpenCode11xToolState>,

    // Fields for "reasoning" type
    /// Reasoning content
    #[serde(default)]
    pub reasoning: Option<String>,
}

/// Tool execution state in a tool part.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenCode11xToolState {
    /// Execution status: "pending", "running", "completed", "error"
    #[serde(default)]
    pub status: String,
    /// Tool input (JSON object with tool-specific fields)
    #[serde(default)]
    pub input: Option<serde_json::Value>,
    /// Tool output string
    #[serde(default)]
    pub output: Option<String>,
    /// Tool title/description
    #[serde(default)]
    pub title: Option<String>,
    /// Additional metadata
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    /// Execution time
    #[serde(default)]
    pub time: Option<OpenCode11xTimeRange>,
}

/// Time range for tool execution.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenCode11xTimeRange {
    /// Start timestamp (milliseconds)
    #[serde(default)]
    pub start: u64,
    /// End timestamp (milliseconds)
    #[serde(default)]
    pub end: u64,
}

/// Timestamps for sessions and messages.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenCode11xTime {
    /// Creation timestamp (milliseconds since epoch)
    #[serde(default)]
    pub created: u64,
    /// Last update timestamp (milliseconds since epoch)
    #[serde(default)]
    pub updated: u64,
    /// Completion timestamp (milliseconds since epoch)
    #[serde(default)]
    pub completed: u64,
}

/// Summary statistics for sessions.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenCode11xSummary {
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub files: u64,
}

// ============================================================================
// Legacy OpenCode Format Types (pre-1.1.x)
// Keep these for backwards compatibility with tests that use the old format.
// ============================================================================

/// Legacy OpenCode session (pre-1.1.x format with messages array).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeSession {
    pub session_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub model: String,
    pub messages: Vec<OpenCodeMessage>,
    pub metadata: OpenCodeMetadata,
}

/// Legacy OpenCode message (pre-1.1.x format).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<OpenCodeToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

/// Legacy OpenCode tool call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub call_type: String,
    pub function: OpenCodeFunction,
}

impl OpenCodeToolCall {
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
    pub name: String,
    pub arguments: String,
}

/// Legacy OpenCode metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OpenCodeMetadata {
    pub cwd: String,
    pub agent: String,
    pub provider: String,
}

// ============================================================================
// OpenCode Session Watcher (1.1.x Multi-File Format)
// ============================================================================

/// OpenCode session file watcher for 1.1.x multi-file format.
///
/// This watcher monitors OpenCode's multi-file storage structure:
/// - Session files in `storage/session/{projectID}/ses_*.json`
/// - Message files in `storage/message/{sessionID}/msg_*.json`
/// - Part files in `storage/part/{messageID}/prt_*.json`
///
/// # Implementation Details
///
/// 1. Accepts a session file path (e.g., `.../ses_abc.json`)
/// 2. Extracts the session ID from the filename
/// 3. Polls the `storage/message/{sessionID}/` directory for new message files
/// 4. For each message, polls `storage/part/{messageID}/` for part files
/// 5. Correlates parts into SessionFileEvent objects
#[derive(Debug)]
pub struct OpenCodeSessionWatcher {
    /// Path to the session file being watched
    session_path: PathBuf,
    /// Base storage directory (e.g., ~/.local/share/opencode/storage)
    storage_base: PathBuf,
    /// Session ID extracted from the session file (may be populated during watching)
    #[allow(dead_code)]
    session_id: Option<String>,
    /// Whether the watcher is currently running
    running: Arc<AtomicBool>,
    /// Number of events already processed (used as offset tracking)
    events_seen: Arc<AtomicU64>,
    /// Shutdown signal sender
    shutdown_tx: Option<mpsc::Sender<()>>,
}

impl OpenCodeSessionWatcher {
    /// Create a new OpenCode session watcher.
    ///
    /// # Arguments
    ///
    /// * `session_path` - Path to the session JSON file to watch. The watcher
    ///   extracts the session ID from this path and monitors related directories.
    ///
    /// # Note
    ///
    /// The file does not need to exist when the watcher is created. The
    /// watcher will wait for the file to be created if it doesn't exist.
    pub fn new(session_path: PathBuf) -> Self {
        // Derive the storage base from the session path
        // Session path: .../storage/session/{projectID}/ses_*.json
        // Storage base: .../storage/
        let storage_base = session_path
            .parent() // {projectID}
            .and_then(|p| p.parent()) // session
            .and_then(|p| p.parent()) // storage
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| {
                // Fallback to default storage location
                dirs_home().join(".local").join("share").join("opencode").join("storage")
            });

        Self {
            session_path,
            storage_base,
            session_id: None,
            running: Arc::new(AtomicBool::new(false)),
            events_seen: Arc::new(AtomicU64::new(0)),
            shutdown_tx: None,
        }
    }

    /// Extract session ID from the session file.
    async fn read_session_id(session_path: &Path) -> Option<String> {
        let content = fs::read(session_path).await.ok()?;
        let session: OpenCode11xSession = serde_json::from_slice(&content).ok()?;
        Some(session.id)
    }

    /// Get the message directory for a session.
    #[allow(dead_code)]
    fn message_dir(&self) -> PathBuf {
        self.storage_base
            .join("message")
            .join(self.session_id.as_deref().unwrap_or("unknown"))
    }

    /// Get the part directory for a message.
    #[allow(dead_code)]
    fn part_dir(&self, message_id: &str) -> PathBuf {
        self.storage_base.join("part").join(message_id)
    }

    /// Read and parse all message files for this session.
    #[allow(dead_code)]
    async fn read_messages(&self) -> Vec<OpenCode11xMessage> {
        let msg_dir = self.message_dir();
        let mut messages = Vec::new();

        let mut entries = match fs::read_dir(&msg_dir).await {
            Ok(entries) => entries,
            Err(_) => return messages,
        };

        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                if let Ok(content) = fs::read(&path).await {
                    if let Ok(msg) = serde_json::from_slice::<OpenCode11xMessage>(&content) {
                        messages.push(msg);
                    }
                }
            }
        }

        // Sort by creation time
        messages.sort_by_key(|m| m.time.created);
        messages
    }

    /// Read and parse all part files for a message.
    #[allow(dead_code)]
    async fn read_parts(&self, message_id: &str) -> Vec<OpenCode11xPart> {
        let part_dir = self.part_dir(message_id);
        let mut parts = Vec::new();

        let mut entries = match fs::read_dir(&part_dir).await {
            Ok(entries) => entries,
            Err(_) => return parts,
        };

        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                if let Ok(content) = fs::read(&path).await {
                    if let Ok(part) = serde_json::from_slice::<OpenCode11xPart>(&content) {
                        parts.push(part);
                    }
                }
            }
        }

        parts
    }

    /// Convert an OpenCode 1.1.x part to a SessionFileEvent.
    #[allow(dead_code)]
    fn part_to_event(
        &self,
        message: &OpenCode11xMessage,
        part: &OpenCode11xPart,
        index: u64,
    ) -> Option<SessionFileEvent> {
        let entry_type = match part.part_type.as_str() {
            "text" => {
                let content = part.text.clone().unwrap_or_default();
                if content.is_empty() {
                    return None;
                }
                match message.role.as_str() {
                    "user" => SessionEntryType::UserMessage { content },
                    "assistant" => SessionEntryType::AgentMessage {
                        content,
                        is_thinking: false,
                    },
                    _ => SessionEntryType::Unknown {
                        description: format!("Unknown role: {}", message.role),
                    },
                }
            }

            "reasoning" => {
                let content =
                    part.reasoning.clone().or_else(|| part.text.clone()).unwrap_or_default();
                if content.is_empty() {
                    return None;
                }
                SessionEntryType::AgentMessage {
                    content,
                    is_thinking: true,
                }
            }

            "tool" => {
                let tool_name = part.tool.clone().unwrap_or_else(|| "unknown".to_string());
                let call_id = part.call_id.clone().unwrap_or_default();

                // Detect sub-agent tool calls: "Task" or "dispatch_agent" spawn sub-agents.
                let is_sub_agent_tool =
                    tool_name == "Task" || tool_name == "dispatch_agent";

                if let Some(state) = &part.state {
                    // Check if this is a completed tool call with output
                    if state.status == "completed" || state.output.is_some() {
                        // Emit as ToolResult (tool call with result)
                        let output = state.output.clone().unwrap_or_default();
                        let is_error = state.status == "error";

                        let mut event = SessionFileEvent::new(
                            format!("opencode-{}-{}", part.id, Uuid::new_v4()),
                            SessionEntryType::ToolResult {
                                tool_id: format!("{}:{}", tool_name, call_id),
                                content: output,
                                is_error,
                            },
                            index,
                            AgentType::OpenCode,
                        );

                        if is_sub_agent_tool && !call_id.is_empty() {
                            event.sub_agent_id = Some(call_id);
                        }

                        return Some(event);
                    } else {
                        // Tool call without result yet
                        let args = state.input.clone().unwrap_or(serde_json::Value::Null);
                        let entry_type = SessionEntryType::ToolUse {
                            tool_name: tool_name.clone(),
                            tool_id: Some(call_id.clone()),
                            args,
                        };

                        if is_sub_agent_tool && !call_id.is_empty() {
                            let event_id = format!("opencode-{}-{}", part.id, Uuid::new_v4());
                            let mut event = SessionFileEvent::new(
                                event_id,
                                entry_type,
                                index,
                                AgentType::OpenCode,
                            );
                            event.sub_agent_id = Some(call_id);
                            return Some(event);
                        }

                        entry_type
                    }
                } else {
                    return None;
                }
            }

            // Skip lifecycle events
            "step-start" | "step-finish" => return None,

            other => {
                trace!("Unknown part type: {}", other);
                return None;
            }
        };

        let event_id = format!("opencode-{}-{}", part.id, Uuid::new_v4());
        Some(SessionFileEvent::new(
            event_id,
            entry_type,
            index,
            AgentType::OpenCode,
        ))
    }

    /// Main watch loop for 1.1.x multi-file format.
    async fn watch_loop_11x(
        session_path: PathBuf,
        storage_base: PathBuf,
        running: Arc<AtomicBool>,
        events_seen: Arc<AtomicU64>,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        // Wait for session file to exist and read session ID
        let session_id = loop {
            if !running.load(Ordering::Relaxed) {
                debug!("OpenCodeSessionWatcher: Shutdown requested before session file found");
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                debug!("OpenCodeSessionWatcher: Shutdown signal received");
                running.store(false, Ordering::Relaxed);
                return;
            }

            if let Some(id) = Self::read_session_id(&session_path).await {
                debug!("OpenCodeSessionWatcher: Found session ID: {}", id);
                break id;
            }

            trace!(
                "OpenCodeSessionWatcher: Waiting for session file: {}",
                session_path.display()
            );
            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
        };

        let msg_dir = storage_base.join("message").join(&session_id);
        let part_base = storage_base.join("part");

        // Track which messages and parts we've already processed
        let mut seen_messages: HashSet<String> = HashSet::new();
        let mut seen_parts: HashSet<String> = HashSet::new();

        // If starting from end, mark all existing content as seen
        if start_from_end {
            // Read existing messages
            if let Ok(mut entries) = fs::read_dir(&msg_dir).await {
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let path = entry.path();
                    if path.extension().is_some_and(|ext| ext == "json") {
                        if let Ok(content) = fs::read(&path).await {
                            if let Ok(msg) = serde_json::from_slice::<OpenCode11xMessage>(&content)
                            {
                                seen_messages.insert(msg.id.clone());

                                // Mark all parts as seen
                                let part_dir = part_base.join(&msg.id);
                                if let Ok(mut part_entries) = fs::read_dir(&part_dir).await {
                                    while let Ok(Some(part_entry)) = part_entries.next_entry().await
                                    {
                                        let part_path = part_entry.path();
                                        if part_path.extension().is_some_and(|ext| ext == "json") {
                                            if let Ok(part_content) = fs::read(&part_path).await {
                                                if let Ok(part) =
                                                    serde_json::from_slice::<OpenCode11xPart>(
                                                        &part_content,
                                                    )
                                                {
                                                    seen_parts.insert(part.id.clone());
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            debug!(
                "OpenCodeSessionWatcher: Starting from end with {} messages, {} parts seen",
                seen_messages.len(),
                seen_parts.len()
            );
        }

        let mut event_index = events_seen.load(Ordering::Relaxed);

        // Main polling loop
        loop {
            if !running.load(Ordering::Relaxed) {
                debug!("OpenCodeSessionWatcher: Shutdown requested");
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                debug!("OpenCodeSessionWatcher: Shutdown signal received");
                running.store(false, Ordering::Relaxed);
                return;
            }

            // Read all messages
            let mut messages = Vec::new();
            if let Ok(mut entries) = fs::read_dir(&msg_dir).await {
                while let Ok(Some(entry)) = entries.next_entry().await {
                    let path = entry.path();
                    if path.extension().is_some_and(|ext| ext == "json") {
                        if let Ok(content) = fs::read(&path).await {
                            if let Ok(msg) = serde_json::from_slice::<OpenCode11xMessage>(&content)
                            {
                                messages.push(msg);
                            }
                        }
                    }
                }
            }

            // Sort by creation time
            messages.sort_by_key(|m| m.time.created);

            // Process each message
            for message in &messages {
                // Read parts for this message
                let part_dir = part_base.join(&message.id);
                let mut parts = Vec::new();

                if let Ok(mut entries) = fs::read_dir(&part_dir).await {
                    while let Ok(Some(entry)) = entries.next_entry().await {
                        let path = entry.path();
                        if path.extension().is_some_and(|ext| ext == "json") {
                            if let Ok(content) = fs::read(&path).await {
                                if let Ok(part) =
                                    serde_json::from_slice::<OpenCode11xPart>(&content)
                                {
                                    parts.push(part);
                                }
                            }
                        }
                    }
                }

                // Process new parts
                for part in parts {
                    if seen_parts.contains(&part.id) {
                        continue;
                    }

                    seen_parts.insert(part.id.clone());

                    if let Some(event) = Self::part_to_event_static(message, &part, event_index) {
                        if event_tx.send(event).await.is_err() {
                            debug!("OpenCodeSessionWatcher: Event channel closed");
                            running.store(false, Ordering::Relaxed);
                            return;
                        }
                        event_index += 1;
                        events_seen.store(event_index, Ordering::Relaxed);
                    }
                }

                // Mark message as seen
                seen_messages.insert(message.id.clone());
            }

            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
        }
    }

    /// Static version of part_to_event for use in watch loop and external parsing.
    pub fn part_to_event_static(
        message: &OpenCode11xMessage,
        part: &OpenCode11xPart,
        index: u64,
    ) -> Option<SessionFileEvent> {
        let entry_type = match part.part_type.as_str() {
            "text" => {
                let content = part.text.clone().unwrap_or_default();
                if content.is_empty() {
                    return None;
                }
                match message.role.as_str() {
                    "user" => SessionEntryType::UserMessage { content },
                    "assistant" => SessionEntryType::AgentMessage {
                        content,
                        is_thinking: false,
                    },
                    _ => SessionEntryType::Unknown {
                        description: format!("Unknown role: {}", message.role),
                    },
                }
            }

            "reasoning" => {
                let content =
                    part.reasoning.clone().or_else(|| part.text.clone()).unwrap_or_default();
                if content.is_empty() {
                    return None;
                }
                SessionEntryType::AgentMessage {
                    content,
                    is_thinking: true,
                }
            }

            "tool" => {
                let tool_name = part.tool.clone().unwrap_or_else(|| "unknown".to_string());
                let call_id = part.call_id.clone().unwrap_or_default();

                // Detect sub-agent tool calls: OpenCode shares the same tool protocol
                // as Claude Code, where "Task" or "dispatch_agent" tools spawn sub-agents.
                let is_sub_agent_tool =
                    tool_name == "Task" || tool_name == "dispatch_agent";

                if let Some(state) = &part.state {
                    if state.status == "completed" || state.output.is_some() {
                        let output = state.output.clone().unwrap_or_default();
                        let is_error = state.status == "error";

                        let mut event = SessionFileEvent::new(
                            format!("opencode-{}-{}", part.id, Uuid::new_v4()),
                            SessionEntryType::ToolResult {
                                tool_id: format!("{}:{}", tool_name, call_id),
                                content: output,
                                is_error,
                            },
                            index,
                            AgentType::OpenCode,
                        );

                        if is_sub_agent_tool && !call_id.is_empty() {
                            event.sub_agent_id = Some(call_id);
                        }

                        return Some(event);
                    } else {
                        let args = state.input.clone().unwrap_or(serde_json::Value::Null);
                        let entry_type = SessionEntryType::ToolUse {
                            tool_name: tool_name.clone(),
                            tool_id: Some(call_id.clone()),
                            args,
                        };

                        if is_sub_agent_tool && !call_id.is_empty() {
                            let event_id = format!("opencode-{}-{}", part.id, Uuid::new_v4());
                            let mut event = SessionFileEvent::new(
                                event_id,
                                entry_type,
                                index,
                                AgentType::OpenCode,
                            );
                            event.sub_agent_id = Some(call_id);
                            return Some(event);
                        }

                        entry_type
                    }
                } else {
                    return None;
                }
            }

            "step-start" | "step-finish" => return None,

            other => {
                trace!("Unknown part type: {}", other);
                return None;
            }
        };

        let event_id = format!("opencode-{}-{}", part.id, Uuid::new_v4());
        Some(SessionFileEvent::new(
            event_id,
            entry_type,
            index,
            AgentType::OpenCode,
        ))
    }

    // ========================================================================
    // Legacy Format Support (for backwards compatibility with tests)
    // ========================================================================

    /// Main watch loop for legacy single-file format (pre-1.1.x).
    ///
    /// The legacy format stores all messages in a single JSON file that is
    /// rewritten on each update. We need to poll the file for changes and
    /// parse new messages incrementally.
    async fn watch_loop_legacy(
        session_path: PathBuf,
        running: Arc<AtomicBool>,
        events_seen: Arc<AtomicU64>,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let mut messages_seen: usize = 0;
        let mut last_file_len: u64 = 0;
        let mut file_found = false;

        // Initial phase: wait for file to exist
        while !file_found {
            if !running.load(Ordering::Relaxed) {
                debug!("OpenCodeSessionWatcher: Shutdown requested before file found");
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                debug!("OpenCodeSessionWatcher: Shutdown signal received");
                running.store(false, Ordering::Relaxed);
                return;
            }

            match fs::metadata(&session_path).await {
                Ok(metadata) => {
                    file_found = true;
                    last_file_len = metadata.len();

                    // Read and process the initial file content
                    if let Ok(content) = fs::read(&session_path).await {
                        if let Ok(session) = serde_json::from_slice::<OpenCodeSession>(&content) {
                            if start_from_end {
                                // Just count messages to skip them
                                messages_seen = session.messages.len();
                                events_seen.store(messages_seen as u64, Ordering::Relaxed);
                                debug!(
                                    "OpenCodeSessionWatcher: Starting from end, {} messages seen",
                                    messages_seen
                                );
                            } else {
                                // Emit events for existing messages
                                match Self::parse_new_entries_legacy(&content, 0) {
                                    Ok(events) => {
                                        let new_count = events.len();
                                        for event in events {
                                            if event_tx.send(event).await.is_err() {
                                                debug!(
                                                    "OpenCodeSessionWatcher: Event channel closed"
                                                );
                                                running.store(false, Ordering::Relaxed);
                                                return;
                                            }
                                        }
                                        messages_seen = new_count;
                                        events_seen.store(messages_seen as u64, Ordering::Relaxed);
                                        debug!(
                                            "OpenCodeSessionWatcher: Initial parse emitted {} events",
                                            new_count
                                        );
                                    }
                                    Err(e) => {
                                        debug!(
                                            "OpenCodeSessionWatcher: Error parsing initial file: {}",
                                            e
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                Err(_) => {
                    trace!(
                        "OpenCodeSessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                }
            }

            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
        }

        // Main watch loop
        loop {
            if !running.load(Ordering::Relaxed) {
                debug!("OpenCodeSessionWatcher: Shutdown requested");
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                debug!("OpenCodeSessionWatcher: Shutdown signal received");
                running.store(false, Ordering::Relaxed);
                return;
            }

            // Check if file has changed
            let current_len = match fs::metadata(&session_path).await {
                Ok(m) => m.len(),
                Err(e) => {
                    trace!(
                        "OpenCodeSessionWatcher: Error checking file: {} - {}",
                        session_path.display(),
                        e
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                    continue;
                }
            };

            if current_len != last_file_len {
                last_file_len = current_len;

                // Read and parse the file
                let content = match fs::read(&session_path).await {
                    Ok(c) => c,
                    Err(e) => {
                        debug!(
                            "OpenCodeSessionWatcher: Error reading file: {} - {}",
                            session_path.display(),
                            e
                        );
                        tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                        continue;
                    }
                };

                match Self::parse_new_entries_legacy(&content, messages_seen) {
                    Ok(events) => {
                        let new_event_count = events.len();
                        for event in events {
                            if event_tx.send(event).await.is_err() {
                                debug!("OpenCodeSessionWatcher: Event channel closed");
                                running.store(false, Ordering::Relaxed);
                                return;
                            }
                        }
                        messages_seen += new_event_count;
                        events_seen.store(messages_seen as u64, Ordering::Relaxed);
                        debug!(
                            "OpenCodeSessionWatcher: Emitted {} new events, total seen: {}",
                            new_event_count, messages_seen
                        );
                    }
                    Err(e) => {
                        debug!("OpenCodeSessionWatcher: Error parsing session: {}", e);
                    }
                }
            }

            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
        }
    }

    /// Parse a legacy OpenCode session file and return new events.
    /// This is kept for backwards compatibility with tests using the old format.
    #[allow(dead_code)]
    fn parse_new_entries_legacy(
        content: &[u8],
        messages_seen: usize,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let session: OpenCodeSession =
            serde_json::from_slice(content).map_err(|e| SessionWatcherError::JsonParse {
                offset: 0,
                message: format!("Failed to parse OpenCode session JSON: {}", e),
            })?;

        let mut events = Vec::new();

        for (idx, message) in session.messages.iter().enumerate().skip(messages_seen) {
            let entry_type = Self::convert_legacy_message_to_entry_type(message);
            let event_id = format!("opencode-{}-{}", idx, Uuid::new_v4());

            let mut event =
                SessionFileEvent::new(event_id, entry_type, idx as u64, AgentType::OpenCode);

            if let Ok(raw) = serde_json::to_string(message) {
                event.raw_json = Some(raw);
            }

            events.push(event);
        }

        Ok(events)
    }

    /// Convert a legacy OpenCode message to a SessionEntryType.
    #[allow(dead_code)]
    fn convert_legacy_message_to_entry_type(message: &OpenCodeMessage) -> SessionEntryType {
        match message.role.as_str() {
            "user" => SessionEntryType::UserMessage {
                content: message.content.clone().unwrap_or_default(),
            },

            "assistant" => {
                if let Some(tool_calls) = &message.tool_calls {
                    if let Some(first_call) = tool_calls.first() {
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

                SessionEntryType::AgentMessage {
                    content: message.content.clone().unwrap_or_default(),
                    is_thinking: false,
                }
            }

            "tool" => SessionEntryType::ToolResult {
                tool_id: message.tool_call_id.clone().unwrap_or_default(),
                content: message.content.clone().unwrap_or_default(),
                is_error: false,
            },

            other => SessionEntryType::Unknown {
                description: format!("Unknown message role: {}", other),
            },
        }
    }
}

/// Get the user's home directory.
fn dirs_home() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"))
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
        let storage_base = self.storage_base.clone();
        let running = self.running.clone();
        let events_seen = self.events_seen.clone();

        // Detect format: 1.1.x uses storage/session/{projectID}/ses_*.json path structure.
        // Normalize to forward slashes for cross-platform comparison (Windows uses backslashes).
        let session_path_normalized = session_path.to_string_lossy().replace('\\', "/");
        let is_11x_format = session_path_normalized.contains("/storage/session/");

        if is_11x_format {
            debug!(
                "OpenCodeSessionWatcher: Using 1.1.x multi-file format for {}",
                session_path.display()
            );
            tokio::spawn(async move {
                Self::watch_loop_11x(
                    session_path,
                    storage_base,
                    running,
                    events_seen,
                    event_tx,
                    shutdown_rx,
                    start_from_end,
                )
                .await;
            });
        } else {
            debug!(
                "OpenCodeSessionWatcher: Using legacy single-file format for {}",
                session_path.display()
            );
            tokio::spawn(async move {
                Self::watch_loop_legacy(
                    session_path,
                    running,
                    events_seen,
                    event_tx,
                    shutdown_rx,
                    start_from_end,
                )
                .await;
            });
        }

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
        self.events_seen.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use tokio::fs;
    use tokio::time::{Duration, timeout};

    // ========================================================================
    // Test Helpers for 1.1.x Format
    // ========================================================================

    async fn setup_11x_storage(temp_dir: &TempDir) -> (PathBuf, String) {
        let storage = temp_dir.path().join("storage");
        let session_dir = storage.join("session").join("global");
        let message_dir = storage.join("message");
        let part_dir = storage.join("part");

        fs::create_dir_all(&session_dir).await.unwrap();
        fs::create_dir_all(&message_dir).await.unwrap();
        fs::create_dir_all(&part_dir).await.unwrap();

        let session_id = "ses_test123";
        let session = OpenCode11xSession {
            id: session_id.to_string(),
            slug: "test-session".to_string(),
            version: "1.1.23".to_string(),
            project_id: "global".to_string(),
            directory: "/workspace".to_string(),
            title: "Test Session".to_string(),
            time: OpenCode11xTime {
                created: 1700000000000,
                updated: 1700000000000,
                completed: 0,
            },
            summary: OpenCode11xSummary::default(),
        };

        let session_path = session_dir.join(format!("{}.json", session_id));
        fs::write(&session_path, serde_json::to_string(&session).unwrap())
            .await
            .unwrap();

        // Create message directory for this session
        fs::create_dir_all(message_dir.join(session_id)).await.unwrap();

        (session_path, session_id.to_string())
    }

    async fn add_user_message(temp_dir: &TempDir, session_id: &str, msg_id: &str, content: &str) {
        let storage = temp_dir.path().join("storage");
        let msg_dir = storage.join("message").join(session_id);
        let part_dir = storage.join("part").join(msg_id);

        fs::create_dir_all(&msg_dir).await.unwrap();
        fs::create_dir_all(&part_dir).await.unwrap();

        // Create message file
        let message = OpenCode11xMessage {
            id: msg_id.to_string(),
            session_id: session_id.to_string(),
            role: "user".to_string(),
            time: OpenCode11xTime {
                created: chrono::Utc::now().timestamp_millis() as u64,
                updated: 0,
                completed: 0,
            },
            parent_id: None,
            model_id: None,
            provider_id: None,
            agent: None,
        };
        fs::write(
            msg_dir.join(format!("{}.json", msg_id)),
            serde_json::to_string(&message).unwrap(),
        )
        .await
        .unwrap();

        // Create part file
        let part = OpenCode11xPart {
            id: format!("prt_{}", msg_id),
            session_id: session_id.to_string(),
            message_id: msg_id.to_string(),
            part_type: "text".to_string(),
            text: Some(content.to_string()),
            call_id: None,
            tool: None,
            state: None,
            reasoning: None,
        };
        fs::write(
            part_dir.join(format!("prt_{}.json", msg_id)),
            serde_json::to_string(&part).unwrap(),
        )
        .await
        .unwrap();
    }

    async fn add_assistant_message(
        temp_dir: &TempDir,
        session_id: &str,
        msg_id: &str,
        content: &str,
    ) {
        let storage = temp_dir.path().join("storage");
        let msg_dir = storage.join("message").join(session_id);
        let part_dir = storage.join("part").join(msg_id);

        fs::create_dir_all(&msg_dir).await.unwrap();
        fs::create_dir_all(&part_dir).await.unwrap();

        let message = OpenCode11xMessage {
            id: msg_id.to_string(),
            session_id: session_id.to_string(),
            role: "assistant".to_string(),
            time: OpenCode11xTime {
                created: chrono::Utc::now().timestamp_millis() as u64,
                updated: 0,
                completed: 0,
            },
            parent_id: None,
            model_id: None,
            provider_id: None,
            agent: None,
        };
        fs::write(
            msg_dir.join(format!("{}.json", msg_id)),
            serde_json::to_string(&message).unwrap(),
        )
        .await
        .unwrap();

        let part = OpenCode11xPart {
            id: format!("prt_{}", msg_id),
            session_id: session_id.to_string(),
            message_id: msg_id.to_string(),
            part_type: "text".to_string(),
            text: Some(content.to_string()),
            call_id: None,
            tool: None,
            state: None,
            reasoning: None,
        };
        fs::write(
            part_dir.join(format!("prt_{}.json", msg_id)),
            serde_json::to_string(&part).unwrap(),
        )
        .await
        .unwrap();
    }

    async fn add_tool_call(
        temp_dir: &TempDir,
        session_id: &str,
        msg_id: &str,
        tool_name: &str,
        output: &str,
    ) {
        let storage = temp_dir.path().join("storage");
        let msg_dir = storage.join("message").join(session_id);
        let part_dir = storage.join("part").join(msg_id);

        fs::create_dir_all(&msg_dir).await.unwrap();
        fs::create_dir_all(&part_dir).await.unwrap();

        let message = OpenCode11xMessage {
            id: msg_id.to_string(),
            session_id: session_id.to_string(),
            role: "assistant".to_string(),
            time: OpenCode11xTime {
                created: chrono::Utc::now().timestamp_millis() as u64,
                updated: 0,
                completed: 0,
            },
            parent_id: None,
            model_id: None,
            provider_id: None,
            agent: None,
        };
        fs::write(
            msg_dir.join(format!("{}.json", msg_id)),
            serde_json::to_string(&message).unwrap(),
        )
        .await
        .unwrap();

        let part = OpenCode11xPart {
            id: format!("prt_{}", msg_id),
            session_id: session_id.to_string(),
            message_id: msg_id.to_string(),
            part_type: "tool".to_string(),
            text: None,
            call_id: Some("call_123".to_string()),
            tool: Some(tool_name.to_string()),
            state: Some(OpenCode11xToolState {
                status: "completed".to_string(),
                input: Some(serde_json::json!({"command": "ls -la"})),
                output: Some(output.to_string()),
                title: None,
                metadata: None,
                time: None,
            }),
            reasoning: None,
        };
        fs::write(
            part_dir.join(format!("prt_{}.json", msg_id)),
            serde_json::to_string(&part).unwrap(),
        )
        .await
        .unwrap();
    }

    // ========================================================================
    // 1.1.x Format Tests
    // ========================================================================

    #[test]
    fn test_watcher_creation() {
        let path =
            PathBuf::from("/home/user/.local/share/opencode/storage/session/global/ses_test.json");
        let watcher = OpenCodeSessionWatcher::new(path.clone());

        assert_eq!(watcher.session_path(), path.as_path());
        assert_eq!(watcher.agent_type(), AgentType::OpenCode);
        assert!(!watcher.is_running());
        assert_eq!(watcher.current_offset(), 0);
    }

    #[tokio::test]
    async fn test_11x_watcher_detects_messages() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let (session_path, session_id) = setup_11x_storage(&temp_dir).await;

        let mut watcher = OpenCodeSessionWatcher::new(session_path);
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");

        // Give watcher time to start
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Add a user message
        add_user_message(&temp_dir, &session_id, "msg_001", "Hello OpenCode!").await;

        // Wait for event
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout waiting for event")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::UserMessage { .. }
        ));

        if let SessionEntryType::UserMessage { content } = &event.entry_type {
            assert_eq!(content, "Hello OpenCode!");
        }

        watcher.stop().await.expect("Failed to stop watcher");
    }

    #[tokio::test]
    async fn test_11x_watcher_detects_assistant_messages() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let (session_path, session_id) = setup_11x_storage(&temp_dir).await;

        let mut watcher = OpenCodeSessionWatcher::new(session_path);
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");

        tokio::time::sleep(Duration::from_millis(100)).await;

        add_assistant_message(
            &temp_dir,
            &session_id,
            "msg_002",
            "I'll help you with that.",
        )
        .await;

        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::AgentMessage { .. }
        ));

        if let SessionEntryType::AgentMessage {
            content,
            is_thinking,
        } = &event.entry_type
        {
            assert_eq!(content, "I'll help you with that.");
            assert!(!is_thinking);
        }

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    async fn test_11x_watcher_detects_tool_calls() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let (session_path, session_id) = setup_11x_storage(&temp_dir).await;

        let mut watcher = OpenCodeSessionWatcher::new(session_path);
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");

        tokio::time::sleep(Duration::from_millis(100)).await;

        add_tool_call(
            &temp_dir,
            &session_id,
            "msg_003",
            "bash",
            "file1.txt\nfile2.txt",
        )
        .await;

        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        assert!(matches!(
            event.entry_type,
            SessionEntryType::ToolResult { .. }
        ));

        if let SessionEntryType::ToolResult {
            content, is_error, ..
        } = &event.entry_type
        {
            assert!(content.contains("file1.txt"));
            assert!(!is_error);
        }

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    async fn test_11x_watcher_start_from_end() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let (session_path, session_id) = setup_11x_storage(&temp_dir).await;

        // Add messages before starting watcher
        add_user_message(&temp_dir, &session_id, "msg_old1", "Old message 1").await;
        add_assistant_message(&temp_dir, &session_id, "msg_old2", "Old response").await;

        let mut watcher = OpenCodeSessionWatcher::new(session_path);
        let mut rx = watcher.start(true).await.expect("Failed to start watcher");

        tokio::time::sleep(Duration::from_millis(100)).await;

        // Add new message after starting
        add_user_message(&temp_dir, &session_id, "msg_new", "New message").await;

        // Should only receive the new message
        let event = timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("Timeout")
            .expect("Channel closed");

        if let SessionEntryType::UserMessage { content } = &event.entry_type {
            assert_eq!(content, "New message");
        } else {
            panic!("Expected UserMessage, got {:?}", event.entry_type);
        }

        watcher.stop().await.expect("Failed to stop");
    }

    #[tokio::test]
    async fn test_11x_watcher_multiple_messages() {
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let (session_path, session_id) = setup_11x_storage(&temp_dir).await;

        let mut watcher = OpenCodeSessionWatcher::new(session_path);
        let mut rx = watcher.start(false).await.expect("Failed to start watcher");

        tokio::time::sleep(Duration::from_millis(100)).await;

        // Add multiple messages
        add_user_message(&temp_dir, &session_id, "msg_a", "Message A").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        add_assistant_message(&temp_dir, &session_id, "msg_b", "Message B").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        add_user_message(&temp_dir, &session_id, "msg_c", "Message C").await;

        // Collect events
        let mut received = 0;
        while received < 3 {
            match timeout(Duration::from_secs(2), rx.recv()).await {
                Ok(Some(_)) => received += 1,
                Ok(None) => panic!("Channel closed after {} events", received),
                Err(_) => panic!("Timeout after {} events", received),
            }
        }

        assert_eq!(received, 3);
        watcher.stop().await.expect("Failed to stop");
    }

    // ========================================================================
    // Legacy Format Tests (backwards compatibility)
    // ========================================================================

    fn make_legacy_session(messages: Vec<OpenCodeMessage>) -> String {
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

    #[test]
    fn test_parse_legacy_user_message() {
        let messages = vec![make_user_message("Hello, OpenCode!")];
        let session_json = make_legacy_session(messages);

        let events = OpenCodeSessionWatcher::parse_new_entries_legacy(session_json.as_bytes(), 0)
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
    fn test_parse_legacy_assistant_message() {
        let messages = vec![make_assistant_message("I'll help you with that.")];
        let session_json = make_legacy_session(messages);

        let events = OpenCodeSessionWatcher::parse_new_entries_legacy(session_json.as_bytes(), 0)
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
    fn test_parse_legacy_only_new_messages() {
        let messages = vec![
            make_user_message("First message"),
            make_assistant_message("First response"),
            make_user_message("Second message"),
            make_assistant_message("Second response"),
        ];
        let session_json = make_legacy_session(messages);

        // Parse with 2 messages already seen
        let events = OpenCodeSessionWatcher::parse_new_entries_legacy(session_json.as_bytes(), 2)
            .expect("Should parse");

        assert_eq!(events.len(), 2, "Should only return 2 new messages");

        match &events[0].entry_type {
            SessionEntryType::UserMessage { content } => {
                assert_eq!(content, "Second message");
            }
            _ => panic!("Expected UserMessage"),
        }
    }
}
