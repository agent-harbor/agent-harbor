// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task Execution ViewModel - for active/completed/merged task cards

// No super imports needed here; remove unused imports
use crate::clock::{Clock, SystemClock};
use crate::settings::Settings;
use crate::view::text_utils::sanitize_display_text;
use ah_core::SessionEvent;
use ah_domain_types::task::ToolStatus;
use ah_domain_types::{AgentChoice, TaskExecution, TaskState};
use chrono::{DateTime, Utc};
use std::collections::VecDeque;
use tracing::{debug, trace};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArenaSide {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArenaOutcome {
    Running,
    Winner,
    Loser,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArenaSideViewModel {
    pub agent: AgentChoice,
    pub session_id: Option<String>,
    pub state: TaskState,
    pub outcome: ArenaOutcome,
    /// Recent, per-agent output snippets shown in the dashboard arena card.
    ///
    /// Uses `VecDeque` for O(1) `pop_front()` when trimming old lines.
    /// A plain `Vec` with `drain(0..excess)` was O(n) per insertion once the
    /// buffer reached its 10,000-line capacity — a measurable performance
    /// regression on fast-outputting agents.
    pub recent_output: VecDeque<String>,
    /// When this agent side first transitioned to Running.
    pub started_at: Option<DateTime<Utc>>,
    /// When this agent side reached a terminal state (cleared on reprompt).
    pub stopped_at: Option<DateTime<Utc>>,
    /// Estimated input tokens consumed (heuristic: tool output bytes / 4).
    pub estimated_input_tokens: u64,
    /// Estimated output tokens produced (from OutputStats.estimated_tokens).
    pub estimated_output_tokens: u64,
    /// Cumulative time spent in the Running state (across pause/resume cycles).
    pub cumulative_running: chrono::Duration,
    /// When the most recent Running period started (None when not running).
    pub last_running_start: Option<DateTime<Utc>>,
    /// Lines scrolled back from the bottom (0 = auto-follow at tail).
    /// Increased by mouse scroll up in the output pane.
    pub scroll_offset: usize,
}

impl ArenaSideViewModel {
    /// Compute the elapsed duration for this arena side.
    ///
    /// Returns the time between `started_at` and either `stopped_at` (if the agent
    /// finished) or `now` (if still running). Returns `None` if the agent hasn't
    /// started yet.
    pub fn elapsed(&self, now: DateTime<Utc>) -> Option<chrono::Duration> {
        let start = self.started_at?;
        let end = self.stopped_at.unwrap_or(now);
        Some(end.signed_duration_since(start))
    }

    /// Compute the total running duration including any in-progress running period.
    pub fn running_duration(&self, now: DateTime<Utc>) -> chrono::Duration {
        let mut total = self.cumulative_running;
        if let Some(start) = self.last_running_start {
            total += now.signed_duration_since(start);
        }
        total
    }
}

/// Format a duration as a human-readable string (e.g. "2m 34s", "1h 05m").
pub fn format_elapsed(duration: chrono::Duration) -> String {
    let total_secs = duration.num_seconds().max(0);
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    if hours > 0 {
        format!("{}h {:02}m", hours, minutes)
    } else if minutes > 0 {
        format!("{}m {:02}s", minutes, seconds)
    } else {
        format!("{}s", seconds)
    }
}

/// Format a time breakdown showing total with running/idle split.
///
/// If idle time is zero (never paused), returns just the total elapsed.
/// Otherwise returns e.g. `"2m 34s (run 1m 20s idle 1m 14s)"`.
/// For compact mode (arena sides), returns `"2m 34s (1m 20s/1m 14s)"`.
pub fn format_time_breakdown(
    total: chrono::Duration,
    running: chrono::Duration,
    compact: bool,
) -> String {
    let total_str = format_elapsed(total);
    // Clamp running to total to avoid negative idle from timing jitter.
    let clamped_running = if running > total { total } else { running };
    let idle = total - clamped_running;
    // Only show breakdown if there has been measurable idle time (>= 1 second).
    if idle.num_seconds() <= 0 {
        return total_str;
    }
    let run_str = format_elapsed(clamped_running);
    let idle_str = format_elapsed(idle);
    if compact {
        format!("{} ({}/{})", total_str, run_str, idle_str)
    } else {
        format!("{} (run {} idle {})", total_str, run_str, idle_str)
    }
}

/// Format a token count with K/M suffixes for readability.
pub fn format_tokens(count: u64) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}K", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArenaTaskViewModel {
    pub left: ArenaSideViewModel,
    pub right: ArenaSideViewModel,
}

impl ArenaTaskViewModel {
    pub fn maybe_from_agents(agents: &[AgentChoice], initial_state: TaskState) -> Option<Self> {
        if agents.len() != 2 || agents.iter().any(|agent| agent.count != 1) {
            return None;
        }

        // Arena mode pits two different connected subscriptions/providers.
        // We treat "different AgentSoftware" as an arena candidate.
        if agents[0].agent.software == agents[1].agent.software {
            return None;
        }

        Some(Self {
            left: ArenaSideViewModel {
                agent: agents[0].clone(),
                session_id: None,
                state: initial_state,
                outcome: ArenaOutcome::Running,
                recent_output: VecDeque::new(),
                started_at: None,
                stopped_at: None,
                estimated_input_tokens: 0,
                estimated_output_tokens: 0,
                cumulative_running: chrono::Duration::zero(),
                last_running_start: None,
                scroll_offset: 0,
            },
            right: ArenaSideViewModel {
                agent: agents[1].clone(),
                session_id: None,
                state: initial_state,
                outcome: ArenaOutcome::Running,
                recent_output: VecDeque::new(),
                started_at: None,
                stopped_at: None,
                estimated_input_tokens: 0,
                estimated_output_tokens: 0,
                cumulative_running: chrono::Duration::zero(),
                last_running_start: None,
                scroll_offset: 0,
            },
        })
    }

    pub fn set_session_ids(&mut self, session_ids: &[String]) {
        if let Some(first) = session_ids.first() {
            self.left.session_id = Some(first.clone());
        }
        if let Some(second) = session_ids.get(1) {
            self.right.session_id = Some(second.clone());
        }
    }

    pub fn mark_winner(&mut self, side: ArenaSide) {
        match side {
            ArenaSide::Left => {
                self.left.outcome = ArenaOutcome::Winner;
                self.right.outcome = ArenaOutcome::Loser;
            }
            ArenaSide::Right => {
                self.left.outcome = ArenaOutcome::Loser;
                self.right.outcome = ArenaOutcome::Winner;
            }
        }
    }

    pub fn is_finalized(&self) -> bool {
        matches!(self.left.outcome, ArenaOutcome::Winner)
            || matches!(self.right.outcome, ArenaOutcome::Winner)
    }

    pub fn side_for_session_id(&self, session_id: &str) -> Option<ArenaSide> {
        if self.left.session_id.as_deref() == Some(session_id) {
            return Some(ArenaSide::Left);
        }
        if self.right.session_id.as_deref() == Some(session_id) {
            return Some(ArenaSide::Right);
        }
        None
    }

    pub fn assign_unbound_session(&mut self, session_id: &str) -> Option<ArenaSide> {
        if self.left.session_id.as_deref() == Some(session_id) {
            return Some(ArenaSide::Left);
        }
        if self.right.session_id.as_deref() == Some(session_id) {
            return Some(ArenaSide::Right);
        }

        if self.left.session_id.is_none() {
            self.left.session_id = Some(session_id.to_string());
            return Some(ArenaSide::Left);
        }
        if self.right.session_id.is_none() {
            self.right.session_id = Some(session_id.to_string());
            return Some(ArenaSide::Right);
        }

        None
    }
}

/// Focus states specific to task execution cards
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TaskExecutionFocusState {
    /// The card is not focused (default state)
    None,
    /// The stop button is focused
    StopButton,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskMetadataViewModel {
    pub repository: String,
    pub branch: String,
    pub models: Vec<AgentChoice>,
    pub state: TaskState,
    pub timestamp: String,
    pub delivery_indicators: String, // Delivery status indicators (⎇ ⇄ ✓)
}

/// Additional execution metadata shown in the task info modal.
///
/// This is populated from launch parameters (when available) or falls back
/// to best-effort values derived from the task itself. All fields are
/// optional to keep the view model robust when some data is unavailable
/// (for example, for tasks loaded from older backends or external systems).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TaskExecutionInfoViewModel {
    /// Effective working directory where the agent is running commands.
    pub working_dir: Option<String>,
    /// Logical project/workspace identifier (typically the repository path).
    pub project_workspace: Option<String>,
    /// Target branch where results are intended to be merged (e.g. main).
    pub target_branch: Option<String>,
    /// Source branch where the PR will be opened from.
    pub source_branch: Option<String>,
    /// Working copy isolation mode (InPlace, Worktree, CowOverlay, Auto).
    pub working_copy_mode: Option<String>,
    /// Filesystem snapshot mode/provider description.
    pub fs_snapshot_mode: Option<String>,
    /// Agent software being used (e.g., "claude", "codex", "cursor").
    pub agent: Option<String>,
    /// Model being used (e.g., "sonnet", "gpt-4").
    pub model: Option<String>,
}

/// Type of user input for distinguishing between text and audio input.
///
/// This enum is used to generate the appropriate title for user input cards:
/// - `Text`: Shows "YOU WROTE" or "{NAME} WROTE"
/// - `Audio`: Shows "YOU SAID" or "{NAME} SAID"
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputType {
    /// Text input (keyboard, paste, etc.)
    #[default]
    Text,
    /// Audio/voice input (transcribed speech)
    Audio,
}

impl InputType {
    /// Get the verb for this input type.
    ///
    /// - Text: "WROTE"
    /// - Audio: "SAID"
    pub fn verb(&self) -> &'static str {
        match self {
            InputType::Text => "WROTE",
            InputType::Audio => "SAID",
        }
    }
}

/// Activity entries for active task cards
#[derive(Debug, Clone, PartialEq)]
pub enum AgentActivityRow {
    /// Agent thought/reasoning
    AgentThought { thought: String },
    /// Agent file edit
    AgentEdit {
        file_path: String,
        lines_added: usize,
        lines_removed: usize,
        description: Option<String>,
    },
    /// Agent read file
    AgentRead {
        file_path: String,
        range: Option<String>,
    },
    /// Agent deleted file(s)
    AgentDeleted {
        file_path: String,
        lines_removed: usize,
    },
    /// User (or collaborator) input
    ///
    /// Displays user input with appropriate title based on input type and author:
    /// - Text input from current user: "YOU WROTE"
    /// - Audio input from current user: "YOU SAID"
    /// - Text input from collaborator: "{NAME} WROTE"
    /// - Audio input from collaborator: "{NAME} SAID"
    ///
    /// When `confirmed` is false, a spinner is shown in the lower-right corner
    /// to indicate optimistic UI state while awaiting server confirmation.
    UserInput {
        /// The author of the input (e.g., "YOU" or collaborator name like "JOHN")
        author: String,
        /// The content of the user input
        content: String,
        /// Type of input (text or audio)
        input_type: InputType,
        /// Whether the input has been confirmed by the server.
        /// When false, an optimistic spinner indicator is shown.
        confirmed: bool,
        /// Timestamp when the input was created
        timestamp: std::time::Instant,
    },
    /// Tool usage with execution state
    ToolUse {
        tool_name: String,
        /// The actual command line the tool ran (e.g. the shell command for a
        /// Bash/shell tool, extracted from the `tool_use` event args). `None`
        /// for tools that carry no command string, in which case the RAN card
        /// falls back to displaying the tool name. This is what the RAN card
        /// renders on its `$ …` line so the card shows the real command
        /// (`$ echo …`) rather than just the tool name (`$ Bash`).
        command: Option<String>,
        tool_execution_id: String,
        last_line: Option<String>, // None = just started, Some = has output
        completed: bool,           // true when ToolResult received
        status: ToolStatus,
        pipeline: Option<PipelineMeta>,
        /// Time when the tool execution started (for elapsed time display).
        /// Used by the hero card to show "00:45" format during execution.
        start_time: std::time::Instant,
        /// Time when the tool execution completed (for static timestamp display).
        /// When Some, the card shows the completion time instead of elapsed duration.
        end_time: Option<std::time::Instant>,
    },
    /// Agent plan/todo list
    Plan {
        /// List of plan entries
        entries: Vec<PlanEntryVM>,
        /// Whether this is an update to an existing plan
        is_update: bool,
        /// Timestamp when the plan was created/updated
        timestamp: Option<std::time::SystemTime>,
    },
    /// A synchronous, blocking **AGENT QUESTION** (Agent-Question-Automation
    /// M7). The agent parked its own turn until this is answered, so the row is
    /// rendered as an inline, answerable card drawn with the **blocked** accent
    /// (distinct from normal activity). Answering it in place delivers the
    /// shaped answer through the reused follow-up/answer channel
    /// (→ `Session::deliver`), and the row transitions to `answer = Some(..)`
    /// (rendered as answered) while the agent unblocks.
    ///
    /// See `specs/Agent-Activity-TUI-PRD.md` §"Inline Blocking-Question
    /// Card".
    AgentQuestion(AgentQuestionRow),
}

/// The state of an inline blocking-question card (an
/// [`AgentActivityRow::AgentQuestion`]). Self-contained and headless-testable:
/// tracks the originating request, the question shape, and the in-place answer
/// state (choice cursor / multi-select set / free-text buffer). `answer` is
/// `Some` once submitted, at which point the card renders as answered.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentQuestionRow {
    /// The originating request id that opened the wait (correlates with the
    /// `SessionAwaitingInput` for the same park). Used to key the delivered
    /// answer back to the blocked request.
    pub request: String,
    /// The kind of question the agent is blocked on.
    pub kind: ah_rest_api_contract::types::SessionAgentQuestionKind,
    /// The question text shown to the user.
    pub prompt: String,
    /// The selectable options (choice kinds); empty for free-form / confirmation.
    pub options: Vec<ah_rest_api_contract::types::SessionAgentQuestionOption>,
    /// Cursor into `options` for choice kinds (highlighted row).
    pub cursor: usize,
    /// Selected option indices for `multi_choice`. For `single_choice` the
    /// selection is implied by `cursor` at submit time.
    pub selected: Vec<usize>,
    /// Free-text answer buffer for `free_form`.
    pub text: String,
    /// The submitted answer, once answered in place. When `Some`, the card is
    /// no longer answerable and renders the resolved answer.
    pub answer: Option<String>,
}

impl AgentQuestionRow {
    /// Whether this question is still awaiting an answer (blocking the agent).
    /// Drives the blocked accent and the inbox-on-stop bucket.
    pub fn is_unanswered(&self) -> bool {
        self.answer.is_none()
    }
}

/// A single entry in an agent's plan/todo list.
///
/// This is the view model representation of a plan entry, containing the
/// content, status, and priority information needed for rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanEntryVM {
    /// The content/description of the plan item
    pub content: String,
    /// Current status of the item
    pub status: PlanStatusVM,
    /// Priority level of the item
    pub priority: PriorityVM,
}

/// Status of a plan entry for the view model.
///
/// Maps to the domain PlanEntryStatus with clear TUI-specific semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStatusVM {
    /// Task not yet started
    Pending,
    /// Task currently being worked on
    InProgress,
    /// Task finished successfully
    Completed,
}

impl PlanStatusVM {
    /// Get the status icon for this plan entry status.
    ///
    /// - Pending: ○ (open circle)
    /// - InProgress: ● (filled circle)
    /// - Completed: ✓ (checkmark)
    pub fn icon(&self) -> &'static str {
        match self {
            PlanStatusVM::Pending => "○",
            PlanStatusVM::InProgress => "●",
            PlanStatusVM::Completed => "✓",
        }
    }
}

/// Priority level for plan entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PriorityVM {
    High,
    #[default]
    Medium,
    Low,
}

/// Command execution state for detailed status tracking.
///
/// This enum provides finer-grained status information than the simple
/// success/failure model, allowing the UI to distinguish between different
/// termination conditions (normal exit, signal, still running).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandState {
    /// Command is currently executing
    Running,
    /// Command completed successfully (exit code 0)
    Succeeded,
    /// Command failed with a non-zero exit code
    Failed(i32),
    /// Command was killed by a signal (e.g., SIGTERM, SIGKILL)
    Killed(i32),
}

impl CommandState {
    /// Create a CommandState from exit code and signal.
    pub fn from_exit(exit_code: Option<i32>, signal: Option<i32>) -> Self {
        match (exit_code, signal) {
            (Some(0), _) => CommandState::Succeeded,
            (Some(code), _) => CommandState::Failed(code),
            (None, Some(sig)) => CommandState::Killed(sig),
            (None, None) => CommandState::Failed(-1), // Unknown failure
        }
    }

    /// Returns true if the command completed successfully.
    pub fn is_success(&self) -> bool {
        matches!(self, CommandState::Succeeded)
    }

    /// Returns true if the command is still running.
    pub fn is_running(&self) -> bool {
        matches!(self, CommandState::Running)
    }
}

/// Output metrics for tracking command output volume.
///
/// These metrics are accumulated from CommandChunk events and provide
/// visibility into how much data a command produced (for display and
/// context budget estimation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OutputMetrics {
    /// Bytes written to stdout
    pub stdout_bytes: u64,
    /// Bytes written to stderr
    pub stderr_bytes: u64,
    /// Total line count (approximate, based on newlines seen)
    pub lines_count: u64,
}

impl OutputMetrics {
    /// Create new empty metrics
    pub fn new() -> Self {
        Self::default()
    }

    /// Update metrics from a chunk of output data.
    pub fn accumulate(&mut self, data: &[u8], is_stderr: bool) {
        let bytes = data.len() as u64;
        if is_stderr {
            self.stderr_bytes += bytes;
        } else {
            self.stdout_bytes += bytes;
        }
        // Count newlines for approximate line count
        self.lines_count += data.iter().filter(|&&b| b == b'\n').count() as u64;
    }

    /// Total bytes (stdout + stderr)
    pub fn total_bytes(&self) -> u64 {
        self.stdout_bytes + self.stderr_bytes
    }

    /// Format total bytes as human-readable string (e.g., "12K", "1.5M")
    pub fn format_size(&self) -> String {
        format_bytes(self.total_bytes())
    }
}

/// Format bytes as human-readable string (e.g., "213B", "12K", "1.5M")
pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{}B", bytes)
    } else if bytes < 1024 * 1024 {
        let kb = bytes as f64 / 1024.0;
        if kb < 10.0 {
            format!("{:.1}K", kb)
        } else {
            format!("{}K", kb as u64)
        }
    } else if bytes < 1024 * 1024 * 1024 {
        let mb = bytes as f64 / (1024.0 * 1024.0);
        if mb < 10.0 {
            format!("{:.1}M", mb)
        } else {
            format!("{}M", mb as u64)
        }
    } else {
        let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        format!("{:.1}G", gb)
    }
}

/// Format a duration as "MM:SS" elapsed time format.
///
/// This format is used for hero card time indicators during execution:
/// - "00:45" for 45 seconds
/// - "02:30" for 2 minutes 30 seconds
/// - "99:59" max display (clamped at 99 minutes)
///
/// # Arguments
///
/// * `duration` - The duration to format
///
/// # Returns
///
/// A string in "MM:SS" format.
pub fn format_elapsed_time(duration: std::time::Duration) -> String {
    let total_secs = duration.as_secs();
    let mins = (total_secs / 60).min(99);
    let secs = total_secs % 60;
    format!("{:02}:{:02}", mins, secs)
}

/// Compute elapsed time from start_time to now.
///
/// This is a helper for the view layer to compute the current elapsed duration
/// for display in hero cards.
pub fn compute_elapsed(start_time: std::time::Instant) -> std::time::Duration {
    start_time.elapsed()
}

/// Per-command metadata for pipeline-aware tool rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct PipelineMeta {
    pub segments: Vec<PipelineSegment>,
}

impl PipelineMeta {
    pub fn status_for(&self, idx: usize) -> Option<PipelineStatus> {
        self.segments.get(idx).and_then(|s| s.status)
    }

    pub fn output_for(&self, idx: usize) -> Option<&str> {
        self.segments.get(idx).and_then(|s| s.output_size.as_deref())
    }

    /// Create PipelineMeta from SandboxCommandCompleted pipeline_status.
    pub fn from_pipeline_status(statuses: &[ah_core::task_manager::PipelineSegmentStatus]) -> Self {
        let segments = statuses
            .iter()
            .enumerate()
            .map(|(idx, seg)| {
                // A segment is skipped if a previous segment failed
                let prev_failed = statuses.iter().take(idx).any(|prev| prev.exit_code != Some(0));

                let status = if prev_failed && seg.exit_code.is_none() {
                    Some(PipelineStatus::Skipped)
                } else {
                    match seg.exit_code {
                        Some(0) => Some(PipelineStatus::Success),
                        Some(_) => Some(PipelineStatus::Failed),
                        None => None, // Still running or skipped
                    }
                };

                PipelineSegment {
                    command: seg.command.clone(),
                    exit_code: seg.exit_code.map(|c| c as i32),
                    output_bytes: seg.output_bytes as u64,
                    output_size: Some(format_bytes(seg.output_bytes as u64)),
                    status,
                    is_skipped: prev_failed && seg.exit_code.is_none(),
                }
            })
            .collect();

        Self { segments }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineStatus {
    Success,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PipelineSegment {
    /// The command text for this segment (e.g., "grep pattern")
    pub command: String,
    /// Exit code of this segment (None if still running or skipped)
    pub exit_code: Option<i32>,
    /// Output bytes from this segment
    pub output_bytes: u64,
    /// Formatted output size (e.g., "12K")
    pub output_size: Option<String>,
    /// Pipeline status derived from exit code
    pub status: Option<PipelineStatus>,
    /// True if this segment was skipped due to prior failure
    pub is_skipped: bool,
}

impl PipelineSegment {
    pub fn new(status: Option<PipelineStatus>, output_size: Option<String>) -> Self {
        Self {
            command: String::new(),
            exit_code: None,
            output_bytes: 0,
            output_size,
            status,
            is_skipped: false,
        }
    }

    /// Create a segment from a command string with no status yet.
    pub fn from_command(command: String) -> Self {
        Self {
            command,
            exit_code: None,
            output_bytes: 0,
            output_size: None,
            status: None,
            is_skipped: false,
        }
    }
}

/// Different visual types of regular task cards (active/completed/merged)
#[derive(Debug, Clone, PartialEq)]
pub enum TaskCardType {
    /// Active task with real-time activity
    Active {
        activity_entries: Vec<AgentActivityRow>, // Processed activity data (ViewModel layer)
        pause_delete_buttons: String,
    },
    /// Completed task with delivery indicators
    Completed {
        delivery_indicators: String, // Formatted indicator text with colors
    },
    /// Merged task with delivery indicators
    Merged {
        delivery_indicators: String, // Formatted indicator text with colors
    },
}

/// ViewModel for task execution cards (active/completed/merged)
#[derive(Debug, Clone, PartialEq)]
pub struct TaskExecutionViewModel {
    pub id: String,          // Unique identifier for the task card
    pub task: TaskExecution, // Domain object
    pub title: String,
    pub metadata: TaskMetadataViewModel,
    /// Rich execution metadata used by the task info modal.
    pub info: TaskExecutionInfoViewModel,
    pub height: u16,
    pub card_type: TaskCardType,         // Active, Completed, or Merged
    pub recent_output: VecDeque<String>, // Last N output lines for completed cards
    pub arena: Option<ArenaTaskViewModel>,
    pub launch_command: Option<String>, // Debug launch command for this task
    pub focus_element: TaskExecutionFocusState, // Current focus within this card
    pub needs_redraw: bool,             // Flag indicating if the task card needs to be redrawn

    /// Whether to show activity logs instead of the default metrics summary.
    /// Default: false (show metrics). Toggle via "Logs" button or `L` key.
    pub show_logs: bool,
    /// True when this card was created as part of an arena launch.
    /// Preserved after arena collapse so the card always shows metrics
    /// (never activity logs) and the `L` key toggle is disabled.
    pub arena_originated: bool,
    /// True when a non-interactive arena task has reached a terminal state
    /// (both sides Completed/Failed). Used by the view layer to render a
    /// distinct "Battle Complete" visual instead of the normal "Completed"
    /// indicator, so arena results stand out on the dashboard.
    pub battle_complete: bool,
    /// When this task first transitioned to Running.
    pub started_at: Option<DateTime<Utc>>,
    /// When this task reached a terminal state (cleared on reprompt resume).
    pub stopped_at: Option<DateTime<Utc>>,
    /// Estimated input tokens consumed (heuristic: tool output bytes / 4).
    pub estimated_input_tokens: u64,
    /// Estimated output tokens produced (from OutputStats.estimated_tokens).
    pub estimated_output_tokens: u64,
    /// Cumulative time spent in the Running state (across pause/resume cycles).
    pub cumulative_running: chrono::Duration,
    /// When the most recent Running period started (None when not running).
    pub last_running_start: Option<DateTime<Utc>>,
    /// After arena collapse, the session_id of the winning agent.
    /// Used to filter out stale events from the loser's broadcast channel
    /// that may arrive after the arena has been collapsed to a single view.
    pub collapsed_winner_session_id: Option<String>,
    /// Tracks the last accepted ToolUse event (tool name + timestamp), used to
    /// rate-limit duplicate/flood events from the same tool to at most ~10/sec.
    /// Events from different tools are never rate-limited against each other.
    pub last_tool_use_event: Option<(String, std::time::Instant)>,
    /// Token usage tracking for this task's session.
    ///
    /// Accumulates input/output tokens from TurnComplete events to display
    /// context usage percentage in the footer.
    pub token_usage: crate::view_model::token_usage::TokenUsageVM,
    /// M13d (N4d): record of the workspace prepared by the daemon's
    /// `PrepareWorkspace` RPC, used to drive `CleanupWorkspace` when
    /// the task ends. `Default::default()` (`None` fields) for cards
    /// constructed before the prep call returns or for tests that
    /// don't exercise the launch path.
    pub prepared_workspace: PreparedWorkspaceRecord,
}

/// Record of a workspace prepared via the daemon's M13d `PrepareWorkspace`
/// RPC. Held on the task card so the matching `CleanupWorkspace` RPC can
/// be issued when the session ends. `Default` is "no workspace prepared".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreparedWorkspaceRecord {
    pub path: Option<std::path::PathBuf>,
    pub cleanup_token: Option<String>,
}

/// Input-Required inbox bucket for a session card (Agent-Question-Automation
/// M7, mirroring the WebUI `active-tasks-accordion-vm` buckets). A session
/// parked on an unanswered blocking question sorts into **Blocked** — ahead of
/// async feedback — exactly like a session whose agent "ended its turn awaiting
/// user action". See `specs/Agent-Activity-TUI-PRD.md` §"Inbox-on-stop".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxBucket {
    /// Agent is stopped waiting for the user (blocked on an unanswered question
    /// or otherwise awaiting input). Surfaces in the Input-Required inbox.
    Blocked,
    /// Actively working (running/provisioning/etc.).
    Running,
    /// Waiting to start.
    Queued,
    /// Reached a terminal state.
    Completed,
}

impl TaskExecutionViewModel {
    pub fn is_arena_task(&self) -> bool {
        self.arena.is_some()
    }

    /// Whether this session is parked on an **unanswered blocking question**
    /// (Agent-Question-Automation M7). Reuses the `AgentQuestion` activity-row
    /// signal so a question-parked session is recognized as needing the user —
    /// the inbox-on-stop signal.
    pub fn has_unanswered_question(&self) -> bool {
        if let TaskCardType::Active {
            activity_entries, ..
        } = &self.card_type
        {
            activity_entries
                .iter()
                .any(|row| matches!(row, AgentActivityRow::AgentQuestion(q) if q.is_unanswered()))
        } else {
            false
        }
    }

    /// Classify this session into an Input-Required inbox bucket. A session
    /// stopped/dormant on an unanswered blocking question buckets into
    /// [`InboxBucket::Blocked`] (inbox-on-stop), ahead of its raw task state, so
    /// it appears in the Input-Required inbox blocked bucket and is answerable
    /// from there via the same `Session::deliver` answer path.
    pub fn inbox_bucket(&self) -> InboxBucket {
        if self.has_unanswered_question() {
            return InboxBucket::Blocked;
        }
        match self.task.state {
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Merged => {
                InboxBucket::Completed
            }
            TaskState::Queued | TaskState::Draft | TaskState::Provisioning => InboxBucket::Queued,
            // A session that stopped/paused (agent ended its turn) without an
            // open question is still awaiting the user's next action.
            TaskState::Stopped | TaskState::Paused | TaskState::Stopping | TaskState::Pausing => {
                InboxBucket::Blocked
            }
            TaskState::Running | TaskState::Resuming => InboxBucket::Running,
        }
    }

    /// Whether this session should appear in the Input-Required inbox blocked
    /// bucket (the inbox-on-stop surface).
    pub fn is_in_input_required_inbox(&self) -> bool {
        self.inbox_bucket() == InboxBucket::Blocked
    }

    /// Toggle between metrics summary (default) and activity logs view.
    ///
    /// Arena-originated cards always show metrics, so the toggle is a no-op.
    pub fn toggle_show_logs(&mut self) {
        if self.arena_originated {
            return;
        }
        self.show_logs = !self.show_logs;
        self.needs_redraw = true;
    }

    /// Compute the elapsed duration for this task (non-arena).
    ///
    /// Returns the time between `started_at` and either `stopped_at` (if the
    /// task finished) or `now` (if still running). Returns `None` if the task
    /// hasn't started yet.
    pub fn elapsed(&self, now: DateTime<Utc>) -> Option<chrono::Duration> {
        let start = self.started_at?;
        let end = self.stopped_at.unwrap_or(now);
        Some(end.signed_duration_since(start))
    }

    /// Compute the total running duration including any in-progress running period.
    pub fn running_duration(&self, now: DateTime<Utc>) -> chrono::Duration {
        let mut total = self.cumulative_running;
        if let Some(start) = self.last_running_start {
            total += now.signed_duration_since(start);
        }
        total
    }

    pub fn set_arena_session_ids(&mut self, session_ids: &[String]) {
        let Some(arena) = self.arena.as_mut() else {
            return;
        };
        arena.set_session_ids(session_ids);
        self.needs_redraw = true;
    }

    pub fn mark_arena_winner(&mut self, side: ArenaSide) {
        let Some(arena) = self.arena.as_mut() else {
            return;
        };
        arena.mark_winner(side);
        self.needs_redraw = true;
    }

    /// Collapse an arena task to a single-agent view after the loser reaches a final state.
    ///
    /// Returns the loser's session_id for workspace cleanup, if the collapse happened.
    /// The collapse only proceeds when:
    /// 1. The arena is finalized (a winner has been marked).
    /// 2. The loser side has reached a terminal state (Completed/Failed/Cancelled/Stopped/Merged).
    ///
    /// After collapse, `self.arena` is set to `None` and the card renders as a normal
    /// single-agent card using the winner's accumulated `recent_output`.
    pub fn try_collapse_arena_to_winner(&mut self) -> Option<String> {
        let arena = self.arena.as_ref()?;
        if !arena.is_finalized() {
            return None;
        }

        // Find winner and loser sides.
        let (winner, loser) = match (arena.left.outcome, arena.right.outcome) {
            (ArenaOutcome::Winner, ArenaOutcome::Loser) => (&arena.left, &arena.right),
            (ArenaOutcome::Loser, ArenaOutcome::Winner) => (&arena.right, &arena.left),
            _ => return None,
        };

        // Only collapse once the loser is in a terminal state.
        let loser_terminal = matches!(
            loser.state,
            TaskState::Completed
                | TaskState::Failed
                | TaskState::Cancelled
                | TaskState::Stopped
                | TaskState::Merged
        );
        if !loser_terminal {
            return None;
        }

        let loser_session = loser.session_id.clone();

        // Preserve the winner's state, timing, tokens, and output on the card.
        // Without this, the loser's failure state (propagated via combined_arena_state)
        // would persist after collapse, making the winner appear as "Failed".
        let winner_state = winner.state;
        let winner_started_at = winner.started_at;
        let winner_stopped_at = winner.stopped_at;
        let winner_input_tokens = winner.estimated_input_tokens;
        let winner_output_tokens = winner.estimated_output_tokens;
        let winner_cumulative_running = winner.cumulative_running;
        let winner_last_running_start = winner.last_running_start;
        let winner_session_id = winner.session_id.clone();
        let winner_agent = winner.agent.clone();
        self.recent_output = winner.recent_output.clone();

        // Remove arena — card will now render as a normal single-agent card.
        self.arena = None;

        // Update the card title and agent list to reflect the winner only.
        // Without this, the title would still show "Arena: Left vs Right" or
        // default to the left agent's name regardless of which side won.
        self.title = winner_agent.display_name();
        self.task.agents = vec![winner_agent.clone()];
        self.metadata.models = vec![winner_agent];

        // Record the winner's session_id so that process_task_event_for_session
        // can filter out late events from the loser's broadcast channel.
        self.collapsed_winner_session_id = winner_session_id;

        // Restore the card's state to the winner's actual state. The card-level
        // state may have been set to Failed/Cancelled by combined_arena_state
        // when the loser was killed, but the winner is still Running/Completed.
        self.task.state = winner_state;
        self.metadata.state = winner_state;
        self.started_at = winner_started_at;
        self.stopped_at = winner_stopped_at;
        self.estimated_input_tokens = winner_input_tokens;
        self.estimated_output_tokens = winner_output_tokens;
        self.cumulative_running = winner_cumulative_running;
        self.last_running_start = winner_last_running_start;

        // Ensure the card type reflects the winner's state. If the loser's
        // terminal status briefly set card_type to Completed/Merged before
        // collapse, we must restore it to Active for a still-running winner.
        let is_final = matches!(
            winner_state,
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Merged
        );
        if !is_final && !matches!(self.card_type, TaskCardType::Active { .. }) {
            self.card_type = TaskCardType::Active {
                activity_entries: Vec::new(),
                pause_delete_buttons: "Pause | Delete".to_string(),
            };
        }

        self.needs_redraw = true;

        loser_session
    }

    /// Force-collapse the arena to the winner, bypassing the loser terminal state check.
    ///
    /// This is a last-resort fallback used when the loser session has already been
    /// cleared (killed) but its terminal status event never arrived. The normal
    /// `try_collapse_arena_to_winner()` requires the loser to be in a terminal state,
    /// which may not happen if the process was killed externally.
    ///
    /// Returns the loser's session_id for workspace cleanup, or `None` if no arena
    /// is present or the arena is not finalized.
    pub fn force_collapse_arena(&mut self) -> Option<String> {
        let arena = self.arena.as_ref()?;
        if !arena.is_finalized() {
            return None;
        }

        // Find winner and loser sides.
        let (winner, loser) = match (arena.left.outcome, arena.right.outcome) {
            (ArenaOutcome::Winner, ArenaOutcome::Loser) => (&arena.left, &arena.right),
            (ArenaOutcome::Loser, ArenaOutcome::Winner) => (&arena.right, &arena.left),
            _ => return None,
        };

        let loser_session = loser.session_id.clone();

        // Preserve the winner's state, timing, tokens, and output.
        let winner_state = winner.state;
        let winner_started_at = winner.started_at;
        let winner_stopped_at = winner.stopped_at;
        let winner_input_tokens = winner.estimated_input_tokens;
        let winner_output_tokens = winner.estimated_output_tokens;
        let winner_cumulative_running = winner.cumulative_running;
        let winner_last_running_start = winner.last_running_start;
        let winner_session_id = winner.session_id.clone();
        let winner_agent = winner.agent.clone();
        self.recent_output = winner.recent_output.clone();

        tracing::warn!(
            task_id = %self.id,
            loser_session = ?loser_session,
            loser_state = ?loser.state,
            "Force-collapsing arena: loser was in state {:?} (not terminal)",
            loser.state,
        );

        // Remove arena.
        self.arena = None;

        // Update title and agents to reflect the winner.
        self.title = winner_agent.display_name();
        self.task.agents = vec![winner_agent.clone()];
        self.metadata.models = vec![winner_agent];

        // Record the winner's session_id for post-collapse event filtering.
        self.collapsed_winner_session_id = winner_session_id;

        // Restore winner state on the card.
        self.task.state = winner_state;
        self.metadata.state = winner_state;
        self.started_at = winner_started_at;
        self.stopped_at = winner_stopped_at;
        self.estimated_input_tokens = winner_input_tokens;
        self.estimated_output_tokens = winner_output_tokens;
        self.cumulative_running = winner_cumulative_running;
        self.last_running_start = winner_last_running_start;

        // Ensure correct card type.
        let is_final = matches!(
            winner_state,
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Merged
        );
        if !is_final && !matches!(self.card_type, TaskCardType::Active { .. }) {
            self.card_type = TaskCardType::Active {
                activity_entries: Vec::new(),
                pause_delete_buttons: "Pause | Delete".to_string(),
            };
        }

        self.needs_redraw = true;

        loser_session
    }

    pub fn process_task_event_for_session(
        &mut self,
        session_id: &str,
        event: SessionEvent,
        settings: &Settings,
    ) {
        if self.arena.is_some() {
            self.process_task_event_arena(session_id, event, settings);
        } else if let Some(ref winner_sid) = self.collapsed_winner_session_id {
            // After arena collapse, only process events from the winning session.
            // The loser's broadcast channel may still deliver in-flight events
            // (especially Status(Cancelled/Stopped)) which would corrupt the
            // winner's card state if processed blindly.
            if session_id == winner_sid {
                self.process_task_event(event, settings);
            } else {
                trace!(
                    "Ignoring post-collapse event from loser session {} on task {}: {:?}",
                    session_id, self.id, event
                );
            }
        } else {
            self.process_task_event(event, settings);
        }
    }

    /// Process a SessionEvent directly on this task card
    /// This is the core event processing logic that can be called directly
    pub fn process_task_event(&mut self, event: SessionEvent, settings: &Settings) {
        trace!(
            "Processing task event directly on active task {}: {:?}",
            self.id, event
        );

        // Reprompt resumes are not always accompanied by clean "Working(...)" log lines.
        // Promote explicit input/tool-start events back to running immediately.
        if self.task.state == TaskState::Paused
            && matches!(
                &event,
                SessionEvent::UserInput { .. }
                    | SessionEvent::ToolUse { .. }
                    | SessionEvent::SandboxCommandStarted { .. }
                    | SessionEvent::CommandStart { .. }
            )
        {
            self.apply_status_update(TaskState::Running);
        }

        // Handle TurnComplete events to accumulate token usage
        if let SessionEvent::TurnComplete {
            input_tokens,
            output_tokens,
            ..
        } = &event
        {
            debug!(
                "Accumulating token usage for task {}: input={}, output={}",
                self.id, input_tokens, output_tokens
            );
            self.token_usage.handle_turn_complete(*input_tokens, *output_tokens);
            self.needs_redraw = true;
        }

        // Handle workspace preparation event to store working directory and repo metadata.
        if let SessionEvent::WorkspacePrepared { working_dir, .. } = &event {
            debug!(
                "Updating working directory for task {}: {:?}",
                self.id, working_dir
            );
            self.task.working_dir = Some(working_dir.clone());

            // Keep metadata.repository in sync with the actual working directory.
            let repo_label = repo_label_from_path(working_dir);
            if self.metadata.repository != repo_label {
                self.metadata.repository = repo_label;
            }
            self.needs_redraw = true;
        }

        // Detect branch switches from sandbox commands (the full shell command string
        // submitted via the ACP terminal/create API).
        if let SessionEvent::SandboxCommandStarted { command, cwd, .. } = &event {
            if let Some(branch) = detect_branch_from_command(command) {
                debug!("Branch switch detected for task {}: {}", self.id, branch);
                self.metadata.branch = branch.clone();
                self.info.source_branch = Some(branch);
                self.needs_redraw = true;
            }
            // Update repository if cwd changed (agent may cd into a different repo).
            if let Some(dir) = cwd {
                let repo_label = repo_label_from_path(dir);
                if self.metadata.repository != repo_label {
                    debug!("Working dir changed for task {}: {}", self.id, repo_label);
                    self.metadata.repository = repo_label;
                    self.needs_redraw = true;
                }
            }
        }

        // Detect branch switches from fine-grained command-trace events (already
        // tokenised into executable + args by the kernel shim).
        if let SessionEvent::CommandStart {
            executable,
            args,
            cwd,
            ..
        } = &event
        {
            if let Some(branch) = detect_branch_from_args(executable, args) {
                debug!(
                    "Branch switch detected (cmdtrace) for task {}: {}",
                    self.id, branch
                );
                self.metadata.branch = branch.clone();
                self.info.source_branch = Some(branch);
                self.needs_redraw = true;
            }
            // Update repository if cwd changed.
            if let Some(dir_str) = cwd {
                let dir = std::path::PathBuf::from(dir_str);
                let repo_label = repo_label_from_path(&dir);
                if self.metadata.repository != repo_label {
                    debug!(
                        "Working dir changed (cmdtrace) for task {}: {}",
                        self.id, repo_label
                    );
                    self.metadata.repository = repo_label;
                    self.needs_redraw = true;
                }
            }
        }

        // Detect branch switches from ToolUse events (Bash/shell tool invocations).
        // This is the primary detection path for TUI dashboards: ToolUse events
        // arrive via the broadcast channel (convert_api_session_event), whereas
        // SandboxCommandStarted / CommandStart events are emitted through separate
        // channels (AcpSession internal sinks, CommandTraceBridge) that never reach
        // the TUI's broadcast receiver.
        if let SessionEvent::ToolUse {
            tool_name,
            tool_args,
            ..
        } = &event
        {
            if is_bash_like_tool(tool_name) {
                if let Some(command) = tool_args.get("command").and_then(|v| v.as_str()) {
                    if let Some(branch) = detect_branch_from_command(command) {
                        debug!(
                            "Branch switch detected (ToolUse) for task {}: {}",
                            self.id, branch
                        );
                        self.metadata.branch = branch.clone();
                        self.info.source_branch = Some(branch);
                        self.needs_redraw = true;
                    }
                }
            }
        }

        // Track recent output for display on completed cards.
        // Strip ANSI escape sequences from log messages before storing: raw ANSI
        // codes rendered by Paragraph::new() appear as garbled visible text.
        if let SessionEvent::Log { message, .. } = &event {
            push_trimmed(
                &mut self.recent_output,
                sanitize_display_text(message, None),
                settings.activity_rows(),
            );
        }

        // Handle status changes that affect the entire task
        if let SessionEvent::Status { status, ts, .. } = &event {
            let incoming_state = *status;
            let current_state = self.task.state;

            // Track timing for non-arena cards (mirrors ArenaSideViewModel logic).
            if incoming_state == TaskState::Running && self.started_at.is_none() {
                self.started_at = Some(*ts);
            }
            let is_terminal = matches!(
                incoming_state,
                TaskState::Completed
                    | TaskState::Failed
                    | TaskState::Cancelled
                    | TaskState::Stopped
            );

            // Track running/idle time: accumulate running duration on exit from Running.
            if incoming_state == TaskState::Running && self.last_running_start.is_none() {
                self.last_running_start = Some(*ts);
            } else if incoming_state != TaskState::Running {
                if let Some(start) = self.last_running_start.take() {
                    let segment = ts.signed_duration_since(start);
                    if segment > chrono::Duration::zero() {
                        self.cumulative_running += segment;
                    }
                }
            }

            if is_terminal {
                self.stopped_at = Some(*ts);
            }
            // On reprompt (Paused→Running transition), clear stopped_at.
            if incoming_state == TaskState::Running && self.stopped_at.is_some() {
                self.stopped_at = None;
            }

            let is_final_state = |s: TaskState| {
                matches!(
                    s,
                    TaskState::Completed
                        | TaskState::Failed
                        | TaskState::Cancelled
                        | TaskState::Merged
                )
            };

            // Be defensive against out-of-order status events:
            // once we reach a final state, don't allow later non-final updates to "resurrect" the task.
            let desired_state = if is_final_state(current_state) {
                match (current_state, incoming_state) {
                    (TaskState::Merged, _) => TaskState::Merged,
                    (
                        TaskState::Completed | TaskState::Failed | TaskState::Cancelled,
                        TaskState::Merged,
                    ) => TaskState::Merged,
                    _ => current_state,
                }
            } else {
                incoming_state
            };

            if self.task.state != desired_state {
                self.task.state = desired_state;
                self.needs_redraw = true;
            }
            if self.metadata.state != desired_state {
                self.metadata.state = desired_state;
                self.needs_redraw = true;
            }

            if is_final_state(desired_state) {
                let new_card_type = match desired_state {
                    TaskState::Completed | TaskState::Failed | TaskState::Cancelled => {
                        TaskCardType::Completed {
                            delivery_indicators: match desired_state {
                                TaskState::Failed => "Failed".to_string(),
                                TaskState::Cancelled => "Cancelled".to_string(),
                                _ => String::new(),
                            },
                        }
                    }
                    TaskState::Merged => TaskCardType::Merged {
                        delivery_indicators: String::new(),
                    },
                    _ => unreachable!("Final state must map to Completed or Merged card type"),
                };
                if self.card_type != new_card_type {
                    self.card_type = new_card_type;
                    self.needs_redraw = true;
                }
                return; // Don't process as activity entry since card is no longer active
            }

            // Ensure non-final tasks stay in the active card type.
            if !matches!(self.card_type, TaskCardType::Active { .. }) {
                self.card_type = TaskCardType::Active {
                    activity_entries: Vec::new(),
                    pause_delete_buttons: "Pause | Delete".to_string(),
                };
                self.needs_redraw = true;
            }
        }

        // Accumulate token estimates for non-arena cards (same heuristic as arena).
        //
        // Input tokens = data flowing INTO the model's context (tool outputs, command
        // results, user messages). Output tokens = data the model GENERATES (thoughts,
        // log messages, tool call arguments).
        //
        // Important: The LocalTaskManager only emits `Log` and `Status` events through
        // its broadcast channel (all PTY output → Log). Rich event types like
        // SandboxCommandCompleted, ToolResult, CommandChunk, and UserInput are only
        // available when the ACP bridge is active. To ensure input token estimates are
        // non-zero for local PTY agents, Log events count toward BOTH input and output:
        // agent PTY output interleaves model reasoning with tool/command results that
        // get fed back into context.
        match &event {
            SessionEvent::SandboxCommandCompleted { stats, .. } => {
                // Command output (stdout+stderr) is fed back to the agent as tool
                // result context — count as input tokens.
                let est = stats
                    .estimated_tokens
                    .map(|t| t as u64)
                    .unwrap_or_else(|| (stats.stdout_bytes as u64 + stats.stderr_bytes as u64) / 4);
                self.estimated_input_tokens = self.estimated_input_tokens.saturating_add(est);
            }
            SessionEvent::ToolResult { tool_output, .. } => {
                // Tool output bytes / 4 as approximate input tokens
                // (the agent reads tool output as part of its context).
                let approx_tokens = (tool_output.len() as u64) / 4;
                self.estimated_input_tokens =
                    self.estimated_input_tokens.saturating_add(approx_tokens);
            }
            SessionEvent::Thought { thought, .. } => {
                // Thought text represents model output — count as output tokens.
                let approx_tokens = (thought.len() as u64) / 4;
                self.estimated_output_tokens =
                    self.estimated_output_tokens.saturating_add(approx_tokens);
            }
            SessionEvent::Log { message, .. } => {
                // Log events carry raw PTY output (terminal text written by
                // the agent). This is model OUTPUT — the agent's reasoning,
                // tool calls, and status messages visible on screen.
                // Input tokens (context fed TO the model: user prompts, tool
                // results) are tracked by dedicated event types (UserInput,
                // ToolResult, SandboxCommandCompleted, CommandChunk) and cannot
                // be inferred from terminal output alone.
                let approx_tokens = (message.len() as u64) / 4;
                self.estimated_output_tokens =
                    self.estimated_output_tokens.saturating_add(approx_tokens);
            }
            SessionEvent::UserInput { content, .. } => {
                // User prompts are model input context — count as input tokens.
                let approx_tokens = (content.len() as u64) / 4;
                self.estimated_input_tokens =
                    self.estimated_input_tokens.saturating_add(approx_tokens);
            }
            SessionEvent::ToolUse { tool_args, .. } => {
                // Tool call arguments are generated by the model — count as output
                // tokens. (The model decides what arguments to pass to tools.)
                let approx_tokens = (tool_args.to_string().len() as u64) / 4;
                self.estimated_output_tokens =
                    self.estimated_output_tokens.saturating_add(approx_tokens);
            }
            SessionEvent::CommandChunk { data, .. } => {
                // Raw command output bytes from the trace shim. This data is read
                // by the agent as tool/command results — count as input tokens.
                let approx_tokens = (data.len() as u64) / 4;
                self.estimated_input_tokens =
                    self.estimated_input_tokens.saturating_add(approx_tokens);
            }
            _ => {}
        }

        // Rate-limit ToolUse events to prevent event floods from overwhelming the UI.
        // The heuristic PTY buffer scanner (now removed) could emit thousands of duplicate
        // ToolUse events per second; this guard caps them to ~10/sec per tool name as
        // defense-in-depth. Events from different tools are never throttled.
        if let SessionEvent::ToolUse { tool_name, .. } = &event {
            let now = std::time::Instant::now();
            if let Some((last_name, last_time)) = &self.last_tool_use_event {
                if last_name == tool_name
                    && now.duration_since(*last_time) < std::time::Duration::from_millis(100)
                {
                    return;
                }
            }
            self.last_tool_use_event = Some((tool_name.clone(), now));
        }

        // Only process activity entries if the task is still active
        if let TaskCardType::Active {
            ref mut activity_entries,
            ..
        } = self.card_type
        {
            if process_activity_event(activity_entries, &event, settings.activity_rows()) {
                self.needs_redraw = true;
            }
        }
    }

    fn process_task_event_arena(
        &mut self,
        session_id: &str,
        event: SessionEvent,
        settings: &Settings,
    ) {
        debug!(
            "Processing arena task event on {} for session {}: {:?}",
            self.id, session_id, event
        );

        if matches!(
            &event,
            SessionEvent::UserInput { .. }
                | SessionEvent::ToolUse { .. }
                | SessionEvent::SandboxCommandStarted { .. }
                | SessionEvent::CommandStart { .. }
        ) {
            if let Some(arena) = self.arena.as_mut() {
                let side = arena
                    .side_for_session_id(session_id)
                    .or_else(|| arena.assign_unbound_session(session_id));
                if let Some(side) = side {
                    let side_vm = match side {
                        ArenaSide::Left => &mut arena.left,
                        ArenaSide::Right => &mut arena.right,
                    };
                    // In interactive mode, a UserInput/ToolUse event while Paused
                    // means the agent was reprompted — resume to Running.
                    // In non-interactive mode, Paused should not resume (agents
                    // run to completion without reprompting).
                    if !settings.arena_non_interactive() && side_vm.state == TaskState::Paused {
                        side_vm.state = clamp_status_update(side_vm.state, TaskState::Running);
                    }
                }

                let derived = derive_arena_card_state(arena, settings);
                self.apply_status_update(derived);
            }
        }

        // Detect branch and repository changes from arena side events.
        // Arena cards share a single metadata display, so whichever side
        // switches branch/repo updates the card-level metadata.
        if let SessionEvent::WorkspacePrepared { working_dir, .. } = &event {
            let repo_label = repo_label_from_path(working_dir);
            if self.metadata.repository != repo_label {
                self.metadata.repository = repo_label;
                self.needs_redraw = true;
            }
        }
        if let SessionEvent::SandboxCommandStarted { command, cwd, .. } = &event {
            if let Some(branch) = detect_branch_from_command(command) {
                debug!(
                    "Branch switch detected (arena) for task {}: {}",
                    self.id, branch
                );
                self.metadata.branch = branch.clone();
                self.info.source_branch = Some(branch);
                self.needs_redraw = true;
            }
            if let Some(dir) = cwd {
                let repo_label = repo_label_from_path(dir);
                if self.metadata.repository != repo_label {
                    debug!(
                        "Working dir changed (arena) for task {}: {}",
                        self.id, repo_label
                    );
                    self.metadata.repository = repo_label;
                    self.needs_redraw = true;
                }
            }
        }
        if let SessionEvent::CommandStart {
            executable,
            args,
            cwd,
            ..
        } = &event
        {
            if let Some(branch) = detect_branch_from_args(executable, args) {
                debug!(
                    "Branch switch detected (arena cmdtrace) for task {}: {}",
                    self.id, branch
                );
                self.metadata.branch = branch.clone();
                self.info.source_branch = Some(branch);
                self.needs_redraw = true;
            }
            if let Some(dir_str) = cwd {
                let dir = std::path::PathBuf::from(dir_str);
                let repo_label = repo_label_from_path(&dir);
                if self.metadata.repository != repo_label {
                    debug!(
                        "Working dir changed (arena cmdtrace) for task {}: {}",
                        self.id, repo_label
                    );
                    self.metadata.repository = repo_label;
                    self.needs_redraw = true;
                }
            }
        }

        // Detect branch switches from ToolUse events in arena mode.
        // Same rationale as the non-arena path: ToolUse events reach the TUI
        // broadcast channel while SandboxCommandStarted / CommandStart do not.
        if let SessionEvent::ToolUse {
            tool_name,
            tool_args,
            ..
        } = &event
        {
            if is_bash_like_tool(tool_name) {
                if let Some(command) = tool_args.get("command").and_then(|v| v.as_str()) {
                    if let Some(branch) = detect_branch_from_command(command) {
                        debug!(
                            "Branch switch detected (arena ToolUse) for task {}: {}",
                            self.id, branch
                        );
                        self.metadata.branch = branch.clone();
                        self.info.source_branch = Some(branch);
                        self.needs_redraw = true;
                    }
                }
            }
        }

        if let Some(line) = summarize_event_for_dashboard(&event) {
            // Arena panes use a larger buffer than the default activity_rows()
            // so that completed/dead agents have scrollable output history.
            // The dashboard render clips to the visible pane height; the extra
            // lines exist solely for scroll-back.
            const ARENA_OUTPUT_BUFFER: usize = 10_000;
            if let Some(arena) = self.arena.as_mut() {
                let side = arena
                    .side_for_session_id(session_id)
                    .or_else(|| arena.assign_unbound_session(session_id));
                if let Some(side) = side {
                    let target = match side {
                        ArenaSide::Left => &mut arena.left.recent_output,
                        ArenaSide::Right => &mut arena.right.recent_output,
                    };
                    // Strip ANSI escape sequences before storing: raw codes
                    // appear as garbled text in ratatui Paragraph widgets.
                    push_trimmed(
                        target,
                        sanitize_display_text(&line, None),
                        ARENA_OUTPUT_BUFFER,
                    );
                    self.needs_redraw = true;
                }
            }
        }

        // Keep the global recent_output updated too (used by completed cards and tests).
        // Strip ANSI escape sequences: raw codes appear as garbled text in Paragraph::new().
        if let SessionEvent::Log { message, .. } = &event {
            push_trimmed(
                &mut self.recent_output,
                sanitize_display_text(message, None),
                settings.activity_rows(),
            );
        }

        // Handle status events as per-session updates, then derive an overall task state.
        if let SessionEvent::Status { status, ts, .. } = &event {
            if let Some(arena) = self.arena.as_mut() {
                let side = arena
                    .side_for_session_id(session_id)
                    .or_else(|| arena.assign_unbound_session(session_id));
                if let Some(side) = side {
                    let side_vm = match side {
                        ArenaSide::Left => &mut arena.left,
                        ArenaSide::Right => &mut arena.right,
                    };
                    side_vm.state = clamp_status_update(side_vm.state, *status);

                    // In non-interactive mode, Paused means the agent finished
                    // its single prompt — remap to Completed immediately.
                    if settings.arena_non_interactive() && side_vm.state == TaskState::Paused {
                        side_vm.state = TaskState::Completed;
                    }

                    // Track timing: record when the agent first starts running.
                    if *status == TaskState::Running && side_vm.started_at.is_none() {
                        side_vm.started_at = Some(*ts);
                    }
                    // Record when the agent reaches a terminal state.
                    // In non-interactive mode, Paused→Completed also counts as
                    // terminal (checked via the post-remap `side_vm.state`).
                    let is_terminal = matches!(
                        side_vm.state,
                        TaskState::Completed
                            | TaskState::Failed
                            | TaskState::Cancelled
                            | TaskState::Stopped
                    );

                    // Track running/idle time: accumulate running duration on exit.
                    if side_vm.state == TaskState::Running && side_vm.last_running_start.is_none() {
                        side_vm.last_running_start = Some(*ts);
                    } else if side_vm.state != TaskState::Running {
                        if let Some(start) = side_vm.last_running_start.take() {
                            let segment = ts.signed_duration_since(start);
                            if segment > chrono::Duration::zero() {
                                side_vm.cumulative_running += segment;
                            }
                        }
                    }

                    if is_terminal {
                        side_vm.stopped_at = Some(*ts);
                    }
                    // On reprompt (Paused→Running transition), clear stopped_at.
                    // Only applies in interactive mode — non-interactive agents
                    // never resume from Paused.
                    if !settings.arena_non_interactive()
                        && *status == TaskState::Running
                        && side_vm.stopped_at.is_some()
                    {
                        side_vm.stopped_at = None;
                    }

                    // Detect silent failure: agent reached Completed without
                    // ever starting or producing output. This typically means
                    // it failed during launch (e.g., missing credentials,
                    // auth error). Remap to Failed so the user sees the problem.
                    if side_vm.state == TaskState::Completed
                        && side_vm.started_at.is_none()
                        && side_vm.recent_output.is_empty()
                    {
                        side_vm.state = TaskState::Failed;
                        side_vm.recent_output.push_back(format!(
                            "Agent {} never responded — check credentials or configuration",
                            side_vm.agent.display_name()
                        ));
                    }
                }

                let derived = derive_arena_card_state(arena, settings);
                self.apply_status_update(derived);

                // Mark battle_complete when a non-interactive arena reaches a
                // terminal state. This drives a distinct "Battle Complete" visual
                // in the dashboard view, separate from normal task completion.
                if settings.arena_non_interactive()
                    && matches!(
                        derived,
                        TaskState::Completed | TaskState::Failed | TaskState::Merged
                    )
                    && self.arena.is_some()
                {
                    self.battle_complete = true;
                }
            }

            // Both modes now persist both sides — no arena collapse.
            return;
        }

        // Accumulate token estimates from sandbox command completions, tool results,
        // and agent thoughts. Uses the same heuristics as non-arena cards.
        //
        // Input = data the model reads (command output, tool results, user messages).
        // Output = data the model generates (thoughts, log messages, tool call args).
        if let Some(arena) = self.arena.as_mut() {
            let side = arena
                .side_for_session_id(session_id)
                .or_else(|| arena.assign_unbound_session(session_id));
            if let Some(side) = side {
                let side_vm = match side {
                    ArenaSide::Left => &mut arena.left,
                    ArenaSide::Right => &mut arena.right,
                };
                match &event {
                    SessionEvent::SandboxCommandCompleted { stats, .. } => {
                        // Command output fed back to the agent — input tokens.
                        let est = stats.estimated_tokens.map(|t| t as u64).unwrap_or_else(|| {
                            (stats.stdout_bytes as u64 + stats.stderr_bytes as u64) / 4
                        });
                        side_vm.estimated_input_tokens =
                            side_vm.estimated_input_tokens.saturating_add(est);
                    }
                    SessionEvent::ToolResult { tool_output, .. } => {
                        // Tool output read by the agent — input tokens.
                        let approx_tokens = (tool_output.len() as u64) / 4;
                        side_vm.estimated_input_tokens =
                            side_vm.estimated_input_tokens.saturating_add(approx_tokens);
                    }
                    SessionEvent::Thought { thought, .. } => {
                        // Model reasoning output — output tokens.
                        let approx_tokens = (thought.len() as u64) / 4;
                        side_vm.estimated_output_tokens =
                            side_vm.estimated_output_tokens.saturating_add(approx_tokens);
                    }
                    SessionEvent::Log { message, .. } => {
                        // PTY output = model output tokens (see non-arena comment).
                        let approx_tokens = (message.len() as u64) / 4;
                        side_vm.estimated_output_tokens =
                            side_vm.estimated_output_tokens.saturating_add(approx_tokens);
                    }
                    SessionEvent::UserInput { content, .. } => {
                        // User prompts — input tokens.
                        let approx_tokens = (content.len() as u64) / 4;
                        side_vm.estimated_input_tokens =
                            side_vm.estimated_input_tokens.saturating_add(approx_tokens);
                    }
                    SessionEvent::ToolUse { tool_args, .. } => {
                        // Tool call arguments (model-generated) — output tokens.
                        let approx_tokens = (tool_args.to_string().len() as u64) / 4;
                        side_vm.estimated_output_tokens =
                            side_vm.estimated_output_tokens.saturating_add(approx_tokens);
                    }
                    SessionEvent::CommandChunk { data, .. } => {
                        // Raw command output read by the agent — input tokens.
                        let approx_tokens = (data.len() as u64) / 4;
                        side_vm.estimated_input_tokens =
                            side_vm.estimated_input_tokens.saturating_add(approx_tokens);
                    }
                    _ => {}
                }
            }
        }

        // For non-status events, update aggregated activity entries (best-effort) if still active.
        if matches!(
            self.task.state,
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Merged
        ) {
            return;
        }

        // Rate-limit ToolUse events (defense-in-depth, same as process_task_event)
        if let SessionEvent::ToolUse { tool_name, .. } = &event {
            let now = std::time::Instant::now();
            if let Some((last_name, last_time)) = &self.last_tool_use_event {
                if last_name == tool_name
                    && now.duration_since(*last_time) < std::time::Duration::from_millis(100)
                {
                    return;
                }
            }
            self.last_tool_use_event = Some((tool_name.clone(), now));
        }

        if !matches!(self.card_type, TaskCardType::Active { .. }) {
            self.card_type = TaskCardType::Active {
                activity_entries: Vec::new(),
                pause_delete_buttons: "Pause | Delete".to_string(),
            };
            self.needs_redraw = true;
        }

        if let TaskCardType::Active {
            ref mut activity_entries,
            ..
        } = self.card_type
        {
            if process_activity_event(activity_entries, &event, settings.activity_rows()) {
                self.needs_redraw = true;
            }
        }
    }

    fn apply_status_update(&mut self, desired_state: TaskState) {
        let is_final_state = |s: TaskState| {
            matches!(
                s,
                TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Merged
            )
        };

        let current_state = self.task.state;
        let incoming_state = desired_state;

        // Be defensive against out-of-order status events:
        // once we reach a final state, don't allow later non-final updates to "resurrect" the task.
        let desired_state = if is_final_state(current_state) {
            match (current_state, incoming_state) {
                (TaskState::Merged, _) => TaskState::Merged,
                (
                    TaskState::Completed | TaskState::Failed | TaskState::Cancelled,
                    TaskState::Merged,
                ) => TaskState::Merged,
                _ => current_state,
            }
        } else {
            incoming_state
        };

        if self.task.state != desired_state {
            self.task.state = desired_state;
            self.needs_redraw = true;
        }
        if self.metadata.state != desired_state {
            self.metadata.state = desired_state;
            self.needs_redraw = true;
        }

        if is_final_state(desired_state) {
            let new_card_type = match desired_state {
                TaskState::Completed | TaskState::Failed | TaskState::Cancelled => {
                    TaskCardType::Completed {
                        delivery_indicators: match desired_state {
                            TaskState::Failed => "Failed".to_string(),
                            TaskState::Cancelled => "Cancelled".to_string(),
                            _ => String::new(),
                        },
                    }
                }
                TaskState::Merged => TaskCardType::Merged {
                    delivery_indicators: String::new(),
                },
                _ => unreachable!("Final state must map to Completed or Merged card type"),
            };
            if self.card_type != new_card_type {
                self.card_type = new_card_type;
                self.needs_redraw = true;
            }
            return;
        }

        // Ensure non-final tasks stay in the active card type.
        if !matches!(self.card_type, TaskCardType::Active { .. }) {
            self.card_type = TaskCardType::Active {
                activity_entries: Vec::new(),
                pause_delete_buttons: "Pause | Delete".to_string(),
            };
            self.needs_redraw = true;
        }
    }

    /// Check if this task card needs to be redrawn
    pub fn needs_redraw(&self) -> bool {
        self.needs_redraw
    }

    /// Clear the needs_redraw flag (call after redrawing)
    pub fn clear_needs_redraw(&mut self) {
        self.needs_redraw = false;
    }

    /// Scroll an arena side's output pane.
    ///
    /// `lines` > 0 scrolls up (back in history), `lines` < 0 scrolls down
    /// (towards the tail). The offset is clamped to the available history.
    pub fn scroll_arena_output(&mut self, side: ArenaSide, lines: isize) {
        let arena = match self.arena.as_mut() {
            Some(a) => a,
            None => return,
        };
        let side_vm = match side {
            ArenaSide::Left => &mut arena.left,
            ArenaSide::Right => &mut arena.right,
        };
        let max_offset = side_vm.recent_output.len().saturating_sub(1);
        let new_offset = if lines > 0 {
            side_vm.scroll_offset.saturating_add(lines as usize).min(max_offset)
        } else {
            side_vm.scroll_offset.saturating_sub(lines.unsigned_abs())
        };
        if new_offset != side_vm.scroll_offset {
            side_vm.scroll_offset = new_offset;
            self.needs_redraw = true;
        }
    }
}

/// The line a finished tool's card shows: the first line of what the command
/// printed, or `Completed` for an output with no line.
///
/// A Codex shell result starts with a header the model reads (`Chunk ID:`,
/// `Wall time:`, … then `Output:`); the command's own output follows it, so
/// the card shows that output's first line rather than the header's. A path
/// the command printed first is then on the card, where its mark can be
/// clicked (`specs/Clickable-Identifiers.md` CLK-AREQ1).
fn tool_output_first_line(output: &str) -> String {
    let printed = ah_agents::codex_session::tool_output::split_exec_result(output)
        .map_or(output, |parts| parts.output);
    printed.lines().next().map_or_else(
        || crate::l10n::tr(&ah_l10n::t!("Completed", ctx = "tool card output line")),
        str::to_string,
    )
}

/// Process a SessionEvent to update activity rows, using the production
/// wall-clock for any `Instant` captured during the event handling.
///
/// This is the entry point used by callers that do not need a deterministic
/// time source (production code paths and tests that only inspect activity
/// row structure rather than rendered elapsed-time strings).
///
/// Callers that need deterministic time (notably the scenario snapshot
/// runner) should use [`process_activity_event_with_clock`] and pass a
/// [`crate::clock::ManualClock`].
pub fn process_activity_event(
    activity_entries: &mut Vec<AgentActivityRow>,
    event: &SessionEvent,
    max_rows: usize,
) -> bool {
    process_activity_event_with_clock(activity_entries, event, max_rows, &SystemClock)
}

/// Process a SessionEvent to update activity rows, using `clock` as the
/// source of every `Instant` captured during the event handling
/// (`start_time`, `end_time`, optimistic input timestamps).
///
/// Returns true if the rows were modified (requiring a redraw).
pub fn process_activity_event_with_clock(
    activity_entries: &mut Vec<AgentActivityRow>,
    event: &SessionEvent,
    max_rows: usize,
    clock: &dyn Clock,
) -> bool {
    let mut modified = false;

    match event {
        SessionEvent::Thought { thought, .. } => {
            // Skip empty thoughts as they provide no value in the UI
            if thought.trim().is_empty() {
                tracing::debug!("Skipping empty Thought event");
                return modified;
            }

            // Debug: log when we receive a thought event
            tracing::debug!(
                "Received Thought event (len={}): {:?}",
                thought.len(),
                &thought[..thought.len().min(100)]
            );

            // Add new thought entry
            let activity_entry = AgentActivityRow::AgentThought {
                thought: thought.clone(),
            };
            activity_entries.push(activity_entry);

            // Debug: log activity_entries count after adding
            tracing::debug!(
                "Activity entries count after adding thought: {}",
                activity_entries.len()
            );

            modified = true;
        }
        SessionEvent::FileEdit {
            file_path,
            lines_added,
            lines_removed,
            description,
            ..
        } => {
            // Add new file edit entry
            let activity_entry = AgentActivityRow::AgentEdit {
                file_path: file_path.clone(),
                lines_added: *lines_added,
                lines_removed: *lines_removed,
                description: description.clone(),
            };
            activity_entries.push(activity_entry);
            modified = true;
        }
        SessionEvent::ToolUse {
            tool_name,
            tool_args,
            tool_execution_id,
            status,
            ..
        } => {
            // Add new tool use entry, carrying the actual command line for
            // shell/bash-like tools so the RAN card renders the real command
            // (`$ echo …`) instead of just the tool name (`$ Bash`).
            let activity_entry = AgentActivityRow::ToolUse {
                tool_name: tool_name.clone(),
                command: command_from_tool_args(tool_name, tool_args),
                tool_execution_id: tool_execution_id.clone(),
                last_line: None,
                completed: false,
                status: *status,
                pipeline: None,
                start_time: clock.now(),
                end_time: None,
            };
            activity_entries.push(activity_entry);
            modified = true;
        }
        SessionEvent::Log {
            message,
            tool_execution_id: Some(tool_exec_id),
            ..
        } => {
            // Update existing tool use entry with log message as last_line
            if let Some(AgentActivityRow::ToolUse {
                tool_execution_id: _,
                ref mut last_line,
                ..
            }) = activity_entries.iter_mut().rev().find(|entry| {
                matches!(entry, AgentActivityRow::ToolUse { tool_execution_id: exec_id, .. } if exec_id == tool_exec_id)
            }) {
                *last_line = Some(message.clone());
                modified = true;
            } else {
                debug!("Log message for unknown tool execution ID: {}", tool_exec_id);
            }
        }
        SessionEvent::Log {
            message,
            tool_execution_id: None,
            level,
            ..
        } => {
            // Add general log messages as activity entries
            use ah_domain_types::task::LogLevel;
            let activity_entry = match level {
                LogLevel::Error => AgentActivityRow::AgentThought {
                    thought: format!("Error: {}", message),
                },
                LogLevel::Warn => AgentActivityRow::AgentThought {
                    thought: format!("Warning: {}", message),
                },
                LogLevel::Info => AgentActivityRow::AgentThought {
                    thought: message.clone(),
                },
                LogLevel::Debug | LogLevel::Trace => AgentActivityRow::AgentThought {
                    thought: format!("Debug: {}", message),
                },
            };
            activity_entries.push(activity_entry);
            modified = true;
        }
        SessionEvent::ToolResult {
            tool_name: _,
            tool_output,
            tool_execution_id,
            status: result_status,
            ..
        } => {
            // Update existing tool use entry to mark as completed
            if let Some(AgentActivityRow::ToolUse {
                ref mut completed,
                ref mut last_line,
                ref mut status,
                ref mut end_time,
                ..
            }) = activity_entries.iter_mut().rev().find(|entry| {
                matches!(entry, AgentActivityRow::ToolUse { tool_execution_id: exec_id, .. } if exec_id == tool_execution_id)
            }) {
                *completed = true;
                *status = *result_status;
                // Record completion time for static timestamp display
                *end_time = Some(clock.now());
                // The output's first line, unless the call already streamed one.
                if last_line.is_none() {
                    *last_line = Some(tool_output_first_line(tool_output));
                }
                modified = true;
            } else {
                debug!(
                    "Tool result for unknown tool execution ID: {}",
                    tool_execution_id
                );
            }
        }
        SessionEvent::Status { .. } => {
            // Status events are handled by the caller or ignored for activity rows
        }
        SessionEvent::UserInput {
            author, content, ..
        } => {
            // What the agent's harness sent as the user's turn and the native
            // client never shows is not the user's card; a slash command is
            // shown as the user typed it (AAT-AREQ5).
            let Some(shown) = native_user_input(content) else {
                return modified;
            };
            let content = &shown;
            // Check if we have an unconfirmed user input with the same content
            // If so, mark it as confirmed instead of adding a new row
            let mut found_unconfirmed = false;
            if let Some(AgentActivityRow::UserInput {
                author: existing_author,
                content: existing_content,
                confirmed,
                ..
            }) = activity_entries.last_mut()
            {
                if !*confirmed {
                    // Check for exact match first (fast path)
                    let is_match = if existing_content == content {
                        true
                    } else {
                        // Fuzzy match content if exact match fails
                        // We ignore author for fuzzy matching as we cannot rely on it being consistent
                        // (e.g. "YOU" vs "User" vs specific name)
                        let max_len = std::cmp::max(existing_content.len(), content.len());
                        if max_len > 0 {
                            let distance = strsim::levenshtein(existing_content, content);
                            let similarity = 1.0 - (distance as f64 / max_len as f64);
                            similarity >= 0.95
                        } else {
                            false
                        }
                    };

                    if is_match {
                        *confirmed = true;
                        // Update content/author to match the server's version
                        if existing_content != content {
                            *existing_content = content.clone();
                        }
                        if existing_author != author {
                            *existing_author = author.clone();
                        }
                        found_unconfirmed = true;
                        modified = true;
                    }
                }
            }

            if !found_unconfirmed {
                let activity_entry = AgentActivityRow::UserInput {
                    author: author.clone(),
                    content: content.clone(),
                    input_type: InputType::default(), // Default to Text; audio detection TODO
                    confirmed: true,
                    timestamp: clock.now(),
                };
                activity_entries.push(activity_entry);
                modified = true;
            }
        }
        SessionEvent::SandboxCommandStarted {
            execution_id,
            command,
            ..
        } => {
            // Add sandbox command as a tool use entry
            let activity_entry = AgentActivityRow::ToolUse {
                tool_name: "sandbox".to_string(),
                command: None,
                tool_execution_id: execution_id.clone(),
                last_line: Some(command.clone()),
                completed: false,
                status: ah_domain_types::ToolStatus::Started,
                pipeline: None,
                start_time: clock.now(),
                end_time: None,
            };
            activity_entries.push(activity_entry);
            modified = true;
        }
        SessionEvent::SandboxCommandCompleted {
            execution_id,
            exit_code,
            pipeline_status,
            ..
        } => {
            // Update existing sandbox command entry to mark as completed
            // and populate pipeline metadata if available
            if let Some(AgentActivityRow::ToolUse {
                ref mut completed,
                ref mut status,
                ref mut last_line,
                ref mut pipeline,
                ref mut end_time,
                ..
            }) = activity_entries.iter_mut().rev().find(|entry| {
                matches!(entry, AgentActivityRow::ToolUse { tool_execution_id: exec_id, .. } if exec_id == execution_id)
            }) {
                *completed = true;
                *status = if exit_code == &Some(0) {
                    ah_domain_types::ToolStatus::Completed
                } else {
                    ah_domain_types::ToolStatus::Failed
                };
                // Record completion time for static timestamp display
                *end_time = Some(clock.now());
                if last_line.is_none() {
                    *last_line = Some(format!("exit code: {:?}", exit_code));
                }

                // Populate pipeline metadata from pipeline_status if available
                // This enables per-segment coloring in the RAN card (green=success, red=failure, gray=skipped)
                if let Some(statuses) = pipeline_status {
                    *pipeline = Some(PipelineMeta::from_pipeline_status(statuses));
                }

                modified = true;
            }
        }
        SessionEvent::FileRead { .. } => {
            // File read events are logged but don't produce activity rows
            // They are tracked for monitoring and debugging purposes
        }
        SessionEvent::RawAcpMessage { .. } => {
            // Raw ACP messages are infrastructure events not displayed in the activity log
            // They are used for passthrough in access point mode
        }
        SessionEvent::WorkspacePrepared { .. } => {
            // WorkspacePrepared is an internal event for tracking working directory
            // It doesn't need to be shown in the activity log
        }
        SessionEvent::SubAgent { .. }
        | SessionEvent::Delegation { .. }
        | SessionEvent::Orchestration { .. } => {
            // Harness events — not yet rendered as activity rows
        }
        SessionEvent::ContextFiles {
            kind, total_count, ..
        } => {
            activity_entries.push(AgentActivityRow::AgentThought {
                thought: format!("\u{1F4C4} {} files in context ({})", total_count, kind),
            });
            modified = true;
        }
        SessionEvent::CommandStart {
            execution_id,
            executable,
            args,
            pid,
            ..
        } => {
            // Fine-grained command start from the trace shim
            // Display as a tool use entry with the executable as the tool name
            let command_str = if args.is_empty() {
                executable.clone()
            } else {
                format!("{} {}", executable, args.join(" "))
            };
            let activity_entry = AgentActivityRow::ToolUse {
                tool_name: format!("cmd[{}]", pid),
                command: None,
                tool_execution_id: execution_id.clone(),
                last_line: Some(command_str),
                completed: false,
                status: ah_domain_types::ToolStatus::Started,
                pipeline: None,
                start_time: clock.now(),
                end_time: None,
            };
            activity_entries.push(activity_entry);
            modified = true;
        }
        SessionEvent::CommandChunk {
            execution_id,
            data,
            is_stderr,
            ..
        } => {
            // Update the corresponding command entry with the latest output line
            if let Some(AgentActivityRow::ToolUse {
                ref mut last_line, ..
            }) = activity_entries.iter_mut().rev().find(|entry| {
                matches!(entry, AgentActivityRow::ToolUse { tool_execution_id: exec_id, .. } if exec_id == execution_id)
            }) {
                // Convert bytes to string and get the last meaningful line
                let output = String::from_utf8_lossy(data);
                let prefix = if *is_stderr { "! " } else { "" };
                if let Some(line) = output.lines().rfind(|l| !l.is_empty()) {
                    *last_line = Some(format!("{}{}", prefix, line));
                    modified = true;
                }
            }
        }
        SessionEvent::CommandEnd {
            execution_id,
            exit_code,
            signal,
            ..
        } => {
            // Mark the command as completed
            if let Some(AgentActivityRow::ToolUse {
                ref mut completed,
                ref mut status,
                ref mut last_line,
                ref mut end_time,
                ..
            }) = activity_entries.iter_mut().rev().find(|entry| {
                matches!(entry, AgentActivityRow::ToolUse { tool_execution_id: exec_id, .. } if exec_id == execution_id)
            }) {
                *completed = true;
                // Record completion time for static timestamp display
                *end_time = Some(clock.now());
                *status = match (exit_code, signal) {
                    (Some(0), _) => ah_domain_types::ToolStatus::Completed,
                    (_, Some(sig)) => {
                        if last_line.is_none() {
                            *last_line = Some(format!("killed by signal {}", sig));
                        }
                        ah_domain_types::ToolStatus::Failed
                    }
                    (Some(code), None) => {
                        if last_line.is_none() {
                            *last_line = Some(format!("exit code: {}", code));
                        }
                        ah_domain_types::ToolStatus::Failed
                    }
                    (None, None) => ah_domain_types::ToolStatus::Failed,
                };
                modified = true;
            }
        }
        SessionEvent::FileWrite { .. } => {
            // FileWrite events are tracked for monitoring but don't produce activity rows
            // They could be accumulated into a file operations summary in the future
        }
        SessionEvent::AgentMessage {
            content,
            is_thinking,
            ..
        } => {
            // Agent messages from PTY stream processing are displayed as thoughts
            // Both thinking and user-facing messages appear in the activity log
            let formatted = if *is_thinking {
                format!("[thinking] {}", content)
            } else {
                content.clone()
            };
            let activity_entry = AgentActivityRow::AgentThought { thought: formatted };
            activity_entries.push(activity_entry);
            modified = true;
        }
        SessionEvent::Plan {
            entries,
            is_update,
            ts,
        } => {
            // Convert domain PlanEntry to view model PlanEntryVM
            let vm_entries: Vec<PlanEntryVM> = entries
                .iter()
                .map(|entry| {
                    let status = match entry.status {
                        ah_core::task_manager::PlanEntryStatus::Pending => PlanStatusVM::Pending,
                        ah_core::task_manager::PlanEntryStatus::InProgress => {
                            PlanStatusVM::InProgress
                        }
                        ah_core::task_manager::PlanEntryStatus::Completed => {
                            PlanStatusVM::Completed
                        }
                    };
                    // Priority is u32 where 1 = highest, so map accordingly
                    // 1 = High, 2 = Medium, 3+ = Low, None = Medium
                    let priority = match entry.priority {
                        Some(1) => PriorityVM::High,
                        Some(2) => PriorityVM::Medium,
                        None => PriorityVM::Medium,
                        _ => PriorityVM::Low,
                    };
                    PlanEntryVM {
                        content: entry.content.clone(),
                        status,
                        priority,
                    }
                })
                .collect();

            let activity_entry = AgentActivityRow::Plan {
                entries: vm_entries,
                is_update: *is_update,
                timestamp: Some(std::time::SystemTime::from(*ts)),
            };
            activity_entries.push(activity_entry);
            modified = true;
        }
        // Turn complete events don't produce activity rows
        SessionEvent::TurnComplete { .. } => {
            // These events could be displayed as status indicators in the future
        }
        // LLM request events are not displayed as activity rows yet
        SessionEvent::LlmRequest { .. } => {
            // TODO: render as LlmRequestCard in future milestone
        }
        SessionEvent::AgentQuestion {
            request,
            kind,
            prompt,
            options,
            ..
        } => {
            // Inline, answerable blocking-question card (Agent-Question-
            // Automation M7). Rendered with the blocked accent; answered in
            // place via the reused answer channel. Idempotent per request id:
            // a re-emit of the same park (e.g. on resume-from-dormant) updates
            // the existing row rather than stacking duplicates.
            if let Some(AgentActivityRow::AgentQuestion(existing)) =
                activity_entries.iter_mut().find(|entry| {
                    matches!(entry, AgentActivityRow::AgentQuestion(row) if row.request == *request)
                })
            {
                existing.kind = *kind;
                existing.prompt = prompt.clone();
                existing.options = options.clone();
                modified = true;
            } else {
                activity_entries.push(AgentActivityRow::AgentQuestion(AgentQuestionRow {
                    request: request.clone(),
                    kind: *kind,
                    prompt: prompt.clone(),
                    options: options.clone(),
                    cursor: 0,
                    selected: Vec::new(),
                    text: String::new(),
                    answer: None,
                }));
                modified = true;
            }
        }
        // Account events are session-header state (the bound-account badge
        // and the wait-out countdown, `RAR6`), not activity-log rows.
        SessionEvent::SessionAccount { .. } => {}
        // A priority change re-sorts the dashboard (Inbox-Prioritization M7);
        // it adds no row to the agent's activity.
        SessionEvent::PriorityChanged { .. } => {}
        // A usage record (LRC-AREQ1) feeds the usage ledger
        // (`AgentSessionViewModel::handle_session_event`); it adds no row.
        SessionEvent::LlmUsage { .. } => {}
        // Likewise the agent's session report (the lineage and the cost
        // popup's cross-check), and the published prevented-halts level
        // (PHM-AREQ1), which is the footer indicator's number that
        // `AgentSessionViewModel` adopts, never a row.
        SessionEvent::AgentSessionReport { .. }
        | SessionEvent::CostLineage { .. }
        | SessionEvent::PreventedHalts { .. } => {}
    };

    // Keep only the most recent N events
    let before_trim = activity_entries.len();
    while activity_entries.len() > max_rows {
        activity_entries.remove(0);
    }
    if before_trim > activity_entries.len() {
        debug!(
            "Trimmed {} activity entries to fit limit",
            before_trim - activity_entries.len()
        );
        modified = true;
    }

    modified
}

/// Append a line and trim the buffer to at most `max_rows` entries.
///
/// Uses `VecDeque::pop_front()` for O(1) removal instead of `Vec::drain()`
/// which is O(n) — critical when the buffer is 10,000+ lines.
fn push_trimmed(lines: &mut VecDeque<String>, line: String, max_rows: usize) {
    lines.push_back(line);
    while lines.len() > max_rows {
        lines.pop_front();
    }
}

fn clamp_status_update(current: TaskState, incoming: TaskState) -> TaskState {
    let is_final_state = |s: TaskState| {
        matches!(
            s,
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Merged
        )
    };

    // Final state lock: once completed/failed/cancelled/merged, only allow
    // transitions to Merged (which subsumes other final states).
    if is_final_state(current) {
        match (current, incoming) {
            (TaskState::Merged, _) => TaskState::Merged,
            (
                TaskState::Completed | TaskState::Failed | TaskState::Cancelled,
                TaskState::Merged,
            ) => TaskState::Merged,
            _ => current,
        }
    } else {
        // Prevent regression to early states (Queued/Provisioning) once the task
        // has progressed past them. Late-arriving out-of-order status events from
        // the broadcast channel can cause flaky Running→Provisioning transitions.
        // We intentionally allow Paused↔Running (reprompt cycle).
        let past_early = matches!(
            current,
            TaskState::Running
                | TaskState::Pausing
                | TaskState::Paused
                | TaskState::Resuming
                | TaskState::Stopping
                | TaskState::Stopped
        );
        let incoming_early = matches!(incoming, TaskState::Queued | TaskState::Provisioning);
        if past_early && incoming_early {
            return current;
        }
        incoming
    }
}

fn combined_arena_state(left: TaskState, right: TaskState) -> TaskState {
    let is_finalish = |s: TaskState| {
        matches!(
            s,
            TaskState::Completed
                | TaskState::Failed
                | TaskState::Cancelled
                | TaskState::Merged
                | TaskState::Stopped
        )
    };

    // If both sessions are done (including a user-initiated stop), surface the strongest final state.
    if is_finalish(left) && is_finalish(right) {
        if left == TaskState::Merged || right == TaskState::Merged {
            return TaskState::Merged;
        }
        if left == TaskState::Failed || right == TaskState::Failed {
            return TaskState::Failed;
        }
        if left == TaskState::Cancelled || right == TaskState::Cancelled {
            return TaskState::Cancelled;
        }
        if left == TaskState::Stopped && right == TaskState::Stopped {
            return TaskState::Stopped;
        }
        return TaskState::Completed;
    }

    // Prefer transitional states that indicate an in-progress stop.
    if left == TaskState::Stopping || right == TaskState::Stopping {
        return TaskState::Stopping;
    }

    // Any running-ish state means the arena is still active.
    let is_runningish = |s: TaskState| {
        matches!(
            s,
            TaskState::Running | TaskState::Pausing | TaskState::Resuming
        )
    };
    if is_runningish(left) || is_runningish(right) {
        return TaskState::Running;
    }

    // Paused only when BOTH sides are idle (paused or in a final state).
    // Previously this returned Paused when EITHER side was paused, causing the
    // overall task to appear idle even if one agent was still provisioning.
    let left_idle = left == TaskState::Paused || is_finalish(left);
    let right_idle = right == TaskState::Paused || is_finalish(right);
    if left_idle && right_idle {
        return TaskState::Paused;
    }

    // Otherwise, keep it queued/provisioning until something runs.
    if left == TaskState::Provisioning || right == TaskState::Provisioning {
        return TaskState::Provisioning;
    }
    TaskState::Queued
}

/// Derive the overall arena card state after finalization.
///
/// Both interactive and non-interactive modes persist both sides after the
/// winner is selected. The card stays Running while the loser is still active,
/// and uses the winner's state once the loser reaches a terminal state (so a
/// loser failure doesn't poison the card).
fn derive_arena_card_state(arena: &ArenaTaskViewModel, _settings: &Settings) -> TaskState {
    if !arena.is_finalized() {
        return combined_arena_state(arena.left.state, arena.right.state);
    }

    // Both sides persist. Derive state from the winner, but keep the card
    // Running while the loser is still active.
    let (winner, loser) = match (arena.left.outcome, arena.right.outcome) {
        (ArenaOutcome::Winner, _) => (&arena.left, &arena.right),
        (_, ArenaOutcome::Winner) => (&arena.right, &arena.left),
        _ => return combined_arena_state(arena.left.state, arena.right.state),
    };
    let loser_terminal = matches!(
        loser.state,
        TaskState::Completed
            | TaskState::Failed
            | TaskState::Cancelled
            | TaskState::Stopped
            | TaskState::Merged
    );
    if loser_terminal {
        winner.state
    } else {
        TaskState::Running
    }
}

/// Check whether a tool name corresponds to a shell/bash-like tool.
///
/// Agent frameworks use varying names for shell execution tools. Claude Code
/// uses `"Bash"`, Codex uses `"shell"`, and other frameworks may use
/// `"execute"`, `"terminal"`, or `"run_command"`. The match is
/// case-insensitive so casing variations are handled uniformly.
pub(crate) fn is_bash_like_tool(tool_name: &str) -> bool {
    let lower = tool_name.to_ascii_lowercase();
    lower == "bash"
        || lower == "shell"
        || lower == "execute"
        || lower == "terminal"
        || lower == "run_command"
        || lower == "exec_command"
}

/// What the native client shows of a user turn `content`, or `None` when it
/// shows nothing (`specs/Agent-Activity-TUI-PRD.md` AAT-AREQ5). Claude Code
/// records its own harness messages as user turns: a background task's
/// `<task-notification>` (drawn on that task's tool card instead), the
/// `[Your previous response had no visible output…]` nudge, a local
/// command's `<local-command-caveat>` and `<local-command-stdout>`, and a
/// `<system-reminder>`; it hides all of them. A slash command
/// (`<command-name>/exit</command-name>…`) is shown as typed: `/exit` and
/// its arguments.
pub fn native_user_input(content: &str) -> Option<String> {
    let trimmed = content.trim_start();
    const HIDDEN: &[&str] = &[
        "<task-notification>",
        "<local-command-caveat>",
        "<local-command-stdout>",
        "<local-command-stderr>",
        "<system-reminder>",
        "[Your previous response had no visible output",
        "[Request interrupted by user",
    ];
    if HIDDEN.iter().any(|prefix| trimmed.starts_with(prefix)) {
        return None;
    }
    if trimmed.starts_with("<command-name>") || trimmed.starts_with("<command-message>") {
        let tag = |name: &str| -> Option<String> {
            let open = format!("<{name}>");
            let close = format!("</{name}>");
            let start = trimmed.find(&open)? + open.len();
            let end = trimmed[start..].find(&close)? + start;
            Some(trimmed[start..end].trim().to_string())
        };
        let name =
            tag("command-name").or_else(|| tag("command-message").map(|m| format!("/{m}")))?;
        let args = tag("command-args").unwrap_or_default();
        return Some(if args.is_empty() {
            name
        } else {
            format!("{name} {args}")
        });
    }
    Some(content.to_string())
}

/// The `<tool-use-id>` and `<summary>` of a Claude Code `<task-notification>`
/// user turn: which background task finished, and how its notification
/// reads (`Agent "…" finished`), as the native client shows it under the
/// task.
pub fn task_notification(content: &str) -> Option<(String, String)> {
    let trimmed = content.trim_start();
    if !trimmed.starts_with("<task-notification>") {
        return None;
    }
    let tag = |name: &str| -> Option<String> {
        let open = format!("<{name}>");
        let close = format!("</{name}>");
        let start = trimmed.find(&open)? + open.len();
        let end = trimmed[start..].find(&close)? + start;
        Some(trimmed[start..end].trim().to_string())
    };
    Some((tag("tool-use-id")?, tag("summary")?))
}

/// What a `tool_use` event's card names after its label: the command line a
/// shell/bash-like tool ran, else the subject of another tool (the pattern
/// it searched for, the file or path it touched, the URL or query, a
/// sub-agent task's description), as the native clients show it
/// (`Search(pattern: "pub fn")`, `Read(src/utils.rs)`; AAT-AREQ4).
///
/// Agent frameworks carry the command a shell tool ran in the tool_use event
/// args under the `"command"` key (Claude Code's `Bash` tool, Codex's shell
/// call, etc.; Codex's `exec_command` names it `cmd`). This lifts that string
/// into the `AgentActivityRow::ToolUse` so the RAN card can render the actual
/// command (`$ echo …`) rather than the tool name (`$ Bash`). Returns `None`
/// when no non-empty string is present, in which case the card falls back to
/// the tool name.
pub(crate) fn command_from_tool_args(
    tool_name: &str,
    tool_args: &serde_json::Value,
) -> Option<String> {
    let keys: &[&str] = if is_bash_like_tool(tool_name) {
        &["command", "cmd"]
    } else {
        &[
            "pattern",
            "file_path",
            "path",
            "url",
            "query",
            "description",
            "notebook_path",
            // A sub-agent's task (Codex's `spawn_agent`), and the agent an
            // `interrupt_agent` stops.
            "message",
            "target",
        ]
    };
    let (key, value) = keys.iter().find_map(|key| {
        tool_args
            .get(*key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| (*key, s))
    })?;
    // An absolute path by its last two parts, so the file name survives a
    // narrow header (`…/src/utils.rs`).
    let is_path = matches!(key, "file_path" | "path" | "notebook_path");
    let parts: Vec<&str> = value.split('/').filter(|p| !p.is_empty()).collect();
    if is_path && value.starts_with('/') && parts.len() > 2 {
        return Some(format!("…/{}", parts[parts.len() - 2..].join("/")));
    }
    // A message by its first line, as Codex shows a spawned agent's task.
    if key == "message" {
        return value.lines().map(str::trim).find(|line| !line.is_empty()).map(str::to_string);
    }
    Some(value.to_string())
}

fn summarize_event_for_dashboard(event: &SessionEvent) -> Option<String> {
    match event {
        SessionEvent::Log { message, .. } => Some(message.clone()),
        SessionEvent::Thought { thought, .. } => Some(format!("💭 {}", thought)),
        SessionEvent::ToolUse { tool_name, .. } => Some(format!("🔧 {}", tool_name)),
        SessionEvent::ToolResult { tool_name, .. } => Some(format!("✅ {}", tool_name)),
        SessionEvent::FileEdit { file_path, .. } => Some(format!("📝 {}", file_path)),
        SessionEvent::FileRead { file_path, .. } => Some(format!("📖 {}", file_path)),
        SessionEvent::UserInput {
            author, content, ..
        } => Some(format!("👤 {}: {}", author, content)),
        SessionEvent::SandboxCommandStarted { command, .. } => Some(format!("▶ {}", command)),
        SessionEvent::SandboxCommandCompleted {
            exit_code, signal, ..
        } => Some(match (exit_code, signal) {
            (Some(code), _) => format!("■ exit {}", code),
            (None, Some(sig)) => format!("■ signal {}", sig),
            (None, None) => "■ done".to_string(),
        }),
        SessionEvent::Status { .. } | SessionEvent::RawAcpMessage { .. } => None,
        _ => None,
    }
}

/// Extract a short repository label from a working directory path.
///
/// Uses the last path component (directory name) as a human-readable label,
/// matching the convention used when cards are first created from
/// `TaskExecution::repository`.
fn repo_label_from_path(path: &std::path::Path) -> String {
    path.file_name().and_then(|n| n.to_str()).unwrap_or("unknown").to_string()
}

/// Detect a branch name from a git checkout/switch command string.
///
/// Recognises:
/// - `git checkout <branch>`
/// - `git checkout -b <branch>`
/// - `git switch <branch>`
/// - `git switch -c/-C <branch>`
///
/// Returns `None` for non-branch-switching commands (e.g. `git checkout -- file`).
pub(crate) fn detect_branch_from_command(command: &str) -> Option<String> {
    // Split on whitespace; shell quoting is not expected for branch names.
    let tokens: Vec<&str> = command.split_whitespace().collect();

    // Find the "git" token (may be preceded by env vars, sudo, etc.)
    let git_pos = tokens.iter().position(|t| *t == "git" || t.ends_with("/git"))?;

    // The sub-command must immediately follow "git".
    let sub = tokens.get(git_pos + 1)?;

    match *sub {
        "checkout" => {
            // Collect remaining tokens after "checkout".
            let rest = &tokens[git_pos + 2..];
            if rest.is_empty() {
                return None;
            }
            // `git checkout -- <path>` — file checkout, not branch switch
            if rest.contains(&"--") {
                return None;
            }
            // Skip option flags (-b, -B, -f, --track, etc.) and their values.
            let mut i = 0;
            let mut saw_create_flag = false;
            while i < rest.len() {
                let tok = rest[i];
                if tok == "-b" || tok == "-B" {
                    saw_create_flag = true;
                    i += 1; // next token is the branch name
                    continue;
                }
                if tok.starts_with('-') {
                    // Skip flags like -f, --track, --no-track, etc.
                    i += 1;
                    continue;
                }
                // First non-flag token is the branch name.
                let branch = tok.to_string();
                if !branch.is_empty() {
                    return Some(branch);
                }
                break;
            }
            let _ = saw_create_flag; // used implicitly: -b <branch> falls through correctly
            None
        }
        "switch" => {
            let rest = &tokens[git_pos + 2..];
            if rest.is_empty() {
                return None;
            }
            // `git switch --detach` — not a branch switch
            if rest.contains(&"--detach") {
                return None;
            }
            let mut i = 0;
            while i < rest.len() {
                let tok = rest[i];
                if tok == "-c" || tok == "-C" || tok == "--create" || tok == "--force-create" {
                    i += 1; // next token is the branch name
                    continue;
                }
                if tok.starts_with('-') {
                    i += 1;
                    continue;
                }
                let branch = tok.to_string();
                if !branch.is_empty() {
                    return Some(branch);
                }
                break;
            }
            None
        }
        _ => None,
    }
}

/// Detect a branch name from parsed command-trace arguments (executable + args).
///
/// Operates on the `CommandStart` event's `executable` and `args` fields, which
/// have already been split by the kernel — no shell tokenisation needed.
fn detect_branch_from_args(executable: &str, args: &[String]) -> Option<String> {
    // Executable must be "git" or end with "/git".
    let is_git = executable == "git" || executable.ends_with("/git");
    if !is_git {
        return None;
    }

    // Reconstruct a command string and delegate to the shared parser.
    let mut cmd = String::from("git");
    for arg in args {
        cmd.push(' ');
        cmd.push_str(arg);
    }
    detect_branch_from_command(&cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::SessionEvent;
    use ah_core::task_manager::OutputStats;
    use ah_domain_types::task::{LogLevel, ToolStatus};
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution};
    use chrono::Utc;
    use std::collections::HashMap;

    // -----------------------------------------------------------------------
    // Test helpers
    // -----------------------------------------------------------------------

    /// Build a minimal arena task card with pre-assigned session IDs.
    fn make_test_arena_card() -> TaskExecutionViewModel {
        let left = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "opus".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Opus".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        };
        let right = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("GPT-5".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        };

        let task = TaskExecution {
            id: "arena-test-001".to_string(),
            repository: "test-repo".to_string(),
            branch: "main".to_string(),
            agents: vec![left, right],
            state: TaskState::Running,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            activity: vec![],
            delivery_status: vec![],
            working_dir: None,
            handle: None,
        };

        let mut arena =
            ArenaTaskViewModel::maybe_from_agents(&task.agents, task.state).expect("arena");
        arena.set_session_ids(&["session-left".to_string(), "session-right".to_string()]);

        let metadata = TaskMetadataViewModel {
            repository: task.repository.clone(),
            branch: task.branch.clone(),
            models: task.agents.clone(),
            state: task.state,
            timestamp: "00:00".to_string(),
            delivery_indicators: String::new(),
        };

        TaskExecutionViewModel {
            id: task.id.clone(),
            task,
            title: "Arena Test".to_string(),
            metadata,
            info: Default::default(),
            height: 10,
            card_type: TaskCardType::Active {
                activity_entries: vec![],
                pause_delete_buttons: "Pause | Delete".to_string(),
            },
            recent_output: VecDeque::new(),
            arena_originated: true,
            battle_complete: false,
            arena: Some(arena),
            launch_command: None,
            focus_element: TaskExecutionFocusState::None,
            needs_redraw: false,
            show_logs: false,
            started_at: None,
            stopped_at: None,
            estimated_input_tokens: 0,
            estimated_output_tokens: 0,
            cumulative_running: chrono::Duration::zero(),
            last_running_start: None,
            collapsed_winner_session_id: None,
            last_tool_use_event: None,
            token_usage: Default::default(),
            prepared_workspace: Default::default(),
        }
    }

    fn status_event(state: TaskState) -> SessionEvent {
        SessionEvent::Status {
            status: state,
            ts: Utc::now(),
        }
    }

    fn status_event_at(state: TaskState, ts: DateTime<Utc>) -> SessionEvent {
        SessionEvent::Status { status: state, ts }
    }

    /// Settings with `arena_non_interactive = false` (interactive arena mode).
    ///
    /// This matches the production default, but is kept as an explicit helper
    /// so tests clearly document which arena mode they exercise.
    fn interactive_arena_settings() -> Settings {
        Settings {
            agent_arena_non_interactive: Some(false),
            ..Settings::default()
        }
    }

    fn tool_result_event(output: &str) -> SessionEvent {
        SessionEvent::ToolResult {
            tool_name: "bash".to_string(),
            tool_output: output.to_string(),
            tool_execution_id: "exec-1".to_string(),
            status: ToolStatus::Completed,
            ts: Utc::now(),
        }
    }

    /// The card a tool result completes, for a call of `tool_name` whose
    /// result is `output`.
    fn completed_tool_row(tool_name: &str, output: &str) -> AgentActivityRow {
        let tool_use = SessionEvent::ToolUse {
            tool_name: tool_name.to_string(),
            tool_args: serde_json::json!({ "cmd": "printf x" }),
            tool_execution_id: "exec-1".to_string(),
            status: ToolStatus::Started,
            ts: Utc::now(),
        };
        let mut rows = Vec::new();
        for event in [tool_use, tool_result_event(output)] {
            assert!(process_activity_event(&mut rows, &event, 100));
        }
        assert_eq!(rows.len(), 1, "one row per call: {rows:?}");
        let row = rows.remove(0);
        let AgentActivityRow::ToolUse { completed, .. } = &row else {
            panic!("a tool row: {row:?}");
        };
        assert!(*completed);
        row
    }

    fn card_line(row: &AgentActivityRow) -> Option<&str> {
        match row {
            AgentActivityRow::ToolUse { last_line, .. } => last_line.as_deref(),
            other => panic!("a tool row: {other:?}"),
        }
    }

    /// A Codex result's card shows the first line the command printed, after
    /// the header Codex writes for the model, not the header's first line
    /// (`specs/Clickable-Identifiers.md` CLK-AREQ1: a path a tool printed is
    /// on the Agent Activity card, where its mark can be clicked).
    #[test]
    fn a_tool_result_card_shows_the_first_output_line_after_codexs_header() {
        let output = "Chunk ID: 6ad9ea\nWall time: 0.0100 seconds\nProcess exited with code 0\n\
                      Original token count: 9\nOutput:\nhelpers live in src/bar.rs\nmore\n";
        let row = completed_tool_row("exec_command", output);
        assert_eq!(card_line(&row), Some("helpers live in src/bar.rs"));

        let silent = "Wall time: 0.0100 seconds\nProcess exited with code 0\nOutput:\n";
        let row = completed_tool_row("exec_command", silent);
        assert_eq!(
            card_line(&row),
            Some("Completed"),
            "a command that printed nothing"
        );
    }

    /// A result with no Codex header shows its own first line.
    #[test]
    fn a_tool_result_card_without_a_header_shows_the_first_output_line() {
        let row = completed_tool_row("bash", "src/bar.rs:3: helpers\nsecond line\n");
        assert_eq!(card_line(&row), Some("src/bar.rs:3: helpers"));
        let row = completed_tool_row("bash", "");
        assert_eq!(card_line(&row), Some("Completed"));
    }

    fn sandbox_completed_event(estimated_tokens: Option<usize>) -> SessionEvent {
        SessionEvent::SandboxCommandCompleted {
            execution_id: "exec-1".to_string(),
            exit_code: Some(0),
            signal: None,
            stats: OutputStats {
                stdout_bytes: 100,
                stderr_bytes: 0,
                total_lines: 5,
                estimated_tokens,
            },
            pipeline_status: None,
            ts: Utc::now(),
        }
    }

    // -----------------------------------------------------------------------
    // Input-Required inbox bucketing (Agent-Question-Automation M7)
    // -----------------------------------------------------------------------

    /// Build a minimal non-arena active session card in `state` whose activity
    /// log contains `rows`.
    fn make_session_card(state: TaskState, rows: Vec<AgentActivityRow>) -> TaskExecutionViewModel {
        let agent = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "opus".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Opus".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        };
        let task = TaskExecution {
            id: "sess-inbox".to_string(),
            repository: "test-repo".to_string(),
            branch: "main".to_string(),
            agents: vec![agent.clone()],
            state,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            activity: vec![],
            delivery_status: vec![],
            working_dir: None,
            handle: None,
        };
        let metadata = TaskMetadataViewModel {
            repository: task.repository.clone(),
            branch: task.branch.clone(),
            models: task.agents.clone(),
            state,
            timestamp: "00:00".to_string(),
            delivery_indicators: String::new(),
        };
        TaskExecutionViewModel {
            id: task.id.clone(),
            task,
            title: "Inbox Test".to_string(),
            metadata,
            info: Default::default(),
            height: 10,
            card_type: TaskCardType::Active {
                activity_entries: rows,
                pause_delete_buttons: "Pause | Delete".to_string(),
            },
            recent_output: VecDeque::new(),
            arena_originated: false,
            battle_complete: false,
            arena: None,
            launch_command: None,
            focus_element: TaskExecutionFocusState::None,
            needs_redraw: false,
            show_logs: false,
            started_at: None,
            stopped_at: None,
            estimated_input_tokens: 0,
            estimated_output_tokens: 0,
            cumulative_running: chrono::Duration::zero(),
            last_running_start: None,
            collapsed_winner_session_id: None,
            last_tool_use_event: None,
            token_usage: Default::default(),
            prepared_workspace: Default::default(),
        }
    }

    fn unanswered_question_row(request: &str) -> AgentActivityRow {
        AgentActivityRow::AgentQuestion(AgentQuestionRow {
            request: request.to_string(),
            kind: ah_rest_api_contract::types::SessionAgentQuestionKind::Confirmation,
            prompt: "Proceed?".to_string(),
            options: Vec::new(),
            cursor: 0,
            selected: Vec::new(),
            text: String::new(),
            answer: None,
        })
    }

    /// The load-bearing M7 inbox-on-stop verification (view-model half): a
    /// session stopped/dormant on an unanswered blocking question buckets into
    /// the Input-Required inbox **blocked** bucket, and is recognized as needing
    /// the user (so it is answerable from there via the same answer path).
    #[test]
    fn e2e_tui_stopped_question_routes_to_input_required_inbox() {
        // A session that has STOPPED while a blocking question is still
        // unanswered routes to the blocked bucket (inbox-on-stop).
        let stopped = make_session_card(TaskState::Stopped, vec![unanswered_question_row("req-1")]);
        assert!(stopped.has_unanswered_question());
        assert_eq!(stopped.inbox_bucket(), InboxBucket::Blocked);
        assert!(stopped.is_in_input_required_inbox());

        // Even a still-"running" session parked on an unanswered question is
        // blocked (the agent stopped its turn waiting for the answer), ahead of
        // its raw task state.
        let running_but_parked =
            make_session_card(TaskState::Running, vec![unanswered_question_row("req-2")]);
        assert_eq!(running_but_parked.inbox_bucket(), InboxBucket::Blocked);

        // Once the question is answered, the card leaves the blocked bucket and
        // follows its task state again.
        let answered_row = AgentActivityRow::AgentQuestion(AgentQuestionRow {
            answer: Some("yes".to_string()),
            ..match unanswered_question_row("req-3") {
                AgentActivityRow::AgentQuestion(q) => q,
                _ => unreachable!(),
            }
        });
        let answered = make_session_card(TaskState::Running, vec![answered_row]);
        assert!(!answered.has_unanswered_question());
        assert_eq!(answered.inbox_bucket(), InboxBucket::Running);

        // A plain running session with no question is not in the inbox.
        let plain = make_session_card(
            TaskState::Running,
            vec![AgentActivityRow::AgentThought {
                thought: "working".to_string(),
            }],
        );
        assert_eq!(plain.inbox_bucket(), InboxBucket::Running);
        assert!(!plain.is_in_input_required_inbox());
    }

    // -----------------------------------------------------------------------
    // combined_arena_state() tests
    // -----------------------------------------------------------------------

    #[test]
    fn combined_arena_state_both_paused_returns_paused() {
        assert_eq!(
            combined_arena_state(TaskState::Paused, TaskState::Paused),
            TaskState::Paused,
        );
    }

    #[test]
    fn combined_arena_state_one_paused_one_provisioning_returns_provisioning() {
        // This is the key fix: previously returned Paused, which was incorrect
        // because the other agent is still provisioning and hasn't started yet.
        assert_eq!(
            combined_arena_state(TaskState::Paused, TaskState::Provisioning),
            TaskState::Provisioning,
        );
        assert_eq!(
            combined_arena_state(TaskState::Provisioning, TaskState::Paused),
            TaskState::Provisioning,
        );
    }

    #[test]
    fn combined_arena_state_one_paused_one_queued_returns_queued() {
        // Paused + Queued: the queued side hasn't started, so overall is Queued.
        assert_eq!(
            combined_arena_state(TaskState::Paused, TaskState::Queued),
            TaskState::Queued,
        );
    }

    #[test]
    fn combined_arena_state_one_paused_one_completed_returns_paused() {
        // One side finished, the other is paused — overall is idle (Paused).
        assert_eq!(
            combined_arena_state(TaskState::Paused, TaskState::Completed),
            TaskState::Paused,
        );
        assert_eq!(
            combined_arena_state(TaskState::Completed, TaskState::Paused),
            TaskState::Paused,
        );
    }

    #[test]
    fn combined_arena_state_one_paused_one_running_returns_running() {
        // One side is still running — overall should be Running.
        assert_eq!(
            combined_arena_state(TaskState::Paused, TaskState::Running),
            TaskState::Running,
        );
        assert_eq!(
            combined_arena_state(TaskState::Running, TaskState::Paused),
            TaskState::Running,
        );
    }

    #[test]
    fn combined_arena_state_both_completed_returns_completed() {
        assert_eq!(
            combined_arena_state(TaskState::Completed, TaskState::Completed),
            TaskState::Completed,
        );
    }

    #[test]
    fn combined_arena_state_one_completed_one_failed_returns_failed() {
        // Failed takes precedence over Completed (strongest final state).
        assert_eq!(
            combined_arena_state(TaskState::Completed, TaskState::Failed),
            TaskState::Failed,
        );
    }

    #[test]
    fn combined_arena_state_one_stopped_one_completed_returns_completed() {
        assert_eq!(
            combined_arena_state(TaskState::Stopped, TaskState::Completed),
            TaskState::Completed,
        );
    }

    #[test]
    fn combined_arena_state_both_stopped_returns_stopped() {
        assert_eq!(
            combined_arena_state(TaskState::Stopped, TaskState::Stopped),
            TaskState::Stopped,
        );
    }

    #[test]
    fn combined_arena_state_one_stopping_one_running_returns_stopping() {
        assert_eq!(
            combined_arena_state(TaskState::Stopping, TaskState::Running),
            TaskState::Stopping,
        );
    }

    #[test]
    fn combined_arena_state_both_queued_returns_queued() {
        assert_eq!(
            combined_arena_state(TaskState::Queued, TaskState::Queued),
            TaskState::Queued,
        );
    }

    #[test]
    fn combined_arena_state_one_provisioning_one_running_returns_running() {
        assert_eq!(
            combined_arena_state(TaskState::Provisioning, TaskState::Running),
            TaskState::Running,
        );
    }

    #[test]
    fn combined_arena_state_merged_takes_priority_over_everything() {
        for state in [
            TaskState::Completed,
            TaskState::Failed,
            TaskState::Cancelled,
            TaskState::Stopped,
        ] {
            assert_eq!(
                combined_arena_state(TaskState::Merged, state),
                TaskState::Merged,
                "Merged should take priority over {:?}",
                state,
            );
            assert_eq!(
                combined_arena_state(state, TaskState::Merged),
                TaskState::Merged,
                "Merged should take priority over {:?} (symmetric)",
                state,
            );
        }
    }

    #[test]
    fn combined_arena_state_paused_plus_stopped_returns_paused() {
        // Stopped is final-ish; paused side is idle. Both idle → Paused.
        assert_eq!(
            combined_arena_state(TaskState::Paused, TaskState::Stopped),
            TaskState::Paused,
        );
    }

    // -----------------------------------------------------------------------
    // try_collapse_arena_to_winner() tests
    // -----------------------------------------------------------------------

    #[test]
    fn collapse_returns_none_when_not_finalized() {
        let mut card = make_test_arena_card();
        // Arena is not finalized (no winner marked).
        assert!(!card.arena.as_ref().unwrap().is_finalized());
        assert!(card.try_collapse_arena_to_winner().is_none());
        // Arena should still be present.
        assert!(card.arena.is_some());
    }

    #[test]
    fn collapse_returns_none_when_loser_not_terminal() {
        let mut card = make_test_arena_card();
        card.mark_arena_winner(ArenaSide::Left);
        // Right side (loser) is still Running — not terminal yet.
        assert_eq!(card.arena.as_ref().unwrap().right.state, TaskState::Running);
        assert!(card.try_collapse_arena_to_winner().is_none());
        assert!(card.arena.is_some());
    }

    #[test]
    fn collapse_succeeds_when_loser_stopped() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // Mark left as winner.
        card.mark_arena_winner(ArenaSide::Left);

        // Set right side (loser) to Stopped via a status event.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopped),
            &settings,
        );

        // If collapse already happened in process_task_event_arena, arena is None.
        if card.arena.is_some() {
            let result = card.try_collapse_arena_to_winner();
            assert_eq!(result, Some("session-right".to_string()));
        }
        // Either way, arena should now be None.
        assert!(card.arena.is_none(), "arena should be collapsed");
    }

    #[test]
    fn collapse_preserves_winner_recent_output() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // Push some output to the left (winner) side.
        card.process_task_event_for_session(
            "session-left",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "winner output line".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);

        // Stop the loser.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopped),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();

        // Arena should be collapsed.
        assert!(card.arena.is_none());
        // Winner's recent output should be preserved on the main card.
        assert!(
            card.recent_output.iter().any(|line| line.contains("winner output")),
            "winner's arena-side output should be preserved in card.recent_output after collapse, got: {:?}",
            card.recent_output,
        );
    }

    #[test]
    fn collapse_is_idempotent() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.mark_arena_winner(ArenaSide::Left);
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopped),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();

        // First collapse should have happened above.
        assert!(card.arena.is_none());

        // Second call should return None (already collapsed).
        let result = card.try_collapse_arena_to_winner();
        assert!(result.is_none());
    }

    #[test]
    fn collapse_returns_none_when_no_arena() {
        // Non-arena card.
        let mut card = make_test_arena_card();
        card.arena = None;
        assert!(card.try_collapse_arena_to_winner().is_none());
    }

    #[test]
    fn collapse_for_each_terminal_state() {
        // Verify collapse works when loser reaches any terminal state.
        for terminal in [
            TaskState::Completed,
            TaskState::Failed,
            TaskState::Cancelled,
            TaskState::Stopped,
            TaskState::Merged,
        ] {
            let mut card = make_test_arena_card();
            let settings = Settings::default();

            card.mark_arena_winner(ArenaSide::Right);

            // Move left (loser) to terminal state.
            card.process_task_event_for_session("session-left", status_event(terminal), &settings);

            // Explicitly call try_collapse_arena_to_winner to test the utility
            // function (no longer triggered automatically by events).
            let _ = card.try_collapse_arena_to_winner();

            assert!(
                card.arena.is_none(),
                "arena should collapse when loser reaches {:?}",
                terminal,
            );
        }
    }

    // -----------------------------------------------------------------------
    // format_elapsed() tests
    // -----------------------------------------------------------------------

    #[test]
    fn format_elapsed_seconds_only() {
        assert_eq!(format_elapsed(chrono::Duration::seconds(5)), "5s");
        assert_eq!(format_elapsed(chrono::Duration::seconds(0)), "0s");
        assert_eq!(format_elapsed(chrono::Duration::seconds(59)), "59s");
    }

    #[test]
    fn format_elapsed_minutes_and_seconds() {
        assert_eq!(format_elapsed(chrono::Duration::seconds(60)), "1m 00s");
        assert_eq!(format_elapsed(chrono::Duration::seconds(154)), "2m 34s");
        assert_eq!(format_elapsed(chrono::Duration::seconds(3599)), "59m 59s");
    }

    #[test]
    fn format_elapsed_hours() {
        assert_eq!(format_elapsed(chrono::Duration::seconds(3600)), "1h 00m");
        assert_eq!(format_elapsed(chrono::Duration::seconds(3660)), "1h 01m");
        assert_eq!(format_elapsed(chrono::Duration::seconds(7500)), "2h 05m");
    }

    #[test]
    fn format_elapsed_negative_clamps_to_zero() {
        assert_eq!(format_elapsed(chrono::Duration::seconds(-10)), "0s");
    }

    // -----------------------------------------------------------------------
    // format_tokens() tests
    // -----------------------------------------------------------------------

    #[test]
    fn format_tokens_small() {
        assert_eq!(format_tokens(0), "0");
        assert_eq!(format_tokens(42), "42");
        assert_eq!(format_tokens(999), "999");
    }

    #[test]
    fn format_tokens_thousands() {
        assert_eq!(format_tokens(1000), "1.0K");
        assert_eq!(format_tokens(1500), "1.5K");
        assert_eq!(format_tokens(999_999), "1000.0K");
    }

    #[test]
    fn format_tokens_millions() {
        assert_eq!(format_tokens(1_000_000), "1.0M");
        assert_eq!(format_tokens(2_500_000), "2.5M");
    }

    // -----------------------------------------------------------------------
    // ArenaSideViewModel::elapsed() tests
    // -----------------------------------------------------------------------

    #[test]
    fn elapsed_returns_none_before_start() {
        let side = ArenaSideViewModel {
            agent: AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "opus".to_string(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            session_id: None,
            state: TaskState::Queued,
            outcome: ArenaOutcome::Running,
            recent_output: VecDeque::new(),
            started_at: None,
            stopped_at: None,
            estimated_input_tokens: 0,
            estimated_output_tokens: 0,
            cumulative_running: chrono::Duration::zero(),
            last_running_start: None,
            scroll_offset: 0,
        };
        assert!(side.elapsed(Utc::now()).is_none());
    }

    #[test]
    fn elapsed_uses_now_when_still_running() {
        let start = Utc::now() - chrono::Duration::seconds(10);
        let side = ArenaSideViewModel {
            agent: AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "opus".to_string(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            session_id: None,
            state: TaskState::Running,
            outcome: ArenaOutcome::Running,
            recent_output: VecDeque::new(),
            started_at: Some(start),
            stopped_at: None,
            estimated_input_tokens: 0,
            estimated_output_tokens: 0,
            cumulative_running: chrono::Duration::zero(),
            last_running_start: None,
            scroll_offset: 0,
        };
        let elapsed = side.elapsed(Utc::now()).unwrap();
        // Should be approximately 10 seconds (±1s for test timing).
        assert!(elapsed.num_seconds() >= 9 && elapsed.num_seconds() <= 12);
    }

    #[test]
    fn elapsed_uses_stopped_at_when_finished() {
        let start = Utc::now() - chrono::Duration::seconds(100);
        let stop = start + chrono::Duration::seconds(30);
        let side = ArenaSideViewModel {
            agent: AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "opus".to_string(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            session_id: None,
            state: TaskState::Completed,
            outcome: ArenaOutcome::Running,
            recent_output: VecDeque::new(),
            started_at: Some(start),
            stopped_at: Some(stop),
            estimated_input_tokens: 0,
            estimated_output_tokens: 0,
            cumulative_running: chrono::Duration::zero(),
            last_running_start: None,
            scroll_offset: 0,
        };
        let elapsed = side.elapsed(Utc::now()).unwrap();
        assert_eq!(elapsed.num_seconds(), 30);
    }

    // -----------------------------------------------------------------------
    // Token and timing accumulation via process_task_event_arena()
    // -----------------------------------------------------------------------

    #[test]
    fn arena_timing_set_on_first_running_status() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();
        let t0 = Utc::now();

        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Running, t0),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.started_at, Some(t0));
        // Right side should not be affected.
        assert!(arena.right.started_at.is_none());
    }

    #[test]
    fn arena_timing_stopped_at_set_on_terminal_status() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();
        let t0 = Utc::now();
        let t1 = t0 + chrono::Duration::seconds(30);

        // Start left side.
        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Running, t0),
            &settings,
        );
        // Complete left side.
        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Completed, t1),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.started_at, Some(t0));
        assert_eq!(arena.left.stopped_at, Some(t1));
    }

    #[test]
    fn arena_timing_reprompt_clears_stopped_at() {
        let mut card = make_test_arena_card();
        let settings = interactive_arena_settings();
        let t0 = Utc::now();
        let t1 = t0 + chrono::Duration::seconds(10);
        let t2 = t1 + chrono::Duration::seconds(5);

        // Run → Paused → Running (reprompt).
        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Running, t0),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Paused, t1),
            &settings,
        );
        // Check that Paused does NOT set stopped_at (Paused is not terminal).
        assert!(card.arena.as_ref().unwrap().left.stopped_at.is_none());

        // Reprompt: Running again clears stopped_at.
        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Running, t2),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        // started_at should still be the original start time (not overwritten).
        assert_eq!(arena.left.started_at, Some(t0));
        // stopped_at should be cleared on reprompt.
        assert!(arena.left.stopped_at.is_none());
    }

    #[test]
    fn arena_input_tokens_accumulated_from_sandbox_completed() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // SandboxCommandCompleted represents command output that the agent reads
        // as tool results — classified as input tokens.
        card.process_task_event_for_session(
            "session-left",
            sandbox_completed_event(Some(150)),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            sandbox_completed_event(Some(50)),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.estimated_input_tokens, 200);
        // Right side should be unaffected.
        assert_eq!(arena.right.estimated_input_tokens, 0);
    }

    #[test]
    fn arena_input_tokens_none_estimated_falls_back_to_stdout_bytes() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // When estimated_tokens is None, fallback to (stdout_bytes + stderr_bytes) / 4.
        // The test helper uses stdout_bytes=100, stderr_bytes=0 → 100/4 = 25.
        card.process_task_event_for_session(
            "session-left",
            sandbox_completed_event(None),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.estimated_input_tokens, 25);
    }

    #[test]
    fn arena_input_tokens_accumulated_from_tool_result() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // 100 bytes → ~25 tokens heuristic.
        let output = "x".repeat(100);
        card.process_task_event_for_session("session-right", tool_result_event(&output), &settings);

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.right.estimated_input_tokens, 25);
        assert_eq!(arena.left.estimated_input_tokens, 0);
    }

    #[test]
    fn arena_input_tokens_accumulate_across_multiple_tool_results() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        let output1 = "a".repeat(80); // 20 tokens
        let output2 = "b".repeat(40); // 10 tokens
        card.process_task_event_for_session(
            "session-right",
            tool_result_event(&output1),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            tool_result_event(&output2),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.right.estimated_input_tokens, 30);
    }

    // -----------------------------------------------------------------------
    // Arena reprompt detection (Paused→Running on user input events)
    // -----------------------------------------------------------------------

    #[test]
    fn arena_reprompt_on_user_input_resumes_paused_side() {
        let mut card = make_test_arena_card();
        let settings = interactive_arena_settings();

        // Pause the left side.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        assert_eq!(card.arena.as_ref().unwrap().left.state, TaskState::Paused);

        // UserInput event on the paused side should resume it.
        card.process_task_event_for_session(
            "session-left",
            SessionEvent::UserInput {
                author: "user".to_string(),
                content: "continue".to_string(),
                ts: Utc::now(),
            },
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.state, TaskState::Running);
    }

    // -----------------------------------------------------------------------
    // ArenaTaskViewModel unit tests
    // -----------------------------------------------------------------------

    #[test]
    fn arena_not_created_for_same_software() {
        let agent = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "opus".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        };
        let result =
            ArenaTaskViewModel::maybe_from_agents(&[agent.clone(), agent], TaskState::Running);
        assert!(result.is_none(), "same software should not create arena");
    }

    #[test]
    fn arena_not_created_for_single_agent() {
        let agent = AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "opus".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        };
        assert!(ArenaTaskViewModel::maybe_from_agents(&[agent], TaskState::Running).is_none());
    }

    #[test]
    fn arena_mark_winner_sets_outcomes() {
        let mut card = make_test_arena_card();
        let arena = card.arena.as_mut().unwrap();
        arena.mark_winner(ArenaSide::Left);
        assert_eq!(arena.left.outcome, ArenaOutcome::Winner);
        assert_eq!(arena.right.outcome, ArenaOutcome::Loser);
        assert!(arena.is_finalized());
    }

    #[test]
    fn arena_assign_unbound_session() {
        let card = make_test_arena_card();
        let arena = card.arena.as_ref().unwrap();
        // Pre-assigned sessions should be found.
        assert_eq!(
            arena.side_for_session_id("session-left"),
            Some(ArenaSide::Left),
        );
        assert_eq!(
            arena.side_for_session_id("session-right"),
            Some(ArenaSide::Right),
        );
        // Unknown session should not match.
        assert!(arena.side_for_session_id("unknown").is_none());
    }

    // -----------------------------------------------------------------------
    // Non-arena timing/token tracking and show_logs toggle tests
    // -----------------------------------------------------------------------

    fn make_test_non_arena_card() -> TaskExecutionViewModel {
        let task = TaskExecution {
            id: "task-1".to_string(),
            repository: "/repo".to_string(),
            branch: "main".to_string(),
            agents: vec![AgentChoice {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: ah_domain_types::AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "claude-opus-4".to_string(),
                display_name: Some("Claude Opus".to_string()),
                count: 1,
                settings: Default::default(),
                acp_stdio_launch_command: None,
                tier: None,
            }],
            state: TaskState::Queued,
            timestamp: "00:00".to_string(),
            activity: vec![],
            delivery_status: vec![],
            working_dir: None,
            handle: None,
        };
        let metadata = TaskMetadataViewModel {
            repository: task.repository.clone(),
            branch: task.branch.clone(),
            models: task.agents.clone(),
            state: task.state,
            timestamp: "00:00".to_string(),
            delivery_indicators: String::new(),
        };
        TaskExecutionViewModel {
            id: task.id.clone(),
            task,
            title: "Test Task".to_string(),
            metadata,
            info: Default::default(),
            height: 10,
            card_type: TaskCardType::Active {
                activity_entries: vec![],
                pause_delete_buttons: "Pause | Delete".to_string(),
            },
            recent_output: VecDeque::new(),
            arena_originated: false,
            battle_complete: false,
            arena: None,
            launch_command: None,
            focus_element: TaskExecutionFocusState::None,
            needs_redraw: false,
            show_logs: false,
            started_at: None,
            stopped_at: None,
            estimated_input_tokens: 0,
            estimated_output_tokens: 0,
            cumulative_running: chrono::Duration::zero(),
            last_running_start: None,
            collapsed_winner_session_id: None,
            last_tool_use_event: None,
            token_usage: Default::default(),
            prepared_workspace: Default::default(),
        }
    }

    #[test]
    fn show_logs_toggle_flips_and_marks_redraw() {
        let mut card = make_test_non_arena_card();
        assert!(!card.show_logs);
        card.toggle_show_logs();
        assert!(card.show_logs);
        assert!(card.needs_redraw);
        card.needs_redraw = false;
        card.toggle_show_logs();
        assert!(!card.show_logs);
        assert!(card.needs_redraw);
    }

    #[test]
    fn non_arena_started_at_set_on_running() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        let t0 = Utc::now();

        // Transition to Running — should record started_at
        card.process_task_event(status_event_at(TaskState::Running, t0), &settings);
        assert_eq!(card.started_at, Some(t0));
        assert!(card.stopped_at.is_none());

        // Subsequent Running events should NOT overwrite started_at
        let t1 = t0 + chrono::Duration::seconds(5);
        card.process_task_event(status_event_at(TaskState::Running, t1), &settings);
        assert_eq!(
            card.started_at,
            Some(t0),
            "started_at must not be overwritten"
        );
    }

    #[test]
    fn non_arena_stopped_at_set_on_terminal_state() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        let t0 = Utc::now();
        let t1 = t0 + chrono::Duration::seconds(30);

        card.process_task_event(status_event_at(TaskState::Running, t0), &settings);
        card.process_task_event(status_event_at(TaskState::Completed, t1), &settings);
        assert_eq!(card.started_at, Some(t0));
        assert_eq!(card.stopped_at, Some(t1));
    }

    #[test]
    fn non_arena_stopped_at_cleared_on_reprompt() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        let t0 = Utc::now();
        let t1 = t0 + chrono::Duration::seconds(10);
        let t2 = t0 + chrono::Duration::seconds(20);

        card.process_task_event(status_event_at(TaskState::Running, t0), &settings);
        card.process_task_event(status_event_at(TaskState::Stopped, t1), &settings);
        assert_eq!(card.stopped_at, Some(t1));

        // Reprompt: Running after Stopped clears stopped_at
        card.process_task_event(status_event_at(TaskState::Running, t2), &settings);
        assert!(
            card.stopped_at.is_none(),
            "stopped_at should be cleared on reprompt"
        );
    }

    #[test]
    fn non_arena_elapsed_computes_correctly() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        let t0 = Utc::now();
        let t1 = t0 + chrono::Duration::seconds(42);

        // No started_at → elapsed returns None
        assert!(card.elapsed(t0).is_none());

        card.process_task_event(status_event_at(TaskState::Running, t0), &settings);

        // Still running → elapsed = now - started_at
        let elapsed = card.elapsed(t1).unwrap();
        assert_eq!(elapsed.num_seconds(), 42);

        // Completed → elapsed = stopped_at - started_at
        card.process_task_event(status_event_at(TaskState::Completed, t1), &settings);
        let elapsed = card.elapsed(t0 + chrono::Duration::seconds(100)).unwrap();
        assert_eq!(
            elapsed.num_seconds(),
            42,
            "elapsed should freeze at stopped_at"
        );
    }

    #[test]
    fn non_arena_token_accumulation_from_tool_result() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        card.process_task_event(status_event(TaskState::Running), &settings);

        // ToolResult adds input tokens (bytes/4 heuristic)
        card.process_task_event(tool_result_event("x".repeat(400).as_str()), &settings);
        assert_eq!(card.estimated_input_tokens, 100); // 400 bytes / 4

        card.process_task_event(tool_result_event("y".repeat(200).as_str()), &settings);
        assert_eq!(card.estimated_input_tokens, 150); // 100 + 50
    }

    #[test]
    fn non_arena_token_accumulation_from_sandbox_completed() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        card.process_task_event(status_event(TaskState::Running), &settings);

        // SandboxCommandCompleted represents command output fed back to the agent
        // as tool results — classified as input tokens.
        card.process_task_event(sandbox_completed_event(Some(500)), &settings);
        assert_eq!(card.estimated_input_tokens, 500);

        card.process_task_event(sandbox_completed_event(Some(300)), &settings);
        assert_eq!(card.estimated_input_tokens, 800);

        // None estimated_tokens falls back to stdout_bytes/4 (100/4 = 25).
        card.process_task_event(sandbox_completed_event(None), &settings);
        assert_eq!(card.estimated_input_tokens, 825);
    }

    // -----------------------------------------------------------------------
    // Arena keep flow + collapse regression tests
    // -----------------------------------------------------------------------

    /// Regression: after keep, the loser's Cancelled status must NOT
    /// propagate to the card. The card should reflect the winner's state.
    #[test]
    fn arena_keep_loser_cancelled_does_not_poison_card_state() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // Both sides running.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );
        assert_eq!(card.task.state, TaskState::Running);

        // User keeps left → right is loser.
        card.mark_arena_winner(ArenaSide::Left);
        assert!(card.arena.as_ref().unwrap().is_finalized());

        // Loser's Cancelled status arrives (from the kill).
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Cancelled),
            &settings,
        );

        // Card state should be the winner's Running, NOT Cancelled.
        assert_eq!(
            card.task.state,
            TaskState::Running,
            "card state must reflect winner (Running), not loser (Cancelled)"
        );
        assert_eq!(card.metadata.state, TaskState::Running);
    }

    /// Regression: after keep, the loser's Failed status must NOT
    /// propagate to the card.
    #[test]
    fn arena_keep_loser_failed_does_not_poison_card_state() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Keep right → left is loser.
        card.mark_arena_winner(ArenaSide::Right);

        // Loser's Failed status arrives.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Failed),
            &settings,
        );

        assert_eq!(
            card.task.state,
            TaskState::Running,
            "card state must reflect winner (Running), not loser (Failed)"
        );
    }

    /// Regression: collapse should happen when the loser reaches a
    /// terminal state after keep.
    #[test]
    fn arena_collapse_on_loser_cancelled_after_keep() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // Both sides running.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Keep left.
        card.mark_arena_winner(ArenaSide::Left);
        // Immediate collapse attempt — loser not yet terminal.
        let collapsed = card.try_collapse_arena_to_winner();
        assert!(collapsed.is_none(), "loser not yet terminal, no collapse");
        assert!(card.arena.is_some());

        // Loser's Cancelled status arrives.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Cancelled),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();
        assert!(
            card.arena.is_none(),
            "arena should collapse after loser reaches terminal state"
        );
        assert_eq!(card.task.state, TaskState::Running);
        assert!(matches!(card.card_type, TaskCardType::Active { .. }));
    }

    /// Collapse should preserve the winner's accumulated tokens.
    #[test]
    fn arena_collapse_preserves_winner_tokens() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // Both sides running with some tokens.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            sandbox_completed_event(Some(500)),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            tool_result_event(&"x".repeat(400)),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            sandbox_completed_event(Some(200)),
            &settings,
        );

        // Keep left → right is loser.
        card.mark_arena_winner(ArenaSide::Left);

        // Loser reaches terminal state.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopped),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();
        assert!(card.arena.is_none(), "should have collapsed");
        // Winner (left) had: SandboxCompleted(500) → input, ToolResult(400 bytes / 4 = 100) → input.
        // No output-classified events were sent for the left side.
        assert_eq!(card.estimated_output_tokens, 0);
        assert_eq!(card.estimated_input_tokens, 600);
    }

    /// After collapse, if the winner is still running, the card_type must
    /// be Active (not stuck in Completed from a transient loser status).
    #[test]
    fn arena_collapse_restores_active_card_type_for_running_winner() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);

        // Loser stopped.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopped),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();
        assert!(card.arena.is_none());
        assert_eq!(card.task.state, TaskState::Running);
        assert!(
            matches!(card.card_type, TaskCardType::Active { .. }),
            "card_type must be Active for a running winner, got {:?}",
            card.card_type
        );
    }

    /// Winner completing BEFORE loser is cancelled — card should show
    /// Completed after collapse, not Running or Cancelled.
    #[test]
    fn arena_collapse_with_completed_winner_shows_completed() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Winner completes.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Completed),
            &settings,
        );

        // Now keep left (already completed).
        card.mark_arena_winner(ArenaSide::Left);

        // Loser cancelled.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Cancelled),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();
        assert!(card.arena.is_none(), "should collapse");
        assert_eq!(card.task.state, TaskState::Completed);
    }

    // -----------------------------------------------------------------------
    // Token estimation from Log and UserInput events
    // -----------------------------------------------------------------------

    fn log_event(message: &str) -> SessionEvent {
        SessionEvent::Log {
            level: LogLevel::Info,
            message: message.to_string(),
            tool_execution_id: None,
            ts: Utc::now(),
        }
    }

    fn user_input_event(content: &str) -> SessionEvent {
        SessionEvent::UserInput {
            author: "user".to_string(),
            content: content.to_string(),
            ts: Utc::now(),
        }
    }

    fn thought_event(thought: &str) -> SessionEvent {
        SessionEvent::Thought {
            thought: thought.to_string(),
            reasoning: None,
            ts: Utc::now(),
        }
    }

    #[test]
    fn non_arena_log_events_accumulate_output_token_counter_only() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        card.process_task_event(status_event(TaskState::Running), &settings);

        // 200 bytes / 4 = 50 tokens — Log is model OUTPUT (terminal text
        // written by the agent). Input tokens are tracked by dedicated event
        // types (UserInput, ToolResult, etc.).
        card.process_task_event(log_event(&"a".repeat(200)), &settings);
        assert_eq!(card.estimated_output_tokens, 50);
        assert_eq!(card.estimated_input_tokens, 0);

        // + 100 bytes / 4 = 25 more output tokens
        card.process_task_event(log_event(&"b".repeat(100)), &settings);
        assert_eq!(card.estimated_output_tokens, 75);
        assert_eq!(card.estimated_input_tokens, 0);
    }

    #[test]
    fn non_arena_user_input_events_accumulate_input_tokens() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        card.process_task_event(status_event(TaskState::Running), &settings);

        // 400 bytes / 4 = 100 tokens
        card.process_task_event(user_input_event(&"x".repeat(400)), &settings);
        assert_eq!(card.estimated_input_tokens, 100);
    }

    #[test]
    fn non_arena_thought_events_accumulate_output_tokens() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        card.process_task_event(status_event(TaskState::Running), &settings);

        // 120 bytes / 4 = 30 tokens
        card.process_task_event(thought_event(&"t".repeat(120)), &settings);
        assert_eq!(card.estimated_output_tokens, 30);
    }

    #[test]
    fn arena_log_events_accumulate_side_output_token_counter_only() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session("session-left", log_event(&"a".repeat(200)), &settings);

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.estimated_output_tokens, 50);
        assert_eq!(arena.left.estimated_input_tokens, 0);
        assert_eq!(arena.right.estimated_output_tokens, 0);
        assert_eq!(arena.right.estimated_input_tokens, 0);
    }

    #[test]
    fn arena_user_input_events_accumulate_side_input_tokens() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-right",
            user_input_event(&"q".repeat(80)),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.right.estimated_input_tokens, 20);
        assert_eq!(arena.left.estimated_input_tokens, 0);
    }

    /// Mixed events should accumulate tokens from all sources.
    #[test]
    fn non_arena_mixed_token_sources_accumulate() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        card.process_task_event(status_event(TaskState::Running), &settings);

        // Output tokens: Log (200/4=50) + Thought (120/4=30) = 80
        card.process_task_event(log_event(&"a".repeat(200)), &settings);
        card.process_task_event(thought_event(&"t".repeat(120)), &settings);
        assert_eq!(card.estimated_output_tokens, 80);

        // Input tokens: SandboxCompleted (500) + ToolResult (400/4=100) + UserInput (100/4=25) = 625
        // (Log does NOT count toward input — it's terminal output from the model.)
        card.process_task_event(sandbox_completed_event(Some(500)), &settings);
        card.process_task_event(tool_result_event(&"x".repeat(400)), &settings);
        card.process_task_event(user_input_event(&"q".repeat(100)), &settings);
        assert_eq!(card.estimated_input_tokens, 625);
    }

    // -----------------------------------------------------------------------
    // Arena keep edge cases
    // -----------------------------------------------------------------------

    /// Keep when loser has already reached Stopped — immediate collapse.
    #[test]
    fn arena_keep_with_already_stopped_loser_collapses_immediately() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        // Right side already stopped before keep.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopped),
            &settings,
        );

        // Keep left → right is loser AND already terminal.
        card.mark_arena_winner(ArenaSide::Left);
        let collapsed = card.try_collapse_arena_to_winner();

        assert!(collapsed.is_some(), "should collapse immediately");
        assert!(card.arena.is_none());
        assert_eq!(card.task.state, TaskState::Running);
    }

    /// Keep when loser has already completed — immediate collapse, winner
    /// should be the kept side's state, not the loser's Completed.
    #[test]
    fn arena_keep_with_completed_loser_preserves_winner_state() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Completed),
            &settings,
        );

        // Keep left — right (completed) is the loser.
        card.mark_arena_winner(ArenaSide::Left);
        let _ = card.try_collapse_arena_to_winner();

        assert!(card.arena.is_none());
        assert_eq!(
            card.task.state,
            TaskState::Running,
            "winner's Running state should be used, not loser's Completed"
        );
    }

    /// Both sides paused, then keep — loser paused is NOT terminal,
    /// so no immediate collapse.
    #[test]
    fn arena_keep_both_paused_no_immediate_collapse() {
        let mut card = make_test_arena_card();
        let settings = interactive_arena_settings();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Paused),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);
        let collapsed = card.try_collapse_arena_to_winner();

        assert!(
            collapsed.is_none(),
            "Paused is not terminal — no collapse yet"
        );
        assert!(card.arena.is_some());
    }

    /// Verify that collapse returns the loser's session_id for cleanup.
    #[test]
    fn arena_collapse_returns_loser_session_id() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopped),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);
        let collapsed = card.try_collapse_arena_to_winner();

        assert_eq!(
            collapsed,
            Some("session-right".to_string()),
            "should return loser's session_id"
        );
    }

    /// After collapse, winner's recent_output should be on the card.
    #[test]
    fn arena_collapse_preserves_winner_recent_output() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // Generate some output on the winner side.
        card.process_task_event_for_session(
            "session-left",
            log_event("winner output line 1"),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            log_event("winner output line 2"),
            &settings,
        );

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopped),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);
        let _ = card.try_collapse_arena_to_winner();

        assert!(card.arena.is_none());
        assert!(
            card.recent_output.iter().any(|l| l.contains("winner output")),
            "winner's recent_output should be preserved on the card"
        );
    }

    /// Winner state derivation: when finalized, non-status events
    /// should still derive from the winner's state.
    #[test]
    fn arena_finalized_non_status_events_use_winner_state() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);

        // Loser's paused side gets a tool use event — the card should
        // still reflect the winner's Running state.
        card.process_task_event_for_session(
            "session-right",
            SessionEvent::ToolUse {
                tool_name: "bash".to_string(),
                tool_args: serde_json::Value::Null,
                tool_execution_id: "exec-2".to_string(),
                status: ToolStatus::Started,
                ts: Utc::now(),
            },
            &settings,
        );

        assert_eq!(card.task.state, TaskState::Running);
    }

    /// Winner timing should be preserved after collapse.
    #[test]
    fn arena_collapse_preserves_winner_timing() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();
        let t0 = Utc::now();
        let t1 = t0 + chrono::Duration::seconds(5);

        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Running, t0),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event_at(TaskState::Running, t1),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopped),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);
        let _ = card.try_collapse_arena_to_winner();

        assert!(card.arena.is_none());
        assert_eq!(card.started_at, Some(t0), "winner's start time preserved");
        assert!(card.stopped_at.is_none(), "winner still running");
    }

    // -----------------------------------------------------------------------
    // Post-collapse loser event filtering tests
    // -----------------------------------------------------------------------

    #[test]
    fn post_collapse_loser_status_event_is_ignored() {
        // Regression: after arena collapse, late Status(Cancelled) events from
        // the loser's broadcast channel were processed by process_task_event
        // (which ignores session_id), corrupting the winner's card state.
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // Start both sides.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Keep left (winner), right becomes loser.
        card.mark_arena_winner(ArenaSide::Left);

        // Loser gets Cancelled.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Cancelled),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();

        assert!(card.arena.is_none(), "arena should be collapsed");
        assert_eq!(card.task.state, TaskState::Running, "winner still running");
        assert_eq!(
            card.collapsed_winner_session_id.as_deref(),
            Some("session-left"),
            "winner session_id recorded"
        );

        // Late loser event arrives after collapse — MUST be ignored.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Cancelled),
            &settings,
        );
        assert_eq!(
            card.task.state,
            TaskState::Running,
            "loser's late Cancelled must not corrupt winner state"
        );
        assert!(
            matches!(card.card_type, TaskCardType::Active { .. }),
            "card must remain Active, not flip to Completed"
        );
    }

    #[test]
    fn post_collapse_loser_log_event_is_ignored() {
        // After collapse, log events from the loser must not accumulate tokens
        // or output on the winner's card.
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );
        card.mark_arena_winner(ArenaSide::Left);
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Cancelled),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();

        assert!(card.arena.is_none());

        let tokens_before = card.estimated_output_tokens;
        let output_len_before = card.recent_output.len();

        // Late loser log event — should be silently dropped.
        card.process_task_event_for_session(
            "session-right",
            SessionEvent::Log {
                message: "loser's stale log line".to_string(),
                tool_execution_id: None,
                level: LogLevel::Info,
                ts: Utc::now(),
            },
            &settings,
        );

        assert_eq!(
            card.estimated_output_tokens, tokens_before,
            "loser's log must not add output tokens"
        );
        assert_eq!(
            card.recent_output.len(),
            output_len_before,
            "loser's log must not add to recent_output"
        );
    }

    #[test]
    fn post_collapse_winner_events_still_processed() {
        // After collapse, events from the winner's session must still be processed.
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );
        card.mark_arena_winner(ArenaSide::Left);
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Cancelled),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();

        assert!(card.arena.is_none());

        // Winner log event — must be processed normally.
        card.process_task_event_for_session(
            "session-left",
            SessionEvent::Log {
                message: "winner is still working".to_string(),
                tool_execution_id: None,
                level: LogLevel::Info,
                ts: Utc::now(),
            },
            &settings,
        );
        assert!(
            card.estimated_output_tokens > 0,
            "winner's log must accumulate output tokens"
        );
        assert!(
            card.recent_output.iter().any(|l| l.contains("winner is still working")),
            "winner's log must appear in recent_output"
        );

        // Winner completes normally.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Completed),
            &settings,
        );
        assert_eq!(card.task.state, TaskState::Completed);
        assert!(matches!(card.card_type, TaskCardType::Completed { .. }));
    }

    // -----------------------------------------------------------------------
    // Arena state machine edge case tests
    // -----------------------------------------------------------------------

    /// Right side wins (mirrors the left-wins tests for symmetry).
    #[test]
    fn arena_keep_right_side_wins() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Keep right → left is loser.
        card.mark_arena_winner(ArenaSide::Right);

        // Loser (left) gets cancelled.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Cancelled),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();

        // Arena should collapse, winner state preserved.
        assert!(card.arena.is_none(), "arena should collapse");
        assert_eq!(card.task.state, TaskState::Running);
        assert_eq!(
            card.collapsed_winner_session_id.as_deref(),
            Some("session-right"),
            "right side winner session_id recorded"
        );
    }

    /// Both sides complete before keep is called — keep the left side.
    /// The card should show Completed (winner's terminal state).
    #[test]
    fn arena_both_sides_complete_before_keep() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Both complete.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Completed),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Completed),
            &settings,
        );

        // Arena not yet finalized — no winner marked, so no collapse yet.
        // (The combined_arena_state picks "worst" non-finalized state, so
        // Completed is correct.)
        assert!(card.arena.is_some(), "no winner marked yet, arena stays");

        // Now keep left.
        card.mark_arena_winner(ArenaSide::Left);

        // Loser is already in terminal state → collapse should succeed.
        let loser_sid = card.try_collapse_arena_to_winner();
        assert_eq!(loser_sid.as_deref(), Some("session-right"));
        assert!(card.arena.is_none());
        assert_eq!(card.task.state, TaskState::Completed);
        assert!(matches!(card.card_type, TaskCardType::Completed { .. }));
    }

    /// Mark winner twice on the same side should be idempotent.
    #[test]
    fn arena_mark_winner_idempotent() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);
        let arena1 = card.arena.clone();

        card.mark_arena_winner(ArenaSide::Left);
        let arena2 = card.arena.clone();

        assert_eq!(arena1, arena2, "double mark_winner should be idempotent");
    }

    /// Loser goes through Stopping → Stopped (multi-step shutdown).
    #[test]
    fn arena_loser_multi_step_shutdown() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);

        // Loser transitions: Running → Stopping.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopping),
            &settings,
        );
        assert!(
            card.arena.is_some(),
            "Stopping is not terminal, no collapse yet"
        );
        assert_eq!(
            card.task.state,
            TaskState::Running,
            "winner state should be reflected"
        );

        // Loser transitions: Stopping → Stopped.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopped),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();

        assert!(
            card.arena.is_none(),
            "Stopped is terminal, should collapse now"
        );
        assert_eq!(card.task.state, TaskState::Running);
    }

    /// After collapse, late loser Failed event should be ignored.
    #[test]
    fn post_collapse_loser_failed_event_is_ignored() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );
        card.mark_arena_winner(ArenaSide::Left);
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopped),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();

        assert!(card.arena.is_none());

        // Late loser Failed event — must be ignored.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Failed),
            &settings,
        );
        assert_eq!(
            card.task.state,
            TaskState::Running,
            "loser's late Failed must not corrupt winner state"
        );
    }

    /// After collapse, late loser Thought event should not accumulate tokens.
    #[test]
    fn post_collapse_loser_thought_event_is_ignored() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );
        card.mark_arena_winner(ArenaSide::Left);
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Cancelled),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();

        assert!(card.arena.is_none());

        let tokens_before = card.estimated_output_tokens;

        // Late loser Thought — should be silently dropped.
        card.process_task_event_for_session(
            "session-right",
            thought_event("loser still thinking"),
            &settings,
        );
        assert_eq!(
            card.estimated_output_tokens, tokens_before,
            "loser's late Thought must not add output tokens"
        );
    }

    /// After collapse, late loser UserInput event should not accumulate tokens.
    #[test]
    fn post_collapse_loser_user_input_event_is_ignored() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );
        card.mark_arena_winner(ArenaSide::Left);
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Cancelled),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();

        assert!(card.arena.is_none());

        let tokens_before = card.estimated_input_tokens;

        // Late loser UserInput — should be silently dropped.
        card.process_task_event_for_session(
            "session-right",
            user_input_event("stale reprompt from loser"),
            &settings,
        );
        assert_eq!(
            card.estimated_input_tokens, tokens_before,
            "loser's late UserInput must not add input tokens"
        );
    }

    /// Reprompt (Paused→Running) on arena side should work before finalization.
    #[test]
    fn arena_reprompt_before_finalization_clears_stopped_at() {
        let mut card = make_test_arena_card();
        let settings = interactive_arena_settings();
        let t0 = Utc::now();
        let t1 = t0 + chrono::Duration::seconds(10);
        let t2 = t0 + chrono::Duration::seconds(20);

        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Running, t0),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event_at(TaskState::Running, t0),
            &settings,
        );

        // Left side stops.
        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Stopped, t1),
            &settings,
        );
        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.stopped_at, Some(t1));

        // Left side resumes (reprompt).
        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Running, t2),
            &settings,
        );
        let arena = card.arena.as_ref().unwrap();
        assert!(
            arena.left.stopped_at.is_none(),
            "reprompt should clear stopped_at"
        );
        assert_eq!(
            arena.left.started_at,
            Some(t0),
            "started_at should not change on reprompt"
        );
    }

    /// Winner's state transitions after collapse should work normally.
    /// Specifically: Running → Paused → Running (reprompt) → Completed.
    #[test]
    fn post_collapse_winner_full_lifecycle() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );
        card.mark_arena_winner(ArenaSide::Left);
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Cancelled),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();

        assert!(card.arena.is_none());

        // Winner pauses.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        assert_eq!(card.task.state, TaskState::Paused);

        // Winner receives reprompt via UserInput — should auto-resume.
        card.process_task_event_for_session(
            "session-left",
            user_input_event("continue with fixes"),
            &settings,
        );
        assert_eq!(
            card.task.state,
            TaskState::Running,
            "UserInput should auto-resume from Paused"
        );

        // Winner completes.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Completed),
            &settings,
        );
        assert_eq!(card.task.state, TaskState::Completed);
        assert!(matches!(card.card_type, TaskCardType::Completed { .. }));
    }

    /// Collapse with right-side winner — verify tokens and timing are correct.
    #[test]
    fn arena_collapse_right_winner_preserves_metrics() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();
        let t0 = Utc::now();
        let t1 = t0 + chrono::Duration::seconds(3);

        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Running, t0),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event_at(TaskState::Running, t1),
            &settings,
        );

        // Right side generates output tokens.
        card.process_task_event_for_session(
            "session-right",
            log_event(&"r".repeat(200)),
            &settings,
        );
        // Left side generates different tokens (should be discarded on collapse).
        card.process_task_event_for_session("session-left", log_event(&"l".repeat(800)), &settings);

        // Keep right.
        card.mark_arena_winner(ArenaSide::Right);
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Cancelled),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();
        assert!(card.arena.is_none());
        assert_eq!(card.started_at, Some(t1), "right's start time preserved");
        // Right had 200 bytes / 4 = 50 output tokens.
        assert_eq!(card.estimated_output_tokens, 50);
    }

    /// Verify that no winner marked + no terminal state = no collapse.
    #[test]
    fn arena_no_collapse_without_winner() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Right side stops — but no winner was marked.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopped),
            &settings,
        );

        // Arena should still be present (no winner = no collapse).
        assert!(
            card.arena.is_some(),
            "no winner marked, arena should not collapse"
        );
    }

    /// Arena with loser reaching Failed (not Cancelled/Stopped) should collapse.
    #[test]
    fn arena_collapse_on_loser_failed() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);

        // Loser fails (rather than being cancelled/stopped).
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Failed),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();
        assert!(card.arena.is_none(), "Failed is terminal, should collapse");
        assert_eq!(card.task.state, TaskState::Running, "winner still running");
    }

    /// Arena with loser reaching Completed (unusual but possible) should collapse.
    #[test]
    fn arena_collapse_on_loser_completed() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);

        // Loser completes (e.g. agent finished before the cancel propagated).
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Completed),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();
        assert!(
            card.arena.is_none(),
            "Completed is terminal, should collapse"
        );
        assert_eq!(card.task.state, TaskState::Running, "winner still running");
    }

    /// Both arena sides receive rapid interleaved events without finalization.
    /// The card state should always reflect combined_arena_state.
    #[test]
    fn arena_rapid_interleaved_events_no_finalization() {
        let mut card = make_test_arena_card();
        let settings = interactive_arena_settings();

        // Alternate events on both sides rapidly.
        let events = vec![
            ("session-left", status_event(TaskState::Running)),
            ("session-right", status_event(TaskState::Running)),
            ("session-left", log_event("left thinking...")),
            ("session-right", log_event("right thinking...")),
            ("session-left", thought_event("left reasoning")),
            ("session-right", thought_event("right reasoning")),
            ("session-left", log_event("left editing file")),
            ("session-right", log_event("right editing file")),
            ("session-left", status_event(TaskState::Pausing)),
            ("session-right", log_event("right still going")),
            ("session-left", status_event(TaskState::Paused)),
        ];

        for (sid, event) in events {
            card.process_task_event_for_session(sid, event, &settings);
        }

        assert!(card.arena.is_some(), "arena should still be active");

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.state, TaskState::Paused);
        assert_eq!(arena.right.state, TaskState::Running);

        // Both sides should have accumulated output tokens.
        assert!(arena.left.estimated_output_tokens > 0);
        assert!(arena.right.estimated_output_tokens > 0);

        // Both sides should have recent output lines.
        assert!(!arena.left.recent_output.is_empty());
        assert!(!arena.right.recent_output.is_empty());
    }

    /// Token accumulation should be independent per arena side.
    #[test]
    fn arena_token_accumulation_per_side() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Left gets 100 bytes of log → 25 output tokens (Log = model output only).
        card.process_task_event_for_session("session-left", log_event(&"a".repeat(100)), &settings);
        // Right gets 400 bytes of log → 100 output tokens.
        card.process_task_event_for_session(
            "session-right",
            log_event(&"b".repeat(400)),
            &settings,
        );

        // Left gets tool result → input tokens only.
        card.process_task_event_for_session(
            "session-left",
            tool_result_event(&"x".repeat(200)),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.estimated_output_tokens, 25);
        assert_eq!(arena.right.estimated_output_tokens, 100);
        // Left: ToolResult(50) = 50. Right: 0 (Log doesn't count as input).
        assert_eq!(arena.left.estimated_input_tokens, 50);
        assert_eq!(arena.right.estimated_input_tokens, 0);
    }

    // -----------------------------------------------------------------------
    // Bug 5 regression: collapse must set winner title and agents
    // -----------------------------------------------------------------------

    #[test]
    fn collapse_sets_winner_title_and_agents() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // Confirm initial title includes both agents.
        assert_eq!(card.title, "Arena Test");
        assert_eq!(card.task.agents.len(), 2);

        // Both sides running.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Keep RIGHT (the Codex side) as winner.
        card.mark_arena_winner(ArenaSide::Right);

        // Loser (left) stops.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Stopped),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();

        assert!(card.arena.is_none(), "arena should be collapsed");

        // Title should now be the winner's display name, not "Arena Test".
        let expected_name = "GPT-5"; // display_name of the right side
        assert_eq!(
            card.title, expected_name,
            "title should be the winner's display name after collapse"
        );

        // Agents list should contain only the winner.
        assert_eq!(card.task.agents.len(), 1);
        assert_eq!(card.task.agents[0].display_name(), expected_name);

        // Metadata models should also reflect the winner.
        assert_eq!(card.metadata.models.len(), 1);
        assert_eq!(card.metadata.models[0].display_name(), expected_name);
    }

    /// Same test but with the left side as winner, to verify symmetry.
    #[test]
    fn collapse_sets_winner_title_left_winner() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Keep LEFT (Claude Opus) as winner.
        card.mark_arena_winner(ArenaSide::Left);

        // Loser (right) stops.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopped),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();

        assert!(card.arena.is_none());
        assert_eq!(card.title, "Claude Opus");
        assert_eq!(card.task.agents.len(), 1);
        assert_eq!(card.task.agents[0].display_name(), "Claude Opus");
    }

    // -----------------------------------------------------------------------
    // Bug 3 regression: ToolUse and CommandChunk accumulate tokens
    // -----------------------------------------------------------------------

    #[test]
    fn token_accumulation_from_tool_use_non_arena() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        card.process_task_event(status_event(TaskState::Running), &settings);

        // ToolUse with JSON args → output tokens (the model generates tool call args).
        let tool_args = serde_json::json!({
            "command": "ls -la /home/user/project",
            "description": "List files in project directory"
        });
        card.process_task_event(
            SessionEvent::ToolUse {
                tool_name: "bash".to_string(),
                tool_args: tool_args.clone(),
                tool_execution_id: "exec-tu-1".to_string(),
                status: ToolStatus::Started,
                ts: Utc::now(),
            },
            &settings,
        );

        let expected_tokens = (tool_args.to_string().len() as u64) / 4;
        assert!(expected_tokens > 0, "tool_args should produce some tokens");
        assert_eq!(card.estimated_output_tokens, expected_tokens);
    }

    #[test]
    fn token_accumulation_from_command_chunk_non_arena() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        card.process_task_event(status_event(TaskState::Running), &settings);

        // CommandChunk with raw bytes → input tokens (command output read by agent).
        let data = b"total 42\ndrwxr-xr-x 2 user user 4096 Jan 1 00:00 src\n".to_vec();
        card.process_task_event(
            SessionEvent::CommandChunk {
                execution_id: "exec-cc-1".to_string(),
                data: data.clone(),
                is_stderr: false,
                ts: Utc::now(),
            },
            &settings,
        );

        let expected_tokens = (data.len() as u64) / 4;
        assert_eq!(card.estimated_input_tokens, expected_tokens);
    }

    #[test]
    fn token_accumulation_from_tool_use_arena() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        let tool_args = serde_json::json!({"file": "main.rs", "content": "fn main() {}"});
        card.process_task_event_for_session(
            "session-left",
            SessionEvent::ToolUse {
                tool_name: "write".to_string(),
                tool_args: tool_args.clone(),
                tool_execution_id: "exec-tu-a".to_string(),
                status: ToolStatus::Started,
                ts: Utc::now(),
            },
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        let expected = (tool_args.to_string().len() as u64) / 4;
        // ToolUse is model-generated output (tool call arguments).
        assert_eq!(arena.left.estimated_output_tokens, expected);
        assert_eq!(arena.right.estimated_output_tokens, 0);
    }

    #[test]
    fn token_accumulation_from_command_chunk_arena() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        let data = b"Compiling agent-harbor v0.1.0\n".to_vec();
        card.process_task_event_for_session(
            "session-right",
            SessionEvent::CommandChunk {
                execution_id: "exec-cc-a".to_string(),
                data: data.clone(),
                is_stderr: false,
                ts: Utc::now(),
            },
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        let expected = (data.len() as u64) / 4;
        // CommandChunk is command output read by the agent — input tokens.
        assert_eq!(arena.right.estimated_input_tokens, expected);
        assert_eq!(arena.left.estimated_input_tokens, 0);
    }

    // -----------------------------------------------------------------------
    // Bug 4 regression: status must not regress to Queued/Provisioning
    // -----------------------------------------------------------------------

    #[test]
    fn status_no_regression_to_provisioning_from_running() {
        // clamp_status_update should prevent Running → Provisioning.
        let result = clamp_status_update(TaskState::Running, TaskState::Provisioning);
        assert_eq!(
            result,
            TaskState::Running,
            "Running must not regress to Provisioning"
        );
    }

    #[test]
    fn status_no_regression_to_queued_from_paused() {
        let result = clamp_status_update(TaskState::Paused, TaskState::Queued);
        assert_eq!(
            result,
            TaskState::Paused,
            "Paused must not regress to Queued"
        );
    }

    #[test]
    fn status_no_regression_to_provisioning_from_stopped() {
        let result = clamp_status_update(TaskState::Stopped, TaskState::Provisioning);
        assert_eq!(
            result,
            TaskState::Stopped,
            "Stopped must not regress to Provisioning"
        );
    }

    #[test]
    fn status_allows_paused_to_running_reprompt() {
        // Paused → Running must be allowed (reprompt cycle).
        let result = clamp_status_update(TaskState::Paused, TaskState::Running);
        assert_eq!(
            result,
            TaskState::Running,
            "Paused → Running should be allowed for reprompt"
        );
    }

    #[test]
    fn status_allows_running_to_paused() {
        let result = clamp_status_update(TaskState::Running, TaskState::Paused);
        assert_eq!(
            result,
            TaskState::Paused,
            "Running → Paused should be allowed"
        );
    }

    #[test]
    fn status_allows_provisioning_to_running() {
        let result = clamp_status_update(TaskState::Provisioning, TaskState::Running);
        assert_eq!(
            result,
            TaskState::Running,
            "Provisioning → Running should be allowed"
        );
    }

    #[test]
    fn status_no_regression_in_arena_side() {
        // Verify that clamp_status_update is used in arena side updates.
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // Set left side to Running.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        assert_eq!(card.arena.as_ref().unwrap().left.state, TaskState::Running);

        // Send a stale Provisioning event — should be clamped.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Provisioning),
            &settings,
        );
        assert_eq!(
            card.arena.as_ref().unwrap().left.state,
            TaskState::Running,
            "arena side should not regress from Running to Provisioning"
        );
    }

    // -----------------------------------------------------------------------
    // Bug 2 regression: force_collapse_arena bypasses loser terminal check
    // -----------------------------------------------------------------------

    #[test]
    fn force_collapse_bypasses_loser_terminal_check() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // Both sides running.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Mark right as winner. Left (loser) is still Running.
        card.mark_arena_winner(ArenaSide::Right);

        // Normal collapse should fail — loser not terminal.
        assert!(card.try_collapse_arena_to_winner().is_none());
        assert!(card.arena.is_some());

        // Force collapse should succeed despite loser still Running.
        let result = card.force_collapse_arena();
        assert_eq!(result, Some("session-left".to_string()));
        assert!(card.arena.is_none(), "arena should be force-collapsed");

        // Card should reflect winner's state.
        assert_eq!(card.task.state, TaskState::Running);
        assert_eq!(card.title, "GPT-5");
        assert_eq!(card.task.agents.len(), 1);
    }

    #[test]
    fn force_collapse_returns_none_when_not_finalized() {
        let mut card = make_test_arena_card();
        // No winner marked.
        assert!(card.force_collapse_arena().is_none());
        assert!(card.arena.is_some());
    }

    #[test]
    fn force_collapse_returns_none_when_no_arena() {
        let mut card = make_test_arena_card();
        card.arena = None;
        assert!(card.force_collapse_arena().is_none());
    }

    /// Regression: when right agent is winner, collapse should correctly
    /// identify winner and loser, updating title to the right agent's name.
    #[test]
    fn force_collapse_right_winner_sets_correct_title() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Add tokens to the right (winner) side.
        card.process_task_event_for_session(
            "session-right",
            sandbox_completed_event(Some(999)),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Right);

        let result = card.force_collapse_arena();
        assert!(result.is_some());
        assert!(card.arena.is_none());

        // Winner is right → title should be "GPT-5", not "Claude Opus".
        assert_eq!(card.title, "GPT-5");
        // SandboxCommandCompleted is classified as input tokens (command output
        // fed back into the agent's context window), not output tokens.
        assert_eq!(card.estimated_input_tokens, 999);
        assert_eq!(card.estimated_output_tokens, 0);
        assert_eq!(
            card.collapsed_winner_session_id,
            Some("session-right".to_string())
        );
    }

    // -----------------------------------------------------------------------
    // arena_originated: metrics-only rendering and toggle guard
    // -----------------------------------------------------------------------

    #[test]
    fn arena_originated_set_on_arena_card() {
        let card = make_test_arena_card();
        assert!(
            card.arena_originated,
            "arena card must have arena_originated=true"
        );
    }

    #[test]
    fn arena_originated_false_on_non_arena_card() {
        let card = make_test_non_arena_card();
        assert!(
            !card.arena_originated,
            "non-arena card must have arena_originated=false"
        );
    }

    /// toggle_show_logs is a no-op when arena_originated is true.
    #[test]
    fn arena_originated_blocks_show_logs_toggle() {
        let mut card = make_test_arena_card();
        assert!(!card.show_logs);
        card.toggle_show_logs();
        assert!(
            !card.show_logs,
            "toggle_show_logs must be a no-op on arena-originated cards"
        );
        assert!(
            !card.needs_redraw,
            "no redraw needed when toggle is blocked"
        );
    }

    /// After collapse, arena_originated must remain true so the card
    /// still always shows metrics.
    #[test]
    fn arena_originated_preserved_after_collapse() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);

        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Stopped),
            &settings,
        );

        // Explicitly call try_collapse_arena_to_winner to test the utility
        // function (no longer triggered automatically by events).
        let _ = card.try_collapse_arena_to_winner();

        assert!(card.arena.is_none(), "arena should be collapsed");
        assert!(
            card.arena_originated,
            "arena_originated must be preserved after collapse"
        );
        // Toggle should still be blocked.
        card.toggle_show_logs();
        assert!(!card.show_logs);
    }

    /// After force collapse, arena_originated must remain true.
    #[test]
    fn arena_originated_preserved_after_force_collapse() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);
        let _ = card.force_collapse_arena();

        assert!(card.arena.is_none());
        assert!(
            card.arena_originated,
            "arena_originated must be preserved after force collapse"
        );
    }

    // -----------------------------------------------------------------------
    // Status transition accuracy tests (DS-092, DS-093, DS-116)
    // -----------------------------------------------------------------------

    /// DS-092: A Running→Paused transition fires exactly once per prompt.
    /// Feed Running + Paused events and confirm no duplicate Paused state.
    #[test]
    fn status_transition_fires_once_per_prompt() {
        let mut card = make_test_arena_card();
        let settings = interactive_arena_settings();

        // Single prompt cycle: Running → Paused
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        assert_eq!(card.arena.as_ref().unwrap().left.state, TaskState::Running);

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        assert_eq!(card.arena.as_ref().unwrap().left.state, TaskState::Paused);

        // Duplicate Paused event should not change anything or cause inconsistency.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        assert_eq!(
            card.arena.as_ref().unwrap().left.state,
            TaskState::Paused,
            "Duplicate Paused must not change state"
        );
    }

    /// DS-093: Multiple reprompt cycles without spurious transitions.
    /// Simulate 3 prompt/reprompt cycles and verify the state machine is clean.
    #[test]
    fn multiple_reprompt_cycles_no_spurious_transitions() {
        let mut card = make_test_arena_card();
        let settings = interactive_arena_settings();

        for cycle in 0..3 {
            // Running phase
            card.process_task_event_for_session(
                "session-left",
                status_event(TaskState::Running),
                &settings,
            );
            assert_eq!(
                card.arena.as_ref().unwrap().left.state,
                TaskState::Running,
                "cycle {} should be Running",
                cycle
            );

            // Completion → Paused
            card.process_task_event_for_session(
                "session-left",
                status_event(TaskState::Paused),
                &settings,
            );
            assert_eq!(
                card.arena.as_ref().unwrap().left.state,
                TaskState::Paused,
                "cycle {} should be Paused after completion",
                cycle
            );
        }

        // After 3 cycles, arena should still be intact.
        assert!(
            card.arena.is_some(),
            "Arena must persist after multiple reprompt cycles"
        );
        // No unexpected winner/loser assignments.
        let arena = card.arena.as_ref().unwrap();
        assert_eq!(
            arena.left.outcome,
            ArenaOutcome::Running,
            "No winner should be assigned during normal reprompt cycles"
        );
    }

    /// DS-116: Status transitions correct with 5 concurrent agents.
    /// Create 5 task cards, send interleaved Running/Paused events per card,
    /// assert all reach correct final states.
    #[test]
    fn five_concurrent_agents_no_stuck_states() {
        let settings = interactive_arena_settings();

        // Create 5 independent arena cards.
        let mut cards: Vec<TaskExecutionViewModel> =
            (0..5).map(|_| make_test_arena_card()).collect();

        // Interleave events across all cards — simulate concurrent processing.
        for card in &mut cards {
            card.process_task_event_for_session(
                "session-left",
                status_event(TaskState::Running),
                &settings,
            );
        }
        for card in &mut cards {
            card.process_task_event_for_session(
                "session-right",
                status_event(TaskState::Running),
                &settings,
            );
        }
        // Now pause all left sessions.
        for card in &mut cards {
            card.process_task_event_for_session(
                "session-left",
                status_event(TaskState::Paused),
                &settings,
            );
        }
        // Now pause all right sessions.
        for card in &mut cards {
            card.process_task_event_for_session(
                "session-right",
                status_event(TaskState::Paused),
                &settings,
            );
        }

        // Verify all 5 cards have consistent states.
        for (i, card) in cards.iter().enumerate() {
            let arena =
                card.arena.as_ref().unwrap_or_else(|| panic!("card {} arena must exist", i));
            assert_eq!(
                arena.left.state,
                TaskState::Paused,
                "card {} left should be Paused",
                i
            );
            assert_eq!(
                arena.right.state,
                TaskState::Paused,
                "card {} right should be Paused",
                i
            );
        }
    }

    // -----------------------------------------------------------------------
    // Non-interactive arena mode tests
    // -----------------------------------------------------------------------

    /// Helper: build Settings with non-interactive arena mode enabled.
    fn non_interactive_settings() -> Settings {
        Settings {
            agent_arena_non_interactive: Some(true),
            ..Settings::default()
        }
    }

    /// In non-interactive mode, a Paused status event should be remapped to
    /// Completed — the agent finished its single prompt.
    #[test]
    fn non_interactive_arena_paused_maps_to_completed() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Start both sides.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Left side sends Paused — should become Completed in non-interactive.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(
            arena.left.state,
            TaskState::Completed,
            "Paused should be remapped to Completed in non-interactive mode"
        );
    }

    /// In non-interactive mode, UserInput events should NOT resume a paused
    /// (now Completed) arena side — agents are one-shot.
    #[test]
    fn non_interactive_arena_user_input_does_not_resume() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Start and complete the left side.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        assert_eq!(
            card.arena.as_ref().unwrap().left.state,
            TaskState::Completed,
        );

        // UserInput on the completed side should NOT resume it.
        card.process_task_event_for_session(
            "session-left",
            SessionEvent::UserInput {
                author: "user".to_string(),
                content: "continue".to_string(),
                ts: Utc::now(),
            },
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(
            arena.left.state,
            TaskState::Completed,
            "UserInput should not resume a Completed side in non-interactive mode"
        );
    }

    /// In non-interactive mode, picking a winner should NOT trigger collapse.
    /// Both sides remain visible in the arena.
    #[test]
    fn non_interactive_arena_winner_selection_does_not_collapse() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Both sides run and complete.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Paused),
            &settings,
        );

        // Both should be Completed.
        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.state, TaskState::Completed);
        assert_eq!(arena.right.state, TaskState::Completed);

        // Pick a winner.
        card.mark_arena_winner(ArenaSide::Left);

        // Arena should NOT collapse — both sides persist.
        assert!(
            card.arena.is_some(),
            "Arena should persist after winner selection in non-interactive mode"
        );

        // A status event on the loser side should also NOT trigger collapse.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Completed),
            &settings,
        );
        assert!(
            card.arena.is_some(),
            "Arena should still persist after loser status event"
        );
    }

    /// In non-interactive mode, the card state should be Completed when both
    /// sides are done and a winner is picked.
    #[test]
    fn non_interactive_arena_both_completed_card_state() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Paused),
            &settings,
        );
        card.mark_arena_winner(ArenaSide::Left);

        // Trigger state re-derive via a status event.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Completed),
            &settings,
        );

        assert_eq!(
            card.metadata.state,
            TaskState::Completed,
            "Card should be Completed when both sides are done and winner is picked"
        );
    }

    /// In non-interactive mode, the card stays Running while the loser side is
    /// still active, even after a winner is picked.
    #[test]
    fn non_interactive_arena_loser_still_running_card_running() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Left completes, right is still running.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);

        // Card should stay Running because the loser (right) is still active.
        assert_eq!(
            card.metadata.state,
            TaskState::Running,
            "Card should stay Running while loser is still active"
        );

        // Now the loser finishes.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Paused),
            &settings,
        );

        // Card should now reflect the winner's state (Completed).
        assert_eq!(
            card.metadata.state,
            TaskState::Completed,
            "Card should be Completed once loser finishes"
        );
    }

    /// In non-interactive mode, stopped_at should be set when Paused→Completed
    /// remap fires, not cleared.
    #[test]
    fn non_interactive_arena_stopped_at_set_on_paused() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();
        let t0 = Utc::now();
        let t1 = t0 + chrono::Duration::seconds(10);

        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Running, t0),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Paused, t1),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.state, TaskState::Completed);
        assert_eq!(
            arena.left.stopped_at,
            Some(t1),
            "stopped_at should be set when Paused remaps to Completed"
        );
    }

    /// Verify that interactive mode (default settings) still works: Paused stays
    /// Paused, not remapped to Completed.
    #[test]
    fn interactive_arena_paused_stays_paused() {
        let mut card = make_test_arena_card();
        let settings = interactive_arena_settings();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(
            arena.left.state,
            TaskState::Paused,
            "Paused should stay Paused in interactive (default) mode"
        );
    }

    /// Interactive mode: picking a winner does not collapse the arena.
    /// Both sides persist after winner selection.
    #[test]
    fn interactive_arena_winner_does_not_collapse() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);

        // Loser reaches terminal state — arena should still persist (no collapse).
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Cancelled),
            &settings,
        );

        assert!(
            card.arena.is_some(),
            "Arena should persist after loser terminates — no collapse in either mode"
        );

        // The card state should use the winner's state since the loser is terminal.
        assert_eq!(card.task.state, TaskState::Running);
    }

    // -----------------------------------------------------------------------
    // Arena persistence after winner selection
    // -----------------------------------------------------------------------

    /// Both arena sides persist after winner selection in interactive mode.
    /// Verifies that the arena is still present, both sides have the correct
    /// outcomes, and both session IDs remain accessible.
    #[test]
    fn interactive_arena_both_persist_after_winner_selection() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);

        let arena = card.arena.as_ref().expect("arena should persist after winner selection");
        assert_eq!(arena.left.outcome, ArenaOutcome::Winner);
        assert_eq!(arena.right.outcome, ArenaOutcome::Loser);
        assert_eq!(arena.left.session_id.as_deref(), Some("session-left"));
        assert_eq!(arena.right.session_id.as_deref(), Some("session-right"));
        assert!(
            arena.is_finalized(),
            "arena should be finalized after winner selection"
        );
    }

    /// After marking a winner in interactive mode, the loser's state continues
    /// to update when events arrive — it keeps running and is not killed.
    #[test]
    fn interactive_arena_loser_keeps_running_after_winner_selection() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);

        // Loser receives ToolUse event — should still process it.
        card.process_task_event_for_session(
            "session-right",
            SessionEvent::ToolUse {
                tool_name: "bash".to_string(),
                tool_args: serde_json::json!({"command": "ls"}),
                tool_execution_id: "exec-1".to_string(),
                status: ToolStatus::Started,
                ts: Utc::now(),
            },
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        // The loser side should still be Running (not killed/stopped).
        assert_eq!(
            arena.right.state,
            TaskState::Running,
            "Loser should still be Running after receiving events"
        );
        assert_eq!(arena.right.outcome, ArenaOutcome::Loser);

        // Verify the card state reflects that the loser is still active.
        assert_eq!(
            card.metadata.state,
            TaskState::Running,
            "Card state should be Running while loser is still active"
        );
    }

    /// After finalization, the derived card state is Running while the loser is
    /// still active, and switches to the winner's state once the loser completes.
    /// This now applies to both interactive and non-interactive modes.
    #[test]
    fn interactive_arena_derive_state_uses_both_sides_after_finalization() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Winner completes, loser still running.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Completed),
            &settings,
        );

        card.mark_arena_winner(ArenaSide::Left);

        // Card should be Running while loser (right) is still active.
        assert_eq!(
            card.metadata.state,
            TaskState::Running,
            "Card should be Running while loser is still active after finalization"
        );

        // Now the loser completes.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Completed),
            &settings,
        );

        // Card should now reflect the winner's state (Completed).
        assert_eq!(
            card.metadata.state,
            TaskState::Completed,
            "Card should use winner's state once loser reaches terminal state"
        );

        // Arena still persists.
        assert!(
            card.arena.is_some(),
            "Arena should persist even after both sides complete"
        );
    }

    // -----------------------------------------------------------------------
    // Arena recent_output population & sanitization tests
    // -----------------------------------------------------------------------

    /// Log events should populate the correct arena side's `recent_output`
    /// via `summarize_event_for_dashboard`.
    #[test]
    fn arena_recent_output_populated_from_log_events() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        card.process_task_event_for_session(
            "session-left",
            log_event("left side output"),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            log_event("right side output"),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert!(
            arena.left.recent_output.iter().any(|l| l.contains("left side output")),
            "Left side should contain 'left side output', got: {:?}",
            arena.left.recent_output,
        );
        assert!(
            arena.right.recent_output.iter().any(|l| l.contains("right side output")),
            "Right side should contain 'right side output', got: {:?}",
            arena.right.recent_output,
        );
        // Cross-contamination check: left should NOT have right's output.
        assert!(
            !arena.left.recent_output.iter().any(|l| l.contains("right side output")),
            "Left side should not contain right side output",
        );
    }

    /// ANSI escape sequences should be stripped from arena `recent_output`
    /// at storage time (via `sanitize_display_text`).
    #[test]
    fn arena_recent_output_is_sanitized() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // Send a log event with ANSI color codes.
        card.process_task_event_for_session(
            "session-left",
            SessionEvent::Log {
                level: LogLevel::Info,
                message: "\x1b[31mred text\x1b[0m normal".to_string(),
                tool_execution_id: None,
                ts: Utc::now(),
            },
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        for line in &arena.left.recent_output {
            assert!(
                !line.contains("\x1b["),
                "Arena recent_output should not contain ANSI escapes, got: {:?}",
                line,
            );
        }
        // The text content should still be present.
        assert!(
            arena.left.recent_output.iter().any(|l| l.contains("red text")),
            "Sanitized output should still contain the text content",
        );
    }

    // -----------------------------------------------------------------------
    // Silent arena failure detection tests
    // -----------------------------------------------------------------------

    /// When a side goes directly to Completed without ever reaching Running
    /// (started_at is None) and has no output, it should be remapped to Failed
    /// with an explanatory message.
    #[test]
    fn arena_completed_remapped_to_failed_when_never_started() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // Send Completed directly — no Running event first.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Completed),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(
            arena.left.state,
            TaskState::Failed,
            "Side that completed without starting should be remapped to Failed"
        );
        assert!(
            arena.left.recent_output.iter().any(|l| l.contains("never responded")),
            "Failed side should have an explanatory error message, got: {:?}",
            arena.left.recent_output,
        );
    }

    /// Normal completion (side reached Running first, so started_at is set)
    /// should NOT be remapped to Failed.
    #[test]
    fn arena_completed_not_remapped_when_started() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // Start normally, then complete.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Completed),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(
            arena.left.state,
            TaskState::Completed,
            "Side that ran normally should stay Completed"
        );
    }

    /// If a side has output but never reached Running (started_at is None),
    /// it should stay Completed — the agent was working (maybe output arrived
    /// before the Running status event).
    #[test]
    fn arena_completed_not_remapped_when_has_output() {
        let mut card = make_test_arena_card();
        let settings = Settings::default();

        // Send some output before the Completed status.
        card.process_task_event_for_session(
            "session-left",
            log_event("some agent output"),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Completed),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(
            arena.left.state,
            TaskState::Completed,
            "Side with output should stay Completed even without started_at"
        );
    }

    // -----------------------------------------------------------------------
    // battle_complete flag tests
    // -----------------------------------------------------------------------

    /// When both sides of a non-interactive arena reach terminal states,
    /// battle_complete must be set to true.
    #[test]
    fn battle_complete_set_when_non_interactive_arena_finishes() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();
        assert!(!card.battle_complete, "initially false");

        // Start both sides.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );
        assert!(!card.battle_complete, "still false while running");

        // Complete left side (Paused → Completed in non-interactive mode).
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        assert!(
            !card.battle_complete,
            "still false — only one side finished"
        );

        // Complete right side.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Paused),
            &settings,
        );
        assert!(
            card.battle_complete,
            "must be true once both sides reach terminal state in non-interactive mode"
        );
    }

    /// In interactive arena mode, battle_complete should never be set — even
    /// when both sides complete. Interactive arenas use the standard "Completed"
    /// visual.
    #[test]
    fn battle_complete_not_set_in_interactive_mode() {
        let mut card = make_test_arena_card();
        let settings = interactive_arena_settings();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Completed),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Completed),
            &settings,
        );

        assert!(
            !card.battle_complete,
            "interactive arena should never set battle_complete"
        );
    }

    /// Normal (non-arena) tasks should never have battle_complete set.
    #[test]
    fn battle_complete_not_set_for_non_arena_tasks() {
        let mut card = make_test_non_arena_card();
        let settings = non_interactive_settings();

        card.process_task_event_for_session(
            "session-1",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-1",
            status_event(TaskState::Completed),
            &settings,
        );

        assert!(
            !card.battle_complete,
            "non-arena tasks must never set battle_complete"
        );
    }

    /// If one arena side fails and the other completes, the overall arena
    /// state is Failed (strongest-final-state rule). battle_complete should
    /// still be set because the arena has reached a terminal state.
    #[test]
    fn battle_complete_set_even_when_one_side_fails() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Left completes normally.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Completed),
            &settings,
        );

        // Right fails.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Failed),
            &settings,
        );

        assert!(
            card.battle_complete,
            "battle_complete should be set even when one side fails"
        );
        assert_eq!(
            card.task.state,
            TaskState::Failed,
            "overall card state should be Failed (strongest-final-state rule)"
        );
    }

    /// Same silent-failure detection should work in non-interactive arena mode:
    /// Paused → Completed remap followed by never-started/no-output check → Failed.
    #[test]
    fn non_interactive_arena_completed_remapped_to_failed_when_never_started() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // In non-interactive mode, Paused is remapped to Completed. If the agent
        // never actually started, this should further remap to Failed.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(
            arena.left.state,
            TaskState::Failed,
            "Non-interactive Paused (→Completed) without start should become Failed"
        );
        assert!(
            arena.left.recent_output.iter().any(|l| l.contains("never responded")),
            "Failed side should have an error message, got: {:?}",
            arena.left.recent_output,
        );
    }

    // -----------------------------------------------------------------------
    // A1-A10: Non-interactive arena edge case regression tests
    // -----------------------------------------------------------------------

    /// A1: Both sides reach Failed in non-interactive mode → `battle_complete = true`,
    /// card state = Failed.
    #[test]
    fn non_interactive_arena_both_sides_fail_sets_battle_complete() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Start both sides.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Both sides fail explicitly.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Failed),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Failed),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.state, TaskState::Failed);
        assert_eq!(arena.right.state, TaskState::Failed);
        assert!(
            card.battle_complete,
            "battle_complete must be true when both sides reach Failed"
        );
        assert_eq!(
            card.metadata.state,
            TaskState::Failed,
            "Card state should be Failed when both sides fail"
        );
    }

    /// A2: Left completes, right fails → `battle_complete = true`.
    /// Tests mixed terminal states (Completed + Failed).
    #[test]
    fn non_interactive_arena_one_fail_one_complete_mixed_terminal() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Start both sides.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Left completes (Paused → Completed in non-interactive).
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        // Right fails explicitly.
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Failed),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.state, TaskState::Completed);
        assert_eq!(arena.right.state, TaskState::Failed);
        assert!(
            card.battle_complete,
            "battle_complete must be true with mixed terminal states"
        );
        // Failed takes precedence over Completed in combined_arena_state.
        assert_eq!(
            card.metadata.state,
            TaskState::Failed,
            "Card state should be Failed (strongest-final-state rule)"
        );
    }

    /// A3: One side Completed, other Running → `battle_complete = false`.
    /// Only set when derived card state is terminal.
    #[test]
    fn battle_complete_requires_both_sides_terminal() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Start both sides.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Left completes (Paused → Completed in non-interactive).
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.state, TaskState::Completed);
        assert_eq!(arena.right.state, TaskState::Running);
        assert!(
            !card.battle_complete,
            "battle_complete must remain false while one side is still running"
        );
        // Card state should be Running while right side is still active.
        assert_eq!(
            card.metadata.state,
            TaskState::Running,
            "Card should stay Running while right side is active"
        );
    }

    /// A4: Mark winner in non-interactive (no collapse). Verify both sides' token counts
    /// are untouched by the winner selection.
    #[test]
    fn non_interactive_arena_winner_preserves_both_side_tokens() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Start both sides.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        // Accumulate output tokens (Log) and input tokens (ToolResult) on both sides.
        card.process_task_event_for_session(
            "session-left",
            log_event(&"x".repeat(400)), // 400 / 4 = 100 output tokens
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            tool_result_event(&"a".repeat(200)), // 200 / 4 = 50 input tokens
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            log_event(&"y".repeat(200)), // 200 / 4 = 50 output tokens
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            tool_result_event(&"b".repeat(120)), // 120 / 4 = 30 input tokens
            &settings,
        );

        let left_in_before = card.arena.as_ref().unwrap().left.estimated_input_tokens;
        let left_out_before = card.arena.as_ref().unwrap().left.estimated_output_tokens;
        let right_in_before = card.arena.as_ref().unwrap().right.estimated_input_tokens;
        let right_out_before = card.arena.as_ref().unwrap().right.estimated_output_tokens;

        assert!(
            left_in_before > 0,
            "left should have accumulated input tokens"
        );
        assert!(
            right_in_before > 0,
            "right should have accumulated input tokens"
        );

        // Mark winner — should NOT collapse arena in non-interactive mode.
        card.mark_arena_winner(ArenaSide::Left);

        let arena = card.arena.as_ref().expect("arena must persist in non-interactive mode");
        assert_eq!(
            arena.left.estimated_input_tokens, left_in_before,
            "Winner selection should not change left input tokens"
        );
        assert_eq!(
            arena.left.estimated_output_tokens, left_out_before,
            "Winner selection should not change left output tokens"
        );
        assert_eq!(
            arena.right.estimated_input_tokens, right_in_before,
            "Winner selection should not change right input tokens"
        );
        assert_eq!(
            arena.right.estimated_output_tokens, right_out_before,
            "Winner selection should not change right output tokens"
        );
    }

    /// A5: Log events to both sides in non-interactive. Verify token accumulation is
    /// identical to interactive mode.
    #[test]
    fn non_interactive_arena_log_events_accumulate_tokens() {
        let mut card_ni = make_test_arena_card();
        let mut card_int = make_test_arena_card();
        let ni_settings = non_interactive_settings();
        let int_settings = interactive_arena_settings();

        // Start both sides on both cards.
        for session in &["session-left", "session-right"] {
            card_ni.process_task_event_for_session(
                session,
                status_event(TaskState::Running),
                &ni_settings,
            );
            card_int.process_task_event_for_session(
                session,
                status_event(TaskState::Running),
                &int_settings,
            );
        }

        // Send identical log events to both.
        let msg = "x".repeat(400); // 400 / 4 = 100 tokens per side
        for session in &["session-left", "session-right"] {
            card_ni.process_task_event_for_session(session, log_event(&msg), &ni_settings);
            card_int.process_task_event_for_session(session, log_event(&msg), &int_settings);
        }

        let arena_ni = card_ni.arena.as_ref().unwrap();
        let arena_int = card_int.arena.as_ref().unwrap();

        // Log events count toward both input and output (PTY interleaving).
        assert_eq!(
            arena_ni.left.estimated_input_tokens, arena_int.left.estimated_input_tokens,
            "Non-interactive and interactive should accumulate the same left input tokens"
        );
        assert_eq!(
            arena_ni.left.estimated_output_tokens, arena_int.left.estimated_output_tokens,
            "Non-interactive and interactive should accumulate the same left output tokens"
        );
        assert_eq!(
            arena_ni.right.estimated_input_tokens, arena_int.right.estimated_input_tokens,
            "Non-interactive and interactive should accumulate the same right input tokens"
        );
        assert_eq!(
            arena_ni.right.estimated_output_tokens, arena_int.right.estimated_output_tokens,
            "Non-interactive and interactive should accumulate the same right output tokens"
        );
    }

    /// A6: Log events to both sides. Verify `arena.left.recent_output` and
    /// `arena.right.recent_output` are populated in non-interactive mode.
    #[test]
    fn non_interactive_arena_recent_output_captured() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );

        card.process_task_event_for_session(
            "session-left",
            log_event("left output line"),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            log_event("right output line"),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert!(
            arena.left.recent_output.iter().any(|l| l.contains("left output line")),
            "Left side should have 'left output line', got: {:?}",
            arena.left.recent_output,
        );
        assert!(
            arena.right.recent_output.iter().any(|l| l.contains("right output line")),
            "Right side should have 'right output line', got: {:?}",
            arena.right.recent_output,
        );
        // Cross-contamination check.
        assert!(
            !arena.left.recent_output.iter().any(|l| l.contains("right output line")),
            "Left side should not contain right side output",
        );
        assert!(
            !arena.right.recent_output.iter().any(|l| l.contains("left output line")),
            "Right side should not contain left side output",
        );
    }

    /// A7 / DS-181: Event processing must NEVER auto-collapse the arena.
    ///
    /// In non-interactive mode, when both sides complete (Paused → Completed),
    /// marking a winner and calling `try_collapse_arena_to_winner()` explicitly
    /// may or may not collapse (it depends on whether the loser is in a
    /// terminal state). The *important* invariant is that
    /// `process_task_event_for_session` never collapses the arena by itself.
    ///
    /// This test verifies:
    /// 1. After processing Running → Paused on both sides, arena persists.
    /// 2. After marking a winner, the arena STILL persists (no auto-collapse).
    #[test]
    fn arena_keep_in_non_interactive_does_not_collapse() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Both sides run and complete.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Paused),
            &settings,
        );

        // Verify: event processing alone must not collapse the arena.
        assert!(
            card.arena.is_some(),
            "Arena must persist after event processing — auto-collapse must never happen"
        );

        // Mark winner.
        card.mark_arena_winner(ArenaSide::Left);

        // Verify: marking a winner must not auto-collapse the arena either.
        // The arena should remain `Some` until the dashboard explicitly calls
        // try_collapse_arena_to_winner() (which it only does in interactive mode).
        assert!(
            card.arena.is_some(),
            "Arena must persist after mark_arena_winner — only explicit collapse removes it"
        );
    }

    /// A8 / DS-182: Default settings use non-interactive arena mode, and this
    /// Default settings produce interactive arena mode — Paused stays Paused
    /// (agents can be reprompted, picking a winner kills the loser).
    #[test]
    fn settings_default_is_interactive_arena() {
        let settings = Settings::default();
        assert!(
            !settings.arena_non_interactive(),
            "Settings::default() should return arena_non_interactive() == false (interactive)"
        );

        // Verify propagation: process an arena card with default settings.
        // In interactive mode, Paused stays Paused (no remap).
        let mut card = make_test_arena_card();
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        let arena = card.arena.as_ref().unwrap();
        assert_eq!(
            arena.left.state,
            TaskState::Paused,
            "Interactive default settings must keep Paused as Paused"
        );
    }

    /// A9 / DS-183: When settings have `arena_non_interactive = false`, arena
    /// task processing keeps Paused as Paused (no Completed remap).
    #[test]
    fn interactive_arena_settings_keeps_paused_as_paused() {
        let settings = interactive_arena_settings();
        assert!(
            !settings.arena_non_interactive(),
            "interactive_arena_settings() should return arena_non_interactive() == false"
        );

        // Verify production behavior: in interactive mode, Paused stays Paused.
        let mut card = make_test_arena_card();
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        let arena = card.arena.as_ref().unwrap();
        assert_eq!(
            arena.left.state,
            TaskState::Paused,
            "Interactive mode must keep Paused as Paused — no remap"
        );
    }

    /// A10: Both sides get Completed without ever starting (no Running event,
    /// no output) → both remapped to Failed via silent failure detection.
    /// This exercises the Paused → Completed → Failed chain in non-interactive mode.
    #[test]
    fn non_interactive_arena_silent_failure_both_sides() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Both sides get Paused without ever receiving Running or producing output.
        // Non-interactive mode remaps Paused → Completed, and then the silent failure
        // detector remaps Completed (never started + no output) → Failed.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Paused),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(
            arena.left.state,
            TaskState::Failed,
            "Left side should be remapped to Failed via silent failure detection"
        );
        assert_eq!(
            arena.right.state,
            TaskState::Failed,
            "Right side should be remapped to Failed via silent failure detection"
        );
        assert!(
            arena.left.recent_output.iter().any(|l| l.contains("never responded")),
            "Left side should have error message, got: {:?}",
            arena.left.recent_output,
        );
        assert!(
            arena.right.recent_output.iter().any(|l| l.contains("never responded")),
            "Right side should have error message, got: {:?}",
            arena.right.recent_output,
        );
        assert!(
            card.battle_complete,
            "battle_complete should be true when both sides reach Failed"
        );
    }

    // -------------------------------------------------------------------
    // Branch / repo detection helpers
    // -------------------------------------------------------------------

    #[test]
    fn detect_branch_git_checkout() {
        assert_eq!(
            detect_branch_from_command("git checkout feature/login"),
            Some("feature/login".to_string()),
        );
    }

    #[test]
    fn detect_branch_git_checkout_create() {
        assert_eq!(
            detect_branch_from_command("git checkout -b new-branch"),
            Some("new-branch".to_string()),
        );
    }

    #[test]
    fn detect_branch_git_switch() {
        assert_eq!(
            detect_branch_from_command("git switch develop"),
            Some("develop".to_string()),
        );
    }

    #[test]
    fn detect_branch_git_switch_create() {
        assert_eq!(
            detect_branch_from_command("git switch -c fix/typo"),
            Some("fix/typo".to_string()),
        );
    }

    #[test]
    fn detect_branch_ignores_file_checkout() {
        // `git checkout -- file` is a file restore, not a branch switch.
        assert_eq!(
            detect_branch_from_command("git checkout -- src/main.rs"),
            None
        );
    }

    #[test]
    fn detect_branch_ignores_non_git() {
        assert_eq!(detect_branch_from_command("cargo build"), None);
    }

    #[test]
    fn detect_branch_ignores_detach() {
        assert_eq!(
            detect_branch_from_command("git switch --detach HEAD~3"),
            None
        );
    }

    #[test]
    fn detect_branch_from_args_basic() {
        let args = vec!["checkout".to_string(), "main".to_string()];
        assert_eq!(
            detect_branch_from_args("git", &args),
            Some("main".to_string()),
        );
    }

    #[test]
    fn detect_branch_from_args_full_path() {
        let args = vec!["switch".to_string(), "-c".to_string(), "hotfix".to_string()];
        assert_eq!(
            detect_branch_from_args("/usr/bin/git", &args),
            Some("hotfix".to_string()),
        );
    }

    #[test]
    fn detect_branch_from_args_non_git() {
        let args = vec!["--version".to_string()];
        assert_eq!(detect_branch_from_args("cargo", &args), None);
    }

    #[test]
    fn repo_label_from_path_extracts_dir_name() {
        let path = std::path::PathBuf::from("/home/user/repos/my-project");
        assert_eq!(repo_label_from_path(&path), "my-project");
    }

    #[test]
    fn repo_label_from_path_root() {
        let path = std::path::PathBuf::from("/");
        // Root has no file_name component.
        assert_eq!(repo_label_from_path(&path), "unknown");
    }

    /// Integration test: SandboxCommandStarted with a branch-switch command
    /// updates both `metadata.branch` and `info.source_branch`.
    #[test]
    fn process_event_updates_branch_on_sandbox_command() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Baseline: branch starts as "main".
        assert_eq!(card.metadata.branch, "main");

        let event = SessionEvent::SandboxCommandStarted {
            execution_id: "exec-1".to_string(),
            command: "git checkout feature/dashboard".to_string(),
            cwd: None,
            session_socket_path: None,
            shell_pid: None,
            ts: Utc::now(),
        };
        card.process_task_event(event, &settings);

        assert_eq!(card.metadata.branch, "feature/dashboard");
        assert_eq!(
            card.info.source_branch.as_deref(),
            Some("feature/dashboard"),
        );
    }

    /// Integration test: SandboxCommandStarted with a cwd field updates
    /// `metadata.repository`.
    #[test]
    fn process_event_updates_repo_on_sandbox_cwd() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        assert_eq!(card.metadata.repository, "test-repo");

        let event = SessionEvent::SandboxCommandStarted {
            execution_id: "exec-2".to_string(),
            command: "ls".to_string(),
            cwd: Some(std::path::PathBuf::from("/home/user/other-project")),
            session_socket_path: None,
            shell_pid: None,
            ts: Utc::now(),
        };
        card.process_task_event(event, &settings);

        assert_eq!(card.metadata.repository, "other-project");
    }

    // -----------------------------------------------------------------------
    // format_time_breakdown tests
    // -----------------------------------------------------------------------

    #[test]
    fn format_time_breakdown_no_idle_shows_total_only() {
        let total = chrono::Duration::seconds(154);
        let running = chrono::Duration::seconds(154);
        assert_eq!(format_time_breakdown(total, running, false), "2m 34s");
        assert_eq!(format_time_breakdown(total, running, true), "2m 34s");
    }

    #[test]
    fn format_time_breakdown_with_idle_verbose() {
        let total = chrono::Duration::seconds(154);
        let running = chrono::Duration::seconds(80);
        assert_eq!(
            format_time_breakdown(total, running, false),
            "2m 34s (run 1m 20s idle 1m 14s)"
        );
    }

    #[test]
    fn format_time_breakdown_with_idle_compact() {
        let total = chrono::Duration::seconds(154);
        let running = chrono::Duration::seconds(80);
        assert_eq!(
            format_time_breakdown(total, running, true),
            "2m 34s (1m 20s/1m 14s)"
        );
    }

    #[test]
    fn format_time_breakdown_clamps_running_to_total() {
        // If running > total (jitter), should show total only with no negative idle.
        let total = chrono::Duration::seconds(100);
        let running = chrono::Duration::seconds(105);
        assert_eq!(format_time_breakdown(total, running, false), "1m 40s");
    }

    #[test]
    fn format_time_breakdown_zero_total() {
        let total = chrono::Duration::seconds(0);
        let running = chrono::Duration::seconds(0);
        assert_eq!(format_time_breakdown(total, running, false), "0s");
    }

    #[test]
    fn format_time_breakdown_sub_second_idle_hidden() {
        // Less than 1 second of idle time should not show breakdown.
        let total = chrono::Duration::milliseconds(5500);
        let running = chrono::Duration::milliseconds(5100);
        assert_eq!(format_time_breakdown(total, running, false), "5s");
    }

    // -----------------------------------------------------------------------
    // Running/idle time tracking (non-arena cards)
    // -----------------------------------------------------------------------

    #[test]
    fn non_arena_card_tracks_running_time_single_segment() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        let t0 = Utc::now();

        // Transition to Running.
        card.process_task_event(status_event_at(TaskState::Running, t0), &settings);
        assert!(card.last_running_start.is_some());
        assert_eq!(card.cumulative_running.num_seconds(), 0);

        // Transition to Completed 30s later.
        let t1 = t0 + chrono::Duration::seconds(30);
        card.process_task_event(status_event_at(TaskState::Completed, t1), &settings);
        assert!(card.last_running_start.is_none());
        assert_eq!(card.cumulative_running.num_seconds(), 30);
    }

    #[test]
    fn non_arena_card_tracks_running_time_with_pause() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        let t0 = Utc::now();

        // Run for 20s, then pause for 10s, then run for 15s, then complete.
        card.process_task_event(status_event_at(TaskState::Running, t0), &settings);

        let t1 = t0 + chrono::Duration::seconds(20);
        card.process_task_event(status_event_at(TaskState::Paused, t1), &settings);
        assert_eq!(card.cumulative_running.num_seconds(), 20);
        assert!(card.last_running_start.is_none());

        let t2 = t1 + chrono::Duration::seconds(10);
        card.process_task_event(status_event_at(TaskState::Running, t2), &settings);
        assert!(card.last_running_start.is_some());

        let t3 = t2 + chrono::Duration::seconds(15);
        card.process_task_event(status_event_at(TaskState::Completed, t3), &settings);
        assert_eq!(card.cumulative_running.num_seconds(), 35);
    }

    #[test]
    fn non_arena_card_running_duration_includes_in_progress() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        let t0 = Utc::now() - chrono::Duration::seconds(20);

        card.process_task_event(status_event_at(TaskState::Running, t0), &settings);

        // running_duration at "now" should include the in-progress segment.
        let dur = card.running_duration(Utc::now());
        assert!(dur.num_seconds() >= 19 && dur.num_seconds() <= 22);
    }

    // -----------------------------------------------------------------------
    // Running/idle time tracking (arena sides)
    // -----------------------------------------------------------------------

    #[test]
    fn arena_side_tracks_running_time() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();
        let t0 = Utc::now();

        // Left side starts running.
        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Running, t0),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert!(arena.left.last_running_start.is_some());

        // Left side completes 25s later.
        let t1 = t0 + chrono::Duration::seconds(25);
        card.process_task_event_for_session(
            "session-left",
            status_event_at(TaskState::Paused, t1),
            &settings,
        );

        // In non-interactive mode, Paused is remapped to Completed.
        let arena = card.arena.as_ref().unwrap();
        assert!(arena.left.last_running_start.is_none());
        assert_eq!(arena.left.cumulative_running.num_seconds(), 25);
    }

    #[test]
    fn arena_side_running_duration_helper() {
        let start = Utc::now() - chrono::Duration::seconds(10);
        let side = ArenaSideViewModel {
            agent: AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "opus".to_string(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            session_id: None,
            state: TaskState::Running,
            outcome: ArenaOutcome::Running,
            recent_output: VecDeque::new(),
            started_at: Some(start),
            stopped_at: None,
            estimated_input_tokens: 0,
            estimated_output_tokens: 0,
            cumulative_running: chrono::Duration::seconds(5),
            last_running_start: Some(start),
            scroll_offset: 0,
        };
        // Should be cumulative(5) + in-progress(~10) = ~15s
        let dur = side.running_duration(Utc::now());
        assert!(dur.num_seconds() >= 14 && dur.num_seconds() <= 17);
    }

    // -----------------------------------------------------------------------
    // DS-226: Arena side placeholder when output is empty
    // -----------------------------------------------------------------------

    /// Arena side in Running state with no output should present an empty
    /// `recent_output` vec that the view renders as "Waiting for response...".
    #[test]
    fn arena_side_running_with_no_output_has_empty_recent_output() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Left side transitions to Running.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.state, TaskState::Running);
        assert!(
            arena.left.recent_output.is_empty(),
            "Running side with no Log events should have empty recent_output"
        );
    }

    /// Arena side in Queued state with no output should present empty
    /// `recent_output` that the view renders as "Queued...".
    #[test]
    fn arena_side_queued_has_empty_recent_output() {
        let card = make_test_arena_card();
        let arena = card.arena.as_ref().unwrap();
        // Default state is Running (set by make_test_arena_card's TaskState::Running),
        // but left/right sides start with the initial arena state.
        // Verify that at minimum the recent_output starts empty.
        assert!(
            arena.left.recent_output.is_empty(),
            "Side with no events yet should have empty recent_output"
        );
    }

    /// After receiving a Log event, arena side's recent_output is no longer
    /// empty — the placeholder should no longer be shown.
    #[test]
    fn arena_side_output_replaces_placeholder_after_log() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Left side starts running.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        assert!(card.arena.as_ref().unwrap().left.recent_output.is_empty());

        // Send a Log event.
        card.process_task_event_for_session(
            "session-left",
            SessionEvent::Log {
                message: "Hello from agent".to_string(),
                level: LogLevel::Info,
                tool_execution_id: None,
                ts: Utc::now(),
            },
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert!(
            !arena.left.recent_output.is_empty(),
            "After Log event, recent_output should be non-empty (placeholder replaced)"
        );
        assert!(arena.left.recent_output.iter().any(|s| s.contains("Hello from agent")));
    }

    // -----------------------------------------------------------------------
    // DS-227: Arena side state icons and border colors
    // -----------------------------------------------------------------------

    /// Arena side states map to the expected display values used by the view
    /// for rendering state indicator icons.
    #[test]
    fn arena_side_state_transitions_for_icon_display() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Left → Running.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        assert_eq!(card.arena.as_ref().unwrap().left.state, TaskState::Running);

        // Left → Completed (via Paused in non-interactive mode).
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );
        // Non-interactive mode remaps Paused to Completed.
        assert_eq!(
            card.arena.as_ref().unwrap().left.state,
            TaskState::Completed,
            "Non-interactive Paused should map to Completed for icon display"
        );
    }

    /// Arena side transitions to Failed state for error icon display.
    #[test]
    fn arena_side_failed_state_for_error_icon() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Failed),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(
            arena.left.state,
            TaskState::Failed,
            "Failed side should show error icon (✗)"
        );
    }

    /// Both sides can have independent states for state-aware border colors.
    #[test]
    fn arena_sides_independent_states_for_border_colors() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Left completes, right still running.
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-right",
            status_event(TaskState::Running),
            &settings,
        );
        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Paused),
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(
            arena.left.state,
            TaskState::Completed,
            "Left should be Completed (green border)"
        );
        assert_eq!(
            arena.right.state,
            TaskState::Running,
            "Right should still be Running (default border)"
        );
    }

    // -----------------------------------------------------------------------
    // DS-229: Session-wide output token aggregation
    // -----------------------------------------------------------------------

    /// Non-arena card's output tokens accumulate from Log events.
    #[test]
    fn session_output_tokens_from_non_arena_card() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();

        // Log events estimate output tokens as message.len() / 4.
        // Send a 400-byte message → ~100 tokens.
        let message = "x".repeat(400);
        card.process_task_event(
            SessionEvent::Log {
                message,
                level: LogLevel::Info,
                tool_execution_id: None,
                ts: Utc::now(),
            },
            &settings,
        );

        assert_eq!(
            card.estimated_output_tokens, 100,
            "Non-arena card should accumulate output tokens from Log events"
        );
    }

    /// Arena card's output tokens are tracked per-side.
    #[test]
    fn session_output_tokens_from_arena_sides() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        // Left side: 800-byte Log → 200 tokens.
        card.process_task_event_for_session(
            "session-left",
            SessionEvent::Log {
                message: "a".repeat(800),
                level: LogLevel::Info,
                tool_execution_id: None,
                ts: Utc::now(),
            },
            &settings,
        );
        // Right side: 1200-byte Log → 300 tokens.
        card.process_task_event_for_session(
            "session-right",
            SessionEvent::Log {
                message: "b".repeat(1200),
                level: LogLevel::Info,
                tool_execution_id: None,
                ts: Utc::now(),
            },
            &settings,
        );

        let arena = card.arena.as_ref().unwrap();
        assert_eq!(arena.left.estimated_output_tokens, 200);
        assert_eq!(arena.right.estimated_output_tokens, 300);
        // Total across both sides should be 500.
        let total = arena.left.estimated_output_tokens + arena.right.estimated_output_tokens;
        assert_eq!(total, 500, "Session total should sum both arena sides");
    }

    /// Zero output tokens when no events have been processed.
    #[test]
    fn session_output_tokens_zero_when_no_events() {
        let card = make_test_non_arena_card();
        assert_eq!(
            card.estimated_output_tokens, 0,
            "Fresh card should have zero output tokens"
        );
    }

    /// Multiple Log events accumulate output tokens additively.
    #[test]
    fn session_output_tokens_accumulate_across_events() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();

        // First Log: 400 bytes → 100 tokens.
        card.process_task_event(
            SessionEvent::Log {
                message: "x".repeat(400),
                level: LogLevel::Info,
                tool_execution_id: None,
                ts: Utc::now(),
            },
            &settings,
        );
        // Second Log: 200 bytes → 50 tokens.
        card.process_task_event(
            SessionEvent::Log {
                message: "y".repeat(200),
                level: LogLevel::Info,
                tool_execution_id: None,
                ts: Utc::now(),
            },
            &settings,
        );

        assert_eq!(
            card.estimated_output_tokens, 150,
            "Output tokens should accumulate across multiple Log events"
        );
    }

    // -----------------------------------------------------------------------
    // DS-230: Broadcast events dirty flag (immediate arena output)
    // -----------------------------------------------------------------------

    /// Verify that `needs_redraw` is set after processing a Log event
    /// through `process_task_event_for_session` (the broadcast path).
    #[test]
    fn broadcast_log_event_sets_needs_redraw() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();

        card.process_task_event_for_session(
            "session-left",
            status_event(TaskState::Running),
            &settings,
        );
        card.clear_needs_redraw();
        assert!(!card.needs_redraw());

        // A Log event through the session path should set needs_redraw.
        card.process_task_event_for_session(
            "session-left",
            SessionEvent::Log {
                message: "tool output".to_string(),
                level: LogLevel::Info,
                tool_execution_id: None,
                ts: Utc::now(),
            },
            &settings,
        );

        assert!(
            card.needs_redraw(),
            "Log event via broadcast path must set needs_redraw so the main loop picks it up"
        );
    }

    // -----------------------------------------------------------------------
    // DS-213/DS-214 arena-mode: Branch and repo tracking via arena path
    // -----------------------------------------------------------------------

    /// Arena cards detect branch switches from SandboxCommandStarted events
    /// processed through the arena event path.
    #[test]
    fn arena_card_detects_branch_switch_from_sandbox_command() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();
        assert_eq!(card.metadata.branch, "main");

        card.process_task_event_for_session(
            "session-left",
            SessionEvent::SandboxCommandStarted {
                execution_id: "exec-1".to_string(),
                command: "git checkout feature/arena-fix".to_string(),
                cwd: None,
                session_socket_path: None,
                shell_pid: None,
                ts: Utc::now(),
            },
            &settings,
        );

        assert_eq!(
            card.metadata.branch, "feature/arena-fix",
            "Arena card should update branch from SandboxCommandStarted"
        );
        assert_eq!(
            card.info.source_branch.as_deref(),
            Some("feature/arena-fix")
        );
    }

    /// Arena cards detect branch switches from CommandStart events (kernel
    /// trace shim path).
    #[test]
    fn arena_card_detects_branch_switch_from_command_start() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();
        assert_eq!(card.metadata.branch, "main");

        card.process_task_event_for_session(
            "session-right",
            SessionEvent::CommandStart {
                execution_id: "exec-cs".to_string(),
                executable: "git".to_string(),
                args: vec![
                    "switch".to_string(),
                    "-c".to_string(),
                    "fix/new-branch".to_string(),
                ],
                pid: 1234,
                cwd: None,
                parent_pid: None,
                ts: Utc::now(),
            },
            &settings,
        );

        assert_eq!(
            card.metadata.branch, "fix/new-branch",
            "Arena card should update branch from CommandStart"
        );
    }

    /// Arena cards update repository from SandboxCommandStarted cwd.
    #[test]
    fn arena_card_updates_repo_from_sandbox_cwd() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();
        assert_eq!(card.metadata.repository, "test-repo");

        card.process_task_event_for_session(
            "session-left",
            SessionEvent::SandboxCommandStarted {
                execution_id: "exec-2".to_string(),
                command: "ls".to_string(),
                cwd: Some(std::path::PathBuf::from("/home/user/other-project")),
                session_socket_path: None,
                shell_pid: None,
                ts: Utc::now(),
            },
            &settings,
        );

        assert_eq!(
            card.metadata.repository, "other-project",
            "Arena card should update repo from SandboxCommandStarted cwd"
        );
    }

    /// Arena cards update repository from CommandStart cwd.
    #[test]
    fn arena_card_updates_repo_from_command_start_cwd() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();
        assert_eq!(card.metadata.repository, "test-repo");

        card.process_task_event_for_session(
            "session-right",
            SessionEvent::CommandStart {
                execution_id: "exec-cs2".to_string(),
                executable: "cargo".to_string(),
                args: vec!["build".to_string()],
                pid: 5678,
                cwd: Some("/home/user/different-repo".to_string()),
                parent_pid: None,
                ts: Utc::now(),
            },
            &settings,
        );

        assert_eq!(
            card.metadata.repository, "different-repo",
            "Arena card should update repo from CommandStart cwd"
        );
    }

    /// Arena cards update repository from WorkspacePrepared events.
    #[test]
    fn arena_card_updates_repo_from_workspace_prepared() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();
        assert_eq!(card.metadata.repository, "test-repo");

        card.process_task_event_for_session(
            "session-left",
            SessionEvent::WorkspacePrepared {
                working_dir: std::path::PathBuf::from("/home/user/workspace-project"),
                working_copy: "worktree".to_string(),
                provider: "git".to_string(),
                ts: Utc::now(),
            },
            &settings,
        );

        assert_eq!(
            card.metadata.repository, "workspace-project",
            "Arena card should update repo from WorkspacePrepared"
        );
    }

    // -----------------------------------------------------------------------
    // DS-231/DS-232 (revised): Branch/repo detection via ToolUse events
    //
    // The primary event path for TUI dashboards is ToolUse events from the
    // broadcast channel (convert_api_session_event). SandboxCommandStarted
    // and CommandStart events are emitted through separate channels that
    // never reach the TUI's broadcast receiver.
    // -----------------------------------------------------------------------

    /// Non-arena cards detect branch switches from ToolUse events with
    /// bash-like tool names and a `command` field in tool_args.
    #[test]
    fn non_arena_card_detects_branch_from_tooluse() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        assert_eq!(card.metadata.branch, "main");

        card.process_task_event(
            SessionEvent::ToolUse {
                tool_name: "Bash".to_string(),
                tool_args: serde_json::json!({
                    "command": "git checkout feature/tooluse-branch"
                }),
                tool_execution_id: "exec-tu-branch".to_string(),
                status: ToolStatus::Started,
                ts: Utc::now(),
            },
            &settings,
        );

        assert_eq!(
            card.metadata.branch, "feature/tooluse-branch",
            "Non-arena card should detect branch from ToolUse Bash command"
        );
        assert_eq!(
            card.info.source_branch.as_deref(),
            Some("feature/tooluse-branch")
        );
    }

    /// Arena cards detect branch switches from ToolUse events.
    #[test]
    fn arena_card_detects_branch_from_tooluse() {
        let mut card = make_test_arena_card();
        let settings = non_interactive_settings();
        assert_eq!(card.metadata.branch, "main");

        card.process_task_event_for_session(
            "session-left",
            SessionEvent::ToolUse {
                tool_name: "Bash".to_string(),
                tool_args: serde_json::json!({
                    "command": "git switch -c arena/tooluse-branch"
                }),
                tool_execution_id: "exec-at-branch".to_string(),
                status: ToolStatus::Started,
                ts: Utc::now(),
            },
            &settings,
        );

        assert_eq!(
            card.metadata.branch, "arena/tooluse-branch",
            "Arena card should detect branch from ToolUse Bash command"
        );
        assert_eq!(
            card.info.source_branch.as_deref(),
            Some("arena/tooluse-branch")
        );
    }

    /// ToolUse-based branch detection works with lowercase tool names
    /// (e.g. Codex uses "shell" rather than "Bash").
    #[test]
    fn tooluse_branch_detection_handles_lowercase_tool_name() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();

        card.process_task_event(
            SessionEvent::ToolUse {
                tool_name: "shell".to_string(),
                tool_args: serde_json::json!({
                    "command": "git checkout -b hotfix/urgent"
                }),
                tool_execution_id: "exec-shell-1".to_string(),
                status: ToolStatus::Started,
                ts: Utc::now(),
            },
            &settings,
        );

        assert_eq!(
            card.metadata.branch, "hotfix/urgent",
            "Branch detection should work with lowercase shell tool names"
        );
    }

    /// ToolUse events from non-bash tools (e.g. Write, Read) should NOT
    /// trigger branch detection.
    #[test]
    fn tooluse_branch_detection_ignores_non_bash_tools() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();
        assert_eq!(card.metadata.branch, "main");

        card.process_task_event(
            SessionEvent::ToolUse {
                tool_name: "Write".to_string(),
                tool_args: serde_json::json!({
                    "command": "git checkout feature/sneaky"
                }),
                tool_execution_id: "exec-write-1".to_string(),
                status: ToolStatus::Started,
                ts: Utc::now(),
            },
            &settings,
        );

        assert_eq!(
            card.metadata.branch, "main",
            "Write tool should not trigger branch detection even if args contain git commands"
        );
    }

    /// ToolUse bash events without a `command` field should not panic.
    #[test]
    fn tooluse_branch_detection_handles_missing_command_field() {
        let mut card = make_test_non_arena_card();
        let settings = Settings::default();

        card.process_task_event(
            SessionEvent::ToolUse {
                tool_name: "Bash".to_string(),
                tool_args: serde_json::json!({
                    "input": "git checkout no-command-field"
                }),
                tool_execution_id: "exec-no-cmd".to_string(),
                status: ToolStatus::Started,
                ts: Utc::now(),
            },
            &settings,
        );

        assert_eq!(
            card.metadata.branch, "main",
            "Missing 'command' key should be silently ignored"
        );
    }

    /// is_bash_like_tool covers the expected tool name variants.
    #[test]
    fn is_bash_like_tool_coverage() {
        // Positive cases
        assert!(is_bash_like_tool("Bash"));
        assert!(is_bash_like_tool("bash"));
        assert!(is_bash_like_tool("BASH"));
        assert!(is_bash_like_tool("shell"));
        assert!(is_bash_like_tool("Shell"));
        assert!(is_bash_like_tool("execute"));
        assert!(is_bash_like_tool("terminal"));
        assert!(is_bash_like_tool("run_command"));
        // Negative cases
        assert!(!is_bash_like_tool("Write"));
        assert!(!is_bash_like_tool("Read"));
        assert!(!is_bash_like_tool("Glob"));
        assert!(!is_bash_like_tool("Edit"));
        assert!(!is_bash_like_tool(""));
    }
}
