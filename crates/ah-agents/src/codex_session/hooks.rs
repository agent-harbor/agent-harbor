// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Codex rollout hook handler implementation.
//!
//! This module provides data structures and handlers for processing Codex rollout hooks.
//! Codex supports a `--rollout-hook` flag that calls an external command after each
//! RolloutItem is written, passing the JSON-serialized item as the **last command-line
//! argument** (unlike Claude Code which uses stdin).
//!
//! # Hook Invocation
//!
//! When Codex is launched with `--rollout-hook`, it calls the specified command
//! with the RolloutItem JSON as the final argument:
//!
//! ```bash
//! codex --rollout-hook ah,hook,codex-rollout-entry -- "your prompt"
//! # This calls: ah hook codex-rollout-entry '{"type":"session_meta","payload":{...}}'
//! ```
//!
//! # Rollout Item Types
//!
//! The hook receives various RolloutItem types:
//! - `session_meta`: Session metadata (first item in a session)
//! - `message`: User or assistant messages with content blocks
//! - `local_shell_call`: Shell command executions
//! - `function_call`: Generic tool/function calls
//! - `event_msg`: Informational events
//!
//! # Integration Modes
//!
//! Codex can be observed in two ways:
//! 1. **ACP Mode (codex-acp)**: Agent Harbor acts as ACP client with full visibility
//! 2. **Native Mode with Hooks**: Use `--rollout-hook` for event capture
//!
//! This module supports the second mode by converting RolloutItems to ObservedEvents.
//!
//! # Example
//!
//! ```rust,ignore
//! use ah_agents::codex_session::hooks::CodexRolloutHookHandler;
//!
//! // Create handler
//! let mut handler = CodexRolloutHookHandler::new();
//!
//! // Process JSON argument from --rollout-hook
//! let json_arg = r#"{"type":"session_meta","payload":{"meta":{...}}}"#;
//! handler.handle_rollout_item(json_arg)?;
//!
//! // Later, access the accumulated timeline
//! let timeline = handler.get_observed_timeline();
//! ```
//!
//! # References
//!
//! - Codex CLI source: https://github.com/openai/codex
//! - Rollout hook documentation in Codex README

use ah_core::observed_events::{
    AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline, SessionMetadata, ToolResult,
};
use std::path::PathBuf;
use thiserror::Error;

// Re-use types from session_writer to avoid duplication
use super::{
    CodexContentBlock, CodexFunctionCallPayload, CodexLocalShellCallPayload, CodexMessagePayload,
    CodexResponseContent, CodexResponseItem, CodexRolloutItem, CodexRolloutLine,
    CodexSessionMetaPayload,
};

/// Errors that can occur during Codex hook handling.
#[derive(Debug, Error)]
pub enum CodexHookError {
    /// Failed to parse hook input JSON
    #[error("Failed to parse Codex rollout item: {0}")]
    ParseError(#[from] serde_json::Error),

    /// Session not initialized (no session_meta received yet)
    #[error("Session not initialized - session_meta item has not been received")]
    SessionNotInitialized,

    /// Invalid rollout item type
    #[error("Unrecognized rollout item type")]
    InvalidItemType,
}

/// Result type for Codex hook operations.
pub type CodexHookResult<T> = std::result::Result<T, CodexHookError>;

/// Handler for Codex rollout hook events.
///
/// This handler processes RolloutItems received via the `--rollout-hook` mechanism,
/// converting them to [`ObservedEvent`]s and building an [`ObservedEventTimeline`].
/// The timeline can be used for session replay, verification, or analysis.
///
/// # Usage Pattern
///
/// ```rust,ignore
/// use ah_agents::codex_session::hooks::CodexRolloutHookHandler;
///
/// // Create handler (typically once per hook binary invocation)
/// let mut handler = CodexRolloutHookHandler::new();
///
/// // Process each JSON argument from command line
/// // The JSON is passed as the last argument to the hook command
/// for json_arg in std::env::args().skip(1) {
///     handler.handle_rollout_item(&json_arg)?;
/// }
///
/// // Access the accumulated timeline
/// let timeline = handler.get_observed_timeline();
/// ```
///
/// # State Management
///
/// For hooks that are invoked as separate processes for each event, external
/// persistence (file or shared memory) is needed to maintain state across
/// invocations. This handler is designed to work in both:
/// - Long-running mode (single process handles all events)
/// - Per-event mode (state serialized between invocations)
#[derive(Debug)]
pub struct CodexRolloutHookHandler {
    /// Session ID extracted from session_meta item
    session_id: Option<String>,
    /// Current working directory extracted from session_meta item
    cwd: Option<PathBuf>,
    /// Timeline of observed events built from hook invocations
    observed_timeline: Option<ObservedEventTimeline>,
    /// Counter for generating unique event IDs
    event_index: usize,
}

impl Default for CodexRolloutHookHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexRolloutHookHandler {
    /// Create a new uninitialized hook handler.
    ///
    /// The handler will be initialized automatically when the first `session_meta`
    /// item is received. Until then, attempting to access the timeline will return
    /// `None`.
    pub fn new() -> Self {
        Self {
            session_id: None,
            cwd: None,
            observed_timeline: None,
            event_index: 0,
        }
    }

    /// Create a new hook handler with explicit session configuration.
    ///
    /// This is useful when the session context is known ahead of time,
    /// such as when reading persisted state or in testing scenarios.
    ///
    /// # Arguments
    ///
    /// * `session_id` - The Codex session identifier
    /// * `cwd` - The current working directory for the session
    pub fn with_session(session_id: String, cwd: PathBuf) -> Self {
        let metadata = SessionMetadata::new(session_id.clone(), cwd.clone());
        let timeline = ObservedEventTimeline::new(AgentType::Codex, metadata);

        Self {
            session_id: Some(session_id),
            cwd: Some(cwd),
            observed_timeline: Some(timeline),
            event_index: 0,
        }
    }

    /// Check if the handler has been initialized with session context.
    ///
    /// The handler is initialized when it receives a `session_meta` item
    /// or is created with `with_session()`.
    pub fn is_initialized(&self) -> bool {
        self.observed_timeline.is_some()
    }

    /// Process a RolloutItem JSON argument from the `--rollout-hook`.
    ///
    /// Parses the JSON argument and dispatches to the appropriate handler
    /// based on the item type. Session metadata items initialize the handler;
    /// other items are converted to ObservedEvents and appended to the timeline.
    ///
    /// # Arguments
    ///
    /// * `json_arg` - The JSON-serialized RolloutItem received as command-line argument
    ///
    /// # Returns
    ///
    /// Ok(()) on success, or an error if parsing fails or the item cannot be processed.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let mut handler = CodexRolloutHookHandler::new();
    ///
    /// // First, receive session_meta to initialize
    /// handler.handle_rollout_item(r#"{"type":"session_meta","payload":{...}}"#)?;
    ///
    /// // Then process other items
    /// handler.handle_rollout_item(r#"{"type":"message","payload":{...}}"#)?;
    /// ```
    pub fn handle_rollout_item(&mut self, json_arg: &str) -> CodexHookResult<()> {
        // Try to parse as a full rollout line (with timestamp) first,
        // then fall back to just the item
        let item: CodexRolloutItem =
            if let Ok(line) = serde_json::from_str::<CodexRolloutLine>(json_arg) {
                line.item
            } else {
                serde_json::from_str(json_arg)?
            };

        match item {
            CodexRolloutItem::SessionMeta { payload } => {
                self.handle_session_meta(payload);
            }
            CodexRolloutItem::ResponseItem { payload } => match payload {
                // The current shape of the items handled below: an assistant
                // message and a function call become observed events.
                CodexResponseItem::Message { role, content } if role == "assistant" => {
                    let payload = CodexMessagePayload {
                        role,
                        content: content
                            .into_iter()
                            .map(|part| match part {
                                CodexResponseContent::InputText { text }
                                | CodexResponseContent::OutputText { text } => {
                                    CodexContentBlock::Text { text }
                                }
                            })
                            .collect(),
                    };
                    let event = message_to_observed_event(&payload, self.event_index);
                    self.push_event(event)?;
                }
                CodexResponseItem::FunctionCall {
                    name,
                    arguments,
                    call_id,
                } => {
                    let payload = CodexFunctionCallPayload {
                        name,
                        arguments,
                        call_id,
                    };
                    let event = function_call_to_observed_event(&payload, self.event_index);
                    self.push_event(event)?;
                }
                CodexResponseItem::Message { .. }
                | CodexResponseItem::FunctionCallOutput { .. } => {}
            },
            CodexRolloutItem::Message { payload } => {
                // Only process assistant messages for the observed timeline
                if payload.role == "assistant" {
                    let event = message_to_observed_event(&payload, self.event_index);
                    self.push_event(event)?;
                }
            }
            CodexRolloutItem::LocalShellCall { payload } => {
                // Only record completed shell calls (not in_progress)
                if payload.status != "in_progress" {
                    let event = local_shell_call_to_observed_event(&payload, self.event_index);
                    self.push_event(event)?;
                }
            }
            CodexRolloutItem::FunctionCall { payload } => {
                let event = function_call_to_observed_event(&payload, self.event_index);
                self.push_event(event)?;
            }
            CodexRolloutItem::FunctionCallOutput { .. } => {
                // Function call outputs are handled as part of function call processing;
                // they don't generate separate observed events
            }
            CodexRolloutItem::EventMsg { .. } => {
                // Event messages are informational; we don't track them as observed events
                // They could be logged for debugging purposes
            }
        }

        Ok(())
    }

    /// Handle a session_meta item to initialize the handler.
    ///
    /// This extracts session context from the metadata and creates the timeline.
    fn handle_session_meta(&mut self, payload: CodexSessionMetaPayload) {
        let session_id = payload.meta.id.clone();
        let cwd = PathBuf::from(&payload.meta.cwd);

        // Create session metadata with optional git info
        let mut metadata = SessionMetadata::new(session_id.clone(), cwd.clone());
        if let Some(git) = &payload.git {
            if let Some(branch) = &git.branch {
                metadata = metadata.with_git_branch(branch);
            }
        }
        metadata = metadata.with_agent_version(&payload.meta.cli_version);

        // Create the timeline
        let timeline = ObservedEventTimeline::new(AgentType::Codex, metadata);

        self.session_id = Some(session_id);
        self.cwd = Some(cwd);
        self.observed_timeline = Some(timeline);

        tracing::info!(
            session_id = %self.session_id.as_ref().unwrap(),
            cwd = %self.cwd.as_ref().unwrap().display(),
            "Codex session initialized from hook"
        );
    }

    /// Push an event to the timeline.
    ///
    /// # Errors
    ///
    /// Returns `SessionNotInitialized` if no `session_meta` has been received.
    fn push_event(&mut self, event: ObservedEvent) -> CodexHookResult<()> {
        let timeline =
            self.observed_timeline.as_mut().ok_or(CodexHookError::SessionNotInitialized)?;
        timeline.push_event(event);
        self.event_index += 1;
        Ok(())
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
    pub fn get_cwd(&self) -> Option<&PathBuf> {
        self.cwd.as_ref()
    }

    /// Get the number of events processed (excluding session_meta).
    pub fn event_count(&self) -> usize {
        self.event_index
    }
}

/// Convert a LocalShellCall payload to an ObservedEvent.
///
/// Maps the Codex shell call format to the canonical [`ObservedEventKind::ToolExecution`]
/// representation with tool_name "Bash".
///
/// # Arguments
///
/// * `payload` - The LocalShellCall payload from the rollout item
/// * `event_index` - Sequence number for generating unique event ID
///
/// # Returns
///
/// An [`ObservedEvent`] representing the shell command execution.
pub fn local_shell_call_to_observed_event(
    payload: &CodexLocalShellCallPayload,
    event_index: usize,
) -> ObservedEvent {
    let event_id = format!("codex-hook-{:04}", event_index);

    // Build args JSON matching the Bash tool format
    let mut args = serde_json::json!({
        "command": payload.action.command,
    });
    if let Some(cwd) = &payload.action.cwd {
        args["cwd"] = serde_json::Value::String(cwd.clone());
    }

    // Determine if this is an error based on status
    let is_error = payload.status == "failed";
    let content = payload.output.clone().unwrap_or_default();
    let result = if is_error {
        ToolResult::error(content)
    } else {
        ToolResult::success(content)
    };

    // We don't have duration info from hooks, use 0
    let kind = ObservedEventKind::ToolExecution {
        tool_name: "Bash".to_string(),
        args,
        result,
        duration_ms: 0,
    };

    ObservedEvent::new(event_id, kind, 0)
}

/// Convert a FunctionCall payload to an ObservedEvent.
///
/// Maps the Codex function call format to the canonical [`ObservedEventKind::ToolExecution`]
/// representation.
///
/// # Arguments
///
/// * `payload` - The FunctionCall payload from the rollout item
/// * `event_index` - Sequence number for generating unique event ID
///
/// # Returns
///
/// An [`ObservedEvent`] representing the function call.
pub fn function_call_to_observed_event(
    payload: &CodexFunctionCallPayload,
    event_index: usize,
) -> ObservedEvent {
    let event_id = format!("codex-hook-{:04}", event_index);

    // Parse arguments from JSON string
    let args: serde_json::Value =
        serde_json::from_str(&payload.arguments).unwrap_or(serde_json::json!({}));

    // Function calls don't include results in the hook payload,
    // so we record with an empty success result
    // In a real integration, this might be correlated with subsequent items
    let result = ToolResult::success("");

    let kind = ObservedEventKind::ToolExecution {
        tool_name: payload.name.clone(),
        args,
        result,
        duration_ms: 0,
    };

    ObservedEvent::new(event_id, kind, 0)
}

/// Convert a Message payload to an ObservedEvent.
///
/// Maps Codex message format to [`ObservedEventKind::AgentMessage`].
/// Extracts text content from content blocks, handling both text and thinking blocks.
///
/// # Arguments
///
/// * `payload` - The Message payload from the rollout item
/// * `event_index` - Sequence number for generating unique event ID
///
/// # Returns
///
/// An [`ObservedEvent`] representing the agent message.
pub fn message_to_observed_event(
    payload: &CodexMessagePayload,
    event_index: usize,
) -> ObservedEvent {
    let event_id = format!("codex-hook-{:04}", event_index);

    // Extract content from content blocks
    // For simplicity, concatenate all text blocks and track if any are thinking
    let mut content_parts = Vec::new();
    let mut has_thinking = false;

    for block in &payload.content {
        match block {
            CodexContentBlock::Text { text } => {
                content_parts.push(text.clone());
            }
            CodexContentBlock::Thinking { thinking } => {
                content_parts.push(thinking.clone());
                has_thinking = true;
            }
        }
    }

    let content = content_parts.join("\n");

    let kind = ObservedEventKind::AgentMessage {
        content,
        is_thinking: has_thinking,
    };

    ObservedEvent::new(event_id, kind, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codex_session::CodexShellAction;

    // ========================================================================
    // Sample JSON for Tests
    // ========================================================================

    /// Sample session_meta JSON for testing.
    fn sample_session_meta_json() -> &'static str {
        r#"{
            "type": "session_meta",
            "payload": {
                "meta": {
                    "id": "test-session-abc123",
                    "timestamp": "2025-01-15T10:30:00.000Z",
                    "cwd": "/home/user/project",
                    "originator": "codex-cli",
                    "cli_version": "0.1.0",
                    "instructions": null
                },
                "git": {
                    "commit_hash": "abc123def456",
                    "branch": "feature-branch",
                    "repository_url": "https://github.com/user/repo.git"
                }
            }
        }"#
    }

    /// Sample message JSON for testing.
    fn sample_message_json() -> &'static str {
        r#"{
            "type": "message",
            "payload": {
                "role": "assistant",
                "content": [
                    {
                        "type": "text",
                        "text": "I'll help you with that task."
                    }
                ]
            }
        }"#
    }

    /// Sample local_shell_call JSON for testing.
    fn sample_local_shell_call_json() -> &'static str {
        r#"{
            "type": "local_shell_call",
            "payload": {
                "call_id": "call_abc123",
                "status": "completed",
                "action": {
                    "command": "ls -la",
                    "cwd": "/home/user/project"
                },
                "output": "total 8\ndrwxr-xr-x 2 user user 4096 Jan 15 10:00 .\n"
            }
        }"#
    }

    /// Sample function_call JSON for testing.
    fn sample_function_call_json() -> &'static str {
        r#"{
            "type": "function_call",
            "payload": {
                "name": "read_file",
                "arguments": "{\"path\": \"/home/user/project/README.md\"}",
                "call_id": "call_def456"
            }
        }"#
    }

    /// Sample rollout line with timestamp for testing.
    fn sample_rollout_line_json() -> &'static str {
        r#"{
            "timestamp": "2025-01-15T10:30:05.123Z",
            "type": "message",
            "payload": {
                "role": "assistant",
                "content": [
                    {
                        "type": "text",
                        "text": "Let me check that file."
                    }
                ]
            }
        }"#
    }

    // ========================================================================
    // Verification Tests
    // ========================================================================

    /// Test that session_meta items are parsed correctly.
    ///
    /// Verification requirement: test_rollout_item_session_meta_parsing
    #[test]
    #[serial_test::parallel(env)]
    fn test_rollout_item_session_meta_parsing() {
        let json = sample_session_meta_json();
        let item: CodexRolloutItem =
            serde_json::from_str(json).expect("Failed to parse session_meta");

        match item {
            CodexRolloutItem::SessionMeta { payload } => {
                // Verify meta fields
                assert_eq!(payload.meta.id, "test-session-abc123");
                assert_eq!(payload.meta.cwd, "/home/user/project");
                assert_eq!(payload.meta.originator, "codex-cli");
                assert_eq!(payload.meta.cli_version, "0.1.0");
                assert!(payload.meta.instructions.is_none());

                // Verify git state
                assert!(payload.git.is_some());
                let git = payload.git.unwrap();
                assert_eq!(git.commit_hash, Some("abc123def456".to_string()));
                assert_eq!(git.branch, Some("feature-branch".to_string()));
                assert_eq!(
                    git.repository_url,
                    Some("https://github.com/user/repo.git".to_string())
                );
            }
            _ => panic!("Expected SessionMeta item, got {:?}", item),
        }
    }

    /// Test that message items are parsed correctly.
    ///
    /// Verification requirement: test_rollout_item_message_parsing
    #[test]
    #[serial_test::parallel(env)]
    fn test_rollout_item_message_parsing() {
        let json = sample_message_json();
        let item: CodexRolloutItem = serde_json::from_str(json).expect("Failed to parse message");

        match item {
            CodexRolloutItem::Message { payload } => {
                assert_eq!(payload.role, "assistant");
                assert_eq!(payload.content.len(), 1);

                match &payload.content[0] {
                    CodexContentBlock::Text { text } => {
                        assert_eq!(text, "I'll help you with that task.");
                    }
                    _ => panic!("Expected Text content block"),
                }
            }
            _ => panic!("Expected Message item, got {:?}", item),
        }
    }

    /// Test that local_shell_call items are parsed correctly.
    ///
    /// Verification requirement: test_rollout_item_local_shell_call_parsing
    #[test]
    #[serial_test::parallel(env)]
    fn test_rollout_item_local_shell_call_parsing() {
        let json = sample_local_shell_call_json();
        let item: CodexRolloutItem =
            serde_json::from_str(json).expect("Failed to parse local_shell_call");

        match item {
            CodexRolloutItem::LocalShellCall { payload } => {
                assert_eq!(payload.call_id, "call_abc123");
                assert_eq!(payload.status, "completed");
                assert_eq!(payload.action.command, "ls -la");
                assert_eq!(payload.action.cwd, Some("/home/user/project".to_string()));
                assert!(payload.output.is_some());
                assert!(payload.output.as_ref().unwrap().contains("total 8"));
            }
            _ => panic!("Expected LocalShellCall item, got {:?}", item),
        }
    }

    /// Test that function_call items are parsed correctly.
    ///
    /// Verification requirement: test_rollout_item_function_call_parsing
    #[test]
    #[serial_test::parallel(env)]
    fn test_rollout_item_function_call_parsing() {
        let json = sample_function_call_json();
        let item: CodexRolloutItem =
            serde_json::from_str(json).expect("Failed to parse function_call");

        match item {
            CodexRolloutItem::FunctionCall { payload } => {
                assert_eq!(payload.name, "read_file");
                assert_eq!(payload.call_id, "call_def456");

                // Verify arguments can be parsed
                let args: serde_json::Value =
                    serde_json::from_str(&payload.arguments).expect("Failed to parse arguments");
                assert_eq!(
                    args.get("path").and_then(|v| v.as_str()),
                    Some("/home/user/project/README.md")
                );
            }
            _ => panic!("Expected FunctionCall item, got {:?}", item),
        }
    }

    /// Test that the hook handler accumulates events correctly.
    ///
    /// Verification requirement: test_hook_handler_accumulates_events
    #[test]
    #[serial_test::parallel(env)]
    fn test_hook_handler_accumulates_events() {
        let mut handler = CodexRolloutHookHandler::new();

        // Initially not initialized
        assert!(!handler.is_initialized());
        assert!(handler.get_observed_timeline().is_none());
        assert_eq!(handler.event_count(), 0);

        // Process session_meta to initialize
        handler
            .handle_rollout_item(sample_session_meta_json())
            .expect("Failed to handle session_meta");

        assert!(handler.is_initialized());
        assert_eq!(handler.get_session_id(), Some("test-session-abc123"));
        assert_eq!(handler.event_count(), 0); // session_meta doesn't count as event

        // Process assistant message
        handler
            .handle_rollout_item(sample_message_json())
            .expect("Failed to handle message");
        assert_eq!(handler.event_count(), 1);

        // Process local_shell_call
        handler
            .handle_rollout_item(sample_local_shell_call_json())
            .expect("Failed to handle local_shell_call");
        assert_eq!(handler.event_count(), 2);

        // Process function_call
        handler
            .handle_rollout_item(sample_function_call_json())
            .expect("Failed to handle function_call");
        assert_eq!(handler.event_count(), 3);

        // Verify timeline
        let timeline = handler.get_observed_timeline().expect("Timeline should exist");
        assert_eq!(timeline.len(), 3);
        assert_eq!(timeline.agent_type, AgentType::Codex);
        assert_eq!(timeline.session.session_id, "test-session-abc123");
        assert_eq!(
            timeline.session.git_branch,
            Some("feature-branch".to_string())
        );

        // Verify event order and types
        let event0 = timeline.get_event(0).unwrap();
        assert!(matches!(
            &event0.kind,
            ObservedEventKind::AgentMessage { .. }
        ));

        let event1 = timeline.get_event(1).unwrap();
        assert!(matches!(
            &event1.kind,
            ObservedEventKind::ToolExecution { tool_name, .. } if tool_name == "Bash"
        ));

        let event2 = timeline.get_event(2).unwrap();
        assert!(matches!(
            &event2.kind,
            ObservedEventKind::ToolExecution { tool_name, .. } if tool_name == "read_file"
        ));
    }

    /// Test local_shell_call to ObservedEvent conversion.
    ///
    /// Verification requirement: test_local_shell_call_to_observed_event
    #[test]
    #[serial_test::parallel(env)]
    fn test_local_shell_call_to_observed_event() {
        let payload = CodexLocalShellCallPayload {
            call_id: "call_test123".to_string(),
            status: "completed".to_string(),
            action: CodexShellAction {
                command: "cargo test --release".to_string(),
                cwd: Some("/workspace".to_string()),
            },
            output: Some("test result: ok".to_string()),
        };

        let event = local_shell_call_to_observed_event(&payload, 5);

        assert_eq!(event.id, "codex-hook-0005");
        match &event.kind {
            ObservedEventKind::ToolExecution {
                tool_name,
                args,
                result,
                duration_ms,
            } => {
                assert_eq!(tool_name, "Bash");
                assert_eq!(args["command"], "cargo test --release");
                assert_eq!(args["cwd"], "/workspace");
                assert!(!result.is_error);
                assert_eq!(result.content, "test result: ok");
                assert_eq!(*duration_ms, 0);
            }
            _ => panic!("Expected ToolExecution kind"),
        }
    }

    /// Test function_call to ObservedEvent conversion.
    ///
    /// Verification requirement: test_function_call_to_observed_event
    #[test]
    #[serial_test::parallel(env)]
    fn test_function_call_to_observed_event() {
        let payload = CodexFunctionCallPayload {
            name: "write_file".to_string(),
            arguments: r#"{"path": "/tmp/test.txt", "content": "hello"}"#.to_string(),
            call_id: "call_xyz789".to_string(),
        };

        let event = function_call_to_observed_event(&payload, 10);

        assert_eq!(event.id, "codex-hook-0010");
        match &event.kind {
            ObservedEventKind::ToolExecution {
                tool_name,
                args,
                result,
                ..
            } => {
                assert_eq!(tool_name, "write_file");
                assert_eq!(args["path"], "/tmp/test.txt");
                assert_eq!(args["content"], "hello");
                assert!(!result.is_error);
            }
            _ => panic!("Expected ToolExecution kind"),
        }
    }

    // ========================================================================
    // Additional Tests
    // ========================================================================

    /// Test message_to_observed_event with text content.
    #[test]
    #[serial_test::parallel(env)]
    fn test_message_to_observed_event_text() {
        let payload = CodexMessagePayload {
            role: "assistant".to_string(),
            content: vec![CodexContentBlock::Text {
                text: "Here is my response.".to_string(),
            }],
        };

        let event = message_to_observed_event(&payload, 0);

        match &event.kind {
            ObservedEventKind::AgentMessage {
                content,
                is_thinking,
            } => {
                assert_eq!(content, "Here is my response.");
                assert!(!is_thinking);
            }
            _ => panic!("Expected AgentMessage kind"),
        }
    }

    /// Test message_to_observed_event with thinking content.
    #[test]
    #[serial_test::parallel(env)]
    fn test_message_to_observed_event_thinking() {
        let payload = CodexMessagePayload {
            role: "assistant".to_string(),
            content: vec![CodexContentBlock::Thinking {
                thinking: "Let me analyze this...".to_string(),
            }],
        };

        let event = message_to_observed_event(&payload, 0);

        match &event.kind {
            ObservedEventKind::AgentMessage {
                content,
                is_thinking,
            } => {
                assert_eq!(content, "Let me analyze this...");
                assert!(is_thinking);
            }
            _ => panic!("Expected AgentMessage kind"),
        }
    }

    /// Test message_to_observed_event with mixed content blocks.
    #[test]
    #[serial_test::parallel(env)]
    fn test_message_to_observed_event_mixed() {
        let payload = CodexMessagePayload {
            role: "assistant".to_string(),
            content: vec![
                CodexContentBlock::Thinking {
                    thinking: "Reasoning...".to_string(),
                },
                CodexContentBlock::Text {
                    text: "Here's the answer.".to_string(),
                },
            ],
        };

        let event = message_to_observed_event(&payload, 0);

        match &event.kind {
            ObservedEventKind::AgentMessage {
                content,
                is_thinking,
            } => {
                assert!(content.contains("Reasoning..."));
                assert!(content.contains("Here's the answer."));
                assert!(is_thinking); // True because it contains thinking block
            }
            _ => panic!("Expected AgentMessage kind"),
        }
    }

    /// Test local_shell_call_to_observed_event with failed status.
    #[test]
    #[serial_test::parallel(env)]
    fn test_local_shell_call_failed() {
        let payload = CodexLocalShellCallPayload {
            call_id: "call_fail".to_string(),
            status: "failed".to_string(),
            action: CodexShellAction {
                command: "cat /nonexistent".to_string(),
                cwd: None,
            },
            output: Some("No such file or directory".to_string()),
        };

        let event = local_shell_call_to_observed_event(&payload, 0);

        match &event.kind {
            ObservedEventKind::ToolExecution { result, .. } => {
                assert!(result.is_error);
                assert_eq!(result.content, "No such file or directory");
            }
            _ => panic!("Expected ToolExecution kind"),
        }
    }

    /// Test local_shell_call_to_observed_event without cwd.
    #[test]
    #[serial_test::parallel(env)]
    fn test_local_shell_call_no_cwd() {
        let payload = CodexLocalShellCallPayload {
            call_id: "call_nocwd".to_string(),
            status: "completed".to_string(),
            action: CodexShellAction {
                command: "pwd".to_string(),
                cwd: None,
            },
            output: Some("/home/user".to_string()),
        };

        let event = local_shell_call_to_observed_event(&payload, 0);

        match &event.kind {
            ObservedEventKind::ToolExecution { args, .. } => {
                assert_eq!(args["command"], "pwd");
                assert!(args.get("cwd").is_none() || args["cwd"].is_null());
            }
            _ => panic!("Expected ToolExecution kind"),
        }
    }

    /// Test function_call with invalid JSON arguments.
    #[test]
    #[serial_test::parallel(env)]
    fn test_function_call_invalid_json_args() {
        let payload = CodexFunctionCallPayload {
            name: "some_tool".to_string(),
            arguments: "not valid json".to_string(),
            call_id: "call_bad".to_string(),
        };

        let event = function_call_to_observed_event(&payload, 0);

        match &event.kind {
            ObservedEventKind::ToolExecution { args, .. } => {
                // Should default to empty object
                assert!(args.as_object().map(|o| o.is_empty()).unwrap_or(true));
            }
            _ => panic!("Expected ToolExecution kind"),
        }
    }

    /// Test handler with_session constructor.
    #[test]
    #[serial_test::parallel(env)]
    fn test_handler_with_session() {
        let handler = CodexRolloutHookHandler::with_session(
            "pre-init-session".to_string(),
            PathBuf::from("/test"),
        );

        assert!(handler.is_initialized());
        assert_eq!(handler.get_session_id(), Some("pre-init-session"));
        assert_eq!(handler.get_cwd(), Some(&PathBuf::from("/test")));
        assert_eq!(handler.event_count(), 0);

        let timeline = handler.get_observed_timeline().unwrap();
        assert_eq!(timeline.agent_type, AgentType::Codex);
        assert_eq!(timeline.session.session_id, "pre-init-session");
    }

    /// Test take_observed_timeline consumes the timeline.
    #[test]
    #[serial_test::parallel(env)]
    fn test_take_observed_timeline() {
        let mut handler = CodexRolloutHookHandler::with_session(
            "test-session".to_string(),
            PathBuf::from("/tmp"),
        );

        let timeline = handler.take_observed_timeline();
        assert!(timeline.is_some());
        assert_eq!(timeline.unwrap().session.session_id, "test-session");

        // Second take should return None
        assert!(handler.take_observed_timeline().is_none());
        assert!(!handler.is_initialized());
    }

    /// Test processing event before session_meta fails.
    #[test]
    #[serial_test::parallel(env)]
    fn test_event_before_session_meta() {
        let mut handler = CodexRolloutHookHandler::new();

        // Try to process a message before session_meta
        let result = handler.handle_rollout_item(sample_message_json());

        assert!(result.is_err());
        assert!(matches!(result, Err(CodexHookError::SessionNotInitialized)));
    }

    /// Test user messages are ignored (only assistant messages are tracked).
    #[test]
    #[serial_test::parallel(env)]
    fn test_user_messages_ignored() {
        let mut handler = CodexRolloutHookHandler::new();
        handler.handle_rollout_item(sample_session_meta_json()).unwrap();

        let user_message_json = r#"{
            "type": "message",
            "payload": {
                "role": "user",
                "content": [{"type": "text", "text": "Hello agent!"}]
            }
        }"#;

        handler.handle_rollout_item(user_message_json).unwrap();
        assert_eq!(handler.event_count(), 0); // User message not counted
    }

    /// Test in_progress shell calls are ignored.
    #[test]
    #[serial_test::parallel(env)]
    fn test_in_progress_shell_call_ignored() {
        let mut handler = CodexRolloutHookHandler::new();
        handler.handle_rollout_item(sample_session_meta_json()).unwrap();

        let in_progress_json = r#"{
            "type": "local_shell_call",
            "payload": {
                "call_id": "call_progress",
                "status": "in_progress",
                "action": {"command": "sleep 10"},
                "output": null
            }
        }"#;

        handler.handle_rollout_item(in_progress_json).unwrap();
        assert_eq!(handler.event_count(), 0); // in_progress not counted
    }

    /// Test event_msg items are handled without error but not counted.
    #[test]
    #[serial_test::parallel(env)]
    fn test_event_msg_handled() {
        let mut handler = CodexRolloutHookHandler::new();
        handler.handle_rollout_item(sample_session_meta_json()).unwrap();

        let event_msg_json = r#"{
            "type": "event_msg",
            "payload": {
                "message": "Session started",
                "level": "info"
            }
        }"#;

        handler.handle_rollout_item(event_msg_json).unwrap();
        assert_eq!(handler.event_count(), 0); // event_msg not counted as observed event
    }

    /// Test parsing full rollout line with timestamp.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_rollout_line_with_timestamp() {
        let mut handler = CodexRolloutHookHandler::new();
        handler.handle_rollout_item(sample_session_meta_json()).unwrap();

        // This has a timestamp wrapper
        handler.handle_rollout_item(sample_rollout_line_json()).unwrap();

        assert_eq!(handler.event_count(), 1);

        let timeline = handler.get_observed_timeline().unwrap();
        let event = timeline.get_event(0).unwrap();
        match &event.kind {
            ObservedEventKind::AgentMessage { content, .. } => {
                assert_eq!(content, "Let me check that file.");
            }
            _ => panic!("Expected AgentMessage"),
        }
    }

    /// Test CodexHookError display messages.
    #[test]
    #[serial_test::parallel(env)]
    fn test_error_display() {
        let parse_err = CodexHookError::ParseError(serde_json::from_str::<()>("bad").unwrap_err());
        assert!(parse_err.to_string().contains("Failed to parse Codex rollout item"));

        let not_init = CodexHookError::SessionNotInitialized;
        assert!(not_init.to_string().contains("Session not initialized"));

        let invalid = CodexHookError::InvalidItemType;
        assert!(invalid.to_string().contains("Unrecognized rollout item"));
    }

    /// Test handler Default implementation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_handler_default() {
        let handler: CodexRolloutHookHandler = Default::default();
        assert!(!handler.is_initialized());
        assert_eq!(handler.event_count(), 0);
    }

    /// Test session_meta without git info.
    #[test]
    #[serial_test::parallel(env)]
    fn test_session_meta_without_git() {
        let json = r#"{
            "type": "session_meta",
            "payload": {
                "meta": {
                    "id": "no-git-session",
                    "timestamp": "2025-01-15T10:30:00.000Z",
                    "cwd": "/workspace",
                    "originator": "codex-cli",
                    "cli_version": "0.2.0"
                }
            }
        }"#;

        let mut handler = CodexRolloutHookHandler::new();
        handler.handle_rollout_item(json).unwrap();

        assert!(handler.is_initialized());
        assert_eq!(handler.get_session_id(), Some("no-git-session"));

        let timeline = handler.get_observed_timeline().unwrap();
        assert!(timeline.session.git_branch.is_none());
        assert_eq!(timeline.session.agent_version, Some("0.2.0".to_string()));
    }

    /// Test event ID generation format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_event_id_generation() {
        let payload = CodexFunctionCallPayload {
            name: "test".to_string(),
            arguments: "{}".to_string(),
            call_id: "call".to_string(),
        };

        let event0 = function_call_to_observed_event(&payload, 0);
        let event1 = function_call_to_observed_event(&payload, 1);
        let event99 = function_call_to_observed_event(&payload, 99);
        let event9999 = function_call_to_observed_event(&payload, 9999);

        assert_eq!(event0.id, "codex-hook-0000");
        assert_eq!(event1.id, "codex-hook-0001");
        assert_eq!(event99.id, "codex-hook-0099");
        assert_eq!(event9999.id, "codex-hook-9999");
    }

    /// Test multiple sessions in sequence (simulating process restarts).
    #[test]
    #[serial_test::parallel(env)]
    fn test_multiple_sessions() {
        let mut handler = CodexRolloutHookHandler::new();

        // First session
        handler.handle_rollout_item(sample_session_meta_json()).unwrap();
        handler.handle_rollout_item(sample_message_json()).unwrap();
        assert_eq!(handler.get_session_id(), Some("test-session-abc123"));
        assert_eq!(handler.event_count(), 1);

        // Take the timeline (simulating end of first session)
        let timeline1 = handler.take_observed_timeline().unwrap();
        assert_eq!(timeline1.len(), 1);

        // Second session (new session_meta)
        let session2_meta = r#"{
            "type": "session_meta",
            "payload": {
                "meta": {
                    "id": "session-two",
                    "timestamp": "2025-01-15T11:00:00.000Z",
                    "cwd": "/different/path",
                    "originator": "codex-cli",
                    "cli_version": "0.1.0"
                }
            }
        }"#;

        handler.handle_rollout_item(session2_meta).unwrap();
        assert_eq!(handler.get_session_id(), Some("session-two"));
        // Note: event_index is NOT reset when new session_meta arrives
        // This is intentional - the counter tracks events across handler lifetime
        assert_eq!(handler.event_count(), 1); // Still 1 from before

        handler.handle_rollout_item(sample_message_json()).unwrap();
        assert_eq!(handler.event_count(), 2);
    }
}
