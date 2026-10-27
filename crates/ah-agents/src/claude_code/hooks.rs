// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code hook handler implementation.
//!
//! This module provides data structures and handlers for processing Claude Code hooks.
//! Claude Code hooks are external commands that execute at key moments during agent
//! operation, enabling observation and control of tool executions.
//!
//! # Hook Types
//!
//! Claude Code provides several hook points:
//! - **PreToolUse**: Called before a tool executes (can block execution)
//! - **PostToolUse**: Called after a tool completes (observation only)
//! - **SessionStart**: Called when a session begins
//! - **SessionEnd**: Called when a session terminates
//!
//! This module focuses on PostToolUse and SessionEnd hooks for building an
//! [`ObservedEventTimeline`] from hook events.
//!
//! # Hook Input Format
//!
//! Hooks receive JSON on stdin with common fields and event-specific fields:
//!
//! ```json
//! {
//!   "session_id": "abc123",
//!   "transcript_path": "/Users/user/.claude/projects/xxx/abc123.jsonl",
//!   "cwd": "/Users/user/project",
//!   "hook_event_name": "PostToolUse",
//!   "tool_name": "Write",
//!   "tool_input": { "file_path": "/path/to/file.txt", "content": "..." },
//!   "tool_response": { "filePath": "/path/to/file.txt", "success": true }
//! }
//! ```
//!
//! # References
//!
//! - Claude Code hooks documentation: https://docs.anthropic.com/en/docs/claude-code/hooks
//! - PostToolUse hook: Receives tool_name, tool_input, and tool_response
//! - SessionEnd hook: Receives reason field indicating why session ended

use ah_core::observed_events::{
    AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline, SessionMetadata, ToolResult,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Errors that can occur during hook handling.
#[derive(Debug, Error)]
pub enum HookError {
    /// Failed to parse hook input JSON
    #[error("Failed to parse hook input: {0}")]
    ParseError(#[from] serde_json::Error),

    /// Invalid hook event name
    #[error("Invalid hook event name: {0}")]
    InvalidHookEvent(String),

    /// Missing required field in hook input
    #[error("Missing required field: {0}")]
    MissingField(String),

    /// IO error during hook processing
    #[error("IO error: {0}")]
    IoError(#[from] std::io::Error),

    /// Session not initialized
    #[error("Session not initialized - call initialize() first")]
    SessionNotInitialized,
}

/// Result type for hook operations.
pub type HookResult<T> = std::result::Result<T, HookError>;

/// Common fields present in all Claude Code hook inputs.
///
/// These fields are always present regardless of the specific hook type.
/// The handler uses these to track session state and locate session files.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub struct ClaudeHookInput {
    /// Unique session identifier assigned by Claude Code.
    /// This ID correlates all events within a single conversation.
    pub session_id: String,

    /// Path to the Claude Code transcript file for this session.
    /// Format: ~/.claude/projects/<encoded-path>/<session-id>.jsonl
    pub transcript_path: PathBuf,

    /// Current working directory when the hook was invoked.
    pub cwd: PathBuf,

    /// Name of the hook event (e.g., "PostToolUse", "SessionEnd").
    pub hook_event_name: String,
}

/// PostToolUse hook input received after a tool completes execution.
///
/// This hook is invoked after every tool execution, providing details about
/// what tool was called, its input arguments, and the result. This is the
/// primary mechanism for building an observed event timeline.
///
/// # Example Input
///
/// ```json
/// {
///   "session_id": "abc123",
///   "transcript_path": "/Users/user/.claude/projects/xxx/abc123.jsonl",
///   "cwd": "/Users/user/project",
///   "hook_event_name": "PostToolUse",
///   "tool_name": "Write",
///   "tool_input": {
///     "file_path": "/path/to/file.txt",
///     "content": "file content"
///   },
///   "tool_response": {
///     "filePath": "/path/to/file.txt",
///     "success": true
///   }
/// }
/// ```
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub struct PostToolUseInput {
    /// Common hook input fields (session_id, transcript_path, cwd, hook_event_name)
    #[serde(flatten)]
    pub common: ClaudeHookInput,

    /// Name of the tool that was executed (e.g., "Read", "Write", "Bash", "Edit").
    pub tool_name: String,

    /// Input arguments passed to the tool.
    /// Structure varies by tool type:
    /// - Read: {"file_path": "...", "offset": ..., "limit": ...}
    /// - Write: {"file_path": "...", "content": "..."}
    /// - Bash: {"command": "...", "timeout": ...}
    /// - Edit: {"file_path": "...", "old_string": "...", "new_string": "..."}
    pub tool_input: serde_json::Value,

    /// Response from the tool execution.
    /// Structure varies by tool type:
    /// - Read: {"filePath": "...", "content": "...", "numLines": ...}
    /// - Write: {"filePath": "...", "success": true}
    /// - Bash: {"stdout": "...", "stderr": "...", "exitCode": 0}
    /// - Edit: {"filePath": "...", "success": true}
    pub tool_response: serde_json::Value,
}

/// SessionEnd hook input received when a Claude Code session terminates.
///
/// This hook is invoked when the session ends, providing the reason for
/// termination. This is used to finalize the observed timeline.
///
/// # Example Input
///
/// ```json
/// {
///   "session_id": "abc123",
///   "transcript_path": "/Users/user/.claude/projects/xxx/abc123.jsonl",
///   "cwd": "/Users/user/project",
///   "hook_event_name": "SessionEnd",
///   "reason": "exit"
/// }
/// ```
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub struct SessionEndInput {
    /// Common hook input fields (session_id, transcript_path, cwd, hook_event_name)
    #[serde(flatten)]
    pub common: ClaudeHookInput,

    /// Reason for session termination.
    /// Common values: "exit", "error", "timeout", "interrupt"
    pub reason: String,
}

/// Hook response output sent back to Claude Code.
///
/// The response can optionally block tool execution (for PreToolUse hooks only)
/// or suppress output. For PostToolUse and SessionEnd hooks, an empty response
/// (or response with all None fields) indicates success.
///
/// # Claude Code Hook Response Contract
///
/// - `decision: "block"` - Blocks the tool execution (PreToolUse only)
/// - `reason` - Human-readable explanation (required if blocking)
/// - `suppress_output` - Suppresses hook output in Claude Code UI
///
/// # Example Response
///
/// ```json
/// {}
/// ```
///
/// Or to block a tool (PreToolUse only):
///
/// ```json
/// {
///   "decision": "block",
///   "reason": "This operation is not permitted"
/// }
/// ```
#[derive(Debug, Clone, Serialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HookResponse {
    /// Decision to block tool execution ("block") or allow (absent/null).
    /// Only applicable for PreToolUse hooks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,

    /// Human-readable reason for blocking (required if decision is "block").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,

    /// Whether to suppress hook output in Claude Code's UI.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suppress_output: Option<bool>,
}

impl HookResponse {
    /// Create a new empty (success) response.
    ///
    /// This is the default response for PostToolUse and SessionEnd hooks,
    /// indicating that the hook processed successfully without blocking.
    pub fn success() -> Self {
        Self::default()
    }

    /// Create a blocking response (for PreToolUse hooks only).
    ///
    /// # Arguments
    ///
    /// * `reason` - Human-readable explanation for why the tool is blocked
    ///
    /// # Note
    ///
    /// This is only effective for PreToolUse hooks. PostToolUse and SessionEnd
    /// hooks cannot block because the action has already completed.
    pub fn block(reason: impl Into<String>) -> Self {
        Self {
            decision: Some("block".to_string()),
            reason: Some(reason.into()),
            suppress_output: None,
        }
    }

    /// Create a response with suppressed output.
    ///
    /// When suppress_output is true, Claude Code will not display the hook's
    /// stdout/stderr in its UI. Useful for hooks that produce verbose output.
    pub fn with_suppressed_output(mut self) -> Self {
        self.suppress_output = Some(true);
        self
    }
}

/// Handler for Claude Code hooks that accumulates events into an observed timeline.
///
/// This handler processes PostToolUse and SessionEnd hooks, converting them to
/// [`ObservedEvent`]s and building an [`ObservedEventTimeline`]. The timeline
/// can be used for session replay, verification against expected events, or
/// analysis.
///
/// # Usage Pattern
///
/// ```rust,ignore
/// use ah_agents::claude_code::hooks::{ClaudeCodeHookHandler, PostToolUseInput};
///
/// // Create handler (typically done once per hook binary invocation)
/// let mut handler = ClaudeCodeHookHandler::new();
///
/// // Initialize with first event (sets session context)
/// let input: PostToolUseInput = serde_json::from_reader(std::io::stdin())?;
/// handler.initialize_from_input(&input.common);
///
/// // Process the event
/// let response = handler.handle_post_tool_use(input)?;
///
/// // Output response to stdout
/// serde_json::to_writer(std::io::stdout(), &response)?;
///
/// // Later, access the timeline
/// let timeline = handler.get_observed_timeline();
/// ```
///
/// # State Persistence
///
/// For hooks that are invoked as separate processes for each event, external
/// persistence (file or shared memory) is needed to maintain state across
/// invocations. This handler is designed to work in both:
/// - Long-running mode (single process handles all events)
/// - Per-event mode (state serialized between invocations)
#[derive(Debug)]
pub struct ClaudeCodeHookHandler {
    /// Session ID from Claude Code
    session_id: Option<String>,

    /// Path to the Claude Code transcript file
    transcript_path: Option<PathBuf>,

    /// Current working directory
    cwd: Option<PathBuf>,

    /// Timeline of observed events built from hook invocations
    observed_timeline: Option<ObservedEventTimeline>,

    /// Counter for generating unique event IDs
    event_index: usize,
}

impl Default for ClaudeCodeHookHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeCodeHookHandler {
    /// Create a new uninitialized hook handler.
    ///
    /// The handler must be initialized with session context before processing
    /// events. Use [`initialize_from_input`] or [`initialize`] to set up the
    /// session context.
    pub fn new() -> Self {
        Self {
            session_id: None,
            transcript_path: None,
            cwd: None,
            observed_timeline: None,
            event_index: 0,
        }
    }

    /// Create a new hook handler with explicit session configuration.
    ///
    /// This is useful when the session context is known ahead of time,
    /// such as when reading persisted state.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The Claude Code session identifier
    /// * `cwd` - The current working directory for the session
    pub fn with_session(session_id: String, cwd: PathBuf) -> Self {
        let metadata = SessionMetadata::new(session_id.clone(), cwd.clone());
        let timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

        Self {
            session_id: Some(session_id),
            transcript_path: None,
            cwd: Some(cwd),
            observed_timeline: Some(timeline),
            event_index: 0,
        }
    }

    /// Initialize the handler from hook input common fields.
    ///
    /// This extracts session context from the first hook event received.
    /// Subsequent events are expected to have the same session_id.
    ///
    /// # Arguments
    ///
    /// * `input` - Common fields from a hook input
    pub fn initialize_from_input(&mut self, input: &ClaudeHookInput) {
        self.initialize(
            input.session_id.clone(),
            input.cwd.clone(),
            Some(input.transcript_path.clone()),
        );
    }

    /// Initialize the handler with explicit session parameters.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The Claude Code session identifier
    /// * `cwd` - The current working directory
    /// * `transcript_path` - Optional path to the Claude Code transcript file
    pub fn initialize(
        &mut self,
        session_id: String,
        cwd: PathBuf,
        transcript_path: Option<PathBuf>,
    ) {
        let metadata = SessionMetadata::new(session_id.clone(), cwd.clone());
        let timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

        self.session_id = Some(session_id);
        self.cwd = Some(cwd);
        self.transcript_path = transcript_path;
        self.observed_timeline = Some(timeline);
    }

    /// Check if the handler has been initialized with session context.
    pub fn is_initialized(&self) -> bool {
        self.observed_timeline.is_some()
    }

    /// Process a PostToolUse hook event.
    ///
    /// Converts the hook input to an [`ObservedEvent`] and appends it to the
    /// timeline. Returns a success response to Claude Code.
    ///
    /// # Arguments
    ///
    /// * `input` - The PostToolUse hook input received from Claude Code
    ///
    /// # Returns
    ///
    /// A [`HookResponse`] indicating success (always empty for PostToolUse).
    ///
    /// # Errors
    ///
    /// Returns [`HookError::SessionNotInitialized`] if the handler was not
    /// initialized before calling this method.
    pub fn handle_post_tool_use(&mut self, input: PostToolUseInput) -> HookResult<HookResponse> {
        // Auto-initialize from the first event if not already initialized
        if !self.is_initialized() {
            self.initialize_from_input(&input.common);
        }

        // Convert hook input to observed event
        let event = post_tool_use_to_observed_event(&input, self.event_index);

        // Append to timeline
        let timeline = self.observed_timeline.as_mut().ok_or(HookError::SessionNotInitialized)?;
        timeline.push_event(event);

        self.event_index += 1;

        Ok(HookResponse::success())
    }

    /// Process a SessionEnd hook event.
    ///
    /// Finalizes the observed timeline. This is typically the last event
    /// processed for a session.
    ///
    /// # Arguments
    ///
    /// * `input` - The SessionEnd hook input received from Claude Code
    ///
    /// # Returns
    ///
    /// A [`HookResponse`] indicating success.
    ///
    /// # Errors
    ///
    /// Returns [`HookError::SessionNotInitialized`] if the handler was not
    /// initialized before calling this method.
    pub fn handle_session_end(&mut self, input: SessionEndInput) -> HookResult<HookResponse> {
        // Auto-initialize from the event if not already initialized
        // (edge case: session with no tool uses)
        if !self.is_initialized() {
            self.initialize_from_input(&input.common);
        }

        // Update transcript path if provided
        if self.transcript_path.is_none() {
            self.transcript_path = Some(input.common.transcript_path.clone());
        }

        // The reason field could be used for additional logging/metrics
        // but for now we just acknowledge the session end
        tracing::info!(
            session_id = %input.common.session_id,
            reason = %input.reason,
            event_count = self.event_index,
            "Session ended"
        );

        Ok(HookResponse::success())
    }

    /// Get a reference to the observed event timeline.
    ///
    /// # Returns
    ///
    /// Reference to the timeline, or `None` if the handler is not initialized.
    pub fn get_observed_timeline(&self) -> Option<&ObservedEventTimeline> {
        self.observed_timeline.as_ref()
    }

    /// Get a mutable reference to the observed event timeline.
    ///
    /// # Returns
    ///
    /// Mutable reference to the timeline, or `None` if not initialized.
    pub fn get_observed_timeline_mut(&mut self) -> Option<&mut ObservedEventTimeline> {
        self.observed_timeline.as_mut()
    }

    /// Take ownership of the observed event timeline.
    ///
    /// This consumes the timeline from the handler, leaving the handler
    /// in an uninitialized state. Useful when transferring the timeline
    /// to another component for processing.
    ///
    /// # Returns
    ///
    /// The timeline, or `None` if the handler is not initialized.
    pub fn take_observed_timeline(&mut self) -> Option<ObservedEventTimeline> {
        self.observed_timeline.take()
    }

    /// Get the transcript path for the current session.
    ///
    /// # Returns
    ///
    /// Reference to the transcript path, or `None` if not set.
    pub fn get_transcript_path(&self) -> Option<&Path> {
        self.transcript_path.as_deref()
    }

    /// Get the session ID.
    ///
    /// # Returns
    ///
    /// Reference to the session ID, or `None` if not initialized.
    pub fn get_session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Get the current working directory for the session.
    ///
    /// # Returns
    ///
    /// Reference to the cwd, or `None` if not initialized.
    pub fn get_cwd(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }

    /// Get the number of events processed.
    pub fn event_count(&self) -> usize {
        self.event_index
    }
}

/// Convert a PostToolUse hook input to an ObservedEvent.
///
/// This function maps Claude Code tool names and response formats to the
/// canonical [`ObservedEventKind::ToolExecution`] representation.
///
/// # Arguments
///
/// * `input` - The PostToolUse hook input
/// * `event_index` - Sequence number for this event (used to generate ID)
///
/// # Returns
///
/// An [`ObservedEvent`] representing the tool execution.
///
/// # Tool Response Mapping
///
/// Different Claude Code tools have different response formats:
///
/// - **Read**: `{"filePath": "...", "content": "...", "numLines": ...}`
///   - Mapped to success with content as the result
///
/// - **Write**: `{"filePath": "...", "success": true}`
///   - Mapped to success/error based on `success` field
///
/// - **Bash**: `{"stdout": "...", "stderr": "...", "exitCode": 0}`
///   - Mapped to success if exitCode is 0, error otherwise
///   - Result content is stdout (or stderr if exitCode != 0)
///
/// - **Edit**: `{"filePath": "...", "success": true}`
///   - Mapped to success/error based on `success` field
///
/// - **Other tools**: Response serialized as JSON string
pub fn post_tool_use_to_observed_event(
    input: &PostToolUseInput,
    event_index: usize,
) -> ObservedEvent {
    let event_id = format!("hook-event-{:04}", event_index);

    // Parse tool response to determine result
    let result = parse_tool_response(&input.tool_name, &input.tool_response);

    // We don't have duration information from hooks, so we use 0
    // In a real integration, this could be tracked by comparing timestamps
    let duration_ms = 0;

    let kind = ObservedEventKind::ToolExecution {
        tool_name: input.tool_name.clone(),
        args: input.tool_input.clone(),
        result,
        duration_ms,
    };

    // Create the event with current timestamp
    // Note: The actual execution time is not available from the hook,
    // so we use the current time when the hook is processed
    ObservedEvent::new(event_id, kind, 0)
}

/// Parse a tool response into a ToolResult.
///
/// This function handles the different response formats used by Claude Code tools.
fn parse_tool_response(tool_name: &str, response: &serde_json::Value) -> ToolResult {
    match tool_name {
        "Read" => parse_read_response(response),
        "Write" | "Edit" | "NotebookEdit" => parse_write_response(response),
        "Bash" => parse_bash_response(response),
        "Glob" | "Grep" => parse_search_response(response),
        _ => parse_generic_response(response),
    }
}

/// Parse Read tool response.
///
/// Read responses contain file content and metadata:
/// ```json
/// {
///   "filePath": "/path/to/file",
///   "content": "file content...",
///   "numLines": 100
/// }
/// ```
fn parse_read_response(response: &serde_json::Value) -> ToolResult {
    // Check for error field first
    if let Some(error) = response.get("error").and_then(|e| e.as_str()) {
        return ToolResult::error(error);
    }

    // Extract content
    let content = response
        .get("content")
        .and_then(|c| c.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            // If no content field, serialize the whole response
            serde_json::to_string_pretty(response).unwrap_or_default()
        });

    ToolResult::success(content)
}

/// Parse Write/Edit tool response.
///
/// Write responses indicate success or failure:
/// ```json
/// {
///   "filePath": "/path/to/file",
///   "success": true
/// }
/// ```
fn parse_write_response(response: &serde_json::Value) -> ToolResult {
    // Check for error field first
    if let Some(error) = response.get("error").and_then(|e| e.as_str()) {
        return ToolResult::error(error);
    }

    // Check success field
    let success = response.get("success").and_then(|s| s.as_bool()).unwrap_or(true); // Default to success if field is missing

    let file_path = response.get("filePath").and_then(|p| p.as_str()).unwrap_or("unknown");

    if success {
        ToolResult::success(format!("Successfully wrote to {}", file_path))
    } else {
        ToolResult::error(format!("Failed to write to {}", file_path))
    }
}

/// Parse Bash tool response.
///
/// Bash responses contain stdout, stderr, and exit code:
/// ```json
/// {
///   "stdout": "command output",
///   "stderr": "error output",
///   "exitCode": 0
/// }
/// ```
fn parse_bash_response(response: &serde_json::Value) -> ToolResult {
    // Check for error field first
    if let Some(error) = response.get("error").and_then(|e| e.as_str()) {
        return ToolResult::error(error);
    }

    let exit_code = response.get("exitCode").and_then(|c| c.as_i64()).unwrap_or(0);

    let stdout = response.get("stdout").and_then(|s| s.as_str()).unwrap_or("");

    let stderr = response.get("stderr").and_then(|s| s.as_str()).unwrap_or("");

    if exit_code == 0 {
        ToolResult::success(stdout.to_string())
    } else {
        // Include both stdout and stderr for error cases
        let content = if !stderr.is_empty() {
            format!(
                "Exit code: {}\nstdout: {}\nstderr: {}",
                exit_code, stdout, stderr
            )
        } else {
            format!("Exit code: {}\n{}", exit_code, stdout)
        };
        ToolResult::error(content)
    }
}

/// Parse Glob/Grep search tool response.
///
/// Search responses typically contain lists of matches or file paths.
fn parse_search_response(response: &serde_json::Value) -> ToolResult {
    // Check for error field first
    if let Some(error) = response.get("error").and_then(|e| e.as_str()) {
        return ToolResult::error(error);
    }

    // Serialize the response for search results
    let content = serde_json::to_string_pretty(response).unwrap_or_default();
    ToolResult::success(content)
}

/// Parse generic tool response.
///
/// For unknown tools, we serialize the entire response as JSON.
fn parse_generic_response(response: &serde_json::Value) -> ToolResult {
    // Check for error field first
    if let Some(error) = response.get("error").and_then(|e| e.as_str()) {
        return ToolResult::error(error);
    }

    // Check for is_error field (some tools use this pattern)
    let is_error = response
        .get("is_error")
        .or_else(|| response.get("isError"))
        .and_then(|e| e.as_bool())
        .unwrap_or(false);

    let content = serde_json::to_string_pretty(response).unwrap_or_default();

    if is_error {
        ToolResult::error(content)
    } else {
        ToolResult::success(content)
    }
}

/// Parse hook input from JSON and dispatch to the appropriate type.
///
/// This function examines the `hook_event_name` field to determine which
/// concrete input type to deserialize into.
///
/// # Arguments
///
/// * `json` - Raw JSON string received on stdin
///
/// # Returns
///
/// A [`HookInputKind`] enum indicating the parsed input type.
///
/// # Errors
///
/// Returns [`HookError::ParseError`] if JSON parsing fails, or
/// [`HookError::InvalidHookEvent`] if the hook event name is not recognized.
pub fn parse_hook_input(json: &str) -> HookResult<HookInputKind> {
    // First, parse as generic value to extract hook_event_name
    let value: serde_json::Value = serde_json::from_str(json)?;

    let hook_event_name = value
        .get("hook_event_name")
        .and_then(|n| n.as_str())
        .ok_or_else(|| HookError::MissingField("hook_event_name".to_string()))?;

    match hook_event_name {
        "PostToolUse" => {
            let input: PostToolUseInput = serde_json::from_value(value)?;
            Ok(HookInputKind::PostToolUse(input))
        }
        "SessionEnd" => {
            let input: SessionEndInput = serde_json::from_value(value)?;
            Ok(HookInputKind::SessionEnd(input))
        }
        "PreToolUse" => {
            // We don't handle PreToolUse in detail, but recognize it
            Ok(HookInputKind::PreToolUse(value))
        }
        "SessionStart" => {
            // We don't handle SessionStart in detail, but recognize it
            Ok(HookInputKind::SessionStart(value))
        }
        _ => Err(HookError::InvalidHookEvent(hook_event_name.to_string())),
    }
}

/// Discriminated union of hook input types.
///
/// This enum allows handling different hook events with type safety while
/// supporting the common pattern of reading JSON from stdin and dispatching
/// based on the hook_event_name field.
#[derive(Debug)]
pub enum HookInputKind {
    /// PreToolUse hook (not fully parsed)
    PreToolUse(serde_json::Value),
    /// PostToolUse hook with full parsing
    PostToolUse(PostToolUseInput),
    /// SessionStart hook (not fully parsed)
    SessionStart(serde_json::Value),
    /// SessionEnd hook with full parsing
    SessionEnd(SessionEndInput),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sample PostToolUse JSON for testing.
    fn sample_post_tool_use_json() -> &'static str {
        r#"{
            "session_id": "test-session-123",
            "transcript_path": "/Users/test/.claude/projects/-test/test-session-123.jsonl",
            "cwd": "/Users/test/project",
            "hook_event_name": "PostToolUse",
            "tool_name": "Write",
            "tool_input": {
                "file_path": "/Users/test/project/src/main.rs",
                "content": "fn main() {\n    println!(\"Hello, world!\");\n}"
            },
            "tool_response": {
                "filePath": "/Users/test/project/src/main.rs",
                "success": true
            }
        }"#
    }

    /// Sample SessionEnd JSON for testing.
    fn sample_session_end_json() -> &'static str {
        r#"{
            "session_id": "test-session-123",
            "transcript_path": "/Users/test/.claude/projects/-test/test-session-123.jsonl",
            "cwd": "/Users/test/project",
            "hook_event_name": "SessionEnd",
            "reason": "exit"
        }"#
    }

    /// Test that PostToolUseInput parses correctly from JSON.
    #[test]
    #[serial_test::parallel(env)]
    fn test_post_tool_use_parsing() {
        let json = sample_post_tool_use_json();
        let input: PostToolUseInput =
            serde_json::from_str(json).expect("Failed to parse PostToolUseInput");

        assert_eq!(input.common.session_id, "test-session-123");
        assert_eq!(
            input.common.transcript_path,
            PathBuf::from("/Users/test/.claude/projects/-test/test-session-123.jsonl")
        );
        assert_eq!(input.common.cwd, PathBuf::from("/Users/test/project"));
        assert_eq!(input.common.hook_event_name, "PostToolUse");
        assert_eq!(input.tool_name, "Write");

        // Verify tool_input
        assert_eq!(
            input.tool_input.get("file_path").unwrap().as_str().unwrap(),
            "/Users/test/project/src/main.rs"
        );
        assert!(input.tool_input.get("content").is_some());

        // Verify tool_response
        assert!(input.tool_response.get("success").unwrap().as_bool().unwrap());
    }

    /// Test that SessionEndInput parses correctly from JSON.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_end_parsing() {
        let json = sample_session_end_json();
        let input: SessionEndInput =
            serde_json::from_str(json).expect("Failed to parse SessionEndInput");

        assert_eq!(input.common.session_id, "test-session-123");
        assert_eq!(
            input.common.transcript_path,
            PathBuf::from("/Users/test/.claude/projects/-test/test-session-123.jsonl")
        );
        assert_eq!(input.common.cwd, PathBuf::from("/Users/test/project"));
        assert_eq!(input.common.hook_event_name, "SessionEnd");
        assert_eq!(input.reason, "exit");
    }

    /// Test that post_tool_use_to_observed_event creates correct ObservedEvent.
    #[test]
    #[serial_test::parallel(env)]
    fn test_post_tool_use_to_observed_event() {
        let input: PostToolUseInput =
            serde_json::from_str(sample_post_tool_use_json()).expect("Failed to parse input");

        let event = post_tool_use_to_observed_event(&input, 0);

        assert_eq!(event.id, "hook-event-0000");

        match &event.kind {
            ObservedEventKind::ToolExecution {
                tool_name,
                args,
                result,
                ..
            } => {
                assert_eq!(tool_name, "Write");
                assert_eq!(
                    args.get("file_path").unwrap().as_str().unwrap(),
                    "/Users/test/project/src/main.rs"
                );
                assert!(!result.is_error);
                assert!(result.content.contains("Successfully wrote to"));
            }
            _ => panic!("Expected ToolExecution kind"),
        }
    }

    /// Test that the hook handler accumulates events correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_hook_handler_accumulates_events() {
        let mut handler = ClaudeCodeHookHandler::new();

        // Process first event
        let input1: PostToolUseInput =
            serde_json::from_str(sample_post_tool_use_json()).expect("Failed to parse input");
        handler.handle_post_tool_use(input1).expect("Failed to handle event 1");

        assert!(handler.is_initialized());
        assert_eq!(handler.event_count(), 1);

        // Process second event (Read tool)
        let read_json = r#"{
            "session_id": "test-session-123",
            "transcript_path": "/Users/test/.claude/projects/-test/test-session-123.jsonl",
            "cwd": "/Users/test/project",
            "hook_event_name": "PostToolUse",
            "tool_name": "Read",
            "tool_input": {
                "file_path": "/Users/test/project/Cargo.toml"
            },
            "tool_response": {
                "filePath": "/Users/test/project/Cargo.toml",
                "content": "[package]\nname = \"test\"",
                "numLines": 2
            }
        }"#;
        let input2: PostToolUseInput =
            serde_json::from_str(read_json).expect("Failed to parse input");
        handler.handle_post_tool_use(input2).expect("Failed to handle event 2");

        assert_eq!(handler.event_count(), 2);

        // Process third event (Bash tool)
        let bash_json = r#"{
            "session_id": "test-session-123",
            "transcript_path": "/Users/test/.claude/projects/-test/test-session-123.jsonl",
            "cwd": "/Users/test/project",
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": {
                "command": "cargo build"
            },
            "tool_response": {
                "stdout": "   Compiling test v0.1.0\n    Finished dev",
                "stderr": "",
                "exitCode": 0
            }
        }"#;
        let input3: PostToolUseInput =
            serde_json::from_str(bash_json).expect("Failed to parse input");
        handler.handle_post_tool_use(input3).expect("Failed to handle event 3");

        assert_eq!(handler.event_count(), 3);

        // Verify timeline
        let timeline = handler.get_observed_timeline().expect("Timeline should exist");
        assert_eq!(timeline.len(), 3);
        assert_eq!(timeline.agent_type, AgentType::ClaudeCode);
        assert_eq!(timeline.session.session_id, "test-session-123");

        // Verify event order
        let events: Vec<&str> = timeline
            .iter()
            .map(|e| match &e.kind {
                ObservedEventKind::ToolExecution { tool_name, .. } => tool_name.as_str(),
                _ => "unknown",
            })
            .collect();
        assert_eq!(events, vec!["Write", "Read", "Bash"]);
    }

    /// Test that HookResponse serializes to expected JSON format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_hook_response_serialization() {
        // Empty/success response
        let success = HookResponse::success();
        let json = serde_json::to_string(&success).expect("Failed to serialize");
        assert_eq!(json, "{}");

        // Block response
        let block = HookResponse::block("Not permitted");
        let json = serde_json::to_string(&block).expect("Failed to serialize");
        assert!(json.contains("\"decision\":\"block\""));
        assert!(json.contains("\"reason\":\"Not permitted\""));

        // Response with suppressed output
        let suppressed = HookResponse::success().with_suppressed_output();
        let json = serde_json::to_string(&suppressed).expect("Failed to serialize");
        assert!(json.contains("\"suppressOutput\":true"));
    }

    /// Test parse_hook_input dispatches correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_hook_input_dispatch() {
        // PostToolUse
        let result = parse_hook_input(sample_post_tool_use_json());
        assert!(matches!(result, Ok(HookInputKind::PostToolUse(_))));

        // SessionEnd
        let result = parse_hook_input(sample_session_end_json());
        assert!(matches!(result, Ok(HookInputKind::SessionEnd(_))));

        // Invalid hook event
        let invalid_json = r#"{"hook_event_name": "InvalidEvent"}"#;
        let result = parse_hook_input(invalid_json);
        assert!(matches!(result, Err(HookError::InvalidHookEvent(_))));

        // Missing hook_event_name
        let missing_json = r#"{"session_id": "test"}"#;
        let result = parse_hook_input(missing_json);
        assert!(matches!(result, Err(HookError::MissingField(_))));
    }

    /// Test parsing Read tool responses.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_read_response() {
        let response = serde_json::json!({
            "filePath": "/test/file.txt",
            "content": "file content here",
            "numLines": 10
        });
        let result = parse_tool_response("Read", &response);
        assert!(!result.is_error);
        assert_eq!(result.content, "file content here");

        // Error case
        let error_response = serde_json::json!({
            "error": "File not found"
        });
        let result = parse_tool_response("Read", &error_response);
        assert!(result.is_error);
        assert_eq!(result.content, "File not found");
    }

    /// Test parsing Write tool responses.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_write_response() {
        let response = serde_json::json!({
            "filePath": "/test/file.txt",
            "success": true
        });
        let result = parse_tool_response("Write", &response);
        assert!(!result.is_error);
        assert!(result.content.contains("Successfully wrote to"));

        // Failure case
        let fail_response = serde_json::json!({
            "filePath": "/test/file.txt",
            "success": false
        });
        let result = parse_tool_response("Write", &fail_response);
        assert!(result.is_error);
        assert!(result.content.contains("Failed to write to"));
    }

    /// Test parsing Bash tool responses.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_bash_response() {
        // Success case
        let response = serde_json::json!({
            "stdout": "command output",
            "stderr": "",
            "exitCode": 0
        });
        let result = parse_tool_response("Bash", &response);
        assert!(!result.is_error);
        assert_eq!(result.content, "command output");

        // Error case
        let error_response = serde_json::json!({
            "stdout": "",
            "stderr": "command not found",
            "exitCode": 127
        });
        let result = parse_tool_response("Bash", &error_response);
        assert!(result.is_error);
        assert!(result.content.contains("Exit code: 127"));
        assert!(result.content.contains("command not found"));
    }

    /// Test handler initialization methods.
    #[test]
    #[serial_test::parallel(env)]
    fn test_handler_initialization() {
        // Test new() - uninitialized
        let handler = ClaudeCodeHookHandler::new();
        assert!(!handler.is_initialized());
        assert!(handler.get_observed_timeline().is_none());

        // Test with_session()
        let handler =
            ClaudeCodeHookHandler::with_session("session-123".to_string(), PathBuf::from("/test"));
        assert!(handler.is_initialized());
        assert_eq!(handler.get_session_id(), Some("session-123"));
        assert_eq!(handler.get_cwd(), Some(Path::new("/test")));

        // Test initialize()
        let mut handler = ClaudeCodeHookHandler::new();
        handler.initialize(
            "session-456".to_string(),
            PathBuf::from("/workspace"),
            Some(PathBuf::from("/transcript.jsonl")),
        );
        assert!(handler.is_initialized());
        assert_eq!(handler.get_session_id(), Some("session-456"));
        assert_eq!(
            handler.get_transcript_path(),
            Some(Path::new("/transcript.jsonl"))
        );
    }

    /// Test take_observed_timeline consumes the timeline.
    #[test]
    #[serial_test::parallel(env)]
    fn test_take_observed_timeline() {
        let mut handler =
            ClaudeCodeHookHandler::with_session("session-123".to_string(), PathBuf::from("/test"));

        // First take should return the timeline
        let timeline = handler.take_observed_timeline();
        assert!(timeline.is_some());
        assert_eq!(timeline.unwrap().session.session_id, "session-123");

        // Second take should return None
        let timeline2 = handler.take_observed_timeline();
        assert!(timeline2.is_none());

        // Handler should no longer be initialized
        assert!(!handler.is_initialized());
    }

    /// Test handling SessionEnd.
    #[test]
    #[serial_test::parallel(env)]
    fn test_handle_session_end() {
        let mut handler = ClaudeCodeHookHandler::new();

        // Process some events first
        let input: PostToolUseInput =
            serde_json::from_str(sample_post_tool_use_json()).expect("Failed to parse");
        handler.handle_post_tool_use(input).expect("Failed to handle");

        // Now end the session
        let end_input: SessionEndInput =
            serde_json::from_str(sample_session_end_json()).expect("Failed to parse");
        let response = handler.handle_session_end(end_input).expect("Failed to handle session end");

        // Response should be empty (success)
        assert_eq!(response, HookResponse::success());

        // Handler should still have the timeline
        assert!(handler.is_initialized());
        assert_eq!(handler.event_count(), 1);
    }

    /// Test auto-initialization from first event.
    #[test]
    #[serial_test::parallel(env)]
    fn test_auto_initialization() {
        let mut handler = ClaudeCodeHookHandler::new();
        assert!(!handler.is_initialized());

        // Process event - should auto-initialize
        let input: PostToolUseInput =
            serde_json::from_str(sample_post_tool_use_json()).expect("Failed to parse");
        handler.handle_post_tool_use(input).expect("Failed to handle");

        assert!(handler.is_initialized());
        assert_eq!(handler.get_session_id(), Some("test-session-123"));
    }

    /// Test ClaudeHookInput fields are correctly flattened.
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_hook_input_flattening() {
        let json = sample_post_tool_use_json();
        let input: PostToolUseInput = serde_json::from_str(json).expect("Failed to parse");

        // Verify the common fields are accessible through the flattened struct
        assert_eq!(input.common.session_id, "test-session-123");
        assert_eq!(input.common.hook_event_name, "PostToolUse");
    }

    /// Test HookError variants.
    #[test]
    #[serial_test::parallel(env)]
    fn test_hook_error_display() {
        let parse_err = HookError::ParseError(serde_json::from_str::<()>("invalid").unwrap_err());
        assert!(parse_err.to_string().contains("Failed to parse hook input"));

        let invalid_err = HookError::InvalidHookEvent("BadEvent".to_string());
        assert!(invalid_err.to_string().contains("Invalid hook event name: BadEvent"));

        let missing_err = HookError::MissingField("required_field".to_string());
        assert!(missing_err.to_string().contains("Missing required field: required_field"));

        let not_init_err = HookError::SessionNotInitialized;
        assert!(not_init_err.to_string().contains("Session not initialized"));
    }

    /// Test parsing Edit tool response.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_edit_response() {
        let response = serde_json::json!({
            "filePath": "/test/file.txt",
            "success": true
        });
        let result = parse_tool_response("Edit", &response);
        assert!(!result.is_error);
        assert!(result.content.contains("Successfully wrote to"));
    }

    /// Test parsing Glob/Grep tool responses.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_search_response() {
        let response = serde_json::json!({
            "matches": ["/test/file1.txt", "/test/file2.txt"]
        });
        let result = parse_tool_response("Glob", &response);
        assert!(!result.is_error);
        // Result should be JSON serialized
        assert!(result.content.contains("matches"));
    }

    /// Test parsing unknown tool responses.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_generic_response() {
        let response = serde_json::json!({
            "custom_field": "custom_value"
        });
        let result = parse_tool_response("UnknownTool", &response);
        assert!(!result.is_error);

        // With is_error field
        let error_response = serde_json::json!({
            "is_error": true,
            "message": "Something went wrong"
        });
        let result = parse_tool_response("UnknownTool", &error_response);
        assert!(result.is_error);
    }

    /// Test multiple sessions don't interfere.
    #[test]
    #[serial_test::parallel(env)]
    fn test_independent_handlers() {
        let mut handler1 =
            ClaudeCodeHookHandler::with_session("session-1".to_string(), PathBuf::from("/test1"));
        let handler2 =
            ClaudeCodeHookHandler::with_session("session-2".to_string(), PathBuf::from("/test2"));

        // Add event to handler1
        let input: PostToolUseInput =
            serde_json::from_str(sample_post_tool_use_json()).expect("Failed to parse");
        // Note: This will use the handler's session_id, not the input's
        handler1.handle_post_tool_use(input).expect("Failed");

        // Verify handler2 is unaffected
        assert_eq!(handler2.event_count(), 0);
        assert_eq!(handler2.get_observed_timeline().unwrap().len(), 0);
    }

    /// Test PreToolUse is recognized but not fully parsed.
    #[test]
    #[serial_test::parallel(env)]
    fn test_pre_tool_use_recognized() {
        let json = r#"{
            "session_id": "test",
            "transcript_path": "/test",
            "cwd": "/test",
            "hook_event_name": "PreToolUse",
            "tool_name": "Write"
        }"#;
        let result = parse_hook_input(json);
        assert!(matches!(result, Ok(HookInputKind::PreToolUse(_))));
    }

    /// Test SessionStart is recognized but not fully parsed.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_start_recognized() {
        let json = r#"{
            "session_id": "test",
            "transcript_path": "/test",
            "cwd": "/test",
            "hook_event_name": "SessionStart"
        }"#;
        let result = parse_hook_input(json);
        assert!(matches!(result, Ok(HookInputKind::SessionStart(_))));
    }

    /// Test event ID generation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_event_id_generation() {
        let input: PostToolUseInput =
            serde_json::from_str(sample_post_tool_use_json()).expect("Failed to parse");

        let event0 = post_tool_use_to_observed_event(&input, 0);
        let event1 = post_tool_use_to_observed_event(&input, 1);
        let event99 = post_tool_use_to_observed_event(&input, 99);
        let event1000 = post_tool_use_to_observed_event(&input, 1000);

        assert_eq!(event0.id, "hook-event-0000");
        assert_eq!(event1.id, "hook-event-0001");
        assert_eq!(event99.id, "hook-event-0099");
        assert_eq!(event1000.id, "hook-event-1000");
    }
}
