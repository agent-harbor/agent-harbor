// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task Execution ViewModel - for active/completed/merged task cards

// No super imports needed here; remove unused imports
use crate::settings::Settings;
use ah_core::SessionEvent;
use ah_domain_types::task::ToolStatus;
use ah_domain_types::{AgentChoice, TaskExecution, TaskState};
use std::time::{Duration, Instant};
use tracing::{debug, trace};

/// How often to update the relative time display (in milliseconds)
/// This is synced with the thought cycling interval for simplicity.
const RELATIVE_TIME_UPDATE_INTERVAL_MS: u64 = 1500;

/// Format a duration as a human-readable relative time string.
///
/// Displays time elapsed since task creation in a concise format:
/// - Less than 60 seconds: "Xs ago"
/// - Less than 60 minutes: "Xm ago"
/// - Less than 24 hours: "Xh Ym ago" (or "Xh ago" if no minutes)
/// - 24 hours or more: "Xd ago"
///
/// This provides an at-a-glance understanding of how long a task has been running
/// or completed, which is more intuitive than absolute timestamps during demos.
pub fn format_relative_time(duration: std::time::Duration) -> String {
    let secs = duration.as_secs();
    if secs < 60 {
        format!("{}s ago", secs)
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86400 {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        if mins > 0 {
            format!("{}h {}m ago", hours, mins)
        } else {
            format!("{}h ago", hours)
        }
    } else {
        let days = secs / 86400;
        format!("{}d ago", days)
    }
}

/// Common agent thoughts to cycle through for demo purposes
/// These thoughts create a dynamic, engaging visual effect in the TUI
const AGENT_THOUGHTS: &[&str] = &[
    "analyzing code structure...",
    "searching for relevant patterns...",
    "reviewing implementation details...",
    "understanding project architecture...",
    "checking code dependencies...",
    "evaluating test coverage...",
    "exploring file relationships...",
    "examining API interfaces...",
    "studying error handling...",
    "inspecting configuration files...",
    "reviewing documentation...",
    "analyzing code quality...",
    "understanding data flow...",
    "checking security patterns...",
    "exploring optimization opportunities...",
    "reviewing best practices...",
    "analyzing component interactions...",
    "understanding business logic...",
    "examining edge cases...",
    "studying performance metrics...",
];

/// How often to cycle to the next agent thought (in milliseconds)
const THOUGHT_CYCLE_INTERVAL_MS: u64 = 1500;

/// Focus states specific to task execution cards
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TaskExecutionFocusState {
    /// The card is not focused (default state)
    None,
    /// The stop button is focused
    StopButton,
    /// The copy button is focused
    CopyButton,
    /// The keep button is focused
    KeepButton,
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
    UserInput {
        author: String,
        content: String,
        confirmed: bool,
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
    },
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineStatus {
    Success,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PipelineSegment {
    pub status: Option<PipelineStatus>,
    pub output_size: Option<String>,
}

impl PipelineSegment {
    pub fn new(status: Option<PipelineStatus>, output_size: Option<String>) -> Self {
        Self {
            status,
            output_size,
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

/// Information about a created Pull Request
#[derive(Debug, Clone, PartialEq)]
pub struct PrInfo {
    /// The PR number (e.g., 123)
    pub pr_number: u32,
    /// The full PR URL (e.g., https://github.com/owner/repo/pull/123)
    pub pr_url: String,
    /// The branch name that was created
    pub branch_name: String,
}

/// ViewModel for task execution cards (active/completed/merged)
#[derive(Debug, Clone, PartialEq)]
pub struct TaskExecutionViewModel {
    pub id: String,          // Unique identifier for the task card
    pub task: TaskExecution, // Domain object
    pub title: String,
    pub description: Option<String>, // User's task prompt/description
    pub metadata: TaskMetadataViewModel,
    /// Rich execution metadata used by the task info modal.
    pub info: TaskExecutionInfoViewModel,
    pub height: u16,
    pub card_type: TaskCardType, // Active, Completed, or Merged
    pub focus_element: TaskExecutionFocusState, // Current focus within this card
    pub needs_redraw: bool,      // Flag indicating if the task card needs to be redrawn

    /// Current index in the AGENT_THOUGHTS array for cycling display
    pub current_thought_index: usize,
    /// Last time the thought was updated (for cycling logic)
    pub last_thought_update: Instant,
    /// When this task card was created, used for computing relative time display.
    /// This captures the instant when the ViewModel was created (which may differ
    /// from when the underlying task was actually created in the backend).
    pub created_at: Instant,
    /// Last time the relative time display was updated
    pub last_relative_time_update: Instant,

    /// PR information if a Pull Request was created for this task
    pub pr_info: Option<PrInfo>,
}

impl TaskExecutionViewModel {
    /// Process a SessionEvent directly on this task card
    /// This is the core event processing logic that can be called directly
    pub fn process_task_event(&mut self, event: SessionEvent, settings: &Settings) {
        trace!(
            "Processing task event directly on active task {}: {:?}",
            self.id, event
        );

        // Handle workspace preparation event to store working directory
        if let SessionEvent::WorkspacePrepared { working_dir, .. } = &event {
            debug!(
                "Updating working directory for task {}: {:?}",
                self.id, working_dir
            );
            self.task.working_dir = Some(working_dir.clone());
            self.needs_redraw = true;
        }

        // Handle status changes that affect the entire task
        if let SessionEvent::Status { status, .. } = &event {
            // Update the task's state based on the status
            use ah_domain_types::task::TaskState;

            // Map TaskState to determine card type
            let new_task_state = match status {
                TaskState::Queued
                | TaskState::Provisioning
                | TaskState::Running
                | TaskState::Pausing
                | TaskState::Paused
                | TaskState::Resuming
                | TaskState::Stopping
                | TaskState::Stopped => TaskState::Running, // Keep as running/active state for UI
                TaskState::Completed | TaskState::Failed | TaskState::Cancelled => {
                    TaskState::Completed
                }
                TaskState::Draft | TaskState::Merged => *status, // Keep as-is for these states
            };

            // Update the domain task state
            self.task.state = new_task_state;

            // Mark that we need a redraw due to state change
            self.needs_redraw = true;

            // If task is in a final state, change card type and clear activity entries
            let is_final_state = matches!(
                new_task_state,
                TaskState::Completed | TaskState::Failed | TaskState::Cancelled | TaskState::Merged
            );
            if is_final_state {
                self.card_type = match new_task_state {
                    TaskState::Completed | TaskState::Failed | TaskState::Cancelled => {
                        TaskCardType::Completed {
                            delivery_indicators: match new_task_state {
                                TaskState::Failed => "Failed".to_string(),
                                TaskState::Cancelled => "Cancelled".to_string(),
                                _ => String::new(),
                            },
                        }
                    }
                    TaskState::Merged => TaskCardType::Merged {
                        delivery_indicators: String::new(),
                    },
                    _ => unreachable!("Should not transition to running states here"),
                };
                // Update metadata to reflect final state
                self.metadata.state = new_task_state;
                return; // Don't process as activity entry since card is no longer active
            } else {
                // Update metadata state for active tasks
                self.metadata.state = new_task_state;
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

    /// Check if this task card needs to be redrawn
    pub fn needs_redraw(&self) -> bool {
        self.needs_redraw
    }

    /// Clear the needs_redraw flag (call after redrawing)
    pub fn clear_needs_redraw(&mut self) {
        self.needs_redraw = false;
    }

    /// Get the current agent thought for display
    /// This is only used for active tasks in demo mode
    pub fn current_agent_thought(&self) -> &'static str {
        AGENT_THOUGHTS[self.current_thought_index % AGENT_THOUGHTS.len()]
    }

    /// Get 3 consecutive agent thoughts for display
    /// Returns an array of 3 thoughts starting from the current index
    pub fn current_agent_thoughts(&self) -> [&'static str; 3] {
        let len = AGENT_THOUGHTS.len();
        [
            AGENT_THOUGHTS[self.current_thought_index % len],
            AGENT_THOUGHTS[(self.current_thought_index + 1) % len],
            AGENT_THOUGHTS[(self.current_thought_index + 2) % len],
        ]
    }

    /// Update the cycling agent thought if enough time has elapsed
    /// Returns true if the thought was updated (requiring a redraw)
    pub fn update_cycling_thought(&mut self) -> bool {
        // Only cycle thoughts for active tasks
        if !matches!(self.card_type, TaskCardType::Active { .. }) {
            return false;
        }

        let now = Instant::now();
        let elapsed = now.duration_since(self.last_thought_update);

        if elapsed >= Duration::from_millis(THOUGHT_CYCLE_INTERVAL_MS) {
            self.current_thought_index = (self.current_thought_index + 1) % AGENT_THOUGHTS.len();
            self.last_thought_update = now;
            self.needs_redraw = true;
            true
        } else {
            false
        }
    }

    /// Update the relative time display if enough time has elapsed.
    /// Returns true if the timestamp was updated (requiring a redraw).
    ///
    /// The relative time is computed from `created_at` and stored in
    /// `metadata.timestamp`. This provides a continuously updating display
    /// like "5m ago" that changes as time passes.
    pub fn update_relative_time(&mut self) -> bool {
        let now = Instant::now();
        let elapsed_since_update = now.duration_since(self.last_relative_time_update);

        if elapsed_since_update >= Duration::from_millis(RELATIVE_TIME_UPDATE_INTERVAL_MS) {
            let elapsed_since_creation = now.duration_since(self.created_at);
            let new_timestamp = format_relative_time(elapsed_since_creation);

            // Only mark as needing redraw if the timestamp actually changed
            if new_timestamp != self.metadata.timestamp {
                self.metadata.timestamp = new_timestamp;
                self.last_relative_time_update = now;
                self.needs_redraw = true;
                return true;
            }
            self.last_relative_time_update = now;
        }
        false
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
                ..
            }) = activity_entries.iter_mut().rev().find(|entry| {
                matches!(entry, AgentActivityRow::ToolUse { tool_execution_id: exec_id, .. } if exec_id == tool_execution_id)
            }) {
                *completed = true;
                *status = *result_status;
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
            };
            activity_entries.push(activity_entry);
            modified = true;
        }
        SessionEvent::SandboxCommandCompleted {
            execution_id,
            exit_code,
            ..
        } => {
            // Update existing sandbox command entry to mark as completed
            if let Some(AgentActivityRow::ToolUse {
                ref mut completed,
                ref mut status,
                ref mut last_line,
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
                if last_line.is_none() {
                    *last_line = Some(format!("exit code: {:?}", exit_code));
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
                ..
            }) = activity_entries.iter_mut().rev().find(|entry| {
                matches!(entry, AgentActivityRow::ToolUse { tool_execution_id: exec_id, .. } if exec_id == execution_id)
            }) {
                *completed = true;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_relative_time_seconds() {
        // Less than 60 seconds
        assert_eq!(format_relative_time(Duration::from_secs(0)), "0s ago");
        assert_eq!(format_relative_time(Duration::from_secs(1)), "1s ago");
        assert_eq!(format_relative_time(Duration::from_secs(30)), "30s ago");
        assert_eq!(format_relative_time(Duration::from_secs(59)), "59s ago");
    }

    #[test]
    fn test_format_relative_time_minutes() {
        // 60 seconds to 59 minutes
        assert_eq!(format_relative_time(Duration::from_secs(60)), "1m ago");
        assert_eq!(format_relative_time(Duration::from_secs(90)), "1m ago"); // 1.5 minutes rounds down
        assert_eq!(format_relative_time(Duration::from_secs(120)), "2m ago");
        assert_eq!(format_relative_time(Duration::from_secs(300)), "5m ago");
        assert_eq!(format_relative_time(Duration::from_secs(3599)), "59m ago");
    }

    #[test]
    fn test_format_relative_time_hours() {
        // 1 hour to 23 hours 59 minutes
        assert_eq!(format_relative_time(Duration::from_secs(3600)), "1h ago");
        assert_eq!(format_relative_time(Duration::from_secs(3660)), "1h 1m ago"); // 1 hour 1 minute
        assert_eq!(
            format_relative_time(Duration::from_secs(3600 + 30 * 60)),
            "1h 30m ago"
        ); // 1.5 hours
        assert_eq!(format_relative_time(Duration::from_secs(7200)), "2h ago"); // 2 hours exactly
        assert_eq!(
            format_relative_time(Duration::from_secs(7200 + 23 * 60)),
            "2h 23m ago"
        ); // 2 hours 23 minutes
        assert_eq!(
            format_relative_time(Duration::from_secs(86399)),
            "23h 59m ago"
        ); // Just under 24 hours
    }

    #[test]
    fn test_format_relative_time_days() {
        // 24 hours and beyond
        assert_eq!(format_relative_time(Duration::from_secs(86400)), "1d ago");
        assert_eq!(
            format_relative_time(Duration::from_secs(86400 * 2)),
            "2d ago"
        );
        assert_eq!(
            format_relative_time(Duration::from_secs(86400 * 7)),
            "7d ago"
        ); // 1 week
        assert_eq!(
            format_relative_time(Duration::from_secs(86400 * 30)),
            "30d ago"
        ); // ~1 month
        assert_eq!(
            format_relative_time(Duration::from_secs(86400 * 365)),
            "365d ago"
        ); // ~1 year
    }

    #[test]
    fn test_format_relative_time_edge_cases() {
        // Boundary conditions
        assert_eq!(format_relative_time(Duration::from_secs(59)), "59s ago"); // Last second before minute
        assert_eq!(format_relative_time(Duration::from_secs(60)), "1m ago"); // First second of minute
        assert_eq!(format_relative_time(Duration::from_secs(3599)), "59m ago"); // Last second before hour
        assert_eq!(format_relative_time(Duration::from_secs(3600)), "1h ago"); // First second of hour
        assert_eq!(
            format_relative_time(Duration::from_secs(86399)),
            "23h 59m ago"
        ); // Last second before day
        assert_eq!(format_relative_time(Duration::from_secs(86400)), "1d ago"); // First second of day
    }
}
