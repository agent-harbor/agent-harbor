// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ACP Event Capture Infrastructure for Agent Harbor.
//!
//! This module provides data structures and utilities for capturing tool execution events
//! when Agent Harbor acts as the ACP client (executing tools on behalf of the agent).
//! It forms the foundation of the observability layer that enables:
//!
//! - Recording all tool executions for replay and analysis
//! - Tracking file modifications made during agent sessions
//! - Correlating events with PTY stream positions for terminal mapping
//! - Matching observed events against expected timelines for verification
//!
//! # Architecture
//!
//! The event capture system operates in ACP mode where Agent Harbor:
//! 1. Receives tool execution requests from the agent via ACP protocol
//! 2. Executes the requested operations (file reads, bash commands, etc.)
//! 3. Records each operation as an `ObservedEvent` in the timeline
//! 4. Returns results to the agent while maintaining a complete execution trace
//!
//! # Key Types
//!
//! - [`ObservedEventTimeline`]: Container for a sequence of observed events with session metadata
//! - [`ObservedEvent`]: Individual event with timestamps, IDs, and execution details
//! - [`ObservedEventKind`]: Discriminated union of event types (tool execution, file modification, etc.)
//! - [`AgentType`]: Enumeration of supported agent types for format-specific handling
//!
//! # Example
//!
//! ```rust
//! use ah_core::observed_events::{
//!     ObservedEventTimeline, ObservedEvent, ObservedEventKind, AgentType,
//!     SessionMetadata, ToolResult,
//! };
//! use chrono::Utc;
//! use std::path::PathBuf;
//!
//! // Create a new timeline for a Claude Code session
//! let metadata = SessionMetadata::new(
//!     "session-123".to_string(),
//!     PathBuf::from("/home/user/project"),
//! );
//! let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);
//!
//! // Record a tool execution event
//! let event = ObservedEvent::new(
//!     "event-001".to_string(),
//!     ObservedEventKind::ToolExecution {
//!         tool_name: "read_file".to_string(),
//!         args: serde_json::json!({"path": "src/main.rs"}),
//!         result: ToolResult::success("fn main() {}"),
//!         duration_ms: 15,
//!     },
//!     0,
//! );
//! timeline.push_event(event);
//!
//! assert_eq!(timeline.len(), 1);
//! assert!(!timeline.is_empty());
//! ```

use ah_domain_types::AgentSoftware;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::task_manager::TokenUsage;
#[cfg(test)]
use crate::task_manager::TokenUsageSource;

/// Container for a sequence of observed events from agent execution.
///
/// The timeline maintains an ordered list of events along with metadata about
/// the agent session. Events are appended in chronological order as they occur
/// during tool execution.
///
/// # Thread Safety
///
/// This type is not internally synchronized. For concurrent access, wrap in
/// appropriate synchronization primitives (e.g., `Arc<RwLock<ObservedEventTimeline>>`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObservedEventTimeline {
    /// Ordered list of observed events in chronological order
    pub events: Vec<ObservedEvent>,
    /// Agent type for format-specific handling and interpretation
    pub agent_type: AgentType,
    /// Session metadata including IDs, timestamps, and environment info
    pub session: SessionMetadata,
}

impl ObservedEventTimeline {
    /// Create a new empty event timeline.
    ///
    /// # Arguments
    ///
    /// * `agent_type` - The type of agent being observed (affects event interpretation)
    /// * `session` - Metadata about the session being recorded
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_core::observed_events::{ObservedEventTimeline, AgentType, SessionMetadata};
    /// use std::path::PathBuf;
    ///
    /// let metadata = SessionMetadata::new(
    ///     "session-123".to_string(),
    ///     PathBuf::from("/workspace"),
    /// );
    /// let timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);
    /// assert!(timeline.is_empty());
    /// ```
    pub fn new(agent_type: AgentType, session: SessionMetadata) -> Self {
        Self {
            events: Vec::new(),
            agent_type,
            session,
        }
    }

    /// Append an event to the timeline.
    ///
    /// Events should be pushed in chronological order. This method does not
    /// enforce ordering; callers are responsible for maintaining temporal
    /// consistency.
    ///
    /// # Arguments
    ///
    /// * `event` - The observed event to append
    pub fn push_event(&mut self, event: ObservedEvent) {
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
    pub fn get_event(&self, index: usize) -> Option<&ObservedEvent> {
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
    pub fn iter(&self) -> impl Iterator<Item = &ObservedEvent> {
        self.events.iter()
    }

    /// Find events by tool name.
    ///
    /// # Arguments
    ///
    /// * `tool_name` - Name of the tool to search for
    ///
    /// # Returns
    ///
    /// Iterator over events that are tool executions with the given name.
    pub fn find_by_tool_name<'a>(
        &'a self,
        tool_name: &'a str,
    ) -> impl Iterator<Item = &'a ObservedEvent> {
        self.events.iter().filter(move |e| {
            matches!(
                &e.kind,
                ObservedEventKind::ToolExecution { tool_name: name, .. } if name == tool_name
            )
        })
    }

    /// Find events that have been matched to expected events.
    ///
    /// # Returns
    ///
    /// Iterator over events that have a `matched_expected_index` set.
    pub fn matched_events(&self) -> impl Iterator<Item = &ObservedEvent> {
        self.events.iter().filter(|e| e.matched_expected_index.is_some())
    }

    /// Find events that have not been matched to any expected event.
    ///
    /// # Returns
    ///
    /// Iterator over events that have no `matched_expected_index`.
    pub fn unmatched_events(&self) -> impl Iterator<Item = &ObservedEvent> {
        self.events.iter().filter(|e| e.matched_expected_index.is_none())
    }

    /// Sort events by their start timestamp.
    ///
    /// This is useful after merging events from different sources (e.g.,
    /// mitmproxy dumps) to restore chronological order.
    pub fn sort_by_timestamp(&mut self) {
        self.events.sort_by_key(|e| e.started_at);
    }

    /// The number of leading events that started at or before `cut`: the
    /// `up_to_event_index` that forks or rewinds this timeline to the moment
    /// `cut` (events `0..n` are kept).
    ///
    /// A filesystem snapshot and the transcript must describe one moment
    /// (`specs/Agent-Time-Travel.md`, "Synchronization between terminal time
    /// and agent state"), so the cut keeps the longest *prefix* of events
    /// that started at or before `cut` and stops at the first one that
    /// started after it. An out-of-order event later in the timeline that
    /// predates `cut` is not pulled in across a later one: the transcript
    /// never includes an event recorded after the snapshot.
    pub fn events_started_through(&self, cut: DateTime<Utc>) -> usize {
        self.events.iter().take_while(|event| event.started_at <= cut).count()
    }
}

/// Individual observed event from agent execution.
///
/// Each event represents a discrete action or occurrence during the agent's
/// operation, such as a tool execution, file modification, or terminal command.
/// Events are timestamped and can be correlated with expected events for
/// verification.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObservedEvent {
    /// Unique identifier for this event (may match ExpectedEvent.id)
    pub id: String,
    /// Type of observed action with associated data
    pub kind: ObservedEventKind,
    /// When the event started execution
    pub started_at: DateTime<Utc>,
    /// When the event completed (None if still in progress or fire-and-forget)
    pub completed_at: Option<DateTime<Utc>>,
    /// Associated snapshot ID for point-in-time state capture
    pub snapshot_id: Option<u64>,
    /// Byte offset in PTY stream for terminal output mapping
    pub pty_byte_offset: u64,
    /// Index of matched expected event for verification (None if unmatched)
    pub matched_expected_index: Option<usize>,
    /// Working directory at the time of this event (if known)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
}

impl ObservedEvent {
    /// Create a new observed event with the current timestamp.
    ///
    /// # Arguments
    ///
    /// * `id` - Unique identifier for the event
    /// * `kind` - The type and details of the observed action
    /// * `pty_byte_offset` - Current position in the PTY output stream
    ///
    /// # Example
    ///
    /// ```rust
    /// use ah_core::observed_events::{ObservedEvent, ObservedEventKind, ToolResult};
    ///
    /// let event = ObservedEvent::new(
    ///     "event-001".to_string(),
    ///     ObservedEventKind::ToolExecution {
    ///         tool_name: "read_file".to_string(),
    ///         args: serde_json::json!({"path": "test.txt"}),
    ///         result: ToolResult::success("hello"),
    ///         duration_ms: 10,
    ///     },
    ///     0,
    /// );
    /// ```
    pub fn new(id: String, kind: ObservedEventKind, pty_byte_offset: u64) -> Self {
        Self {
            id,
            kind,
            started_at: Utc::now(),
            completed_at: None,
            snapshot_id: None,
            pty_byte_offset,
            matched_expected_index: None,
            cwd: None,
        }
    }

    /// Create a new event with explicit start and completion times.
    ///
    /// # Arguments
    ///
    /// * `id` - Unique identifier for the event
    /// * `kind` - The type and details of the observed action
    /// * `started_at` - When the event started
    /// * `completed_at` - When the event completed (optional)
    /// * `pty_byte_offset` - Current position in the PTY output stream
    pub fn with_timestamps(
        id: String,
        kind: ObservedEventKind,
        started_at: DateTime<Utc>,
        completed_at: Option<DateTime<Utc>>,
        pty_byte_offset: u64,
    ) -> Self {
        Self {
            id,
            kind,
            started_at,
            completed_at,
            snapshot_id: None,
            pty_byte_offset,
            matched_expected_index: None,
            cwd: None,
        }
    }

    /// Set the working directory for this event.
    pub fn with_cwd(mut self, cwd: PathBuf) -> Self {
        self.cwd = Some(cwd);
        self
    }

    /// Mark the event as completed with the current timestamp.
    pub fn mark_completed(&mut self) {
        self.completed_at = Some(Utc::now());
    }

    /// Mark the event as completed with a specific timestamp.
    pub fn mark_completed_at(&mut self, timestamp: DateTime<Utc>) {
        self.completed_at = Some(timestamp);
    }

    /// Associate this event with a snapshot.
    ///
    /// # Arguments
    ///
    /// * `snapshot_id` - The ID of the associated filesystem snapshot
    pub fn set_snapshot_id(&mut self, snapshot_id: u64) {
        self.snapshot_id = Some(snapshot_id);
    }

    /// Mark this event as matched to an expected event.
    ///
    /// # Arguments
    ///
    /// * `index` - The index of the expected event in the expected timeline
    pub fn set_matched_expected_index(&mut self, index: usize) {
        self.matched_expected_index = Some(index);
    }

    /// Get the duration of the event in milliseconds, if completed.
    ///
    /// # Returns
    ///
    /// The duration in milliseconds if the event has completed, otherwise `None`.
    pub fn duration_ms(&self) -> Option<i64> {
        self.completed_at
            .map(|completed| (completed - self.started_at).num_milliseconds())
    }
}

/// Discriminated union of observed event types.
///
/// Each variant represents a different kind of action that can occur during
/// agent execution, with associated data specific to that action type.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ObservedEventKind {
    /// Tool execution observed via ACP protocol.
    ///
    /// This is the primary event type when Agent Harbor executes tools
    /// on behalf of an agent (read_file, bash, edit_file, etc.).
    ToolExecution {
        /// Name of the tool that was executed (e.g., "read_file", "bash")
        tool_name: String,
        /// Arguments passed to the tool (JSON-encoded)
        args: serde_json::Value,
        /// Result of the tool execution
        result: ToolResult,
        /// Duration of execution in milliseconds
        duration_ms: u64,
    },

    /// File modification observed via filesystem monitoring.
    ///
    /// Captures file system changes made by the agent, either directly
    /// or as a side effect of tool executions.
    FileModification {
        /// Path to the modified file
        path: PathBuf,
        /// Type of modification (created, modified, deleted, renamed)
        modification_type: FileModificationType,
        /// Number of bytes changed (for content modifications)
        bytes_changed: u64,
    },

    /// Terminal command execution observed via PTY interception.
    ///
    /// Captures commands executed in terminal/shell environments,
    /// distinct from direct tool execution.
    TerminalCommand {
        /// The command that was executed
        command: String,
        /// Command line arguments
        args: Vec<String>,
        /// Exit code of the command (None if killed by signal)
        exit_code: Option<i32>,
        /// Bytes written to stdout
        stdout_bytes: u64,
        /// Bytes written to stderr
        stderr_bytes: u64,
    },

    /// Agent message for session reconstruction.
    ///
    /// Captures text output from the agent for replay and analysis,
    /// including thinking blocks if enabled.
    AgentMessage {
        /// The message content
        content: String,
        /// Whether this is thinking/reasoning content vs. user-facing
        is_thinking: bool,
    },

    /// User message in the conversation.
    ///
    /// Captures input from the user for full session reconstruction.
    UserMessage {
        /// The message content
        content: String,
    },

    /// Session metadata from the native session file header.
    ///
    /// Captures agent-specific session information such as version,
    /// model, working directory, and other metadata.
    SessionInfo {
        /// Session ID from the agent
        session_id: String,
        /// Working directory
        cwd: String,
        /// Agent-specific metadata (version, model, git branch, etc.)
        metadata: serde_json::Value,
    },

    /// Sub-agent spawned by the parent agent.
    ///
    /// Marks the beginning of a sub-agent session, typically triggered
    /// by a task/delegation tool.
    SubAgentStart {
        /// ID of this sub-agent session
        sub_agent_id: String,
        /// Description of the sub-agent task
        description: String,
        /// Tool use ID that triggered the sub-agent (e.g., Task tool)
        trigger_tool_use_id: Option<String>,
    },

    /// Sub-agent completed and returned to parent.
    ///
    /// Marks the end of a sub-agent session with the result returned
    /// to the parent agent.
    SubAgentEnd {
        /// ID of the sub-agent session
        sub_agent_id: String,
        /// Result returned to the parent
        result: String,
    },

    /// Full LLM API request/response captured by the tracking proxy.
    ///
    /// This captures requests that don't produce tool calls (thinking,
    /// planning, text-only responses) as well as those that do, providing
    /// comprehensive LLM interaction tracking.
    LlmRequest {
        /// Model used for this request
        model: String,
        /// Number of messages in the request
        message_count: u32,
        /// Summary of the response (first 500 chars of text content)
        response_summary: String,
        /// Whether the response contained tool calls
        has_tool_calls: bool,
        /// Exhaustive provider token usage, when available.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Box<TokenUsage>>,
        /// Serving credentials-account name the proxy used for THIS request
        /// (Platform-Analytics PM1). `None` when the capture path did not
        /// record it. Carried per-request because the proxy may switch
        /// credentials mid-session under throttling.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        serving_credential_account: Option<String>,
    },
}

/// The tool name of a [`ObservedEventKind::tool_result_without_call`] event
/// whose source does not name the tool.
pub const UNNAMED_TOOL: &str = "unknown";

/// The key, in the `args` of a [`ObservedEventKind::tool_result_without_call`]
/// event, that holds the ID of the call the result completes.
pub const TOOL_EXECUTION_ID_ARG: &str = "tool_execution_id";

/// The key, in the `args` of a [`ObservedEventKind::tool_result_without_call`]
/// event, that says where its call is, when the source says so
/// ([`ObservedEventKind::with_call_outside_this_file`]). Its only value is
/// [`CALL_OUTSIDE_THIS_FILE`].
pub const TOOL_CALL_LOCATION_ARG: &str = "call_location";

/// The [`TOOL_CALL_LOCATION_ARG`] of a result whose source names the record
/// that held its call, and that record is not in the file the result was
/// read from: the call is in another transcript (a Claude Code sub-agent or
/// fork continuing its parent's call), or the agent removed the record from
/// the file (Claude Code tombstones an abandoned streaming attempt's
/// messages). `specs/Native-Session-Migration.md` R2, "Results without
/// their call".
pub const CALL_OUTSIDE_THIS_FILE: &str = "outside-this-file";

/// The key, in the `args` of a result whose call is outside its file
/// ([`TOOL_CALL_LOCATION_ARG`]), of the source's ID of the record that held
/// the call (Claude Code's `sourceToolAssistantUUID`), for a reader that
/// reconciles the result with the transcript holding it.
pub const TOOL_CALL_RECORD_ARG: &str = "call_record";

/// The key, in the `metadata` of an [`ObservedEventKind::SessionInfo`]
/// event, that holds the URL of the pull request the native session is
/// linked to (Claude Code's `pr-link` record, `prUrl`). Such a `SessionInfo`
/// carries only metadata: its `session_id` and `cwd` are empty
/// ([`ObservedEventKind::names_session`] is false), so it never stands in
/// for the session's identity. `specs/Native-Session-Migration.md` R2,
/// "Records not converted by design", describes it.
pub const SESSION_INFO_PR_URL: &str = "pr_url";

/// The key of the linked pull request's number (Claude Code `prNumber`), next
/// to [`SESSION_INFO_PR_URL`].
pub const SESSION_INFO_PR_NUMBER: &str = "pr_number";

/// The key of the linked pull request's repository (Claude Code
/// `prRepository`, `owner/name`), next to [`SESSION_INFO_PR_URL`].
pub const SESSION_INFO_PR_REPOSITORY: &str = "pr_repository";

impl ObservedEventKind {
    /// A tool result whose call is not among the events it travels with.
    ///
    /// A [`ObservedEventKind::ToolExecution`] normally carries a call and its
    /// result together. Some results arrive alone: the REST stream sends a
    /// call and its result as two events, and a native transcript can hold a
    /// result whose call is in another file (a Claude Code sub-agent or
    /// forked transcript continues a call its parent session made). Such a
    /// result is kept, not dropped, as a `ToolExecution` whose `args` is
    /// `{"tool_execution_id": <id>}` ([`TOOL_EXECUTION_ID_ARG`]) and whose
    /// `tool_name` is the source's, or [`UNNAMED_TOOL`] when the source does
    /// not name it. A reader reconciles it with its call by that ID
    /// ([`Self::tool_result_call_id`]); `specs/Native-Session-Migration.md`
    /// R2 describes where the call is found.
    pub fn tool_result_without_call(
        tool_name: impl Into<String>,
        tool_execution_id: impl Into<String>,
        result: ToolResult,
    ) -> Self {
        Self::ToolExecution {
            tool_name: tool_name.into(),
            args: serde_json::json!({ TOOL_EXECUTION_ID_ARG: tool_execution_id.into() }),
            result,
            duration_ms: 0,
        }
    }

    /// Say that this [`Self::tool_result_without_call`]'s call is outside
    /// the file it was read from, in the record the source names
    /// `call_record` ([`CALL_OUTSIDE_THIS_FILE`], [`TOOL_CALL_RECORD_ARG`]).
    /// Any other event is returned unchanged.
    #[must_use]
    pub fn with_call_outside_this_file(mut self, call_record: impl Into<String>) -> Self {
        if self.tool_result_call_id().is_some() {
            if let Self::ToolExecution { args, .. } = &mut self {
                if let Some(args) = args.as_object_mut() {
                    args.insert(
                        TOOL_CALL_LOCATION_ARG.to_string(),
                        CALL_OUTSIDE_THIS_FILE.into(),
                    );
                    args.insert(TOOL_CALL_RECORD_ARG.to_string(), call_record.into().into());
                }
            }
        }
        self
    }

    /// The call ID of a [`Self::tool_result_without_call`] event: a
    /// `ToolExecution` whose `args` hold a string [`TOOL_EXECUTION_ID_ARG`]
    /// and nothing else but, optionally, where the call is
    /// ([`Self::with_call_outside_this_file`]). `None` for every other event.
    pub fn tool_result_call_id(&self) -> Option<&str> {
        let Self::ToolExecution { args, .. } = self else {
            return None;
        };
        let args = args.as_object()?;
        let located = match args.get(TOOL_CALL_LOCATION_ARG) {
            None => args.len() == 1,
            Some(location) => {
                location.as_str() == Some(CALL_OUTSIDE_THIS_FILE)
                    && args.get(TOOL_CALL_RECORD_ARG).is_some_and(serde_json::Value::is_string)
                    && args.len() == 3
            }
        };
        located.then(|| args.get(TOOL_EXECUTION_ID_ARG)?.as_str()).flatten()
    }

    /// The record that held the call of a [`Self::tool_result_without_call`]
    /// whose call is outside its file ([`Self::with_call_outside_this_file`]).
    /// `None` for every other event.
    pub fn tool_result_call_outside_this_file(&self) -> Option<&str> {
        self.tool_result_call_id()?;
        let Self::ToolExecution { args, .. } = self else {
            return None;
        };
        args.get(TOOL_CALL_RECORD_ARG)?.as_str()
    }

    /// Whether this is a [`Self::SessionInfo`] that names the session: a
    /// non-empty session ID or working directory. A `SessionInfo` that
    /// carries only metadata (a linked pull request, [`SESSION_INFO_PR_URL`])
    /// does not, so a writer that must record the session's identity still
    /// adds one of its own.
    pub fn names_session(&self) -> bool {
        matches!(self, Self::SessionInfo { session_id, cwd, .. }
            if !session_id.trim().is_empty() || !cwd.trim().is_empty())
    }

    /// The URL of the pull request a [`Self::SessionInfo`] links the session
    /// to ([`SESSION_INFO_PR_URL`]). `None` for every other event.
    pub fn linked_pull_request_url(&self) -> Option<&str> {
        let Self::SessionInfo { metadata, .. } = self else {
            return None;
        };
        metadata.get(SESSION_INFO_PR_URL)?.as_str().filter(|url| !url.trim().is_empty())
    }
}

/// Result of a tool execution.
///
/// Captures both the output content and whether the execution resulted
/// in an error condition, or, for a call whose result was never recorded,
/// that there is no result ([`ToolResult::is_no_result`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolResult {
    /// The content returned by the tool (output text or error message)
    pub content: String,
    /// Whether the tool execution resulted in an error
    pub is_error: bool,
    /// The reserved "no result" marker: the call was made and its result
    /// never arrived (the recording ended, or the turn was interrupted,
    /// before it). Such a call is dangling. It is neither a success nor a
    /// failure of the tool, so `content` is empty and means nothing; a
    /// consumer that does not know the marker sees an error, never a
    /// success. Each session writer handles it as the target agent's
    /// declared dangling-tool-call handling says
    /// (`specs/Fleet-Session-Archive.md` §5, "Read";
    /// `specs/Agent-Session-Supervision.md` §7.3).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_result: bool,
}

impl ToolResult {
    /// The reserved "no result" marker of a dangling call: no content,
    /// flagged as an error so that it never reads as a success.
    pub fn no_result() -> Self {
        Self {
            content: String::new(),
            is_error: true,
            no_result: true,
        }
    }

    /// Whether this is the "no result" marker of a dangling call.
    pub fn is_no_result(&self) -> bool {
        self.no_result
    }

    /// Create a successful tool result.
    ///
    /// # Arguments
    ///
    /// * `content` - The output content from the tool
    pub fn success(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            no_result: false,
        }
    }

    /// Create an error tool result.
    ///
    /// # Arguments
    ///
    /// * `error` - The error message
    pub fn error(error: impl Into<String>) -> Self {
        Self {
            content: error.into(),
            is_error: true,
            no_result: false,
        }
    }
}

/// Type of file modification observed.
///
/// Distinguishes between different kinds of file system changes
/// for accurate event logging and replay.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FileModificationType {
    /// A new file was created
    Created,
    /// An existing file's content was modified
    Modified,
    /// A file was deleted
    Deleted,
    /// A file was renamed (includes the original path)
    Renamed {
        /// The original path before renaming
        from: PathBuf,
    },
}

/// Enumeration of supported agent types.
///
/// Different agents may use different tool naming conventions, argument
/// formats, or protocol variations. The agent type is used for:
///
/// - Format-specific event interpretation
/// - Protocol adaptation
/// - Tool name mapping between agent formats and canonical names
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AgentType {
    /// Anthropic's Claude Code agent (claude-code CLI)
    ClaudeCode,
    /// OpenAI's Codex agent
    Codex,
    /// Block's Goose agent
    Goose,
    /// OpenCode agent
    OpenCode,
    /// xAI Grok Build CLI agent
    Grok,
    /// Meta Muse Code CLI agent (`muse`)
    Muse,
    /// Z.ai ZCode CLI agent (`zcode`)
    Zcode,
    /// MiniMax Code CLI agent (`mcode`)
    MinimaxCode,
    /// Google's Gemini CLI agent
    Gemini,
    /// Alibaba's Qwen Code agent (a Gemini CLI fork)
    Qwen,
    /// GitHub Copilot CLI agent
    Copilot,
    /// Google AntiGravity CLI agent
    AntiGravity,
    /// Anysphere's Cursor: the Cursor CLI (`cursor-agent`) and the Cursor IDE's
    /// agent conversations (read-only native session format)
    Cursor,
    /// GitHub Copilot Chat in VS Code (and VS Code Insiders): the chat
    /// sessions VS Code persists under `User/workspaceStorage/*/chatSessions`
    /// (read-only native session format). Distinct from [`AgentType::Copilot`],
    /// the Copilot CLI and its `session-state` event logs.
    CopilotChat,
    /// Codeium's Windsurf IDE: its Cascade conversations,
    /// `~/.codeium/windsurf/cascade/<id>.pb` (read-only native session format)
    Windsurf,
    /// Zed's agent panel: its threads in `threads/threads.db` (and the
    /// legacy LMDB store before it) and its text threads (read-only native
    /// session format)
    Zed,
    /// Mock agent for testing purposes
    MockAgent,
    /// Unknown or custom agent type
    Unknown(String),
}

impl AgentType {
    /// Get a human-readable name for the agent type.
    pub fn display_name(&self) -> &str {
        match self {
            AgentType::ClaudeCode => "Claude Code",
            AgentType::Codex => "Codex",
            AgentType::Goose => "Goose",
            AgentType::OpenCode => "OpenCode",
            AgentType::Grok => "Grok Build",
            AgentType::Muse => "Muse Code",
            AgentType::Zcode => "ZCode (Z.ai)",
            AgentType::MinimaxCode => "MiniMax Code",
            AgentType::Gemini => "Gemini",
            AgentType::Qwen => "Qwen",
            AgentType::Copilot => "GitHub Copilot",
            AgentType::AntiGravity => "AntiGravity",
            AgentType::Cursor => "Cursor",
            AgentType::CopilotChat => "GitHub Copilot Chat",
            AgentType::Windsurf => "Windsurf",
            AgentType::Zed => "Zed",
            AgentType::MockAgent => "Mock Agent",
            AgentType::Unknown(name) => name,
        }
    }

    /// Check if this is a known agent type (not Unknown).
    pub fn is_known(&self) -> bool {
        !matches!(self, AgentType::Unknown(_))
    }

    /// The agent type whose native session format `software` writes, or
    /// `None` for software with no native session format of its own here
    /// (the AntiGravity GUI, ACP, and the cloud variants).
    ///
    /// The one conversion from [`AgentSoftware`]: a surface that handles only
    /// some agents (those with a session writer, a watcher, a capability row)
    /// filters this answer by its own predicate instead of keeping a map of
    /// its own, so no two surfaces can map one software differently.
    pub fn from_software(software: AgentSoftware) -> Option<Self> {
        Some(match software {
            AgentSoftware::Claude => AgentType::ClaudeCode,
            AgentSoftware::Codex => AgentType::Codex,
            AgentSoftware::Goose => AgentType::Goose,
            AgentSoftware::Opencode => AgentType::OpenCode,
            AgentSoftware::Grok => AgentType::Grok,
            AgentSoftware::Muse => AgentType::Muse,
            AgentSoftware::Zcode => AgentType::Zcode,
            AgentSoftware::MinimaxCode => AgentType::MinimaxCode,
            AgentSoftware::Gemini => AgentType::Gemini,
            AgentSoftware::Qwen => AgentType::Qwen,
            AgentSoftware::Copilot => AgentType::Copilot,
            AgentSoftware::AntiGravity => AgentType::AntiGravity,
            // `cursor-agent` and the Cursor IDE keep one conversation store
            // (`AgentType::Cursor`).
            AgentSoftware::CursorCli | AgentSoftware::Cursor => AgentType::Cursor,
            AgentSoftware::Amp
            | AgentSoftware::Antigravity
            | AgentSoftware::Acp
            | AgentSoftware::CloudCodex
            | AgentSoftware::CloudCopilot
            | AgentSoftware::CloudCursor => return None,
        })
    }

    /// [`Self::from_software`], or [`AgentType::Unknown`] named by the
    /// software's CLI spelling when it has no agent type.
    pub fn for_software(software: AgentSoftware) -> Self {
        Self::from_software(software)
            .unwrap_or_else(|| AgentType::Unknown(software.cli_arg().to_string()))
    }

    /// The canonical [`AgentSoftware`] a native-session agent type belongs to,
    /// for looking it up in the recovery capability registry. `None` for the
    /// IDE chat stores, the mock agent and unknown agents, which have no
    /// registry entry. The Cursor store maps to the CLI, the only Cursor
    /// integration with a native resume.
    pub fn software(&self) -> Option<AgentSoftware> {
        Some(match self {
            AgentType::ClaudeCode => AgentSoftware::Claude,
            AgentType::Codex => AgentSoftware::Codex,
            AgentType::Goose => AgentSoftware::Goose,
            AgentType::OpenCode => AgentSoftware::Opencode,
            AgentType::Grok => AgentSoftware::Grok,
            AgentType::Muse => AgentSoftware::Muse,
            AgentType::Zcode => AgentSoftware::Zcode,
            AgentType::MinimaxCode => AgentSoftware::MinimaxCode,
            AgentType::Gemini => AgentSoftware::Gemini,
            AgentType::Qwen => AgentSoftware::Qwen,
            AgentType::Copilot => AgentSoftware::Copilot,
            AgentType::AntiGravity => AgentSoftware::AntiGravity,
            AgentType::Cursor => AgentSoftware::CursorCli,
            AgentType::CopilotChat
            | AgentType::Windsurf
            | AgentType::Zed
            | AgentType::MockAgent
            | AgentType::Unknown(_) => return None,
        })
    }
}

impl Default for AgentType {
    fn default() -> Self {
        AgentType::Unknown("default".to_string())
    }
}

/// Session metadata for context and reconstruction.
///
/// Contains information about the session environment that is needed
/// for event interpretation, replay, and correlation with external systems.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionMetadata {
    /// Unique session identifier
    pub session_id: String,
    /// When the session started
    pub started_at: DateTime<Utc>,
    /// Current working directory at session start
    pub cwd: PathBuf,
    /// Version of the agent software (if known)
    pub agent_version: Option<String>,
    /// Git branch active at session start (if in a git repo)
    pub git_branch: Option<String>,
    /// LLM model being used (e.g., "claude-3-opus-20240229")
    pub model: Option<String>,
    /// LLM provider (e.g., "anthropic", "openai")
    pub provider: Option<String>,
}

impl SessionMetadata {
    /// Create new session metadata with required fields.
    ///
    /// # Arguments
    ///
    /// * `session_id` - Unique identifier for the session
    /// * `cwd` - Current working directory
    pub fn new(session_id: String, cwd: PathBuf) -> Self {
        Self {
            session_id,
            started_at: Utc::now(),
            cwd,
            agent_version: None,
            git_branch: None,
            model: None,
            provider: None,
        }
    }

    /// Builder method to set the agent version.
    pub fn with_agent_version(mut self, version: impl Into<String>) -> Self {
        self.agent_version = Some(version.into());
        self
    }

    /// Builder method to set the git branch.
    pub fn with_git_branch(mut self, branch: impl Into<String>) -> Self {
        self.git_branch = Some(branch.into());
        self
    }

    /// Builder method to set the model.
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Builder method to set the provider.
    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = Some(provider.into());
        self
    }
}

#[cfg(test)]
mod tests {
    /// `events_started_through` keeps the prefix of events that started at
    /// or before the cut, including one that started exactly at it, and
    /// stops at the first event after it even when a later one predates it.
    #[test]
    fn events_started_through_keeps_the_prefix_up_to_the_cut() {
        use super::*;
        let base = Utc::now();
        let at = |seconds: i64| base + chrono::Duration::seconds(seconds);
        let mut timeline = ObservedEventTimeline::new(
            AgentType::ClaudeCode,
            SessionMetadata::new("s".to_string(), PathBuf::from("/w")),
        );
        let message = |id: &str, started: DateTime<Utc>| {
            ObservedEvent::with_timestamps(
                id.to_string(),
                ObservedEventKind::UserMessage {
                    content: id.to_string(),
                },
                started,
                None,
                0,
            )
        };
        assert_eq!(timeline.events_started_through(at(0)), 0, "empty timeline");
        timeline.push_event(message("a", at(10)));
        timeline.push_event(message("b", at(20)));
        timeline.push_event(message("c", at(30)));
        // Out of order: predates the cut below but follows an event after it.
        timeline.push_event(message("d", at(15)));

        assert_eq!(
            timeline.events_started_through(at(5)),
            0,
            "before every event"
        );
        assert_eq!(
            timeline.events_started_through(at(20)),
            2,
            "inclusive at the cut"
        );
        assert_eq!(
            timeline.events_started_through(at(25)),
            2,
            "stops at the first later event"
        );
        assert_eq!(
            timeline.events_started_through(at(99)),
            4,
            "after every event"
        );
    }

    use super::*;

    /// A result kept without its call carries the call's ID where a reader
    /// finds it, and no other `ToolExecution` is mistaken for one.
    #[test]
    #[serial_test::parallel(env)]
    fn tool_result_without_call_names_its_call() {
        let kind = ObservedEventKind::tool_result_without_call(
            UNNAMED_TOOL,
            "toolu_call",
            ToolResult::error("denied"),
        );
        assert_eq!(kind.tool_result_call_id(), Some("toolu_call"));
        let ObservedEventKind::ToolExecution {
            tool_name, result, ..
        } = &kind
        else {
            panic!("expected a ToolExecution, got {kind:?}");
        };
        assert_eq!(tool_name, UNNAMED_TOOL);
        assert_eq!(result, &ToolResult::error("denied"));

        let call_with_args = ObservedEventKind::ToolExecution {
            tool_name: "Read".into(),
            args: serde_json::json!({ TOOL_EXECUTION_ID_ARG: "x", "path": "a" }),
            result: ToolResult::success(""),
            duration_ms: 0,
        };
        assert_eq!(call_with_args.tool_result_call_id(), None);
        let message = ObservedEventKind::UserMessage {
            content: "hi".into(),
        };
        assert_eq!(message.tool_result_call_id(), None);
    }

    /// FSA2m: a result whose call is outside its file says so, names the
    /// record that held the call, and still names its call. A plain result
    /// without its call says nothing of where the call is, and a call whose
    /// own arguments happen to use the same keys is not mistaken for one.
    #[test]
    #[serial_test::parallel(env)]
    fn a_result_whose_call_is_outside_its_file_says_where_it_is() {
        let kind = ObservedEventKind::tool_result_without_call(
            UNNAMED_TOOL,
            "toolu_call",
            ToolResult::error("interrupted"),
        )
        .with_call_outside_this_file("record-of-the-call");
        assert_eq!(kind.tool_result_call_id(), Some("toolu_call"));
        assert_eq!(
            kind.tool_result_call_outside_this_file(),
            Some("record-of-the-call")
        );
        let ObservedEventKind::ToolExecution { args, .. } = &kind else {
            panic!("expected a ToolExecution, got {kind:?}");
        };
        assert_eq!(
            args,
            &serde_json::json!({
                TOOL_EXECUTION_ID_ARG: "toolu_call",
                TOOL_CALL_LOCATION_ARG: CALL_OUTSIDE_THIS_FILE,
                TOOL_CALL_RECORD_ARG: "record-of-the-call",
            })
        );

        let plain = ObservedEventKind::tool_result_without_call(
            UNNAMED_TOOL,
            "toolu_call",
            ToolResult::success("ok"),
        );
        assert_eq!(plain.tool_result_call_outside_this_file(), None);
        let message = ObservedEventKind::UserMessage {
            content: "hi".into(),
        };
        assert!(
            matches!(
                message.with_call_outside_this_file("r"),
                ObservedEventKind::UserMessage { content } if content == "hi"
            ),
            "only a result without its call takes a location"
        );
        let call = ObservedEventKind::ToolExecution {
            tool_name: "Read".into(),
            args: serde_json::json!({ "file_path": "/work/demo.rs" }),
            result: ToolResult::success("fn main() {}"),
            duration_ms: 3,
        };
        let unchanged = serde_json::to_value(&call).expect("serialize the call");
        assert_eq!(
            serde_json::to_value(call.with_call_outside_this_file("r"))
                .expect("serialize the call"),
            unchanged,
            "a call with its own arguments takes no location"
        );
        let lookalike = ObservedEventKind::ToolExecution {
            tool_name: "Read".into(),
            args: serde_json::json!({ TOOL_EXECUTION_ID_ARG: "x",
                TOOL_CALL_LOCATION_ARG: "somewhere", TOOL_CALL_RECORD_ARG: "r" }),
            result: ToolResult::success(""),
            duration_ms: 0,
        };
        assert_eq!(lookalike.tool_result_call_id(), None);
        assert_eq!(lookalike.tool_result_call_outside_this_file(), None);
    }

    /// Test creating a timeline and adding events.
    #[test]
    #[serial_test::parallel(env)]
    fn test_observed_event_timeline_construction() {
        // Create session metadata
        let metadata = SessionMetadata::new(
            "test-session-001".to_string(),
            PathBuf::from("/home/user/project"),
        )
        .with_agent_version("1.0.0")
        .with_git_branch("main")
        .with_model("claude-3-opus-20240229")
        .with_provider("anthropic");

        // Create timeline
        let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

        // Verify initial state
        assert!(timeline.is_empty());
        assert_eq!(timeline.len(), 0);
        assert_eq!(timeline.agent_type, AgentType::ClaudeCode);
        assert_eq!(timeline.session.session_id, "test-session-001");
        assert_eq!(timeline.session.agent_version, Some("1.0.0".to_string()));
        assert_eq!(timeline.session.git_branch, Some("main".to_string()));
        assert_eq!(
            timeline.session.model,
            Some("claude-3-opus-20240229".to_string())
        );
        assert_eq!(timeline.session.provider, Some("anthropic".to_string()));

        // Add first event - tool execution
        let event1 = ObservedEvent::new(
            "event-001".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "read_file".to_string(),
                args: serde_json::json!({"path": "src/main.rs"}),
                result: ToolResult::success("fn main() { println!(\"Hello\"); }"),
                duration_ms: 15,
            },
            0,
        );
        timeline.push_event(event1);

        assert!(!timeline.is_empty());
        assert_eq!(timeline.len(), 1);

        // Add second event - file modification
        let event2 = ObservedEvent::new(
            "event-002".to_string(),
            ObservedEventKind::FileModification {
                path: PathBuf::from("src/lib.rs"),
                modification_type: FileModificationType::Modified,
                bytes_changed: 256,
            },
            1024,
        );
        timeline.push_event(event2);

        assert_eq!(timeline.len(), 2);

        // Add third event - terminal command
        let event3 = ObservedEvent::new(
            "event-003".to_string(),
            ObservedEventKind::TerminalCommand {
                command: "cargo".to_string(),
                args: vec!["test".to_string()],
                exit_code: Some(0),
                stdout_bytes: 2048,
                stderr_bytes: 0,
            },
            2048,
        );
        timeline.push_event(event3);

        assert_eq!(timeline.len(), 3);

        // Verify event retrieval
        let retrieved = timeline.get_event(0);
        assert!(retrieved.is_some());
        assert_eq!(retrieved.unwrap().id, "event-001");

        let retrieved = timeline.get_event(2);
        assert!(retrieved.is_some());
        assert_eq!(retrieved.unwrap().id, "event-003");

        // Out of bounds returns None
        assert!(timeline.get_event(10).is_none());

        // Test iteration
        let ids: Vec<&str> = timeline.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["event-001", "event-002", "event-003"]);

        // Test find_by_tool_name
        let read_file_events: Vec<_> = timeline.find_by_tool_name("read_file").collect();
        assert_eq!(read_file_events.len(), 1);
        assert_eq!(read_file_events[0].id, "event-001");

        let bash_events: Vec<_> = timeline.find_by_tool_name("bash").collect();
        assert!(bash_events.is_empty());
    }

    /// Test that all ObservedEventKind variants serialize and deserialize correctly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_observed_event_kinds_serialization() {
        // Test ToolExecution
        let tool_exec = ObservedEventKind::ToolExecution {
            tool_name: "bash".to_string(),
            args: serde_json::json!({"command": "ls -la", "timeout": 30}),
            result: ToolResult::success("file1.txt\nfile2.txt"),
            duration_ms: 150,
        };
        let json = serde_json::to_string(&tool_exec).expect("Failed to serialize ToolExecution");
        let deserialized: ObservedEventKind =
            serde_json::from_str(&json).expect("Failed to deserialize ToolExecution");
        if let ObservedEventKind::ToolExecution {
            tool_name,
            args,
            result,
            duration_ms,
        } = deserialized
        {
            assert_eq!(tool_name, "bash");
            assert_eq!(args["command"], "ls -la");
            assert_eq!(args["timeout"], 30);
            assert_eq!(result.content, "file1.txt\nfile2.txt");
            assert!(!result.is_error);
            assert_eq!(duration_ms, 150);
        } else {
            panic!("Expected ToolExecution variant");
        }

        // Test FileModification - Created
        let file_created = ObservedEventKind::FileModification {
            path: PathBuf::from("/tmp/new_file.txt"),
            modification_type: FileModificationType::Created,
            bytes_changed: 100,
        };
        let json =
            serde_json::to_string(&file_created).expect("Failed to serialize FileModification");
        let deserialized: ObservedEventKind =
            serde_json::from_str(&json).expect("Failed to deserialize FileModification");
        if let ObservedEventKind::FileModification {
            path,
            modification_type,
            bytes_changed,
        } = deserialized
        {
            assert_eq!(path, PathBuf::from("/tmp/new_file.txt"));
            assert_eq!(modification_type, FileModificationType::Created);
            assert_eq!(bytes_changed, 100);
        } else {
            panic!("Expected FileModification variant");
        }

        // Test FileModification - Renamed
        let file_renamed = ObservedEventKind::FileModification {
            path: PathBuf::from("/tmp/new_name.txt"),
            modification_type: FileModificationType::Renamed {
                from: PathBuf::from("/tmp/old_name.txt"),
            },
            bytes_changed: 0,
        };
        let json =
            serde_json::to_string(&file_renamed).expect("Failed to serialize FileModification");
        let deserialized: ObservedEventKind =
            serde_json::from_str(&json).expect("Failed to deserialize FileModification");
        if let ObservedEventKind::FileModification {
            modification_type, ..
        } = deserialized
        {
            if let FileModificationType::Renamed { from } = modification_type {
                assert_eq!(from, PathBuf::from("/tmp/old_name.txt"));
            } else {
                panic!("Expected Renamed variant");
            }
        } else {
            panic!("Expected FileModification variant");
        }

        // Test TerminalCommand
        let terminal_cmd = ObservedEventKind::TerminalCommand {
            command: "git".to_string(),
            args: vec!["status".to_string(), "--short".to_string()],
            exit_code: Some(0),
            stdout_bytes: 256,
            stderr_bytes: 0,
        };
        let json =
            serde_json::to_string(&terminal_cmd).expect("Failed to serialize TerminalCommand");
        let deserialized: ObservedEventKind =
            serde_json::from_str(&json).expect("Failed to deserialize TerminalCommand");
        if let ObservedEventKind::TerminalCommand {
            command,
            args,
            exit_code,
            stdout_bytes,
            stderr_bytes,
        } = deserialized
        {
            assert_eq!(command, "git");
            assert_eq!(args, vec!["status", "--short"]);
            assert_eq!(exit_code, Some(0));
            assert_eq!(stdout_bytes, 256);
            assert_eq!(stderr_bytes, 0);
        } else {
            panic!("Expected TerminalCommand variant");
        }

        // Test TerminalCommand with signal termination (no exit code)
        let terminal_killed = ObservedEventKind::TerminalCommand {
            command: "sleep".to_string(),
            args: vec!["3600".to_string()],
            exit_code: None,
            stdout_bytes: 0,
            stderr_bytes: 0,
        };
        let json =
            serde_json::to_string(&terminal_killed).expect("Failed to serialize TerminalCommand");
        let deserialized: ObservedEventKind =
            serde_json::from_str(&json).expect("Failed to deserialize TerminalCommand");
        if let ObservedEventKind::TerminalCommand { exit_code, .. } = deserialized {
            assert_eq!(exit_code, None);
        } else {
            panic!("Expected TerminalCommand variant");
        }

        // Test AgentMessage - regular
        let agent_msg = ObservedEventKind::AgentMessage {
            content: "I'll help you with that task.".to_string(),
            is_thinking: false,
        };
        let json = serde_json::to_string(&agent_msg).expect("Failed to serialize AgentMessage");
        let deserialized: ObservedEventKind =
            serde_json::from_str(&json).expect("Failed to deserialize AgentMessage");
        if let ObservedEventKind::AgentMessage {
            content,
            is_thinking,
        } = deserialized
        {
            assert_eq!(content, "I'll help you with that task.");
            assert!(!is_thinking);
        } else {
            panic!("Expected AgentMessage variant");
        }

        // Test AgentMessage - thinking
        let thinking_msg = ObservedEventKind::AgentMessage {
            content: "Let me analyze this problem step by step...".to_string(),
            is_thinking: true,
        };
        let json = serde_json::to_string(&thinking_msg).expect("Failed to serialize AgentMessage");
        let deserialized: ObservedEventKind =
            serde_json::from_str(&json).expect("Failed to deserialize AgentMessage");
        if let ObservedEventKind::AgentMessage { is_thinking, .. } = deserialized {
            assert!(is_thinking);
        } else {
            panic!("Expected AgentMessage variant");
        }
    }

    /// Test serialization of new ObservedEventKind variants (UserMessage, SessionInfo,
    /// SubAgentStart, SubAgentEnd).
    #[test]
    #[serial_test::parallel(env)]
    fn test_new_event_kinds_serialization() {
        // Test UserMessage
        let user_msg = ObservedEventKind::UserMessage {
            content: "Please fix the bug in main.rs".to_string(),
        };
        let json = serde_json::to_string(&user_msg).expect("Failed to serialize UserMessage");
        assert!(json.contains("\"type\":\"user_message\""));
        let deserialized: ObservedEventKind =
            serde_json::from_str(&json).expect("Failed to deserialize UserMessage");
        if let ObservedEventKind::UserMessage { content } = deserialized {
            assert_eq!(content, "Please fix the bug in main.rs");
        } else {
            panic!("Expected UserMessage variant");
        }

        // Test SessionInfo
        let session_info = ObservedEventKind::SessionInfo {
            session_id: "ses-abc123".to_string(),
            cwd: "/home/user/project".to_string(),
            metadata: serde_json::json!({
                "version": "1.2.0",
                "model": "claude-sonnet-4-20250514",
                "git_branch": "main"
            }),
        };
        let json = serde_json::to_string(&session_info).expect("Failed to serialize SessionInfo");
        assert!(json.contains("\"type\":\"session_info\""));
        let deserialized: ObservedEventKind =
            serde_json::from_str(&json).expect("Failed to deserialize SessionInfo");
        if let ObservedEventKind::SessionInfo {
            session_id,
            cwd,
            metadata,
        } = deserialized
        {
            assert_eq!(session_id, "ses-abc123");
            assert_eq!(cwd, "/home/user/project");
            assert_eq!(metadata["version"], "1.2.0");
        } else {
            panic!("Expected SessionInfo variant");
        }

        // Test SubAgentStart
        let sub_start = ObservedEventKind::SubAgentStart {
            sub_agent_id: "sub-001".to_string(),
            description: "Fix linting errors in src/".to_string(),
            trigger_tool_use_id: Some("toolu_abc".to_string()),
        };
        let json = serde_json::to_string(&sub_start).expect("Failed to serialize SubAgentStart");
        assert!(json.contains("\"type\":\"sub_agent_start\""));
        let deserialized: ObservedEventKind =
            serde_json::from_str(&json).expect("Failed to deserialize SubAgentStart");
        if let ObservedEventKind::SubAgentStart {
            sub_agent_id,
            description,
            trigger_tool_use_id,
        } = deserialized
        {
            assert_eq!(sub_agent_id, "sub-001");
            assert_eq!(description, "Fix linting errors in src/");
            assert_eq!(trigger_tool_use_id, Some("toolu_abc".to_string()));
        } else {
            panic!("Expected SubAgentStart variant");
        }

        // Test SubAgentStart without trigger
        let sub_start_no_trigger = ObservedEventKind::SubAgentStart {
            sub_agent_id: "sub-002".to_string(),
            description: "Review changes".to_string(),
            trigger_tool_use_id: None,
        };
        let json = serde_json::to_string(&sub_start_no_trigger)
            .expect("Failed to serialize SubAgentStart without trigger");
        let deserialized: ObservedEventKind =
            serde_json::from_str(&json).expect("Failed to deserialize SubAgentStart");
        if let ObservedEventKind::SubAgentStart {
            trigger_tool_use_id,
            ..
        } = deserialized
        {
            assert_eq!(trigger_tool_use_id, None);
        } else {
            panic!("Expected SubAgentStart variant");
        }

        // Test SubAgentEnd
        let sub_end = ObservedEventKind::SubAgentEnd {
            sub_agent_id: "sub-001".to_string(),
            result: "Fixed 3 linting errors in 2 files".to_string(),
        };
        let json = serde_json::to_string(&sub_end).expect("Failed to serialize SubAgentEnd");
        assert!(json.contains("\"type\":\"sub_agent_end\""));
        let deserialized: ObservedEventKind =
            serde_json::from_str(&json).expect("Failed to deserialize SubAgentEnd");
        if let ObservedEventKind::SubAgentEnd {
            sub_agent_id,
            result,
        } = deserialized
        {
            assert_eq!(sub_agent_id, "sub-001");
            assert_eq!(result, "Fixed 3 linting errors in 2 files");
        } else {
            panic!("Expected SubAgentEnd variant");
        }
    }

    /// Test LlmRequest serialization roundtrip.
    #[test]
    #[serial_test::parallel(env)]
    fn test_llm_request_serialization() {
        let llm_request = ObservedEventKind::LlmRequest {
            model: "claude-sonnet-4-20250514".to_string(),
            message_count: 5,
            response_summary: "I'll analyze the code and...".to_string(),
            has_tool_calls: false,
            usage: Some(Box::new(TokenUsage::from_counts(
                TokenUsageSource::ProxyResponse,
                1500,
                350,
            ))),
            serving_credential_account: Some("primary".to_string()),
        };
        let json = serde_json::to_string(&llm_request).expect("Failed to serialize LlmRequest");
        assert!(json.contains("\"type\":\"llm_request\""));
        let deserialized: ObservedEventKind =
            serde_json::from_str(&json).expect("Failed to deserialize LlmRequest");
        if let ObservedEventKind::LlmRequest {
            model,
            message_count,
            response_summary,
            has_tool_calls,
            usage,
            serving_credential_account,
        } = deserialized
        {
            assert_eq!(model, "claude-sonnet-4-20250514");
            assert_eq!(message_count, 5);
            assert_eq!(response_summary, "I'll analyze the code and...");
            assert!(!has_tool_calls);
            assert_eq!(usage.and_then(|usage| usage.total_tokens), Some(1850));
            assert_eq!(serving_credential_account.as_deref(), Some("primary"));
        } else {
            panic!("Expected LlmRequest variant");
        }

        // Test with tool calls and no token counts
        let llm_request_tools = ObservedEventKind::LlmRequest {
            model: "gpt-4o".to_string(),
            message_count: 3,
            response_summary: "Let me read that file.".to_string(),
            has_tool_calls: true,
            usage: None,
            serving_credential_account: None,
        };
        let json2 = serde_json::to_string(&llm_request_tools)
            .expect("Failed to serialize LlmRequest with tools");
        let deserialized2: ObservedEventKind =
            serde_json::from_str(&json2).expect("Failed to deserialize LlmRequest");
        if let ObservedEventKind::LlmRequest { has_tool_calls, .. } = deserialized2 {
            assert!(has_tool_calls);
        } else {
            panic!("Expected LlmRequest variant");
        }
    }

    /// Test ObservedEvent cwd field.
    #[test]
    #[serial_test::parallel(env)]
    fn test_observed_event_cwd() {
        let event = ObservedEvent::new(
            "test-cwd".to_string(),
            ObservedEventKind::AgentMessage {
                content: "Hello".to_string(),
                is_thinking: false,
            },
            0,
        );
        assert!(event.cwd.is_none());

        let event_with_cwd = ObservedEvent::new(
            "test-cwd-2".to_string(),
            ObservedEventKind::UserMessage {
                content: "Fix the bug".to_string(),
            },
            0,
        )
        .with_cwd(PathBuf::from("/workspace/project"));
        assert_eq!(
            event_with_cwd.cwd,
            Some(PathBuf::from("/workspace/project"))
        );

        // Verify cwd is skipped in serialization when None
        let json = serde_json::to_string(&event).expect("Failed to serialize");
        assert!(!json.contains("\"cwd\""));

        // Verify cwd is included when Some
        let json_with_cwd = serde_json::to_string(&event_with_cwd).expect("Failed to serialize");
        assert!(json_with_cwd.contains("\"cwd\""));

        // Round-trip
        let deserialized: ObservedEvent =
            serde_json::from_str(&json_with_cwd).expect("Failed to deserialize");
        assert_eq!(deserialized.cwd, Some(PathBuf::from("/workspace/project")));
    }

    /// Test ToolResult helper methods.
    #[test]
    #[serial_test::parallel(env)]
    fn test_tool_result_helpers() {
        let success = ToolResult::success("Operation completed");
        assert_eq!(success.content, "Operation completed");
        assert!(!success.is_error);

        let error = ToolResult::error("File not found");
        assert_eq!(error.content, "File not found");
        assert!(error.is_error);
    }

    /// Test ObservedEvent methods.
    #[test]
    #[serial_test::parallel(env)]
    fn test_observed_event_methods() {
        let mut event = ObservedEvent::new(
            "test-event".to_string(),
            ObservedEventKind::AgentMessage {
                content: "Hello".to_string(),
                is_thinking: false,
            },
            100,
        );

        // Initial state
        assert!(event.completed_at.is_none());
        assert!(event.duration_ms().is_none());
        assert!(event.snapshot_id.is_none());
        assert!(event.matched_expected_index.is_none());

        // Mark completed
        event.mark_completed();
        assert!(event.completed_at.is_some());
        assert!(event.duration_ms().is_some());
        // Duration should be small (a few milliseconds at most)
        assert!(event.duration_ms().unwrap() >= 0);

        // Set snapshot ID
        event.set_snapshot_id(42);
        assert_eq!(event.snapshot_id, Some(42));

        // Set matched index
        event.set_matched_expected_index(5);
        assert_eq!(event.matched_expected_index, Some(5));
    }

    /// Test AgentType methods.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_type_methods() {
        assert_eq!(AgentType::ClaudeCode.display_name(), "Claude Code");
        assert_eq!(AgentType::Codex.display_name(), "Codex");
        assert_eq!(AgentType::Goose.display_name(), "Goose");
        assert_eq!(AgentType::OpenCode.display_name(), "OpenCode");
        assert_eq!(AgentType::Grok.display_name(), "Grok Build");
        assert_eq!(AgentType::Muse.display_name(), "Muse Code");
        assert_eq!(serde_json::to_string(&AgentType::Muse).unwrap(), "\"muse\"");
        assert_eq!(AgentType::Zcode.display_name(), "ZCode (Z.ai)");
        assert_eq!(
            serde_json::to_string(&AgentType::Zcode).unwrap(),
            "\"zcode\""
        );
        assert_eq!(AgentType::MinimaxCode.display_name(), "MiniMax Code");
        assert_eq!(
            serde_json::to_string(&AgentType::MinimaxCode).unwrap(),
            "\"minimax_code\""
        );
        assert_eq!(AgentType::MockAgent.display_name(), "Mock Agent");
        assert_eq!(
            AgentType::Unknown("custom-agent".to_string()).display_name(),
            "custom-agent"
        );

        assert!(AgentType::ClaudeCode.is_known());
        assert!(AgentType::Codex.is_known());
        assert!(!AgentType::Unknown("test".to_string()).is_known());

        // Test default
        let default_agent = AgentType::default();
        assert!(!default_agent.is_known());
    }

    /// Test AgentType serialization.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_type_serialization() {
        let agents = vec![
            AgentType::ClaudeCode,
            AgentType::Codex,
            AgentType::Goose,
            AgentType::OpenCode,
            AgentType::Grok,
            AgentType::Muse,
            AgentType::Zcode,
            AgentType::MinimaxCode,
            AgentType::MockAgent,
            AgentType::Unknown("custom".to_string()),
        ];

        for agent in agents {
            let json = serde_json::to_string(&agent).expect("Failed to serialize AgentType");
            let deserialized: AgentType =
                serde_json::from_str(&json).expect("Failed to deserialize AgentType");
            assert_eq!(agent, deserialized);
        }
    }

    /// Test FileModificationType serialization.
    #[test]
    #[serial_test::parallel(env)]
    fn test_file_modification_type_serialization() {
        let types = vec![
            FileModificationType::Created,
            FileModificationType::Modified,
            FileModificationType::Deleted,
            FileModificationType::Renamed {
                from: PathBuf::from("/old/path"),
            },
        ];

        for mod_type in types {
            let json =
                serde_json::to_string(&mod_type).expect("Failed to serialize FileModificationType");
            let deserialized: FileModificationType =
                serde_json::from_str(&json).expect("Failed to deserialize FileModificationType");
            assert_eq!(mod_type, deserialized);
        }
    }

    /// Test timeline matched/unmatched event filtering.
    #[test]
    #[serial_test::parallel(env)]
    fn test_timeline_event_filtering() {
        let metadata = SessionMetadata::new("test".to_string(), PathBuf::from("/tmp"));
        let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);

        // Add events, some matched, some not
        let mut event1 = ObservedEvent::new(
            "event-1".to_string(),
            ObservedEventKind::AgentMessage {
                content: "msg1".to_string(),
                is_thinking: false,
            },
            0,
        );
        event1.set_matched_expected_index(0);
        timeline.push_event(event1);

        let event2 = ObservedEvent::new(
            "event-2".to_string(),
            ObservedEventKind::AgentMessage {
                content: "msg2".to_string(),
                is_thinking: false,
            },
            100,
        );
        timeline.push_event(event2);

        let mut event3 = ObservedEvent::new(
            "event-3".to_string(),
            ObservedEventKind::AgentMessage {
                content: "msg3".to_string(),
                is_thinking: false,
            },
            200,
        );
        event3.set_matched_expected_index(2);
        timeline.push_event(event3);

        // Test matched events
        let matched: Vec<_> = timeline.matched_events().collect();
        assert_eq!(matched.len(), 2);
        assert_eq!(matched[0].id, "event-1");
        assert_eq!(matched[1].id, "event-3");

        // Test unmatched events
        let unmatched: Vec<_> = timeline.unmatched_events().collect();
        assert_eq!(unmatched.len(), 1);
        assert_eq!(unmatched[0].id, "event-2");
    }

    /// Test full ObservedEventTimeline serialization round-trip.
    #[test]
    #[serial_test::parallel(env)]
    fn test_full_timeline_serialization() {
        let metadata = SessionMetadata::new("session-123".to_string(), PathBuf::from("/workspace"))
            .with_agent_version("2.0.0")
            .with_model("gpt-4");

        let mut timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata);

        timeline.push_event(ObservedEvent::new(
            "evt-1".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "read_file".to_string(),
                args: serde_json::json!({"path": "test.txt"}),
                result: ToolResult::success("content"),
                duration_ms: 10,
            },
            0,
        ));

        timeline.push_event(ObservedEvent::new(
            "evt-2".to_string(),
            ObservedEventKind::FileModification {
                path: PathBuf::from("/workspace/output.txt"),
                modification_type: FileModificationType::Created,
                bytes_changed: 50,
            },
            100,
        ));

        // Serialize and deserialize
        let json = serde_json::to_string_pretty(&timeline).expect("Failed to serialize timeline");
        let deserialized: ObservedEventTimeline =
            serde_json::from_str(&json).expect("Failed to deserialize timeline");

        // Verify
        assert_eq!(deserialized.agent_type, AgentType::OpenCode);
        assert_eq!(deserialized.session.session_id, "session-123");
        assert_eq!(
            deserialized.session.agent_version,
            Some("2.0.0".to_string())
        );
        assert_eq!(deserialized.len(), 2);
        assert_eq!(deserialized.get_event(0).unwrap().id, "evt-1");
        assert_eq!(deserialized.get_event(1).unwrap().id, "evt-2");
    }
}
