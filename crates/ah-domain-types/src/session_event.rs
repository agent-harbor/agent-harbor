// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session activity and lifecycle events.
//!
//! This module defines [`SessionEvent`], the canonical in-process representation
//! of agent activity events (thoughts, tool calls, logs, state transitions, etc.)
//! produced during a task session, along with associated payload structures.
//!
//! These events are emitted by event sources implementing [`super::AgentActivitySource`]
//! and consumed by sinks implementing [`super::AgentActivitySink`].

use std::fmt;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::task::{LogLevel, TaskState, ToolStatus};

/// A single entry in an agent's plan/todo list
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlanEntry {
    /// Description of the task
    pub content: String,
    /// Priority level (1 = highest)
    pub priority: Option<u32>,
    /// Current status of the entry
    pub status: PlanEntryStatus,
}

/// Status of a plan entry
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlanEntryStatus {
    Pending,
    InProgress,
    Completed,
}

/// Delegation lifecycle kind
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegationKind {
    Started,
    Step,
    Completed,
}

impl fmt::Display for DelegationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DelegationKind::Started => write!(f, "started"),
            DelegationKind::Step => write!(f, "step"),
            DelegationKind::Completed => write!(f, "completed"),
        }
    }
}

impl DelegationKind {
    /// Parse from string, returning the kind or falling back to `Step` for unknown values.
    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "started" => DelegationKind::Started,
            "step" => DelegationKind::Step,
            "completed" => DelegationKind::Completed,
            _ => DelegationKind::Step,
        }
    }
}

/// Orchestration event kind
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Each variant maps to a specific action the manager harness can take
/// through Agent Harbor's REST API. The UI surfaces these distinctly.
#[serde(rename_all = "snake_case")]
pub enum OrchestrationKind {
    /// Created a new task via POST /api/v1/tasks
    TaskCreated,
    /// Created a new agent session via POST /api/v1/sessions
    SessionCreated,
    /// Sent a follow-up prompt to a session
    PromptSent,
    /// Cancelled a running session
    SessionCancelled,
    /// Created a filesystem snapshot
    SnapshotCreated,
    /// Created a branch from a snapshot (forked session)
    BranchCreated,
    /// Updated a milestone in a status/milestones file
    MilestoneUpdated,
    /// Requested a code review for a session's work
    ReviewRequested,
    /// Wrote to agent memory files
    MemoryUpdated,
    /// Queried the semantic index for specs
    SpecsSearched,
    /// The agent acknowledged or reported its selected model.
    ModelSelected,
}

impl fmt::Display for OrchestrationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OrchestrationKind::TaskCreated => write!(f, "task_created"),
            OrchestrationKind::SessionCreated => write!(f, "session_created"),
            OrchestrationKind::PromptSent => write!(f, "prompt_sent"),
            OrchestrationKind::SessionCancelled => write!(f, "session_cancelled"),
            OrchestrationKind::SnapshotCreated => write!(f, "snapshot_created"),
            OrchestrationKind::BranchCreated => write!(f, "branch_created"),
            OrchestrationKind::MilestoneUpdated => write!(f, "milestone_updated"),
            OrchestrationKind::ReviewRequested => write!(f, "review_requested"),
            OrchestrationKind::MemoryUpdated => write!(f, "memory_updated"),
            OrchestrationKind::SpecsSearched => write!(f, "specs_searched"),
            OrchestrationKind::ModelSelected => write!(f, "model_selected"),
        }
    }
}

impl OrchestrationKind {
    /// Parse from string, returning the kind or falling back to `TaskCreated` for unknown values.
    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "task_created" => OrchestrationKind::TaskCreated,
            "session_created" => OrchestrationKind::SessionCreated,
            "prompt_sent" => OrchestrationKind::PromptSent,
            "session_cancelled" => OrchestrationKind::SessionCancelled,
            "snapshot_created" => OrchestrationKind::SnapshotCreated,
            "branch_created" => OrchestrationKind::BranchCreated,
            "milestone_updated" => OrchestrationKind::MilestoneUpdated,
            "review_requested" => OrchestrationKind::ReviewRequested,
            "memory_updated" => OrchestrationKind::MemoryUpdated,
            "specs_searched" => OrchestrationKind::SpecsSearched,
            "model_selected" => OrchestrationKind::ModelSelected,
            _ => OrchestrationKind::TaskCreated,
        }
    }
}

/// Statistics about command output for tracking context budget and resource usage
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OutputStats {
    /// Total bytes written to stdout
    pub stdout_bytes: usize,
    /// Total bytes written to stderr
    pub stderr_bytes: usize,
    /// Total number of output lines
    pub total_lines: usize,
    /// Estimated token count for context budget tracking (optional)
    pub estimated_tokens: Option<usize>,
}

/// Status information for a single segment in a command pipeline
///
/// When executing commands with pipes (e.g., `cmd1 | cmd2`), each segment
/// has its own exit status and output statistics.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PipelineSegmentStatus {
    /// The command that was executed in this pipeline segment
    pub command: String,
    /// Exit code of this pipeline segment (None if killed by signal)
    pub exit_code: Option<u32>,
    /// Total bytes output by this segment
    pub output_bytes: usize,
}

/// Provenance for token usage figures attached to an LLM request event.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TokenUsageSource {
    /// No provenance is known. Used only for backward-compatible defaults.
    #[default]
    Unknown,
    /// Counts were reported by the model provider response or native agent session file.
    ProviderReported,
    /// Counts were decoded from a native third-party agent session file.
    SessionFile,
    /// Counts were extracted from a plaintext response captured by Agent Harbor's proxy/MITM path.
    ProxyResponse,
    /// Counts were estimated locally with a tokenizer rather than reported by the provider.
    TokenizerEstimate,
}

/// Phase of an LLM exchange for modality-specific token details.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TokenUsagePhase {
    Input,
    Cache,
    Output,
    ToolInput,
}

/// Modality-specific token detail as reported by providers such as Gemini.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModalityTokenUsage {
    pub phase: TokenUsagePhase,
    pub modality: String,
    pub tokens: u64,
}

/// Provider-token-usage superset captured for an LLM API exchange.
///
/// This is intentionally a superset of the usage fields currently exposed by
/// OpenAI, Anthropic, and Gemini/Vertex. Unknown future provider fields are
/// preserved in `raw_provider_usage_json` so AHR remains forward-compatible.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct TokenUsage {
    pub source: TokenUsageSource,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub input_cached_tokens: Option<u64>,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_creation_input_tokens: Option<u64>,
    pub cache_creation_ephemeral_5m_input_tokens: Option<u64>,
    pub cache_creation_ephemeral_1h_input_tokens: Option<u64>,
    /// OpenAI prompt-cache write tokens (`cache_write_tokens` in Chat
    /// `prompt_tokens_details` and Responses `input_tokens_details`). Unlike
    /// Anthropic's `cache_creation_input_tokens`, these are a SUBSET of
    /// `input_tokens`. See `specs/3rd-Party-Agents/Prompt-Caching.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    pub cached_content_tokens: Option<u64>,
    pub input_audio_tokens: Option<u64>,
    pub output_audio_tokens: Option<u64>,
    pub output_reasoning_tokens: Option<u64>,
    pub output_thoughts_tokens: Option<u64>,
    pub accepted_prediction_tokens: Option<u64>,
    pub rejected_prediction_tokens: Option<u64>,
    pub tool_use_prompt_tokens: Option<u64>,
    pub server_web_search_requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modality_details: Vec<ModalityTokenUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_provider_usage_json: Option<String>,
}

impl TokenUsage {
    /// Build a minimal usage record from the legacy input/output counters.
    pub fn from_counts(source: TokenUsageSource, input_tokens: u64, output_tokens: u64) -> Self {
        Self {
            source,
            input_tokens: Some(input_tokens),
            output_tokens: Some(output_tokens),
            total_tokens: Some(input_tokens.saturating_add(output_tokens)),
            ..Self::default()
        }
    }
}

/// The kind of a live blocking [`SessionEvent::AgentQuestion`], mirroring
/// `QuestionKind` in `crates/ah-scenario-format/src/model.rs` so the contract
/// timeline event and the scenario-format event agree on the taxonomy:
///
/// - `free_form` — a bare text prompt (no options);
/// - `single_choice` — pick exactly one of `options`;
/// - `multi_choice` — pick one or more of `options`;
/// - `confirmation` — a yes/no approval.
///
/// See `specs/Agent-Question-Automation.md` §"Synchronous Blocking
/// Questions vs. Async Feedback Requests".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(
    feature = "ssz",
    derive(ssz_derive::Encode, ssz_derive::Decode),
    ssz(enum_behaviour = "tag")
)]
#[serde(rename_all = "snake_case")]
pub enum SessionAgentQuestionKind {
    /// A bare free-form text prompt.
    FreeForm,
    /// Pick exactly one option.
    SingleChoice,
    /// Pick one or more options.
    MultiChoice,
    /// A yes/no approval.
    Confirmation,
}

/// A single selectable option carried by a [`SessionAgentQuestionEvent`] for a
/// choice-kind question, mirroring `QuestionOption` in
/// `crates/ah-scenario-format/src/model.rs` (same field names / camelCase serde)
/// so the contract event and the scenario-format event stay consistent.
///
/// This is the value-level shape the [`crate::SessionEvent::agent_question`]
/// constructor takes; it is JSON-encoded into
/// [`SessionAgentQuestionEvent::options_json`] for the SSZ wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionAgentQuestionOption {
    /// Optional stable id (used by Codex/ACP; else keyed by label).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Human-readable label (required).
    pub label: String,
    /// Optional longer description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional example/artifact preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// Optional recommendation hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<bool>,
    /// The ACP permission kind the option was offered as, set only on the
    /// options of a permission gate (an ACP `session/request_permission`).
    /// A question whose options carry it is a permission gate
    /// (`specs/Agent-Question-Automation.md` § "Answering a permission gate").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<PermissionOptionKind>,
}

/// The kind of an option a permission gate offers, as ACP's
/// [`PermissionOptionKind`](https://agentclientprotocol.com/protocol/tool-calls#permission-options)
/// names it. Answering a gate maps the answer onto these
/// (`specs/Agent-Question-Automation.md` § "Answering a permission gate").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum PermissionOptionKind {
    /// Allow the operation this once.
    AllowOnce,
    /// Allow it, and operations like it from now on.
    AllowAlways,
    /// Reject the operation this once.
    RejectOnce,
    /// Reject it, and operations like it from now on.
    RejectAlways,
}

impl PermissionOptionKind {
    /// Whether choosing the option lets the operation run.
    pub const fn allows(self) -> bool {
        matches!(self, Self::AllowOnce | Self::AllowAlways)
    }
}

impl SessionAgentQuestionOption {
    /// Whether `options` are a permission gate's: any of them carries a
    /// permission kind.
    pub fn is_permission_gate(options: &[SessionAgentQuestionOption]) -> bool {
        options.iter().any(|option| option.permission.is_some())
    }
}

/// One LLM request's usage record (`specs/LLM-Request-Capture.md` LRC-AREQ1),
/// the in-process form of the wire `SessionLlmUsageEvent`: what the session
/// viewer's usage ledger counts (the `N% ctx` figure, LRC-AREQ3). Text fields
/// are the wire's UTF-8 bytes, decoded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct LlmUsageRecord {
    /// The provider's request id, the de-duplication key; empty when unknown.
    pub request_id: String,
    /// `main`, `subagent`, `compaction` or `auxiliary`.
    pub role: String,
    /// The model the request named.
    pub model: String,
    /// The provider's usage; `None` when none was reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    /// Whether the usage is partly estimated (a cut stream).
    pub estimated: bool,
    /// `local-proxy`, `remote-proxy`, `transcript` or `gap`.
    pub source: String,
    /// The credentials account that served it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The response's usage-window headers, a JSON object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_headers_json: Option<String>,
    /// The Agent Harbor session that made the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The provider host that served it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_host: Option<String>,
    /// When it was sent and when it completed, Unix milliseconds (0 when
    /// unknown).
    pub started_at_ms: u64,
    /// See [`Self::started_at_ms`].
    pub completed_at_ms: u64,
    /// When the response's first usage event arrived, Unix milliseconds
    /// (0 when unknown): where the spending rate starts spreading the
    /// request's cost.
    #[serde(default)]
    pub first_usage_at_ms: u64,
    /// The context window the request ran with, in tokens, as the holder of
    /// the request decided (LRC-AREQ1, "The effective context window");
    /// `None` when it did not say (an older record, the transcript's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<u64>,
}

/// Session event types corresponding to SSE events and in-process activity
///
/// These events represent the activity of an agent session,
/// including status changes, tool usage, file operations, and command tracing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    /// Status change event (queued, provisioning, running, etc.)
    Status {
        status: TaskState,
        ts: DateTime<Utc>,
    },
    /// Log message from the task execution
    Log {
        level: LogLevel,
        message: String,
        tool_execution_id: Option<String>,
        ts: DateTime<Utc>,
    },
    /// Agent thought/reasoning event
    Thought {
        thought: String,
        reasoning: Option<String>,
        ts: DateTime<Utc>,
    },
    /// Tool usage started
    ToolUse {
        tool_name: String,
        tool_args: serde_json::Value,
        tool_execution_id: String,
        status: ToolStatus,
        ts: DateTime<Utc>,
    },
    /// Tool execution completed
    ToolResult {
        tool_name: String,
        tool_output: String,
        tool_execution_id: String,
        status: ToolStatus,
        ts: DateTime<Utc>,
    },
    /// File modification event
    FileEdit {
        file_path: String,
        lines_added: usize,
        lines_removed: usize,
        description: Option<String>,
        ts: DateTime<Utc>,
    },
    /// File read operation performed by agent
    FileRead {
        file_path: String,
        ts: DateTime<Utc>,
    },
    /// User input event
    UserInput {
        author: String,
        content: String,
        ts: DateTime<Utc>,
    },
    /// Agent plan update event with todo items
    Plan {
        entries: Vec<PlanEntry>,
        is_update: bool,
        ts: DateTime<Utc>,
    },
    /// LLM turn completion event with stop reason and token usage.
    ///
    /// Emitted when the LLM finishes responding to a prompt. The stop_reason
    /// indicates why the model stopped generating (e.g., "end_turn", "tool_use",
    /// "max_tokens"), and the token counts come from the LLM API response.
    TurnComplete {
        /// Why the LLM stopped generating
        stop_reason: String,
        /// Input tokens consumed for this turn
        input_tokens: u64,
        /// Output tokens generated for this turn
        output_tokens: u64,
        ts: DateTime<Utc>,
    },
    /// A command or pipeline was started in the sandbox
    ///
    /// This is an abstract event emitted when the ACP client executes a command
    /// via terminal/create. The underlying ACP protocol details are handled
    /// internally - consumers see only the high-level command execution.
    SandboxCommandStarted {
        /// Unique execution ID for correlating output and completion events
        execution_id: String,
        /// The command being executed (for display purposes)
        command: String,
        /// Working directory where the command is executed
        cwd: Option<PathBuf>,
        /// Session socket path for followers to connect in access point mode
        /// Only populated when the consumer needs to provide follower access
        session_socket_path: Option<PathBuf>,
        /// Shell process ID for correlating child process events from command-trace shim.
        /// When available, this enables linking `CommandStart` events (which include
        /// `parent_pid`) back to the shell execution that spawned them.
        shell_pid: Option<u32>,
        ts: DateTime<Utc>,
    },
    /// A sandbox command completed execution
    ///
    /// This event is emitted when a command started via SandboxCommandStarted
    /// has finished executing. The execution_id correlates with the start event.
    SandboxCommandCompleted {
        /// Execution ID matching the SandboxCommandStarted event
        execution_id: String,
        /// Exit code (None if killed by signal)
        exit_code: Option<u32>,
        /// Signal number if the command was killed by a signal
        signal: Option<i32>,
        /// Final output statistics
        stats: OutputStats,
        /// Per-pipeline-segment status for commands with pipes (e.g., `cmd1 | cmd2`)
        pipeline_status: Option<Vec<PipelineSegmentStatus>>,
        ts: DateTime<Utc>,
    },
    /// Event from a sub-agent session, wrapping a regular SessionEvent.
    /// This enables recursive event nesting — a sub-agent of a sub-agent works naturally.
    SubAgent {
        sub_agent_id: String,
        parent_session_id: String,
        /// The actual event from the sub-agent
        event: Box<SessionEvent>,
        ts: DateTime<Utc>,
    },
    /// Delegation lifecycle event
    Delegation {
        kind: DelegationKind,
        description: Option<String>,
        active_sub_agents: u32,
        total_sub_agents: u32,
        payload: Option<serde_json::Value>,
        ts: DateTime<Utc>,
    },
    /// Manager orchestration event
    Orchestration {
        kind: OrchestrationKind,
        target_session_id: Option<String>,
        description: Option<String>,
        payload: Option<serde_json::Value>,
        ts: DateTime<Utc>,
    },
    /// Raw ACP message for passthrough in access point mode
    ///
    /// Preserves original JSON for zero-loss forwarding to downstream clients.
    /// Note: terminal/create messages are NOT passed through - they are
    /// intercepted and handled locally via SandboxCommandStarted events.
    RawAcpMessage {
        /// Original JSON-RPC message as received from the agent
        raw_json: String,
        /// Parsed method name for routing decisions (e.g., "session/update")
        method: Option<String>,
        /// Extracted session ID if present in the message
        session_id: Option<String>,
        ts: DateTime<Utc>,
    },
    /// Fine-grained command start event from the command trace shim
    ///
    /// This event is emitted when the command trace shim intercepts a process
    /// execution (via LD_PRELOAD). It provides detailed process information
    /// including the exact executable, arguments, and environment.
    ///
    /// Unlike `SandboxCommandStarted` which is emitted at the ACP terminal/create
    /// level, this event captures each individual process in a pipeline.
    CommandStart {
        /// Unique execution ID for correlating output and completion events
        execution_id: String,
        /// Executable path being run
        executable: String,
        /// Command line arguments (argv)
        args: Vec<String>,
        /// Process ID of the command
        pid: u32,
        /// Parent process ID
        parent_pid: Option<u32>,
        /// Working directory
        cwd: Option<String>,
        ts: DateTime<Utc>,
    },
    /// Command output chunk from the trace shim
    ///
    /// This event carries raw output data from a traced command's stdout or stderr.
    /// Multiple chunks may be emitted for a single command execution.
    CommandChunk {
        /// Execution ID correlating with CommandStart
        execution_id: String,
        /// Raw output data
        data: Vec<u8>,
        /// True if this is stderr output, false for stdout
        is_stderr: bool,
        ts: DateTime<Utc>,
    },
    /// Command execution completed event from the trace shim
    ///
    /// This event is emitted when a traced command exits, either normally
    /// with an exit code or due to a signal.
    CommandEnd {
        /// Execution ID correlating with CommandStart
        execution_id: String,
        /// Exit code (None if killed by signal)
        exit_code: Option<i32>,
        /// Signal number if terminated by signal
        signal: Option<i32>,
        ts: DateTime<Utc>,
    },
    /// Workspace prepared for task execution
    ///
    /// Emitted after workspace preparation completes successfully, providing
    /// the working directory path where the agent will execute.
    WorkspacePrepared {
        /// Absolute path to the working directory for this task
        working_dir: PathBuf,
        /// The working copy mode used (e.g., "worktree", "cow_overlay", "in_place")
        working_copy: String,
        /// The snapshot provider used (e.g., "git", "zfs", "btrfs", "none")
        provider: String,
        ts: DateTime<Utc>,
    },
    /// File write event detected by the command trace shim
    ///
    /// This event is emitted when the shim intercepts a file write operation,
    /// allowing the recorder to track file modifications made by commands.
    /// Unlike `FileEdit` which captures structured diff information, this event
    /// captures raw write operations at the syscall level.
    FileWrite {
        /// Command execution ID that performed the write (if attributable)
        /// "0" indicates the write could not be attributed to a specific command
        execution_id: String,
        /// Full path to the file that was written
        file_path: String,
        /// Number of bytes written in this operation
        bytes_written: u64,
        /// Whether this was a file creation (true) or modification of existing file (false)
        is_create: bool,
        ts: DateTime<Utc>,
    },
    /// Context files tracking event
    ContextFiles {
        /// "added", "removed", "snapshot"
        kind: String,
        /// JSON-encoded array of {path, contentHash, reason}
        files_json: String,
        /// Total count of files currently in context
        total_count: u32,
        ts: DateTime<Utc>,
    },
    /// Agent message detected from PTY output
    ///
    /// This event is emitted when the AgentMessageDetector identifies an agent
    /// message in the terminal output. Agent messages are the text the agent
    /// displays to explain its reasoning (e.g., "I'll create a file for you").
    ///
    /// These events are used to:
    /// - Populate the ObservedEventTimeline for session forking
    /// - Provide real-time visibility into agent thinking
    /// - Enable message replay in forked sessions
    AgentMessage {
        /// Unique identifier for this message
        message_id: String,
        /// The clean text content of the message (ANSI codes stripped)
        content: String,
        /// Whether this is a "thinking" message (internal reasoning) vs user-facing
        is_thinking: bool,
        /// PTY byte offset where this message was detected
        pty_byte_offset: u64,
        ts: DateTime<Utc>,
    },
    /// LLM API request/response captured by the tracking proxy.
    ///
    /// Emitted when --capture-all-llm-requests is enabled. Classified as either
    /// "session-tied" (part of the conversation flow) or "auxiliary" (one-off
    /// requests like summarization, context compression, etc.)
    LlmRequest {
        /// Model used for this request
        model: String,
        /// Number of messages in the request
        message_count: u32,
        /// Summary of the response (first 500 chars)
        response_summary: String,
        /// Whether the response included tool calls
        has_tool_calls: bool,
        /// Exhaustive provider token usage, when available.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Box<TokenUsage>>,
        /// Serving credentials-account name the proxy used for THIS request
        /// (Platform-Analytics PM1). `None` when the capture path did not
        /// record it. Per-request because the proxy may switch credentials
        /// mid-session under throttling.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        serving_credential_account: Option<String>,
        /// Whether this request is tied to the main session conversation
        /// (contains tool_results, matches main system prompt) vs an auxiliary
        /// request (summarization, context compression, etc.)
        is_session_tied: bool,
        ts: DateTime<Utc>,
    },
    /// The native/third-party agent is **blocked on a synchronous question**
    /// and the session has parked awaiting an answer (Agent-Question-Automation
    /// M4/M7). Bridged 1:1 from the contract
    /// [`ah_rest_api_contract::SessionEvent::AgentQuestion`] so the TUI can
    /// surface it as an inline, answerable "AGENT QUESTION" activity card drawn
    /// with the blocked accent. Released **only** by delivering an answer
    /// through `Session::deliver` (the same answer path the follow-up prompt
    /// channel backs). See `specs/Agent-Question-Automation.md`
    /// §"Human Fallback: Inline Card + Inbox-on-Stop".
    AgentQuestion {
        /// The originating request id that opened the wait (correlates with the
        /// `SessionAwaitingInput` emitted for the same park).
        request: String,
        /// The kind of question the agent is blocked on.
        kind: SessionAgentQuestionKind,
        /// The question text shown to the user.
        prompt: String,
        /// The selectable options (for choice kinds); empty for
        /// `free_form` / `confirmation`.
        options: Vec<SessionAgentQuestionOption>,
        ts: DateTime<Utc>,
    },
    /// An account-bearing session lifecycle event (`RAR-AREQ6`): the session
    /// started or resumed bound to an account, is waiting out a rate/usage
    /// limit on it, finished that wait, or was switched to another account.
    /// Bridged 1:1 from the contract's `SessionStarted` / `SessionResumed`
    /// (when they carry an account) and `SessionWaitingForRateLimitReset` /
    /// `SessionRateLimitWaitCompleted` / `SessionAccountSwitched` variants so
    /// in-process consumers (the TUI, the ACP bridge) see the same events the
    /// durable log and the `.ahr` stream record.
    SessionAccount {
        /// The account event.
        event: crate::session_account::SessionAccountEvent,
        ts: DateTime<Utc>,
    },
    /// The session's user-set priority changed
    /// (`specs/Inbox-Prioritization.md`, Session Priority → Lifecycle).
    ///
    /// Recorded on the timeline and broadcast so every open view re-sorts.
    /// Bridged 1:1 from the contract
    /// `ah_rest_api_contract::SessionEvent::PriorityChanged`.
    PriorityChanged {
        /// The level before the change.
        from: crate::SessionPriority,
        /// The level after the change.
        to: crate::SessionPriority,
        /// Who changed it: the authenticated user id when the change came
        /// through an authenticated request, otherwise the surface that made it
        /// (for example `user` for an unauthenticated local request).
        by: String,
        ts: DateTime<Utc>,
    },
    /// One LLM request's usage record (`specs/LLM-Request-Capture.md`
    /// LRC-AREQ1). Bridged 1:1 from the contract
    /// `ah_rest_api_contract::SessionEvent::LlmUsage`, so every view that
    /// reads a session's events (live, from the daemon or the hub, or from a
    /// recording) feeds the same usage ledger. Not a timeline item.
    LlmUsage {
        record: Box<LlmUsageRecord>,
        ts: DateTime<Utc>,
    },
    /// The agent's own report of its session (Claude Code's status line):
    /// its native session id, which links the sessions of a resumed
    /// conversation, and its running total, the cost popup's cross-check
    /// (`specs/LLM-Request-Capture.md` LRC-AREQ2). The in-process form of
    /// `ah_rest_api_contract::SessionEvent::AgentSessionReport`. Not a
    /// timeline item.
    AgentSessionReport {
        report: AgentSessionReport,
        ts: DateTime<Utc>,
    },
    /// The cost of the earlier sessions the viewed session's conversation
    /// continues (LRC-AREQ2's lineage total), resolved by the viewer's
    /// process from the sessions it can reach. In-process only.
    CostLineage {
        lineage: CostLineage,
        ts: DateTime<Utc>,
    },
    /// The session host's **publication** of the session's prevented-halts
    /// count (`specs/Prevented-Halts-Metric.md` PHM-AREQ1). Bridged 1:1 from
    /// `ah_rest_api_contract::SessionEvent::PreventedHalts`, which the Agent
    /// Harbor daemon publishes on a session's channel and the live recorder
    /// publishes to the viewer it hosts.
    ///
    /// Derived state, not a timeline item: it is the number
    /// `ah_analytics::SessionPreventedHalts` folded out of the session's
    /// qualifying objective events, so the view models that show
    /// "N halts prevented" hold it instead of counting anything themselves.
    /// Being a level rather than an increment, the last one received wins.
    PreventedHalts {
        /// Deduplicated prevented-halt episodes attributed to the session:
        /// the sum of `leaves`.
        count: u64,
        /// The non-zero leaves the episodes are counted in, in the leaf
        /// table's order (`specs/Prevented-Halts-Metric.md` § "Publication of
        /// the leaves"), as the host published them. A view holds them for
        /// the halts popup; it never derives them.
        #[serde(default)]
        leaves: Vec<PreventedHaltLeafCount>,
        ts: DateTime<Utc>,
    },
}

/// One leaf of [`SessionEvent::PreventedHalts`]: a leaf key
/// (`<source>.<cause>`, e.g. `proxy.rate_limit`) and the episodes counted in
/// it. Bridged from `ah_rest_api_contract::SessionPreventedHaltLeafCount`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreventedHaltLeafCount {
    /// The leaf key, as the leaf table in `ah_analytics::prevented_halts::leaf`
    /// holds it.
    pub leaf: String,
    /// Episodes counted in the leaf.
    pub count: u64,
}

/// See [`SessionEvent::AgentSessionReport`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct AgentSessionReport {
    /// The agent (`claude`).
    pub agent: String,
    /// The agent's own session id.
    pub native_session_id: String,
    /// The agent's running total for its session, USD; `None` when it
    /// reported none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cost_usd: Option<f64>,
    /// Whether the agent was launched to resume an earlier conversation.
    #[serde(default)]
    pub resumed: bool,
    /// When the agent reported it, Unix milliseconds.
    pub reported_at_ms: u64,
    /// Where the native session id came from (`status-line`,
    /// `session-file`, `launch-arguments`; the contract's
    /// `SessionAgentSessionReportEvent::source`); empty when unknown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
}

/// The cost of the earlier sessions a resumed conversation continues
/// (`specs/LLM-Request-Capture.md` LRC-AREQ2, the lineage total), found by
/// whoever can reach them (the local daemon's event store) and handed to the
/// view in its event stream. In-process only: never on the wire.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct CostLineage {
    /// How many earlier sessions it covers.
    pub sessions: u32,
    /// Their API-equivalent cost, USD.
    pub api_equivalent_usd: f64,
    /// Their real cost, USD (API-equivalent where a request had none).
    pub real_usd: f64,
    /// Their requests without a real cost.
    pub without_real: u32,
    /// Their requests.
    pub requests: u32,
    /// Whether some earlier session's records could not be read (another
    /// machine's, a recording made before usage records existed) or none
    /// was found although the agent was resumed.
    pub partial: bool,
    /// Whether the lineage could not be read at all: on a hub whose state is
    /// in PostgreSQL its session events are the daemon's, and the daemon did
    /// not answer. The view says so instead of showing a lineage.
    #[serde(default)]
    pub unavailable: bool,
}
