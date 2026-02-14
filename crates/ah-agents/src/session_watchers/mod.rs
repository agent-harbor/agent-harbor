// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session File Watchers for Agent Message Monitoring
//!
//! This module provides infrastructure for monitoring agent session files and parsing
//! new entries as they're written. This complements PTY-based message detection by
//! providing structured JSON data directly from the agent's native session files.
//!
//! # Architecture
//!
//! ```text
//! Agent writes to session file
//!         │
//!         ▼
//! ┌─────────────────────┐
//! │  SessionFileWatcher │ ── inotify/FSEvents
//! │  (trait impl)       │
//! └─────────┬───────────┘
//!           │
//!           ▼
//! ┌─────────────────────┐
//! │ IncrementalJsonlParser │
//! │ (tracks file offset)   │
//! └─────────┬───────────┘
//!           │
//!           ▼
//! ┌─────────────────────┐
//! │  SessionFileEvent   │
//! │  (parsed entry)     │
//! └─────────────────────┘
//! ```
//!
//! # Session File Locations
//!
//! | Agent | Session File Pattern |
//! |-------+----------------------|
//! | Claude Code | `~/.claude/projects/<encoded-path>/<session-id>.jsonl` |
//! | Codex | `~/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl` |
//! | Goose | `~/.local/share/goose/sessions/YYYYMMDD_HHMMSS.jsonl` |
//! | OpenCode 1.1.x | `~/.local/share/opencode/storage/session/{projectID}/ses_*.json` |
//!
//! Note: OpenCode 1.1.x uses a multi-file format where session files only contain
//! metadata. Message content is stored in separate files under `storage/message/`
//! and `storage/part/`.
//!
//! # Trade-offs vs PTY Parsing
//!
//! **Pros:**
//! - Structured JSON data, agent has already done parsing
//! - More reliable than regex-based PTY parsing
//! - Access to internal agent state not visible in terminal output
//!
//! **Cons:**
//! - Buffering delays (file writes may be delayed)
//! - File location varies by agent and may change between versions
//! - Not all agents write session files in real-time
//!
//! # Usage
//!
//! ```rust,ignore
//! use ah_agents::session_watchers::{SessionFileWatcher, create_watcher_for_path};
//! use ah_core::observed_events::AgentType;
//!
//! // Create a watcher based on the file path
//! let (watcher, agent_type) = create_watcher_for_path("/home/user/.claude/projects/-home-user-project/session.jsonl").await?;
//!
//! // Process events as they arrive
//! while let Some(event) = watcher.next_event().await {
//!     println!("Agent message: {}", event.content());
//! }
//! ```

pub mod claude_code;
pub mod codex;
pub mod goose;
pub mod opencode;

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

// Re-exports for convenience
pub use claude_code::ClaudeCodeSessionWatcher;
pub use codex::CodexSessionWatcher;
pub use goose::GooseSessionWatcher;
pub use opencode::OpenCodeSessionWatcher;

/// Maximum time to wait for file events before timing out.
pub const DEFAULT_EVENT_TIMEOUT: Duration = Duration::from_millis(100);

/// Polling interval for file size checks when inotify is not available.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// An event parsed from an agent session file.
///
/// This struct represents a single entry that was read from the session file,
/// containing the parsed content and metadata about when and where it was read.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionFileEvent {
    /// Unique identifier for this event
    pub event_id: String,

    /// The type of session entry (message, tool_use, tool_result, etc.)
    pub entry_type: SessionEntryType,

    /// Raw JSON content of the entry (for debugging/logging)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_json: Option<String>,

    /// Byte offset in the file where this entry was read
    pub file_offset: u64,

    /// Timestamp when this event was detected
    pub detected_at: DateTime<Utc>,

    /// Agent type that produced this entry
    pub agent_type: AgentType,
}

impl SessionFileEvent {
    /// Create a new session file event.
    pub fn new(
        event_id: String,
        entry_type: SessionEntryType,
        file_offset: u64,
        agent_type: AgentType,
    ) -> Self {
        Self {
            event_id,
            entry_type,
            raw_json: None,
            file_offset,
            detected_at: Utc::now(),
            agent_type,
        }
    }

    /// Add raw JSON content for debugging.
    pub fn with_raw_json(mut self, raw_json: String) -> Self {
        self.raw_json = Some(raw_json);
        self
    }

    /// Get the message content if this is an agent message.
    pub fn message_content(&self) -> Option<&str> {
        match &self.entry_type {
            SessionEntryType::AgentMessage { content, .. } => Some(content),
            _ => None,
        }
    }

    /// Check if this is a thinking/reasoning message.
    pub fn is_thinking(&self) -> bool {
        matches!(
            &self.entry_type,
            SessionEntryType::AgentMessage {
                is_thinking: true,
                ..
            }
        )
    }
}

/// Type of entry found in the session file.
///
/// Different agents have different entry formats, but they generally fall
/// into these categories.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEntryType {
    /// An agent message (text output to the user)
    AgentMessage {
        /// The message content
        content: String,
        /// Whether this is thinking/reasoning content
        is_thinking: bool,
    },

    /// A user message (input from the user)
    UserMessage {
        /// The message content
        content: String,
    },

    /// Tool/function use request
    ToolUse {
        /// Name of the tool being used
        tool_name: String,
        /// Tool call ID (if available)
        tool_id: Option<String>,
        /// Tool arguments as JSON
        args: serde_json::Value,
    },

    /// Tool/function result
    ToolResult {
        /// Tool call ID this result corresponds to
        tool_id: String,
        /// Result content
        content: String,
        /// Whether the tool execution resulted in an error
        is_error: bool,
    },

    /// Session metadata header
    SessionHeader {
        /// Session ID
        session_id: String,
        /// Working directory
        cwd: String,
        /// Additional metadata as JSON
        metadata: serde_json::Value,
    },

    /// Unknown or unparseable entry type
    Unknown {
        /// Description of what was found
        description: String,
    },
}

/// Errors that can occur during session file watching.
#[derive(Debug, thiserror::Error)]
pub enum SessionWatcherError {
    /// File not found
    #[error("Session file not found: {0}")]
    FileNotFound(PathBuf),

    /// IO error during file operations
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON parsing error
    #[error("JSON parse error at offset {offset}: {message}")]
    JsonParse { offset: u64, message: String },

    /// Unsupported agent type
    #[error("Unsupported agent type for session watching: {0}")]
    UnsupportedAgent(String),

    /// Watcher was stopped
    #[error("Session watcher stopped")]
    Stopped,

    /// Channel closed
    #[error("Event channel closed")]
    ChannelClosed,

    /// Timeout waiting for events
    #[error("Timeout waiting for file events")]
    Timeout,
}

/// Result type for session watcher operations.
pub type SessionWatcherResult<T> = Result<T, SessionWatcherError>;

/// Trait for session file watchers.
///
/// Each agent type has its own implementation that knows how to parse
/// its specific session file format.
#[async_trait]
pub trait SessionFileWatcher: Send + Sync {
    /// Get the agent type this watcher handles.
    fn agent_type(&self) -> AgentType;

    /// Get the path to the session file being watched.
    fn session_path(&self) -> &Path;

    /// Start watching the session file.
    ///
    /// This method should be called once to begin monitoring. It returns
    /// a receiver that will emit events as new entries are written to
    /// the session file.
    ///
    /// # Arguments
    ///
    /// * `start_from_end` - If true, only watch for new entries written after
    ///   this call. If false, also process existing entries in the file.
    async fn start(
        &mut self,
        start_from_end: bool,
    ) -> SessionWatcherResult<mpsc::Receiver<SessionFileEvent>>;

    /// Stop watching the session file.
    ///
    /// This method should be called to clean up resources when monitoring
    /// is no longer needed.
    async fn stop(&mut self) -> SessionWatcherResult<()>;

    /// Check if the watcher is currently running.
    fn is_running(&self) -> bool;

    /// Get the current file offset (bytes read so far).
    fn current_offset(&self) -> u64;
}

/// Infer the agent type from a session file path.
///
/// This function examines the file path to determine which agent created
/// the session file based on known path patterns.
///
/// # Arguments
///
/// * `path` - Path to the session file
///
/// # Returns
///
/// The inferred agent type, or `Unknown` if the path doesn't match any known pattern.
///
/// # Examples
///
/// ```rust
/// use ah_agents::session_watchers::infer_agent_type_from_path;
/// use ah_core::observed_events::AgentType;
/// use std::path::Path;
///
/// // Claude Code session file
/// let path = Path::new("/home/user/.claude/projects/-home-user-code/session.jsonl");
/// assert_eq!(infer_agent_type_from_path(path), AgentType::ClaudeCode);
///
/// // Codex session file
/// let path = Path::new("/home/user/.codex/sessions/2025/01/15/session.rollout.jsonl");
/// assert_eq!(infer_agent_type_from_path(path), AgentType::Codex);
///
/// // Goose session file
/// let path = Path::new("/home/user/.local/share/goose/sessions/20250115_143022.jsonl");
/// assert_eq!(infer_agent_type_from_path(path), AgentType::Goose);
/// ```
pub fn infer_agent_type_from_path(path: &Path) -> AgentType {
    let path_str = path.to_string_lossy();

    // Claude Code: ~/.claude/projects/<encoded-path>/<session-id>.jsonl
    if path_str.contains(".claude/projects/") && path_str.ends_with(".jsonl") {
        return AgentType::ClaudeCode;
    }

    // Codex: ~/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl
    if path_str.contains(".codex/sessions/") && path_str.ends_with(".rollout.jsonl") {
        return AgentType::Codex;
    }

    // Goose: ~/.local/share/goose/sessions/YYYYMMDD_HHMMSS.jsonl
    if path_str.contains(".local/share/goose/sessions/") && path_str.ends_with(".jsonl") {
        return AgentType::Goose;
    }

    // OpenCode 1.1.x: ~/.local/share/opencode/storage/session/{projectID}/ses_*.json
    // The session files are named with a "ses_" prefix.
    if path_str.contains(".local/share/opencode/storage/session/") && path_str.ends_with(".json") {
        return AgentType::OpenCode;
    }

    // OpenCode (legacy): ~/.local/share/opencode/sessions/<session-id>.json
    // Keep for backwards compatibility with older OpenCode versions.
    if path_str.contains(".local/share/opencode/sessions/") && path_str.ends_with(".json") {
        return AgentType::OpenCode;
    }

    AgentType::Unknown("unknown".to_string())
}

/// Create a session file watcher for the given path.
///
/// This function automatically infers the agent type from the path and
/// creates the appropriate watcher implementation.
///
/// # Arguments
///
/// * `path` - Path to the session file to watch
///
/// # Returns
///
/// A tuple of (watcher, agent_type), or an error if the agent type is unsupported.
pub async fn create_watcher_for_path(
    path: impl AsRef<Path>,
) -> SessionWatcherResult<(Box<dyn SessionFileWatcher>, AgentType)> {
    let path = path.as_ref();
    let agent_type = infer_agent_type_from_path(path);

    let watcher: Box<dyn SessionFileWatcher> = match &agent_type {
        AgentType::ClaudeCode => Box::new(ClaudeCodeSessionWatcher::new(path.to_path_buf())),
        AgentType::Codex => Box::new(CodexSessionWatcher::new(path.to_path_buf())),
        AgentType::Goose => Box::new(GooseSessionWatcher::new(path.to_path_buf())),
        AgentType::OpenCode => Box::new(OpenCodeSessionWatcher::new(path.to_path_buf())),
        AgentType::Unknown(name) => {
            return Err(SessionWatcherError::UnsupportedAgent(name.clone()));
        }
        other => {
            return Err(SessionWatcherError::UnsupportedAgent(
                other.display_name().to_string(),
            ));
        }
    };

    Ok((watcher, agent_type))
}

/// Incremental JSONL parser for append-only session files.
///
/// This struct handles the incremental parsing of JSONL files where new
/// lines are appended over time. It tracks the current file position and
/// only parses newly added content.
#[derive(Debug)]
pub struct IncrementalJsonlParser {
    /// Current byte offset in the file
    offset: u64,
    /// Buffer for incomplete lines (partial JSON that spans reads)
    line_buffer: String,
}

impl IncrementalJsonlParser {
    /// Create a new incremental parser starting at the given offset.
    pub fn new(start_offset: u64) -> Self {
        Self {
            offset: start_offset,
            line_buffer: String::new(),
        }
    }

    /// Get the current file offset.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Parse new content and extract complete JSON lines.
    ///
    /// This method handles partial lines that may span multiple reads.
    /// It returns an iterator over (line_start_offset, json_string) pairs.
    ///
    /// # Arguments
    ///
    /// * `content` - New content to parse (bytes read from the file)
    ///
    /// # Returns
    ///
    /// An iterator of (offset, json_string) pairs for each complete line.
    pub fn parse_new_content(&mut self, content: &[u8]) -> Vec<(u64, String)> {
        let text = String::from_utf8_lossy(content);
        let mut results = Vec::new();
        let mut line_start = self.offset;

        // Prepend any buffered partial line
        let full_text = if self.line_buffer.is_empty() {
            text.to_string()
        } else {
            let buffered = std::mem::take(&mut self.line_buffer);
            line_start = self.offset - buffered.len() as u64;
            format!("{}{}", buffered, text)
        };

        // Split into lines
        let mut lines_iter = full_text.split('\n').peekable();
        let mut current_offset = line_start;

        while let Some(line) = lines_iter.next() {
            if lines_iter.peek().is_none() {
                // This is the last segment - might be incomplete
                if !line.is_empty() {
                    // Buffer the incomplete line
                    self.line_buffer = line.to_string();
                }
            } else {
                // Complete line
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    results.push((current_offset, trimmed.to_string()));
                }
                current_offset += line.len() as u64 + 1; // +1 for the newline
            }
        }

        // Update offset to end of parsed content
        self.offset += content.len() as u64;

        results
    }

    /// Clear the parser state and reset to a new offset.
    pub fn reset(&mut self, new_offset: u64) {
        self.offset = new_offset;
        self.line_buffer.clear();
    }

    /// Check if there's a partial line buffered.
    pub fn has_partial_line(&self) -> bool {
        !self.line_buffer.is_empty()
    }
}

/// Content hash for deduplication with PTY-detected messages.
///
/// This function generates a simple hash of message content that can be
/// used to deduplicate messages detected from both session files and PTY
/// output.
pub fn content_hash(content: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    // Normalize whitespace for comparison
    let normalized: String = content.split_whitespace().collect::<Vec<_>>().join(" ");
    normalized.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ========================================================================
    // Agent Type Inference Tests
    // ========================================================================

    #[test]
    fn test_infer_agent_type_claude_code() {
        let paths = [
            "/home/user/.claude/projects/-home-user-project/abc123.jsonl",
            "/Users/dev/.claude/projects/-Users-dev-code/session.jsonl",
            "~/.claude/projects/-tmp/test.jsonl",
        ];

        for path in paths {
            let result = infer_agent_type_from_path(Path::new(path));
            assert_eq!(result, AgentType::ClaudeCode, "Failed for path: {}", path);
        }
    }

    #[test]
    fn test_infer_agent_type_codex() {
        let paths = [
            "/home/user/.codex/sessions/2025/01/15/session-id.rollout.jsonl",
            "/Users/dev/.codex/sessions/2024/12/01/abc.rollout.jsonl",
        ];

        for path in paths {
            let result = infer_agent_type_from_path(Path::new(path));
            assert_eq!(result, AgentType::Codex, "Failed for path: {}", path);
        }
    }

    #[test]
    fn test_infer_agent_type_goose() {
        let paths = [
            "/home/user/.local/share/goose/sessions/20250115_143022.jsonl",
            "/Users/dev/.local/share/goose/sessions/20241201_090000.jsonl",
        ];

        for path in paths {
            let result = infer_agent_type_from_path(Path::new(path));
            assert_eq!(result, AgentType::Goose, "Failed for path: {}", path);
        }
    }

    #[test]
    fn test_infer_agent_type_opencode() {
        let paths = [
            "/home/user/.local/share/opencode/sessions/session-123.json",
            "/Users/dev/.local/share/opencode/sessions/abc-def.json",
        ];

        for path in paths {
            let result = infer_agent_type_from_path(Path::new(path));
            assert_eq!(result, AgentType::OpenCode, "Failed for path: {}", path);
        }
    }

    #[test]
    fn test_infer_agent_type_unknown() {
        let paths = [
            "/tmp/random.jsonl",
            "/home/user/documents/notes.json",
            "/var/log/agent.log",
        ];

        for path in paths {
            let result = infer_agent_type_from_path(Path::new(path));
            assert!(
                matches!(result, AgentType::Unknown(_)),
                "Expected Unknown for path: {}",
                path
            );
        }
    }

    // ========================================================================
    // Incremental Parser Tests
    // ========================================================================

    #[test]
    fn test_incremental_parser_complete_lines() {
        let mut parser = IncrementalJsonlParser::new(0);

        let content = b"{\"type\":\"message\",\"content\":\"hello\"}\n{\"type\":\"message\",\"content\":\"world\"}\n";
        let results = parser.parse_new_content(content);

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, 0); // First line at offset 0
        assert!(results[0].1.contains("hello"));
        assert!(results[1].1.contains("world"));

        assert_eq!(parser.offset(), content.len() as u64);
        assert!(!parser.has_partial_line());
    }

    #[test]
    fn test_incremental_parser_partial_line() {
        let mut parser = IncrementalJsonlParser::new(0);

        // First chunk: incomplete line
        let chunk1 = b"{\"type\":\"messa";
        let results1 = parser.parse_new_content(chunk1);
        assert!(
            results1.is_empty(),
            "Incomplete line should not yield results"
        );
        assert!(parser.has_partial_line());

        // Second chunk: completes the line
        let chunk2 = b"ge\",\"content\":\"hello\"}\n";
        let results2 = parser.parse_new_content(chunk2);
        assert_eq!(results2.len(), 1);
        assert!(results2[0].1.contains("hello"));
        assert!(!parser.has_partial_line());
    }

    #[test]
    fn test_incremental_parser_batched_writes() {
        let mut parser = IncrementalJsonlParser::new(0);

        // Multiple lines in single write
        let content = b"{\"a\":1}\n{\"b\":2}\n{\"c\":3}\n{\"d\":4}\n{\"e\":5}\n";
        let results = parser.parse_new_content(content);

        assert_eq!(results.len(), 5, "Should parse all 5 lines");
    }

    #[test]
    fn test_incremental_parser_empty_lines() {
        let mut parser = IncrementalJsonlParser::new(0);

        let content = b"\n{\"type\":\"message\"}\n\n\n{\"type\":\"result\"}\n";
        let results = parser.parse_new_content(content);

        // Should only return non-empty lines
        assert_eq!(results.len(), 2);
    }

    #[test]
    fn test_incremental_parser_reset() {
        let mut parser = IncrementalJsonlParser::new(0);

        let chunk1 = b"{\"partial\":";
        parser.parse_new_content(chunk1);
        assert!(parser.has_partial_line());

        parser.reset(1000);
        assert!(!parser.has_partial_line());
        assert_eq!(parser.offset(), 1000);
    }

    // ========================================================================
    // Content Hash Tests
    // ========================================================================

    #[test]
    fn test_content_hash_identical() {
        let hash1 = content_hash("Hello, world!");
        let hash2 = content_hash("Hello, world!");
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn test_content_hash_whitespace_normalization() {
        let hash1 = content_hash("Hello,  world!");
        let hash2 = content_hash("Hello, world!");
        let hash3 = content_hash("  Hello,   world!  ");

        // All should normalize to the same hash
        assert_eq!(hash1, hash2);
        assert_eq!(hash2, hash3);
    }

    #[test]
    fn test_content_hash_different_content() {
        let hash1 = content_hash("Hello, world!");
        let hash2 = content_hash("Goodbye, world!");
        assert_ne!(hash1, hash2);
    }

    // ========================================================================
    // SessionFileEvent Tests
    // ========================================================================

    #[test]
    fn test_session_file_event_creation() {
        let event = SessionFileEvent::new(
            "event-001".to_string(),
            SessionEntryType::AgentMessage {
                content: "Hello, I'll help you.".to_string(),
                is_thinking: false,
            },
            1024,
            AgentType::ClaudeCode,
        );

        assert_eq!(event.event_id, "event-001");
        assert_eq!(event.file_offset, 1024);
        assert_eq!(event.agent_type, AgentType::ClaudeCode);
        assert!(event.raw_json.is_none());
        assert_eq!(event.message_content(), Some("Hello, I'll help you."));
        assert!(!event.is_thinking());
    }

    #[test]
    fn test_session_file_event_with_raw_json() {
        let event = SessionFileEvent::new(
            "event-001".to_string(),
            SessionEntryType::AgentMessage {
                content: "Hello".to_string(),
                is_thinking: false,
            },
            0,
            AgentType::Codex,
        )
        .with_raw_json(r#"{"type":"message","content":"Hello"}"#.to_string());

        assert!(event.raw_json.is_some());
        assert!(event.raw_json.unwrap().contains("message"));
    }

    #[test]
    fn test_session_file_event_thinking_message() {
        let event = SessionFileEvent::new(
            "event-001".to_string(),
            SessionEntryType::AgentMessage {
                content: "Let me think...".to_string(),
                is_thinking: true,
            },
            0,
            AgentType::ClaudeCode,
        );

        assert!(event.is_thinking());
        assert_eq!(event.message_content(), Some("Let me think..."));
    }

    #[test]
    fn test_session_file_event_tool_use() {
        let event = SessionFileEvent::new(
            "event-001".to_string(),
            SessionEntryType::ToolUse {
                tool_name: "read_file".to_string(),
                tool_id: Some("toolu_123".to_string()),
                args: serde_json::json!({"path": "test.txt"}),
            },
            0,
            AgentType::ClaudeCode,
        );

        assert!(event.message_content().is_none());
        assert!(!event.is_thinking());
    }

    // ========================================================================
    // SessionEntryType Serialization Tests
    // ========================================================================

    #[test]
    fn test_session_entry_type_serialization() {
        let entries = vec![
            SessionEntryType::AgentMessage {
                content: "Hello".to_string(),
                is_thinking: false,
            },
            SessionEntryType::UserMessage {
                content: "Hi there".to_string(),
            },
            SessionEntryType::ToolUse {
                tool_name: "read".to_string(),
                tool_id: Some("id-123".to_string()),
                args: serde_json::json!({"path": "test.txt"}),
            },
            SessionEntryType::ToolResult {
                tool_id: "id-123".to_string(),
                content: "File contents".to_string(),
                is_error: false,
            },
            SessionEntryType::SessionHeader {
                session_id: "sess-001".to_string(),
                cwd: "/workspace".to_string(),
                metadata: serde_json::json!({"version": "1.0"}),
            },
            SessionEntryType::Unknown {
                description: "Unrecognized entry".to_string(),
            },
        ];

        for entry in entries {
            let json = serde_json::to_string(&entry).expect("Failed to serialize");
            let deserialized: SessionEntryType =
                serde_json::from_str(&json).expect("Failed to deserialize");
            assert_eq!(entry, deserialized);
        }
    }
}
