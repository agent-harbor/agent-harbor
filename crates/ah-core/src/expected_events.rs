// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Expected Events Infrastructure for Agent Harbor.
//!
//! This module provides data structures for capturing "expected events" that are extracted
//! from LLM responses BEFORE the agent executes them. When the LLM suggests a tool_use in
//! its response, we capture that as an expected event, allowing us to:
//!
//! - Know what tool executions to expect before they happen
//! - Filter filesystem snapshots based on anticipated modifications
//! - Match observed events against expected events for verification
//! - Detect unexpected or missing tool executions
//!
//! # Architecture
//!
//! The expected events system operates in the LLM API proxy layer:
//! 1. The proxy intercepts LLM responses (both streaming and non-streaming)
//! 2. Tool use blocks are extracted and converted to `ExpectedEvent` records
//! 3. Events are pushed to the `ExpectedEventTimeline` in order
//! 4. Later, observed events can be matched against expected events
//!
//! # Key Types
//!
//! - [`ExpectedEventTimeline`]: Container for expected events from a session
//! - [`ExpectedEvent`]: Individual expected event with tool details and signature
//! - [`ToolArgsSignature`]: Signature for matching expected to observed events
//! - [`ApiFormat`]: Source format of the LLM response
//!
//! # Example
//!
//! ```rust
//! use ah_core::expected_events::{
//!     ExpectedEventTimeline, ExpectedEvent, ToolArgsSignature, ApiFormat,
//! };
//! use chrono::Utc;
//! use std::path::PathBuf;
//!
//! // Create a new timeline for a session
//! let mut timeline = ExpectedEventTimeline::new("session-123".to_string());
//!
//! // Add an expected event (from LLM response parsing)
//! let event = ExpectedEvent::new(
//!     "toolu_01ABC123".to_string(),
//!     0,
//!     "read_file".to_string(),
//!     serde_json::json!({"path": "src/main.rs"}),
//!     ApiFormat::Anthropic,
//! );
//! timeline.push_event(event);
//!
//! assert_eq!(timeline.len(), 1);
//! assert!(!timeline.is_empty());
//! ```

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

/// Timeline of expected events extracted from LLM responses.
///
/// The timeline maintains an ordered list of events that the LLM has requested
/// to execute. Events are added as they are parsed from LLM responses, before
/// the agent actually executes them.
///
/// # Thread Safety
///
/// This type is not internally synchronized. For concurrent access, wrap in
/// appropriate synchronization primitives (e.g., `Arc<RwLock<ExpectedEventTimeline>>`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExpectedEventTimeline {
    /// Ordered list of expected events in the order they appeared in LLM responses
    pub events: Vec<ExpectedEvent>,
    /// Session identifier for correlation with observed events
    pub session_id: String,
}

impl ExpectedEventTimeline {
    /// Create a new empty expected event timeline.
    ///
    /// # Arguments
    ///
    /// * `session_id` - Unique identifier for the session being tracked
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_core::expected_events::ExpectedEventTimeline;
    ///
    /// let timeline = ExpectedEventTimeline::new("session-123".to_string());
    /// assert!(timeline.is_empty());
    /// assert_eq!(timeline.session_id, "session-123");
    /// ```
    pub fn new(session_id: String) -> Self {
        Self {
            events: Vec::new(),
            session_id,
        }
    }

    /// Append an expected event to the timeline.
    ///
    /// Events should be pushed in the order they appear in LLM responses.
    /// The event's index field should match its position in the timeline.
    ///
    /// # Arguments
    ///
    /// * `event` - The expected event to append
    pub fn push_event(&mut self, event: ExpectedEvent) {
        self.events.push(event);
    }

    /// Get an event by its index in the timeline.
    ///
    /// # Arguments
    ///
    /// * `index` - Zero-based index into the events list
    ///
    /// # Returns
    ///
    /// Reference to the event at the given index, or `None` if out of bounds.
    pub fn get_event(&self, index: usize) -> Option<&ExpectedEvent> {
        self.events.get(index)
    }

    /// Get the number of events in the timeline.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Check if the timeline contains no events.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Get an iterator over all events in the timeline.
    pub fn iter(&self) -> impl Iterator<Item = &ExpectedEvent> {
        self.events.iter()
    }

    /// Find an expected event by its tool_use_id.
    ///
    /// The tool_use_id is the unique identifier assigned by the LLM to each
    /// tool use request (e.g., "toolu_01ABC123" for Anthropic).
    ///
    /// # Arguments
    ///
    /// * `id` - The tool_use_id to search for
    ///
    /// # Returns
    ///
    /// Reference to the matching event, or `None` if not found.
    pub fn find_by_id(&self, id: &str) -> Option<&ExpectedEvent> {
        self.events.iter().find(|e| e.id == id)
    }

    /// Find events by tool name.
    ///
    /// # Arguments
    ///
    /// * `tool_name` - Name of the tool to search for
    ///
    /// # Returns
    ///
    /// Iterator over events that match the given tool name.
    pub fn find_by_tool_name<'a>(
        &'a self,
        tool_name: &'a str,
    ) -> impl Iterator<Item = &'a ExpectedEvent> {
        self.events.iter().filter(move |e| e.tool_name == tool_name)
    }

    /// Get events that may modify the filesystem.
    ///
    /// # Returns
    ///
    /// Iterator over events where `may_modify_fs` is true.
    pub fn fs_modifying_events(&self) -> impl Iterator<Item = &ExpectedEvent> {
        self.events.iter().filter(|e| e.may_modify_fs)
    }
}

/// Individual expected event from an LLM response.
///
/// Each event represents a tool_use block that the LLM has requested to execute.
/// Events are captured before execution to enable:
/// - Predictive snapshot filtering
/// - Event matching and verification
/// - Anomaly detection (unexpected tool calls)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExpectedEvent {
    /// Unique event identifier (tool_use_id from LLM response)
    ///
    /// For Anthropic: looks like "toolu_01ABC123"
    /// For OpenAI: looks like "call_ABC123"
    pub id: String,
    /// Sequential index in the timeline (0-based)
    pub index: usize,
    /// Tool name as specified in the LLM response
    pub tool_name: String,
    /// Tool arguments from the LLM response (JSON value)
    pub args: serde_json::Value,
    /// Signature for matching against observed events
    pub signature: ToolArgsSignature,
    /// Whether this tool may modify the filesystem
    ///
    /// Used to determine if a snapshot should be taken before execution.
    /// True for tools like: write_file, edit_file, bash, etc.
    /// False for tools like: read_file, search, etc.
    pub may_modify_fs: bool,
    /// Source format (OpenAI, Anthropic, Gemini, Cursor, etc.)
    pub source_format: ApiFormat,
    /// When the LLM response containing this tool_use was received
    pub received_at: DateTime<Utc>,
}

impl ExpectedEvent {
    /// Create a new expected event.
    ///
    /// This constructor automatically:
    /// - Creates a signature from the tool name and arguments
    /// - Determines if the tool may modify the filesystem
    /// - Sets the received_at timestamp to now
    ///
    /// # Arguments
    ///
    /// * `id` - The tool_use_id from the LLM response
    /// * `index` - Sequential index in the timeline
    /// * `tool_name` - Name of the tool being called
    /// * `args` - Tool arguments as JSON
    /// * `source_format` - Which API format this came from
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_core::expected_events::{ExpectedEvent, ApiFormat};
    ///
    /// let event = ExpectedEvent::new(
    ///     "toolu_01ABC123".to_string(),
    ///     0,
    ///     "bash".to_string(),
    ///     serde_json::json!({"command": "ls -la"}),
    ///     ApiFormat::Anthropic,
    /// );
    ///
    /// assert_eq!(event.tool_name, "bash");
    /// assert!(event.may_modify_fs); // bash can modify files
    /// ```
    pub fn new(
        id: String,
        index: usize,
        tool_name: String,
        args: serde_json::Value,
        source_format: ApiFormat,
    ) -> Self {
        let signature = Self::create_signature(&tool_name, &args);
        let may_modify_fs = Self::determine_may_modify_fs(&tool_name);

        Self {
            id,
            index,
            tool_name,
            args,
            signature,
            may_modify_fs,
            source_format,
            received_at: Utc::now(),
        }
    }

    /// Create a new expected event with explicit timestamps.
    ///
    /// Use this when reconstructing events from stored data or when
    /// precise timestamp control is needed.
    pub fn with_timestamp(
        id: String,
        index: usize,
        tool_name: String,
        args: serde_json::Value,
        source_format: ApiFormat,
        received_at: DateTime<Utc>,
    ) -> Self {
        let signature = Self::create_signature(&tool_name, &args);
        let may_modify_fs = Self::determine_may_modify_fs(&tool_name);

        Self {
            id,
            index,
            tool_name,
            args,
            signature,
            may_modify_fs,
            source_format,
            received_at,
        }
    }

    /// Create a signature from tool name and arguments.
    ///
    /// The signature is used to match expected events to observed events.
    /// Different strategies are used based on the tool type:
    ///
    /// - File operations: Match by file path
    /// - Shell commands: Match by command prefix (first word)
    /// - Other tools: Match by hash of full arguments
    ///
    /// # Arguments
    ///
    /// * `tool_name` - Name of the tool
    /// * `args` - Tool arguments as JSON
    ///
    /// # Returns
    ///
    /// A `ToolArgsSignature` appropriate for the tool type.
    pub fn create_signature(tool_name: &str, args: &serde_json::Value) -> ToolArgsSignature {
        // Normalize tool name (different agents use different names)
        let normalized = normalize_tool_name(tool_name);

        match normalized.as_str() {
            // File path based matching for file operations
            "read_file" | "write_file" | "edit_file" | "read" | "write" | "edit"
            | "str_replace_editor" | "file_read" | "file_write" => {
                // Try common path field names
                let path = args
                    .get("path")
                    .or_else(|| args.get("file_path"))
                    .or_else(|| args.get("file"))
                    .or_else(|| args.get("filename"))
                    .and_then(|v| v.as_str())
                    .map(PathBuf::from);

                if let Some(p) = path {
                    return ToolArgsSignature::FilePath(p);
                }
            }

            // Command prefix based matching for shell commands
            "bash" | "shell" | "execute" | "run" | "exec" | "terminal" => {
                let command = args
                    .get("command")
                    .or_else(|| args.get("cmd"))
                    .or_else(|| args.get("script"))
                    .and_then(|v| v.as_str());

                if let Some(cmd) = command {
                    // Extract the first word/command as prefix
                    let prefix = cmd.split_whitespace().next().unwrap_or("").to_string();
                    if !prefix.is_empty() {
                        return ToolArgsSignature::CommandPrefix(prefix);
                    }
                }
            }

            _ => {}
        }

        // Fallback: hash the entire arguments
        let args_string = serde_json::to_string(args).unwrap_or_default();
        let mut hasher = DefaultHasher::new();
        args_string.hash(&mut hasher);
        ToolArgsSignature::ArgsHash(format!("{:016x}", hasher.finish()))
    }

    /// Determine if a tool may modify the filesystem.
    ///
    /// This is used to decide whether to take a snapshot before execution.
    /// The classification is conservative - if in doubt, return true.
    ///
    /// # Arguments
    ///
    /// * `tool_name` - Name of the tool
    ///
    /// # Returns
    ///
    /// `true` if the tool may modify files, `false` otherwise.
    pub fn determine_may_modify_fs(tool_name: &str) -> bool {
        let normalized = normalize_tool_name(tool_name);

        match normalized.as_str() {
            // Read-only operations
            "read_file" | "read" | "file_read" | "cat" | "head" | "tail" => false,
            "search" | "grep" | "find" | "glob" | "ls" | "dir" => false,
            "git_status" | "git_log" | "git_diff" | "git_show" => false,
            "web_search" | "web_fetch" | "browse" => false,
            "think" | "thinking" | "reason" => false,

            // Write operations - definitely modify fs
            "write_file" | "write" | "file_write" | "create_file" => true,
            "edit_file" | "edit" | "str_replace_editor" | "patch" => true,
            "delete_file" | "remove" | "rm" | "unlink" => true,
            "mkdir" | "rmdir" | "create_directory" | "remove_directory" => true,
            "move" | "mv" | "rename" | "copy" | "cp" => true,

            // Shell commands - may modify fs
            "bash" | "shell" | "execute" | "run" | "exec" | "terminal" => true,

            // Git write operations
            "git_add" | "git_commit" | "git_push" | "git_checkout" | "git_reset" => true,

            // Unknown tools - be conservative
            _ => true,
        }
    }
}

/// Signature for matching expected events to observed events.
///
/// Different signature types allow for flexible matching strategies:
/// - `FilePath`: Exact path matching for file operations
/// - `CommandPrefix`: Prefix matching for shell commands
/// - `ArgsHash`: Hash-based matching as fallback
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum ToolArgsSignature {
    /// Match by file path (for file operations like read_file, write_file)
    ///
    /// The path should be canonicalized where possible for reliable matching.
    FilePath(PathBuf),

    /// Match by command prefix (for shell commands)
    ///
    /// Contains the first word of the command (e.g., "git", "cargo", "ls").
    /// This allows matching even when arguments differ slightly.
    CommandPrefix(String),

    /// Match by hash of full arguments (fallback for other tools)
    ///
    /// A hex-encoded hash of the JSON-serialized arguments.
    /// Used when no better signature strategy is available.
    ArgsHash(String),
}

impl ToolArgsSignature {
    /// Check if this signature matches another based on type-specific logic.
    ///
    /// - FilePath: Exact match (after normalization)
    /// - CommandPrefix: Exact match on the prefix
    /// - ArgsHash: Exact match on the hash
    pub fn matches(&self, other: &ToolArgsSignature) -> bool {
        match (self, other) {
            (ToolArgsSignature::FilePath(a), ToolArgsSignature::FilePath(b)) => a == b,
            (ToolArgsSignature::CommandPrefix(a), ToolArgsSignature::CommandPrefix(b)) => a == b,
            (ToolArgsSignature::ArgsHash(a), ToolArgsSignature::ArgsHash(b)) => a == b,
            // Different signature types don't match
            _ => false,
        }
    }
}

/// API format enum for identifying the source of LLM responses.
///
/// Different LLM providers use different response formats. This enum
/// helps track where tool_use blocks came from for debugging and
/// format-specific handling.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ApiFormat {
    /// OpenAI API format (ChatCompletion)
    OpenAi,
    /// Anthropic API format (Messages)
    Anthropic,
    /// Google Gemini API format (GenerateContent)
    Gemini,
    /// Cursor CLI native Connect/protobuf format
    Cursor,
}

impl std::fmt::Display for ApiFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiFormat::OpenAi => write!(f, "openai"),
            ApiFormat::Anthropic => write!(f, "anthropic"),
            ApiFormat::Gemini => write!(f, "gemini"),
            ApiFormat::Cursor => write!(f, "cursor"),
        }
    }
}

/// Normalize tool names across different agent implementations.
///
/// Different agents (Claude Code, Codex, Goose, etc.) use different tool names
/// for the same operations. This function normalizes them to a canonical form.
fn normalize_tool_name(tool_name: &str) -> String {
    let lower = tool_name.to_lowercase();

    // Handle common variations
    match lower.as_str() {
        // File reading
        "read_file" | "readfile" | "file_read" | "fileread" | "read" => "read_file".to_string(),

        // File writing
        "write_file" | "writefile" | "file_write" | "filewrite" | "write" | "create_file" => {
            "write_file".to_string()
        }

        // File editing
        "edit_file" | "editfile" | "file_edit" | "fileedit" | "edit" | "str_replace_editor"
        | "str_replace" => "edit_file".to_string(),

        // Shell execution
        "bash" | "shell" | "execute" | "run" | "exec" | "terminal" | "run_command"
        | "run_shell_command" | "execute_command" => "bash".to_string(),

        // Search operations
        "search" | "grep" | "grep_search" | "ripgrep" | "rg" | "find" | "glob"
        | "list_directory" | "listdirectory" | "list_dir" | "listdir" => "search".to_string(),

        // Keep others as-is (lowercased)
        _ => lower,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test creating a timeline and adding events.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_timeline_construction() {
        let mut timeline = ExpectedEventTimeline::new("test-session-001".to_string());

        // Verify initial state
        assert!(timeline.is_empty());
        assert_eq!(timeline.len(), 0);
        assert_eq!(timeline.session_id, "test-session-001");

        // Add first event - read_file
        let event1 = ExpectedEvent::new(
            "toolu_01ABC".to_string(),
            0,
            "read_file".to_string(),
            serde_json::json!({"path": "src/main.rs"}),
            ApiFormat::Anthropic,
        );
        timeline.push_event(event1);

        assert!(!timeline.is_empty());
        assert_eq!(timeline.len(), 1);

        // Add second event - bash
        let event2 = ExpectedEvent::new(
            "toolu_01DEF".to_string(),
            1,
            "bash".to_string(),
            serde_json::json!({"command": "cargo test"}),
            ApiFormat::Anthropic,
        );
        timeline.push_event(event2);

        assert_eq!(timeline.len(), 2);

        // Add third event - write_file
        let event3 = ExpectedEvent::new(
            "call_GHI456".to_string(),
            2,
            "write_file".to_string(),
            serde_json::json!({"path": "output.txt", "content": "hello"}),
            ApiFormat::OpenAi,
        );
        timeline.push_event(event3);

        assert_eq!(timeline.len(), 3);

        // Verify event retrieval by index
        let retrieved = timeline.get_event(0);
        assert!(retrieved.is_some());
        assert_eq!(retrieved.unwrap().id, "toolu_01ABC");

        let retrieved = timeline.get_event(2);
        assert!(retrieved.is_some());
        assert_eq!(retrieved.unwrap().id, "call_GHI456");

        // Out of bounds returns None
        assert!(timeline.get_event(10).is_none());

        // Test iteration
        let ids: Vec<&str> = timeline.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["toolu_01ABC", "toolu_01DEF", "call_GHI456"]);
    }

    /// Test finding events by ID and tool name.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_timeline_find() {
        let mut timeline = ExpectedEventTimeline::new("test".to_string());

        timeline.push_event(ExpectedEvent::new(
            "id1".to_string(),
            0,
            "read_file".to_string(),
            serde_json::json!({"path": "a.rs"}),
            ApiFormat::Anthropic,
        ));
        timeline.push_event(ExpectedEvent::new(
            "id2".to_string(),
            1,
            "bash".to_string(),
            serde_json::json!({"command": "ls"}),
            ApiFormat::Anthropic,
        ));
        timeline.push_event(ExpectedEvent::new(
            "id3".to_string(),
            2,
            "read_file".to_string(),
            serde_json::json!({"path": "b.rs"}),
            ApiFormat::Anthropic,
        ));

        // Find by ID
        let found = timeline.find_by_id("id2");
        assert!(found.is_some());
        assert_eq!(found.unwrap().tool_name, "bash");

        let not_found = timeline.find_by_id("nonexistent");
        assert!(not_found.is_none());

        // Find by tool name
        let read_files: Vec<_> = timeline.find_by_tool_name("read_file").collect();
        assert_eq!(read_files.len(), 2);
        assert_eq!(read_files[0].id, "id1");
        assert_eq!(read_files[1].id, "id3");

        let bash_cmds: Vec<_> = timeline.find_by_tool_name("bash").collect();
        assert_eq!(bash_cmds.len(), 1);
    }

    /// Test serialization and deserialization of ExpectedEvent.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_serialization() {
        let event = ExpectedEvent::new(
            "toolu_test123".to_string(),
            5,
            "write_file".to_string(),
            serde_json::json!({"path": "/tmp/test.txt", "content": "hello world"}),
            ApiFormat::Anthropic,
        );

        // Serialize to JSON
        let json = serde_json::to_string_pretty(&event).expect("Failed to serialize");

        // Deserialize back
        let deserialized: ExpectedEvent =
            serde_json::from_str(&json).expect("Failed to deserialize");

        assert_eq!(deserialized.id, "toolu_test123");
        assert_eq!(deserialized.index, 5);
        assert_eq!(deserialized.tool_name, "write_file");
        assert_eq!(deserialized.args["path"], "/tmp/test.txt");
        assert!(deserialized.may_modify_fs);
        assert_eq!(deserialized.source_format, ApiFormat::Anthropic);
    }

    /// Test full timeline serialization round-trip.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_timeline_serialization() {
        let mut timeline = ExpectedEventTimeline::new("session-456".to_string());

        timeline.push_event(ExpectedEvent::new(
            "id1".to_string(),
            0,
            "read_file".to_string(),
            serde_json::json!({"path": "test.rs"}),
            ApiFormat::Anthropic,
        ));
        timeline.push_event(ExpectedEvent::new(
            "id2".to_string(),
            1,
            "bash".to_string(),
            serde_json::json!({"command": "cargo build"}),
            ApiFormat::OpenAi,
        ));

        // Serialize
        let json = serde_json::to_string_pretty(&timeline).expect("Failed to serialize");

        // Deserialize
        let deserialized: ExpectedEventTimeline =
            serde_json::from_str(&json).expect("Failed to deserialize");

        assert_eq!(deserialized.session_id, "session-456");
        assert_eq!(deserialized.len(), 2);
        assert_eq!(deserialized.get_event(0).unwrap().id, "id1");
        assert_eq!(
            deserialized.get_event(1).unwrap().source_format,
            ApiFormat::OpenAi
        );
    }

    /// Test ToolArgsSignature creation for file paths.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tool_args_signature_file_path() {
        // read_file with path argument
        let sig = ExpectedEvent::create_signature(
            "read_file",
            &serde_json::json!({"path": "src/lib.rs"}),
        );
        assert!(matches!(sig, ToolArgsSignature::FilePath(_)));
        if let ToolArgsSignature::FilePath(p) = sig {
            assert_eq!(p, PathBuf::from("src/lib.rs"));
        }

        // write_file with file_path argument
        let sig = ExpectedEvent::create_signature(
            "write_file",
            &serde_json::json!({"file_path": "/tmp/output.txt", "content": "data"}),
        );
        assert!(matches!(sig, ToolArgsSignature::FilePath(_)));
        if let ToolArgsSignature::FilePath(p) = sig {
            assert_eq!(p, PathBuf::from("/tmp/output.txt"));
        }

        // str_replace_editor (Claude Code's edit tool)
        let sig = ExpectedEvent::create_signature(
            "str_replace_editor",
            &serde_json::json!({"path": "main.py", "old_str": "foo", "new_str": "bar"}),
        );
        assert!(matches!(sig, ToolArgsSignature::FilePath(_)));
    }

    /// Test ToolArgsSignature creation for command prefixes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tool_args_signature_command_prefix() {
        // bash with simple command
        let sig =
            ExpectedEvent::create_signature("bash", &serde_json::json!({"command": "ls -la"}));
        assert!(matches!(sig, ToolArgsSignature::CommandPrefix(_)));
        if let ToolArgsSignature::CommandPrefix(prefix) = sig {
            assert_eq!(prefix, "ls");
        }

        // shell with complex command
        let sig = ExpectedEvent::create_signature(
            "shell",
            &serde_json::json!({"command": "cargo build --release"}),
        );
        if let ToolArgsSignature::CommandPrefix(prefix) = sig {
            assert_eq!(prefix, "cargo");
        }

        // execute with script argument
        let sig = ExpectedEvent::create_signature(
            "execute",
            &serde_json::json!({"script": "git status"}),
        );
        if let ToolArgsSignature::CommandPrefix(prefix) = sig {
            assert_eq!(prefix, "git");
        }
    }

    /// Test ToolArgsSignature hash fallback.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tool_args_signature_hash_fallback() {
        // Unknown tool gets hash signature
        let sig = ExpectedEvent::create_signature(
            "custom_tool",
            &serde_json::json!({"param1": "value1", "param2": 42}),
        );
        assert!(matches!(sig, ToolArgsSignature::ArgsHash(_)));

        // Same args produce same hash
        let sig2 = ExpectedEvent::create_signature(
            "custom_tool",
            &serde_json::json!({"param1": "value1", "param2": 42}),
        );
        assert_eq!(sig, sig2);

        // Different args produce different hash
        let sig3 = ExpectedEvent::create_signature(
            "custom_tool",
            &serde_json::json!({"param1": "different", "param2": 42}),
        );
        assert_ne!(sig, sig3);
    }

    /// Test may_modify_fs detection.
    #[test]
    #[serial_test::parallel(env)]
    fn test_may_modify_fs_detection() {
        // Read-only tools
        assert!(!ExpectedEvent::determine_may_modify_fs("read_file"));
        assert!(!ExpectedEvent::determine_may_modify_fs("Read"));
        assert!(!ExpectedEvent::determine_may_modify_fs("search"));
        assert!(!ExpectedEvent::determine_may_modify_fs("grep"));
        assert!(!ExpectedEvent::determine_may_modify_fs("grep_search"));
        assert!(!ExpectedEvent::determine_may_modify_fs("glob"));
        assert!(!ExpectedEvent::determine_may_modify_fs("list_directory"));
        assert!(!ExpectedEvent::determine_may_modify_fs("web_search"));

        // Write tools
        assert!(ExpectedEvent::determine_may_modify_fs("write_file"));
        assert!(ExpectedEvent::determine_may_modify_fs("Write"));
        assert!(ExpectedEvent::determine_may_modify_fs("edit_file"));
        assert!(ExpectedEvent::determine_may_modify_fs("str_replace_editor"));
        assert!(ExpectedEvent::determine_may_modify_fs("delete_file"));
        assert!(ExpectedEvent::determine_may_modify_fs("mkdir"));

        // Shell commands (can modify)
        assert!(ExpectedEvent::determine_may_modify_fs("bash"));
        assert!(ExpectedEvent::determine_may_modify_fs("shell"));
        assert!(ExpectedEvent::determine_may_modify_fs("run_shell_command"));
        assert!(ExpectedEvent::determine_may_modify_fs("execute"));

        // Unknown tools (conservative - assume may modify)
        assert!(ExpectedEvent::determine_may_modify_fs("unknown_tool"));
    }

    /// Test fs_modifying_events filter.
    #[test]
    #[serial_test::parallel(env)]
    fn test_fs_modifying_events_filter() {
        let mut timeline = ExpectedEventTimeline::new("test".to_string());

        timeline.push_event(ExpectedEvent::new(
            "id1".to_string(),
            0,
            "read_file".to_string(),
            serde_json::json!({"path": "a.rs"}),
            ApiFormat::Anthropic,
        ));
        timeline.push_event(ExpectedEvent::new(
            "id2".to_string(),
            1,
            "write_file".to_string(),
            serde_json::json!({"path": "b.rs", "content": "x"}),
            ApiFormat::Anthropic,
        ));
        timeline.push_event(ExpectedEvent::new(
            "id3".to_string(),
            2,
            "search".to_string(),
            serde_json::json!({"pattern": "TODO"}),
            ApiFormat::Anthropic,
        ));
        timeline.push_event(ExpectedEvent::new(
            "id4".to_string(),
            3,
            "bash".to_string(),
            serde_json::json!({"command": "rm -rf temp/"}),
            ApiFormat::Anthropic,
        ));

        let modifying: Vec<_> = timeline.fs_modifying_events().collect();
        assert_eq!(modifying.len(), 2);
        assert_eq!(modifying[0].id, "id2"); // write_file
        assert_eq!(modifying[1].id, "id4"); // bash
    }

    /// Verifies Cursor source format is represented distinctly from REST formats.
    #[test]
    #[serial_test::parallel(env)]
    fn test_cursor_api_format() {
        let event = ExpectedEvent::new(
            "cursor-write".to_string(),
            0,
            "write_file".to_string(),
            serde_json::json!({"path": "test.txt", "file_text": "hello"}),
            ApiFormat::Cursor,
        );

        assert_eq!(event.source_format, ApiFormat::Cursor);
        assert_eq!(event.source_format.to_string(), "cursor");
        assert!(event.may_modify_fs);
        assert!(matches!(event.signature, ToolArgsSignature::FilePath(_)));
    }

    /// Test ToolArgsSignature matching.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tool_args_signature_matching() {
        let path1 = ToolArgsSignature::FilePath(PathBuf::from("src/main.rs"));
        let path2 = ToolArgsSignature::FilePath(PathBuf::from("src/main.rs"));
        let path3 = ToolArgsSignature::FilePath(PathBuf::from("src/lib.rs"));

        assert!(path1.matches(&path2));
        assert!(!path1.matches(&path3));

        let cmd1 = ToolArgsSignature::CommandPrefix("cargo".to_string());
        let cmd2 = ToolArgsSignature::CommandPrefix("cargo".to_string());
        let cmd3 = ToolArgsSignature::CommandPrefix("git".to_string());

        assert!(cmd1.matches(&cmd2));
        assert!(!cmd1.matches(&cmd3));

        // Different types don't match
        assert!(!path1.matches(&cmd1));
    }

    /// Test ApiFormat display.
    #[test]
    #[serial_test::parallel(env)]
    fn test_api_format_display() {
        assert_eq!(format!("{}", ApiFormat::OpenAi), "openai");
        assert_eq!(format!("{}", ApiFormat::Anthropic), "anthropic");
        assert_eq!(format!("{}", ApiFormat::Gemini), "gemini");
        assert_eq!(format!("{}", ApiFormat::Cursor), "cursor");
    }

    /// Test tool name normalization.
    #[test]
    #[serial_test::parallel(env)]
    fn test_normalize_tool_name() {
        // File reading variations
        assert_eq!(normalize_tool_name("read_file"), "read_file");
        assert_eq!(normalize_tool_name("ReadFile"), "read_file");
        assert_eq!(normalize_tool_name("READ_FILE"), "read_file");
        assert_eq!(normalize_tool_name("file_read"), "read_file");

        // Shell variations
        assert_eq!(normalize_tool_name("bash"), "bash");
        assert_eq!(normalize_tool_name("shell"), "bash");
        assert_eq!(normalize_tool_name("execute"), "bash");
        assert_eq!(normalize_tool_name("run_command"), "bash");

        // Unknown tools stay lowercase
        assert_eq!(normalize_tool_name("CustomTool"), "customtool");
    }
}
