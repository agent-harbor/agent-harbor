// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task Execution ViewModel - for active/completed/merged task cards

// No super imports needed here; remove unused imports
use crate::settings::Settings;
use ah_core::SessionEvent;
use ah_domain_types::task::ToolStatus;
use ah_domain_types::{AgentChoice, TaskExecution, TaskState};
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
    pub recent_output: Vec<String>,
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
                recent_output: Vec::new(),
            },
            right: ArenaSideViewModel {
                agent: agents[1].clone(),
                session_id: None,
                state: initial_state,
                outcome: ArenaOutcome::Running,
                recent_output: Vec::new(),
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
    pub card_type: TaskCardType,    // Active, Completed, or Merged
    pub recent_output: Vec<String>, // Last N output lines for completed cards
    pub arena: Option<ArenaTaskViewModel>,
    pub launch_command: Option<String>, // Debug launch command for this task
    pub focus_element: TaskExecutionFocusState, // Current focus within this card
    pub needs_redraw: bool,      // Flag indicating if the task card needs to be redrawn
    /// Token usage tracking for this task's session.
    ///
    /// Accumulates input/output tokens from TurnComplete events to display
    /// context usage percentage in the footer.
    pub token_usage: crate::view_model::token_usage::TokenUsageVM,
}

impl TaskExecutionViewModel {
    pub fn is_arena_task(&self) -> bool {
        self.arena.is_some()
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

    pub fn process_task_event_for_session(
        &mut self,
        session_id: &str,
        event: SessionEvent,
        settings: &Settings,
    ) {
        if self.arena.is_some() {
            self.process_task_event_arena(session_id, event, settings);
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

        // Handle workspace preparation event to store working directory
        if let SessionEvent::WorkspacePrepared { working_dir, .. } = &event {
            debug!(
                "Updating working directory for task {}: {:?}",
                self.id, working_dir
            );
            self.task.working_dir = Some(working_dir.clone());
            self.needs_redraw = true;
        }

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

        // Handle Log events to update recent output display
        if let SessionEvent::Log { message, .. } = &event {
            let state_before_log = self.task.state;
            let previous_output_line = self.recent_output.last().cloned();
            self.recent_output.push(message.clone());
            let max_rows = settings.activity_rows();
            if self.recent_output.len() > max_rows {
                let excess = self.recent_output.len() - max_rows;
                self.recent_output.drain(0..excess);
            }

            if log_indicates_waiting_for_user_input(message)
                || log_indicates_codex_turn_complete(previous_output_line.as_deref(), message)
            {
                // Some providers communicate "needs reprompt/login" as plain log lines instead of
                // emitting a terminal status event. Treat this as "idle waiting for input" so
                // dashboard actions transition from Interrupt -> Kill.
                self.apply_status_update(TaskState::Paused);
            } else if log_indicates_agent_turn_active(message) {
                let should_resume = should_apply_running_marker_from_log(
                    state_before_log,
                    previous_output_line.as_deref(),
                    message,
                );
                if should_resume {
                    // Codex and other providers often emit explicit "working/interrupt" markers once
                    // a follow-up prompt starts executing. This should flip Idle -> Running quickly.
                    self.apply_status_update(TaskState::Running);
                } else {
                    tracing::debug!(
                        task_id = %self.id,
                        previous = %truncate_for_log(previous_output_line.as_deref().unwrap_or("")),
                        current = %truncate_for_log(message),
                        "Ignoring running marker while task is idle due to missing reprompt evidence"
                    );
                }
            }
        }

        if let SessionEvent::RawAcpMessage {
            raw_json, method, ..
        } = &event
        {
            if raw_acp_message_indicates_turn_complete(raw_json, method.as_deref())
                || raw_acp_message_indicates_prompt_answer_complete(raw_json, method.as_deref())
            {
                // Some ACP providers do not emit an explicit terminal status after answering
                // the initial prompt. Treat end-of-turn as idle/waiting-for-input.
                self.apply_status_update(TaskState::Paused);
            } else if raw_acp_message_indicates_turn_active(raw_json, method.as_deref()) {
                self.apply_status_update(TaskState::Running);
            }
        }

        // Handle status changes that affect the entire task
        if let SessionEvent::Status { status, .. } = &event {
            let incoming_state = *status;
            let current_state = self.task.state;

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
                    if side_vm.state == TaskState::Paused {
                        side_vm.state = clamp_status_update(side_vm.state, TaskState::Running);
                    }
                }

                let combined = combined_arena_state(arena.left.state, arena.right.state);
                self.apply_status_update(combined);
            }
        }

        if let Some(line) = summarize_event_for_dashboard(&event) {
            let max_rows = settings.activity_rows();
            if let Some(arena) = self.arena.as_mut() {
                let side = arena
                    .side_for_session_id(session_id)
                    .or_else(|| arena.assign_unbound_session(session_id));
                if let Some(side) = side {
                    let target = match side {
                        ArenaSide::Left => &mut arena.left.recent_output,
                        ArenaSide::Right => &mut arena.right.recent_output,
                    };
                    push_trimmed(target, line, max_rows);
                    self.needs_redraw = true;
                }
            }
        }

        // Keep the global recent_output updated too (used by completed cards and tests).
        if let SessionEvent::Log { message, .. } = &event {
            let previous_output_line = self.recent_output.last().cloned();
            push_trimmed(
                &mut self.recent_output,
                message.clone(),
                settings.activity_rows(),
            );

            if log_indicates_waiting_for_user_input(message)
                || log_indicates_codex_turn_complete(previous_output_line.as_deref(), message)
            {
                if let Some(arena) = self.arena.as_mut() {
                    let side = arena
                        .side_for_session_id(session_id)
                        .or_else(|| arena.assign_unbound_session(session_id));
                    if let Some(side) = side {
                        let side_vm = match side {
                            ArenaSide::Left => &mut arena.left,
                            ArenaSide::Right => &mut arena.right,
                        };
                        side_vm.state = clamp_status_update(side_vm.state, TaskState::Paused);
                    }

                    let combined = combined_arena_state(arena.left.state, arena.right.state);
                    self.apply_status_update(combined);
                }
            } else if log_indicates_agent_turn_active(message) {
                if let Some(arena) = self.arena.as_mut() {
                    let side = arena
                        .side_for_session_id(session_id)
                        .or_else(|| arena.assign_unbound_session(session_id));
                    if let Some(side) = side {
                        let side_vm = match side {
                            ArenaSide::Left => &mut arena.left,
                            ArenaSide::Right => &mut arena.right,
                        };
                        let should_resume = should_apply_running_marker_from_log(
                            side_vm.state,
                            previous_output_line.as_deref(),
                            message,
                        );
                        if should_resume {
                            side_vm.state = clamp_status_update(side_vm.state, TaskState::Running);
                        } else {
                            tracing::debug!(
                                task_id = %self.id,
                                session_id = %session_id,
                                previous = %truncate_for_log(previous_output_line.as_deref().unwrap_or("")),
                                current = %truncate_for_log(message),
                                "Ignoring arena running marker while side is idle due to missing reprompt evidence"
                            );
                        }
                    }

                    let combined = combined_arena_state(arena.left.state, arena.right.state);
                    self.apply_status_update(combined);
                }
            }
        }

        if let SessionEvent::RawAcpMessage {
            raw_json, method, ..
        } = &event
        {
            if raw_acp_message_indicates_turn_complete(raw_json, method.as_deref())
                || raw_acp_message_indicates_prompt_answer_complete(raw_json, method.as_deref())
            {
                if let Some(arena) = self.arena.as_mut() {
                    let side = arena
                        .side_for_session_id(session_id)
                        .or_else(|| arena.assign_unbound_session(session_id));
                    if let Some(side) = side {
                        let side_vm = match side {
                            ArenaSide::Left => &mut arena.left,
                            ArenaSide::Right => &mut arena.right,
                        };
                        side_vm.state = clamp_status_update(side_vm.state, TaskState::Paused);
                    }

                    let combined = combined_arena_state(arena.left.state, arena.right.state);
                    self.apply_status_update(combined);
                }
            } else if raw_acp_message_indicates_turn_active(raw_json, method.as_deref()) {
                if let Some(arena) = self.arena.as_mut() {
                    let side = arena
                        .side_for_session_id(session_id)
                        .or_else(|| arena.assign_unbound_session(session_id));
                    if let Some(side) = side {
                        let side_vm = match side {
                            ArenaSide::Left => &mut arena.left,
                            ArenaSide::Right => &mut arena.right,
                        };
                        side_vm.state = clamp_status_update(side_vm.state, TaskState::Running);
                    }

                    let combined = combined_arena_state(arena.left.state, arena.right.state);
                    self.apply_status_update(combined);
                }
            }
        }

        // Handle status events as per-session updates, then derive an overall task state.
        if let SessionEvent::Status { status, .. } = &event {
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
                }

                let combined = combined_arena_state(arena.left.state, arena.right.state);
                self.apply_status_update(combined);
            }
            return;
        }

        // For non-status events, update aggregated activity entries (best-effort) if still active.
        if matches!(
            self.task.state,
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Merged
        ) {
            return;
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
}

/// Process a SessionEvent to update activity rows.
/// Returns true if the rows were modified (requiring a redraw).
pub fn process_activity_event(
    activity_entries: &mut Vec<AgentActivityRow>,
    event: &SessionEvent,
    max_rows: usize,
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
            tool_execution_id,
            status,
            ..
        } => {
            // Add new tool use entry
            let activity_entry = AgentActivityRow::ToolUse {
                tool_name: tool_name.clone(),
                tool_execution_id: tool_execution_id.clone(),
                last_line: None,
                completed: false,
                status: *status,
                pipeline: None,
                start_time: std::time::Instant::now(),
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
                *end_time = Some(std::time::Instant::now());
                // Set last_line to first line of final output if not already set
                if last_line.is_none() {
                    *last_line = Some(
                        tool_output
                            .lines()
                            .next()
                            .unwrap_or("Completed")
                            .to_string(),
                    );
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
                    timestamp: std::time::Instant::now(),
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
                tool_execution_id: execution_id.clone(),
                last_line: Some(command.clone()),
                completed: false,
                status: ah_domain_types::ToolStatus::Started,
                pipeline: None,
                start_time: std::time::Instant::now(),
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
                *end_time = Some(std::time::Instant::now());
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
                tool_execution_id: execution_id.clone(),
                last_line: Some(command_str),
                completed: false,
                status: ah_domain_types::ToolStatus::Started,
                pipeline: None,
                start_time: std::time::Instant::now(),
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
                *end_time = Some(std::time::Instant::now());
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

fn push_trimmed(lines: &mut Vec<String>, line: String, max_rows: usize) {
    lines.push(line);
    if lines.len() > max_rows {
        let excess = lines.len() - max_rows;
        lines.drain(0..excess);
    }
}

fn clamp_status_update(current: TaskState, incoming: TaskState) -> TaskState {
    let is_final_state = |s: TaskState| {
        matches!(
            s,
            TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Merged
        )
    };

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

    if left == TaskState::Paused || right == TaskState::Paused {
        return TaskState::Paused;
    }

    // Otherwise, keep it queued/provisioning until something runs.
    if left == TaskState::Provisioning || right == TaskState::Provisioning {
        return TaskState::Provisioning;
    }
    TaskState::Queued
}

fn log_indicates_waiting_for_user_input(message: &str) -> bool {
    let normalized = message.to_ascii_lowercase();
    let hints = [
        "waiting for user input",
        "waiting for input",
        "waiting for human feedback",
        "waiting for intervention",
        "waiting for reprompt",
        "waiting for a reprompt",
        "awaiting reprompt",
        "awaiting user input",
        "awaiting your input",
        "ready for reprompt",
        "needs reprompt",
        "needs a reprompt",
        "waiting for follow-up prompt",
        "waiting for next prompt",
        "needs your input",
        "requires your input",
        "authentication required",
        "not authenticated",
        "unauthorized",
        "api error: 401",
        "please run /login",
        "oauth token has expired",
        "run codex login",
        "run `codex login`",
    ];
    hints.iter().any(|hint| normalized.contains(hint))
}

fn log_indicates_agent_turn_active(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("esc to interrupt") || lower.contains("working(")
}

fn truncate_for_log(value: &str) -> String {
    const MAX_LEN: usize = 160;
    if value.len() <= MAX_LEN {
        return value.to_string();
    }
    let mut end = MAX_LEN;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &value[..end])
}

fn log_contains_codex_prompt_hint(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("for shortcuts")
        && (lower.contains("context left") || lower.contains("? for shortcuts"))
}

fn log_is_user_prompt_line(message: &str) -> bool {
    message.trim_start().starts_with('›')
}

fn log_is_user_reprompt_line(message: &str) -> bool {
    log_is_user_prompt_line(message) && !log_contains_codex_prompt_hint(message)
}

fn log_is_agent_activity_status_line(message: &str) -> bool {
    let trimmed = message.trim_start();
    let Some(first) = trimmed.chars().next() else {
        return false;
    };

    matches!(
        first,
        '•' | '·' | '*' | '✻' | '✢' | '✽' | '✶' | '✳' | '✴' | '✸'
    )
}

fn log_is_bare_running_marker(message: &str) -> bool {
    let mut normalized = message.to_ascii_lowercase();
    normalized.retain(|ch| !ch.is_whitespace());
    if normalized.is_empty() {
        return false;
    }

    // Keep only the explicit spinner/running tokens; if anything remains,
    // this line carries additional context and is not a stale bare marker.
    let mut stripped = normalized.clone();
    stripped = stripped.replace("working(", "");
    stripped = stripped.replace("esctointerrupt", "");
    stripped = stripped.replace("•", "");
    stripped = stripped.replace("·", "");
    stripped = stripped.replace("*", "");
    stripped = stripped.replace("(", "");
    stripped = stripped.replace(")", "");
    stripped = stripped.replace(":", "");
    stripped = stripped.replace(".", "");
    stripped = stripped.replace("-", "");

    stripped.chars().all(|ch| ch.is_ascii_digit() || ch == 's')
}

fn extract_user_prompt_signature(message: &str) -> Option<String> {
    let start = message.find('›')?;
    let after_prompt = &message[start + '›'.len_utf8()..];
    let lower_after_prompt = after_prompt.to_ascii_lowercase();

    let end = lower_after_prompt
        .find("? for shortcuts")
        .or_else(|| lower_after_prompt.find("for shortcuts"))
        .unwrap_or(after_prompt.len());
    let prompt = after_prompt[..end].trim();
    if prompt.is_empty() {
        return None;
    }

    Some(prompt.to_ascii_lowercase())
}

fn extract_codex_prompt_signature(message: &str) -> Option<String> {
    if !log_contains_codex_prompt_hint(message) {
        return None;
    }
    extract_user_prompt_signature(message)
}

fn should_apply_running_marker_from_log(
    current_state: TaskState,
    previous_message: Option<&str>,
    message: &str,
) -> bool {
    if current_state != TaskState::Paused {
        return true;
    }

    // Real reprompts from Codex can surface as a spinner-only activity line without
    // an explicit "› user prompt" line in the event stream. Treat those as resume.
    if log_indicates_agent_turn_active(message) && !log_contains_codex_prompt_hint(message) {
        // A pure "Working(...) esc to interrupt" marker is often a stale redraw
        // from the previous completed turn; keep idle in that narrow case.
        if !log_is_bare_running_marker(message) {
            return true;
        }

        // Spinner-prefixed activity lines are stronger evidence of a fresh turn.
        if log_is_agent_activity_status_line(message) {
            return true;
        }
    }

    let codex_idle_context = previous_message.is_some_and(log_contains_codex_prompt_hint)
        || log_contains_codex_prompt_hint(message);
    if !codex_idle_context {
        return true;
    }

    if log_is_user_reprompt_line(message) {
        return true;
    }

    if previous_message.is_some_and(log_is_user_reprompt_line) {
        return true;
    }

    let current_prompt_signature = extract_codex_prompt_signature(message);
    if let Some(current_prompt_signature) = current_prompt_signature {
        let previous_prompt_signature = previous_message.and_then(extract_codex_prompt_signature);
        if let Some(previous_prompt_signature) = previous_prompt_signature {
            if previous_prompt_signature == current_prompt_signature {
                // Re-prompting with identical text can keep the same codex prompt signature.
                // If we just saw the idle prompt line and now receive an active marker, treat
                // this as a fresh turn instead of stale idle redraw.
                let previous_was_idle_prompt_line = previous_message.is_some_and(|line| {
                    log_is_user_prompt_line(line) && log_contains_codex_prompt_hint(line)
                });
                if previous_was_idle_prompt_line && log_indicates_agent_turn_active(message) {
                    return true;
                }
                return false;
            }
            return true;
        }
        return true;
    }

    false
}

fn log_indicates_codex_turn_complete(previous_message: Option<&str>, message: &str) -> bool {
    let normalized = message.to_ascii_lowercase();

    let assistant_answer_line = |line: &str| {
        let trimmed = line.trim_start();
        trimmed.starts_with('•')
            && !log_indicates_agent_turn_active(line)
            && !line.to_ascii_lowercase().contains("tip:")
    };

    let has_prompt_hint = log_contains_codex_prompt_hint(&normalized);
    let line_is_active = log_indicates_agent_turn_active(message);

    if line_is_active {
        // Active lines without codex prompt hints are always in-flight activity.
        if !has_prompt_hint {
            return false;
        }

        // Some snapshots merge stale running markers with the prompt hint immediately after
        // an assistant answer. Keep this as a completion signal.
        if previous_message.is_some_and(assistant_answer_line) {
            return true;
        }

        // If an active merged line follows the codex idle prompt line, prefer treating it
        // as a potential reprompt turn (even with the same prompt signature).
        if previous_message.is_some_and(|line| {
            log_is_user_prompt_line(line) && log_contains_codex_prompt_hint(line)
        }) {
            return false;
        }

        // If prompt signatures match, this is likely stale redraw of the same idle prompt.
        // If they differ, treat it as a new reprompt turn and let running heuristics resume.
        let current_prompt_signature = extract_codex_prompt_signature(message);
        let previous_prompt_signature = previous_message.and_then(extract_user_prompt_signature);
        return current_prompt_signature
            .zip(previous_prompt_signature)
            .map(|(current, previous)| current == previous)
            .unwrap_or(false);
    }

    // Single noisy PTY line may contain both the answer and the idle prompt hint.
    if has_prompt_hint && assistant_answer_line(message) {
        return true;
    }

    // More commonly in Codex, answer and prompt are split across adjacent lines:
    //   • Hi. How can I help?
    //   › Use /skills ... ? for shortcuts ... context left
    if !has_prompt_hint {
        return false;
    }

    previous_message
        .is_some_and(|line| assistant_answer_line(line) || log_is_user_prompt_line(line))
}

fn raw_acp_message_indicates_turn_complete(raw_json: &str, method: Option<&str>) -> bool {
    let method_is_session_update = method
        .map(|value| value.to_ascii_lowercase().starts_with("session/update"))
        .unwrap_or(true);
    if !method_is_session_update {
        return false;
    }

    let Ok(raw_value) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return false;
    };

    raw_json_contains_turn_complete_marker(&raw_value)
}

fn raw_acp_message_indicates_turn_active(raw_json: &str, method: Option<&str>) -> bool {
    let method_is_session_update = method
        .map(|value| value.to_ascii_lowercase().starts_with("session/update"))
        .unwrap_or(true);
    if !method_is_session_update {
        return false;
    }

    let Ok(raw_value) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return false;
    };

    raw_json_contains_turn_active_marker(&raw_value)
}

fn raw_acp_message_indicates_prompt_answer_complete(raw_json: &str, method: Option<&str>) -> bool {
    // Prompt responses are JSON-RPC responses (`id` + `result`) with no method.
    // If a provider omits stopReason but returns textual/non-tool content, treat
    // that as an answered turn so cards can transition Interrupt -> Kill.
    if method.is_some_and(|value| !value.trim().is_empty()) {
        return false;
    }

    let Ok(raw_value) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return false;
    };

    let Some(map) = raw_value.as_object() else {
        return false;
    };
    if map.get("id").is_none() || map.get("result").is_none() {
        return false;
    }
    if map.get("error").is_some_and(|value| !value.is_null()) {
        return false;
    }
    if raw_json_contains_turn_complete_marker(&raw_value) {
        return false;
    }

    map.get("result").is_some_and(result_contains_non_tool_answer_content)
}

fn result_contains_non_tool_answer_content(result: &serde_json::Value) -> bool {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ContentOutcome {
        None,
        Answer,
        ToolCall,
    }

    fn merge_content_outcome(left: ContentOutcome, right: ContentOutcome) -> ContentOutcome {
        use ContentOutcome::{Answer, None, ToolCall};
        match (left, right) {
            (ToolCall, _) | (_, ToolCall) => ToolCall,
            (Answer, _) | (_, Answer) => Answer,
            _ => None,
        }
    }

    fn is_non_terminal_tool_type(compact_type: &str) -> bool {
        if matches!(
            compact_type,
            "tooluse"
                | "toolcall"
                | "functioncall"
                | "functiontoolcall"
                | "computeruse"
                | "computercall"
                | "mcpcall"
        ) {
            return true;
        }

        // ACP providers emit many variants for tool result/call envelopes
        // (e.g. function_call_output, tool_result). Treat all of them as
        // non-terminal so we do not transition to idle mid-turn.
        let in_tool_family = compact_type.contains("tool")
            || compact_type.contains("function")
            || compact_type.contains("computer")
            || compact_type.contains("mcp");

        in_tool_family
            && (compact_type.contains("call")
                || compact_type.contains("use")
                || compact_type.contains("result")
                || compact_type.contains("output")
                || compact_type.contains("exec"))
    }

    fn is_textual_content_key(key: &str) -> bool {
        let compact = normalize_stop_reason(key)
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .collect::<String>();
        matches!(compact.as_str(), "text" | "outputtext" | "content")
    }

    fn scan_content_value(value: &serde_json::Value, key_hint: Option<&str>) -> ContentOutcome {
        match value {
            serde_json::Value::Array(items) => scan_content_array(items, key_hint),
            serde_json::Value::Object(map) => scan_content_object(map),
            serde_json::Value::String(text) => {
                if key_hint.is_some_and(is_textual_content_key) && !text.trim().is_empty() {
                    ContentOutcome::Answer
                } else {
                    ContentOutcome::None
                }
            }
            _ => ContentOutcome::None,
        }
    }

    fn scan_content_array(content: &[serde_json::Value], key_hint: Option<&str>) -> ContentOutcome {
        let mut outcome = ContentOutcome::None;
        for block in content {
            outcome = merge_content_outcome(outcome, scan_content_value(block, key_hint));
            if outcome == ContentOutcome::ToolCall {
                return ContentOutcome::ToolCall;
            }
        }
        outcome
    }

    fn scan_content_object(map: &serde_json::Map<String, serde_json::Value>) -> ContentOutcome {
        let mut outcome = ContentOutcome::None;

        if let Some(block_type) = map.get("type").and_then(|value| value.as_str()) {
            let compact = normalize_stop_reason(block_type)
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .collect::<String>();
            if is_non_terminal_tool_type(compact.as_str()) {
                return ContentOutcome::ToolCall;
            }
        }

        for (key, value) in map {
            if key.eq_ignore_ascii_case("type") {
                continue;
            }

            if is_textual_content_key(key)
                && value.as_str().is_some_and(|text| !text.trim().is_empty())
            {
                outcome = merge_content_outcome(outcome, ContentOutcome::Answer);
                continue;
            }

            outcome = merge_content_outcome(outcome, scan_content_value(value, Some(key.as_str())));
            if outcome == ContentOutcome::ToolCall {
                return ContentOutcome::ToolCall;
            }
        }

        outcome
    }

    let Some(result_obj) = result.as_object() else {
        return false;
    };

    scan_content_object(result_obj) == ContentOutcome::Answer
}

fn raw_json_contains_turn_complete_marker(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, nested)| {
            if key.eq_ignore_ascii_case("stopReason") || key.eq_ignore_ascii_case("stop_reason") {
                nested.as_str().is_some_and(stop_reason_indicates_turn_complete)
            } else if key.eq_ignore_ascii_case("sessionUpdate")
                || key.eq_ignore_ascii_case("session_update")
            {
                nested.as_str().is_some_and(session_update_indicates_turn_complete)
            } else {
                raw_json_contains_turn_complete_marker(nested)
            }
        }),
        serde_json::Value::Array(items) => items.iter().any(raw_json_contains_turn_complete_marker),
        _ => false,
    }
}

fn raw_json_contains_turn_active_marker(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, nested)| {
            if key.eq_ignore_ascii_case("stopReason") || key.eq_ignore_ascii_case("stop_reason") {
                nested.as_str().is_some_and(stop_reason_indicates_turn_active)
            } else if key.eq_ignore_ascii_case("sessionUpdate")
                || key.eq_ignore_ascii_case("session_update")
            {
                nested.as_str().is_some_and(session_update_indicates_turn_active)
            } else {
                raw_json_contains_turn_active_marker(nested)
            }
        }),
        serde_json::Value::Array(items) => items.iter().any(raw_json_contains_turn_active_marker),
        _ => false,
    }
}

fn stop_reason_indicates_turn_complete(value: &str) -> bool {
    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();

    // Treat terminal stop reasons that imply the agent has answered and is waiting for the next
    // user prompt as idle. Exclude failure/cancel markers and tool-use/non-terminal reasons.
    matches!(
        compact.as_str(),
        "endturn"
            | "maxtokens"
            | "maxturnrequests"
            | "refusal"
            | "completed"
            | "contextlimit"
            | "stopsequence"
    )
}

fn stop_reason_indicates_turn_active(value: &str) -> bool {
    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();

    matches!(
        compact.as_str(),
        "tooluse" | "toolcall" | "functioncall" | "computeruse" | "mcpcall" | "inprogress"
    )
}

fn session_update_indicates_turn_complete(value: &str) -> bool {
    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();

    matches!(
        compact.as_str(),
        "sessioncomplete"
            | "sessionended"
            | "turncomplete"
            | "turnended"
            | "promptanswered"
            | "idle"
            | "waitingforinput"
            | "waitingfornextprompt"
            | "waitingforreprompt"
            | "awaitinginput"
            | "awaitinguserinput"
            | "readyforinput"
            | "readyfornextprompt"
            | "readyforreprompt"
            | "completed"
    )
}

fn session_update_indicates_turn_active(value: &str) -> bool {
    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();

    matches!(
        compact.as_str(),
        "running"
            | "resuming"
            | "resumed"
            | "turnstarted"
            | "promptreceived"
            | "processing"
            | "inprogress"
            | "working"
            | "thinking"
    )
}

fn normalize_stop_reason(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_is_alnum = false;
    let mut prev_is_lower = false;

    for ch in value.trim().chars() {
        if ch == '-' || ch == ' ' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_is_alnum = false;
            prev_is_lower = false;
            continue;
        }

        if ch == '_' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_is_alnum = false;
            prev_is_lower = false;
            continue;
        }

        if ch.is_ascii_uppercase() && prev_is_alnum && prev_is_lower && !out.ends_with('_') {
            out.push('_');
        }

        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_is_alnum = true;
            prev_is_lower = ch.is_ascii_lowercase();
        } else {
            prev_is_alnum = false;
            prev_is_lower = false;
        }
    }

    out.trim_matches('_').to_string()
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
