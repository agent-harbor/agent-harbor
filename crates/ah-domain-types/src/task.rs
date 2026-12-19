// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task-related domain types
//!
//! These types represent tasks, their states, and related business entities
//! that are shared across the Agent Harbor system.

use crate::AgentChoice;
#[cfg(feature = "clap")]
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

// =============================================================================
// Default Constants
// =============================================================================
// These constants define the default values for agent launch options and sandbox
// settings. They should be used throughout the codebase to ensure consistency.

/// Default output format string value ("text")
pub const DEFAULT_OUTPUT_FORMAT_STR: &str = "text";

/// Default agent UI style string value ("native")
pub const DEFAULT_AGENT_UI_STYLE_STR: &str = "native";

/// Default value for allow_network/allow_egress setting
pub const DEFAULT_ALLOW_NETWORK: bool = false;

/// Default value for record_output/record_sessions setting
pub const DEFAULT_RECORD_OUTPUT: bool = false;

/// Task state - shared between REST API and local task management
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum TaskState {
    /// Draft task being edited
    Draft,
    /// Task is queued for execution
    Queued,
    /// Task is being provisioned
    Provisioning,
    /// Task is actively running
    Running,
    /// Task is being paused
    Pausing,
    /// Task execution is paused
    Paused,
    /// Task is resuming from pause
    Resuming,
    /// Task is being stopped
    Stopping,
    /// Task execution is stopped
    Stopped,
    /// Task completed successfully
    Completed,
    /// Task failed during execution
    Failed,
    /// Task was cancelled
    Cancelled,
    /// Task results were merged
    Merged,
}

impl std::fmt::Display for TaskState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let status_str = match self {
            TaskState::Draft => "draft",
            TaskState::Queued => "queued",
            TaskState::Provisioning => "provisioning",
            TaskState::Running => "running",
            TaskState::Pausing => "pausing",
            TaskState::Paused => "paused",
            TaskState::Resuming => "resuming",
            TaskState::Stopping => "stopping",
            TaskState::Stopped => "stopped",
            TaskState::Completed => "completed",
            TaskState::Failed => "failed",
            TaskState::Cancelled => "cancelled",
            TaskState::Merged => "merged",
        };
        write!(f, "{}", status_str)
    }
}

/// Log levels for task events and CLI configuration
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    /// Show only errors
    Error,
    /// Show warnings and errors
    Warn,
    /// Show info, warnings, and errors
    Info,
    /// Show debug info, info, warnings, and errors
    Debug,
    /// Show all log levels including trace
    Trace,
}

#[cfg(test)]
mod tests {
    use super::LogLevel;
    use std::collections::HashSet;

    #[test]
    fn log_level_can_key_deduplicated_log_rows() {
        let mut seen = HashSet::new();

        assert!(seen.insert((LogLevel::Info, "message".to_string())));
        assert!(!seen.insert((LogLevel::Info, "message".to_string())));
        assert!(seen.insert((LogLevel::Warn, "message".to_string())));
    }

    /// `oracle-consensus` forces `questions` into the answerable set and keeps
    /// everything else; `manager` is the identity.
    #[test]
    fn question_automation_mode_compiles_into_the_auto_answer_set() {
        use super::{AutoAnswerCategory as C, QuestionAutomationMode as M};
        use std::str::FromStr as _;

        assert_eq!(M::from_str("oracle_consensus"), Ok(M::OracleConsensus));
        assert_eq!(M::from_str("manager"), Ok(M::Manager));
        assert!(M::from_str("telepathy").is_err());
        assert_eq!(M::default(), M::Manager);
        assert_eq!(
            serde_json::to_value(M::OracleConsensus).expect("serialize"),
            serde_json::json!("oracle-consensus")
        );

        assert_eq!(M::Manager.apply_to(vec![C::None]), vec![C::None]);
        assert_eq!(
            M::OracleConsensus.apply_to(vec![C::None]),
            vec![C::Questions]
        );
        assert_eq!(M::OracleConsensus.apply_to(vec![]), vec![C::Questions]);
        assert_eq!(M::OracleConsensus.apply_to(vec![C::All]), vec![C::All]);
        assert_eq!(
            M::OracleConsensus.apply_to(vec![C::Feedback, C::SafetyPrompts]),
            vec![C::Feedback, C::SafetyPrompts, C::Questions]
        );
        // Already covered: untouched (no duplicate).
        assert_eq!(
            M::OracleConsensus.apply_to(vec![C::Questions, C::Permissions]),
            vec![C::Questions, C::Permissions]
        );
    }
    /// `safety-prompts` round-trips on every string surface and is reachable
    /// **only** by name: `all` does not grant it, and neither does any other
    /// category or the whole rest of the set together.
    /// @spec specs/Agent-Safety-Prompts.md § "Auto-accepting safety prompts"
    #[test]
    fn safety_prompts_is_named_explicitly_and_excluded_from_all() {
        use super::{AutoAnswerCategory as C, safety_prompts_enabled};
        use std::str::FromStr as _;

        assert_eq!(C::from_str("safety-prompts"), Ok(C::SafetyPrompts));
        assert_eq!(C::from_str("safety_prompts"), Ok(C::SafetyPrompts));
        assert_eq!(C::SafetyPrompts.to_string(), "safety-prompts");
        assert_eq!(
            serde_json::to_value(C::SafetyPrompts).expect("serialize"),
            serde_json::json!("safety-prompts")
        );
        assert_eq!(
            serde_json::from_value::<C>(serde_json::json!("safety-prompts")).expect("deserialize"),
            C::SafetyPrompts
        );

        // Every set that does NOT name it leaves it off — `all` included.
        for set in [
            vec![],
            vec![C::All],
            vec![C::None],
            vec![
                C::Questions,
                C::Permissions,
                C::Feedback,
                C::ProductDecisions,
            ],
            vec![C::All, C::None],
        ] {
            assert!(
                !safety_prompts_enabled(&set),
                "{set:?} must not enable safety-prompt acceptance"
            );
        }
        // Named, alone or in a set, it is on.
        for set in [
            vec![C::SafetyPrompts],
            vec![C::All, C::SafetyPrompts],
            vec![C::Questions, C::SafetyPrompts],
        ] {
            assert!(safety_prompts_enabled(&set), "{set:?}");
        }
    }
}

impl std::fmt::Display for LogLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LogLevel::Error => write!(f, "error"),
            LogLevel::Warn => write!(f, "warn"),
            LogLevel::Info => write!(f, "info"),
            LogLevel::Debug => write!(f, "debug"),
            LogLevel::Trace => write!(f, "trace"),
        }
    }
}

impl From<LogLevel> for tracing::Level {
    fn from(level: LogLevel) -> Self {
        match level {
            LogLevel::Error => tracing::Level::ERROR,
            LogLevel::Warn => tracing::Level::WARN,
            LogLevel::Info => tracing::Level::INFO,
            LogLevel::Debug => tracing::Level::DEBUG,
            LogLevel::Trace => tracing::Level::TRACE,
        }
    }
}

/// Tool execution status
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolStatus {
    Started,
    Completed,
    Failed,
}

/// Draft task - represents a task being created/edited
/// Different from TaskCard as it has different lifecycle and structure
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DraftTask {
    pub id: String,
    pub description: String,
    /// Human-readable repository path or name (for display purposes)
    pub repository: String,
    pub branch: String,
    pub selected_agents: Vec<AgentChoice>,
    pub created_at: String,
    /// Repository ID linking to the repository catalog.
    /// This enables proper tracking of which cataloged repository a draft belongs to.
    /// If None, the draft was created before multi-repository support or the repository
    /// was removed from the catalog.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<String>,
}

/// Task execution record - represents executed/running tasks in the domain
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskExecution {
    pub id: String,
    pub repository: String,
    pub branch: String,
    pub agents: Vec<AgentChoice>,
    pub state: TaskState,
    pub timestamp: String,
    pub activity: Vec<String>,                // For active tasks
    pub delivery_status: Vec<DeliveryStatus>, // For completed/merged tasks
    /// The working directory where the agent executes (after workspace preparation)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<std::path::PathBuf>,
    /// The session's handle as the dashboard names it
    /// (`specs/Session-Handles.md` SH-AREQ6): `<qualifier>:<name>` when the
    /// dashboard shows sessions of more than one scope, `@<name>` otherwise,
    /// with ` (superseded)` once the session no longer holds it. Chosen by
    /// whoever builds the list, which is the one that sees every scope on
    /// it. `None` for a session without a handle and for a task this
    /// dashboard launched before its session registered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

/// Delivery status for completed tasks
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DeliveryStatus {
    BranchCreated,
    PullRequestCreated { pr_number: u32, title: String },
    PullRequestMerged { pr_number: u32 },
}
/// Task status - consolidated enum for task lifecycle states
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    /// Task has been created but not yet started
    Pending,
    /// Task is currently running
    Running,
    /// Task completed successfully
    Completed,
    /// Task failed with an error
    Failed,
    /// Task was cancelled
    Cancelled,
}

impl std::fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let status_str = match self {
            TaskStatus::Pending => "pending",
            TaskStatus::Running => "running",
            TaskStatus::Completed => "completed",
            TaskStatus::Failed => "failed",
            TaskStatus::Cancelled => "cancelled",
        };
        write!(f, "{}", status_str)
    }
}

impl std::str::FromStr for TaskStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "pending" => Ok(TaskStatus::Pending),
            "running" => Ok(TaskStatus::Running),
            "completed" => Ok(TaskStatus::Completed),
            "failed" => Ok(TaskStatus::Failed),
            "cancelled" => Ok(TaskStatus::Cancelled),
            _ => Err(format!("Unknown task status: {}", s)),
        }
    }
}

/// How a task launch should be laid out across multiplexer panes.
///
/// This is the AH-level semantic option exposed in the `TaskLaunchParams`
/// builder; it does not depend on any concrete multiplexer crate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SplitMode {
    /// No splitting - create new window
    None,
    /// Split horizontally (side by side)
    Horizontal,
    /// Split vertically (top/bottom)
    Vertical,
    /// Auto - let the multiplexer decide the best split direction
    Auto,
}

/// Multiplexer type - consolidated enum for terminal multiplexers
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
#[serde(rename_all = "kebab-case")]
pub enum MultiplexerType {
    /// tmux multiplexer
    Tmux,
    /// iTerm2 multiplexer
    ITerm2,
    /// Kitty multiplexer
    Kitty,
    /// WezTerm multiplexer
    WezTerm,
    /// Zellij multiplexer
    Zellij,
    /// Screen multiplexer
    Screen,
    /// Tilix multiplexer
    Tilix,
    /// Windows Terminal multiplexer
    WindowsTerminal,
    /// Ghostty multiplexer
    Ghostty,
    /// Vim multiplexer
    Vim,
    /// Neovim multiplexer
    Neovim,
    /// Emacs multiplexer
    Emacs,
    /// Native Agent Harbor multiplexer (built-in, no external dependency)
    Ah,
}

impl std::fmt::Display for MultiplexerType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let type_str = match self {
            MultiplexerType::Tmux => "tmux",
            MultiplexerType::ITerm2 => "iterm2",
            MultiplexerType::Kitty => "kitty",
            MultiplexerType::WezTerm => "wezterm",
            MultiplexerType::Zellij => "zellij",
            MultiplexerType::Screen => "screen",
            MultiplexerType::Tilix => "tilix",
            MultiplexerType::WindowsTerminal => "windows-terminal",
            MultiplexerType::Ghostty => "ghostty",
            MultiplexerType::Vim => "vim",
            MultiplexerType::Neovim => "neovim",
            MultiplexerType::Emacs => "emacs",
            MultiplexerType::Ah => "ah",
        };
        write!(f, "{}", type_str)
    }
}

impl std::str::FromStr for MultiplexerType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "tmux" => Ok(MultiplexerType::Tmux),
            "iterm2" => Ok(MultiplexerType::ITerm2),
            "kitty" => Ok(MultiplexerType::Kitty),
            "wezterm" => Ok(MultiplexerType::WezTerm),
            "zellij" => Ok(MultiplexerType::Zellij),
            "screen" => Ok(MultiplexerType::Screen),
            "tilix" => Ok(MultiplexerType::Tilix),
            "windows-terminal" => Ok(MultiplexerType::WindowsTerminal),
            "ghostty" => Ok(MultiplexerType::Ghostty),
            "vim" => Ok(MultiplexerType::Vim),
            "neovim" => Ok(MultiplexerType::Neovim),
            "emacs" => Ok(MultiplexerType::Emacs),
            "ah" => Ok(MultiplexerType::Ah),
            _ => Err(format!("Unknown multiplexer type: {}", s)),
        }
    }
}

impl MultiplexerType {
    /// Get a human-readable display name for the multiplexer type
    pub fn display_name(&self) -> &'static str {
        match self {
            MultiplexerType::Tmux => "Tmux",
            MultiplexerType::ITerm2 => "iTerm2",
            MultiplexerType::Kitty => "Kitty",
            MultiplexerType::WezTerm => "WezTerm",
            MultiplexerType::Zellij => "Zellij",
            MultiplexerType::Screen => "GNU Screen",
            MultiplexerType::Tilix => "Tilix",
            MultiplexerType::WindowsTerminal => "Windows Terminal",
            MultiplexerType::Ghostty => "Ghostty",
            MultiplexerType::Vim => "Vim",
            MultiplexerType::Neovim => "Neovim",
            MultiplexerType::Emacs => "Emacs",
            MultiplexerType::Ah => "AH Native",
        }
    }
}

/// Output format for agent execution
///
/// Controls the serialization format and TUI style of agent output:
/// - `text`: Full animated TUI with human-readable text output (default)
/// - `basic-text`: Simple stdout appending without cursor movement or animations
/// - `json`: Single JSON object at completion
/// - `stream-json`: Newline-delimited JSON events streamed in real-time
///
/// Supported agents:
/// - Claude Code: `text`, `basic-text` (via `--print`), `json`, `stream-json` via `--output-format`
/// - Codex: `text`, `basic-text` (via `exec`) only (no native JSON support)
/// - Cursor CLI: `text`, `basic-text` (via `-p`), `json`, `stream-json` via `--output-format`
/// - Gemini CLI: `text`, `basic-text` (via positional prompt), `json`, `stream-json` via `--output-format`
/// - Qwen Code: `text`, `json`, `stream-json` via `--output-format`
/// - OpenCode: `text`, `json` via `-f` flag
/// - Copilot CLI: `text`, `basic-text` (via `-p`) only (JSON requested in GitHub issue #52)
/// - Goose: `text`, `basic-text` (via `run -t`) only (no native JSON support)
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum OutputFormat {
    /// Full animated TUI with human-readable text output (default)
    #[default]
    Text,
    /// Simple stdout appending without cursor movement or animations
    #[cfg_attr(feature = "clap", clap(name = "basic-text"))]
    BasicText,
    /// Single JSON object emitted at completion
    Json,
    /// Newline-delimited JSON events streamed in real-time
    #[cfg_attr(feature = "clap", clap(name = "stream-json"))]
    StreamJson,
}

impl std::fmt::Display for OutputFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OutputFormat::Text => write!(f, "text"),
            OutputFormat::BasicText => write!(f, "basic-text"),
            OutputFormat::Json => write!(f, "json"),
            OutputFormat::StreamJson => write!(f, "stream-json"),
        }
    }
}

impl std::str::FromStr for OutputFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "text" => Ok(OutputFormat::Text),
            "basic-text" | "basictext" => Ok(OutputFormat::BasicText),
            "json" => Ok(OutputFormat::Json),
            "stream-json" | "streamjson" => Ok(OutputFormat::StreamJson),
            _ => Err(format!(
                "Unknown output format: {}. Expected 'text', 'basic-text', 'json', or 'stream-json'",
                s
            )),
        }
    }
}

impl OutputFormat {
    /// Returns the default output format as a string
    pub const fn default_str() -> &'static str {
        DEFAULT_OUTPUT_FORMAT_STR
    }
}

/// Agent UI style for agent execution
///
/// Controls whether the agent runs with its native TUI or Agent Harbor's
/// unified TUI:
/// - `native`: Use the agent's native TUI and output schema (default)
/// - `ah`: Use Agent Harbor's unified TUI and schema
///
/// When `ah` (or "agent-harbor") is selected, Agent Harbor will use ACP to
/// communicate with the agent and display output in a consistent format
/// regardless of which agent produced it. This is useful for:
/// - Comparing output across different agents
/// - Building tooling that works with any agent
/// - Recording and replaying sessions with consistent structure
///
/// Example combinations:
/// - `--output-format=text --agent-ui-style=ah` for AH TUI with text output
/// - `--output-format=json --agent-ui-style=ah` for normalized JSON output
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum AgentUiStyle {
    /// Use the agent's native TUI and output schema (default).
    /// The agent runs with its native interface.
    #[default]
    Native,
    /// Use Agent Harbor's unified TUI and schema.
    /// When combined with agents that support ACP, this enables the
    /// Agent Activity TUI with structured display of thoughts, tool calls, and file edits.
    /// Aliases: "agent-harbor", "agent harbor" (case insensitive)
    #[cfg_attr(feature = "clap", clap(name = "ah", alias = "agent-harbor"))]
    Ah,
}

impl std::fmt::Display for AgentUiStyle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AgentUiStyle::Native => write!(f, "native"),
            AgentUiStyle::Ah => write!(f, "ah"),
        }
    }
}

impl std::str::FromStr for AgentUiStyle {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().replace(' ', "-").as_str() {
            "native" => Ok(AgentUiStyle::Native),
            "ah" | "agent-harbor" => Ok(AgentUiStyle::Ah),
            _ => Err(format!(
                "Unknown agent UI style: {}. Expected 'native', 'ah', or 'agent-harbor'",
                s
            )),
        }
    }
}

impl AgentUiStyle {
    /// Returns the default agent UI style as a string
    pub const fn default_str() -> &'static str {
        DEFAULT_AGENT_UI_STYLE_STR
    }

    /// Returns a human-readable display name for UI purposes
    pub const fn display_name(&self) -> &'static str {
        match self {
            AgentUiStyle::Native => "Native",
            AgentUiStyle::Ah => "Agent Harbor",
        }
    }
}

/// Agent output configuration combining format, UI style, and interaction mode
///
/// This struct combines the output knobs into a single configuration:
/// - `output_format`: Controls text vs basic-text vs JSON vs stream-json
/// - `agent_ui_style`: Controls native vs Agent Harbor unified TUI
/// - `non_interactive`: Controls whether agent exits after first turn
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AgentOutputConfig {
    /// Output serialization format (also controls TUI style for text formats)
    pub output_format: OutputFormat,
    /// Agent UI style (native vs Agent Harbor unified TUI)
    #[serde(alias = "output_flavor")]
    pub agent_ui_style: AgentUiStyle,
    /// Non-interactive mode: agent exits after first turn completes.
    /// Equivalent to `codex exec`, `claude -p`, `cursor-agent -p`, etc.
    #[serde(default)]
    pub non_interactive: bool,
}

impl AgentOutputConfig {
    /// Create a new output configuration with defaults
    pub fn new() -> Self {
        Self::default()
    }

    /// Check if this configuration requires JSON output from the agent
    pub fn requires_json(&self) -> bool {
        matches!(
            self.output_format,
            OutputFormat::Json | OutputFormat::StreamJson
        )
    }

    /// Check if this configuration requires basic (non-animated) TUI
    pub fn requires_basic_tui(&self) -> bool {
        matches!(self.output_format, OutputFormat::BasicText)
    }

    /// Check if Agent Harbor's unified TUI should be used
    pub fn uses_agent_harbor_ui(&self) -> bool {
        self.agent_ui_style == AgentUiStyle::Ah
    }
}

/// Task information from external systems (simplified for now)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskInfo {
    pub id: String,
    pub title: String,
    pub status: String,
    pub repository: String,
    pub branch: String,
    pub created_at: String,
    pub models: Vec<AgentChoice>,
    /// Optional reference to the repository catalog entry.
    /// Present for drafts that have a linked catalog entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<String>,
}

impl TaskExecution {
    /// Add activity to an active task
    pub fn add_activity(&mut self, activity: String) {
        // Check if task is in an active/running state
        match self.state {
            TaskState::Queued
            | TaskState::Provisioning
            | TaskState::Running
            | TaskState::Pausing
            | TaskState::Paused
            | TaskState::Resuming
            | TaskState::Stopping
            | TaskState::Stopped => {
                self.activity.push(activity);
                // Keep only last 10 activities for memory efficiency
                if self.activity.len() > 10 {
                    self.activity.remove(0);
                }
            }
            _ => {} // Don't add activity for non-active tasks
        }
    }

    /// Get recent activity for display
    pub fn get_recent_activity(&self, count: usize) -> Vec<String> {
        // Check if task is in an active/running state
        match self.state {
            TaskState::Queued
            | TaskState::Provisioning
            | TaskState::Running
            | TaskState::Pausing
            | TaskState::Paused
            | TaskState::Resuming
            | TaskState::Stopping
            | TaskState::Stopped => {
                let recent: Vec<String> = self.activity.iter().rev().take(count).cloned().collect();
                let mut result: Vec<String> = recent.into_iter().rev().collect();

                // Always return exactly count lines, padding with empty strings at the beginning
                while result.len() < count {
                    result.insert(0, String::new());
                }
                result
            }
            _ => {
                vec![String::new(); count]
            }
        }
    }
}

// =============================================================================
// Task Executor Types
// =============================================================================
// These types control how tasks are executed - either natively (direct agent
// execution) or via the Agent Harbor orchestration layer (long-horizon loop driver).

/// Default task executor string value ("native")
pub const DEFAULT_TASK_EXECUTOR_STR: &str = "native";

/// Default Node.js interpreter string value ("auto")
pub const DEFAULT_NODEJS_INTERPRETER_STR: &str = "auto";

/// Task executor engine selection
///
/// Controls how agent tasks are executed:
/// - `native`: Direct agent execution (current behavior, default for CLI/TUI)
/// - `agent-harbor`: Orchestrated execution via Start-Up Agent and loop driver (default for GUI)
///
/// When using the `agent-harbor` executor, the TypeScript loop driver coordinates
/// task execution with planning, implementation, and review phases.
///
/// Example usage:
/// - `ah agent start --task-executor native --prompt "Fix the bug"` for direct execution
/// - `ah agent start --task-executor agent-harbor --prompt "Implement feature"` for orchestrated execution
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum TaskExecutorEngine {
    /// Direct agent execution (default for CLI/TUI).
    /// The agent runs with its native behavior, executing commands and editing files directly.
    #[default]
    Native,
    /// Orchestrated execution via Agent Harbor's long-horizon loop driver.
    /// Uses a Start-Up Agent for planning and coordinates implementation/review cycles.
    /// Default for GUI applications.
    #[cfg_attr(feature = "clap", clap(name = "agent-harbor", alias = "ah"))]
    AgentHarbor,
    /// Orchestrated execution via the manager harness.
    /// Uses LLM-generated code to orchestrate sessions via the REST API.
    /// Alternative to AgentHarbor — both coexist.
    #[cfg_attr(feature = "clap", clap(name = "manager-harness", alias = "mh"))]
    ManagerHarness,
}

impl std::fmt::Display for TaskExecutorEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TaskExecutorEngine::Native => write!(f, "native"),
            TaskExecutorEngine::AgentHarbor => write!(f, "agent-harbor"),
            TaskExecutorEngine::ManagerHarness => write!(f, "manager-harness"),
        }
    }
}

impl std::str::FromStr for TaskExecutorEngine {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().replace(' ', "-").as_str() {
            "native" => Ok(TaskExecutorEngine::Native),
            "agent-harbor" | "ah" => Ok(TaskExecutorEngine::AgentHarbor),
            "manager-harness" | "mh" => Ok(TaskExecutorEngine::ManagerHarness),
            _ => Err(format!(
                "Unknown task executor: {}. Expected 'native', 'agent-harbor', 'ah', 'manager-harness', or 'mh'",
                s
            )),
        }
    }
}

impl TaskExecutorEngine {
    /// Returns the default task executor as a string
    pub const fn default_str() -> &'static str {
        DEFAULT_TASK_EXECUTOR_STR
    }

    /// Returns a human-readable display name for UI purposes
    pub const fn display_name(&self) -> &'static str {
        match self {
            TaskExecutorEngine::Native => "Native",
            TaskExecutorEngine::AgentHarbor => "Agent Harbor",
            TaskExecutorEngine::ManagerHarness => "Manager Harness",
        }
    }

    /// Check if this executor uses the orchestrated loop driver
    pub const fn uses_loop_driver(&self) -> bool {
        matches!(self, TaskExecutorEngine::AgentHarbor)
    }

    /// Check if this executor uses Node.js (loop driver or manager harness)
    pub const fn uses_nodejs(&self) -> bool {
        matches!(
            self,
            TaskExecutorEngine::AgentHarbor | TaskExecutorEngine::ManagerHarness
        )
    }
}

/// A category of interaction that Agent Harbor may **answer automatically**
/// (via the Manager) instead of asking a human.
///
/// This is the value type of the single `--auto-answer` knob
/// (`specs/Agent-Question-Automation.md` §"Answering Policy: the
/// `--auto-answer` Knob"). The resolved set of categories is compiled into the
/// Manager's `ConsentBoundary` and fed into `DecisionFramework::decide`. The
/// two shortcuts `All` / `None` expand to the full / empty gated set — with
/// one deliberate exception, [`SafetyPrompts`](Self::SafetyPrompts), which
/// `All` does **not** include ([`safety_prompts_enabled`]).
///
/// Surfaces (standard precedence chain): CLI `--auto-answer <comma-set>`, env
/// `AH_AUTO_ANSWER`, TOML `[manager] auto-answer`, and REST
/// `manager.autoAnswer` on `CreateTaskRequest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum AutoAnswerCategory {
    /// Synchronous `agentQuestion`s the agent asks (free-form / choice).
    Questions,
    /// Tool/approval gates — ACP `request_permission`, policy gates, sudo-style
    /// approvals.
    Permissions,
    /// Async feedback requests (`CreateFeedbackRequest`).
    Feedback,
    /// The Manager decides an open product question itself rather than waiting.
    #[cfg_attr(feature = "clap", clap(name = "product-decisions"))]
    ProductDecisions,
    /// A third-party agent's **own safety confirmation** for a destructive
    /// command — today Claude Code's critical-path `rm`/`rmdir` prompt, the
    /// one that survives `--dangerously-skip-permissions`
    /// (`specs/Agent-Safety-Prompts.md`).
    ///
    /// **Not part of [`All`](Self::All): it must be named explicitly.** The
    /// prompt exists because the command can wipe a disk, so answering it
    /// removes a check; Agent Harbor may do that only when it has put its own
    /// check in its place, which is why acceptance is additionally gated on
    /// the session being veto-live and sandboxed. A user who writes
    /// `--auto-answer all` is asking for the Manager's ordinary autonomy, not
    /// for that, so this category is reachable only through
    /// `--auto-answer safety-prompts` (alone or in a set).
    ///
    /// It is also **not** a `ConsentBoundary` flag: the decision is not the
    /// Manager's to make from a prompt's text. Ask
    /// [`safety_prompts_enabled`] instead.
    #[cfg_attr(feature = "clap", clap(name = "safety-prompts"))]
    SafetyPrompts,
    /// Shorthand for the full set of Manager-answerable categories above.
    ///
    /// Deliberately **excludes**
    /// [`SafetyPrompts`](Self::SafetyPrompts) — see that variant.
    All,
    /// Shorthand for the empty set (no category auto-answered).
    None,
}

impl std::fmt::Display for AutoAnswerCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            AutoAnswerCategory::Questions => "questions",
            AutoAnswerCategory::Permissions => "permissions",
            AutoAnswerCategory::Feedback => "feedback",
            AutoAnswerCategory::ProductDecisions => "product-decisions",
            AutoAnswerCategory::SafetyPrompts => "safety-prompts",
            AutoAnswerCategory::All => "all",
            AutoAnswerCategory::None => "none",
        };
        write!(f, "{}", s)
    }
}

impl std::str::FromStr for AutoAnswerCategory {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().replace('_', "-").as_str() {
            "questions" => Ok(AutoAnswerCategory::Questions),
            "permissions" => Ok(AutoAnswerCategory::Permissions),
            "feedback" => Ok(AutoAnswerCategory::Feedback),
            "product-decisions" => Ok(AutoAnswerCategory::ProductDecisions),
            "safety-prompts" => Ok(AutoAnswerCategory::SafetyPrompts),
            "all" => Ok(AutoAnswerCategory::All),
            "none" => Ok(AutoAnswerCategory::None),
            _ => Err(format!(
                "Unknown auto-answer category: {}. Expected 'questions', 'permissions', 'feedback', 'product-decisions', 'safety-prompts', 'all', or 'none'",
                s
            )),
        }
    }
}

/// Whether a resolved `--auto-answer` set permits Agent Harbor to answer a
/// third-party agent's own **safety prompt** for a destructive command.
///
/// True only when [`AutoAnswerCategory::SafetyPrompts`] is named explicitly.
/// [`AutoAnswerCategory::All`] does **not** grant it, which is the whole point
/// of the category: `--auto-answer all` is the ordinary long-horizon posture,
/// and answering a prompt that exists because a command can wipe a disk is not
/// part of it (`specs/Agent-Safety-Prompts.md` § "Auto-accepting safety
/// prompts": "It is **not** part of `all`: it must be named explicitly").
///
/// Enabling the category is *necessary*, never sufficient: acceptance is also
/// gated on the session being veto-live and sandboxed
/// (`ah_recorder::safety_prompt_gate`).
pub fn safety_prompts_enabled(categories: &[AutoAnswerCategory]) -> bool {
    categories.contains(&AutoAnswerCategory::SafetyPrompts)
}

/// Who answers a blocking clarifying question when its category is
/// auto-answerable (`question_automation.mode`,
/// `specs/Workspace-Templates.md` § "How `zero-human` Mode Adapts the Workspace
/// Lifecycle").
///
/// This is orthogonal to the `--auto-answer` knob: the knob decides **whether**
/// Agent Harbor may answer a category instead of a human
/// ([`AutoAnswerCategory`]); the mode decides **who** answers when it may.
///
/// - [`Manager`](Self::Manager): the default. The Manager Agent answers when the
///   knob allows it, otherwise the question waits in the human Inbox.
/// - [`OracleConsensus`](Self::OracleConsensus): the zero-human mode. The
///   question is answered from existing textual artifacts by the persistent
///   oracles ([`ORACLE_CONSENSUS_ORACLES`]) and never waits in the human Inbox,
///   so [`apply_to`](Self::apply_to) forces `questions` into the answerable set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum QuestionAutomationMode {
    /// The Manager Agent answers when `--auto-answer` allows it.
    #[default]
    Manager,
    /// Persistent oracles answer by multi-vendor consensus; no human Inbox.
    OracleConsensus,
}

/// The persistent oracle agents forked to answer a question under
/// [`QuestionAutomationMode::OracleConsensus`].
pub const ORACLE_CONSENSUS_ORACLES: [&str; 2] = ["@spec-index", "@coordinator"];

impl QuestionAutomationMode {
    /// The configuration spelling (`"manager"` / `"oracle-consensus"`).
    pub fn as_str(&self) -> &'static str {
        match self {
            QuestionAutomationMode::Manager => "manager",
            QuestionAutomationMode::OracleConsensus => "oracle-consensus",
        }
    }

    /// Compile this mode into the effective auto-answer set.
    ///
    /// [`Manager`](Self::Manager) leaves `set` untouched. Under
    /// [`OracleConsensus`](Self::OracleConsensus) a clarifying question must
    /// never block in the human Inbox, so `questions` is added unless the set
    /// already covers it (`all` or `questions`); an explicit `none` is
    /// replaced, because the operator chose this mode by applying a zero-human
    /// template. Every other category the caller named is preserved.
    pub fn apply_to(&self, set: Vec<AutoAnswerCategory>) -> Vec<AutoAnswerCategory> {
        if *self == QuestionAutomationMode::Manager {
            return set;
        }
        if set
            .iter()
            .any(|c| matches!(c, AutoAnswerCategory::All | AutoAnswerCategory::Questions))
        {
            return set;
        }
        let mut out: Vec<AutoAnswerCategory> =
            set.into_iter().filter(|c| *c != AutoAnswerCategory::None).collect();
        out.push(AutoAnswerCategory::Questions);
        out
    }
}

impl std::fmt::Display for QuestionAutomationMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for QuestionAutomationMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().replace('_', "-").as_str() {
            "manager" => Ok(QuestionAutomationMode::Manager),
            "oracle-consensus" => Ok(QuestionAutomationMode::OracleConsensus),
            _ => Err(format!(
                "Unknown question-automation mode: {s}. Expected 'manager' or 'oracle-consensus'"
            )),
        }
    }
}

/// The mechanism used to intercept tool-command `execve`s from a **static**
/// (LD_PRELOAD-immune) agent binary under remote command routing.
///
/// A static-PIE agent (e.g. grok, shipped as a static ELF behind Nix `#!`
/// wrappers) cannot be intercepted via `LD_PRELOAD`, so Agent Harbor wraps its
/// launch in one of two internal launchers to catch and route the agent's
/// tool-command `execve`s to the remote command-exec daemon:
///
/// - [`Supervisor`](Self::Supervisor) — the **default**. A persistent external
///   ptrace execve-supervisor (`ah agent static-supervise`). Robust and
///   linkage-agnostic: it works regardless of how the agent binary is linked,
///   at the cost of a ptrace tracer on the agent's syscall path.
/// - [`Hybrid`](Self::Hybrid) — opt-in, x86_64-linux only
///   (`ah agent static-hybrid`). Injects the hybrid shim, body-patches the
///   agent's `execve` sites in-process, arms a seccomp PC-range backstop, then
///   **detaches** — so there is no persistent tracer and steady-state overhead
///   is near-zero. If arming fails it falls back **loudly** to the supervisor
///   (or ACP), so the default path is never silently replaced.
///
/// Surfaces (standard precedence chain): CLI
/// `--static-syscall-interception-method <supervisor|hybrid>`, env
/// `AH_STATIC_SYSCALL_INTERCEPTION_METHOD`, TOML top-level
/// `static-syscall-interception-method`. Declared as `Option<T>` with **no**
/// clap default; the default ([`DEFAULT_STATIC_SYSCALL_INTERCEPTION_METHOD`])
/// is applied after all config layers merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "clap", derive(ValueEnum))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum StaticSyscallInterceptionMethod {
    /// Persistent external ptrace execve-supervisor (`ah agent
    /// static-supervise`). The default: robust and linkage-agnostic.
    Supervisor,
    /// Inject + body-patch + seccomp backstop + detach (`ah agent
    /// static-hybrid`). Near-zero steady-state overhead; x86_64-linux only;
    /// falls back to the supervisor if arming fails.
    Hybrid,
}

/// The default static-syscall-interception method: the persistent ptrace
/// [`Supervisor`](StaticSyscallInterceptionMethod::Supervisor). Applied after
/// all config layers merge (never a clap default), preserving the shipped
/// behavior — `hybrid` is strictly opt-in.
pub const DEFAULT_STATIC_SYSCALL_INTERCEPTION_METHOD: StaticSyscallInterceptionMethod =
    StaticSyscallInterceptionMethod::Supervisor;

impl std::fmt::Display for StaticSyscallInterceptionMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            StaticSyscallInterceptionMethod::Supervisor => "supervisor",
            StaticSyscallInterceptionMethod::Hybrid => "hybrid",
        };
        write!(f, "{}", s)
    }
}

impl std::str::FromStr for StaticSyscallInterceptionMethod {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "supervisor" => Ok(StaticSyscallInterceptionMethod::Supervisor),
            "hybrid" => Ok(StaticSyscallInterceptionMethod::Hybrid),
            _ => Err(format!(
                "Unknown static-syscall-interception method: {}. Expected 'supervisor' or 'hybrid'",
                s
            )),
        }
    }
}

/// Node.js interpreter selection for the TypeScript loop driver
///
/// When using the `agent-harbor` task executor, a Node.js runtime is required
/// to execute the TypeScript loop driver. This enum controls which interpreter
/// is used:
///
/// - `auto`: Automatically detect the best available interpreter (Electron > node)
/// - `electron`: Use the Electron binary bundled with the GUI application
/// - Custom path: Use a specific Node.js executable at the given path
///
/// The Electron interpreter is preferred when available because it:
/// 1. Is guaranteed to be present in GUI installations
/// 2. Provides consistent behavior across platforms
/// 3. Avoids requiring users to install Node.js separately
///
/// Example usage:
/// - `--nodejs-interpreter auto` (default, auto-detect)
/// - `--nodejs-interpreter electron` (force Electron)
/// - `--nodejs-interpreter /usr/local/bin/node` (custom path)
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum NodejsInterpreter {
    /// Automatically detect the interpreter: the `node` on PATH. The GUI
    /// app's Electron is never chosen automatically, because its RunAsNode
    /// fuse is off (specs/Packaging.md PKG-AREQ11, amended 2026-12-16).
    #[default]
    Auto,
    /// Use the Electron binary bundled with the GUI application.
    /// Sets ELECTRON_RUN_AS_NODE=1 environment variable.
    Electron,
    /// Use a specific Node.js executable at the given path.
    /// The path must be absolute and the executable must exist.
    #[serde(untagged)]
    #[cfg_attr(feature = "utoipa", schema(value_type = String))]
    Path(std::path::PathBuf),
}

impl std::fmt::Display for NodejsInterpreter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NodejsInterpreter::Auto => write!(f, "auto"),
            NodejsInterpreter::Electron => write!(f, "electron"),
            NodejsInterpreter::Path(path) => write!(f, "{}", path.display()),
        }
    }
}

impl std::str::FromStr for NodejsInterpreter {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "auto" => Ok(NodejsInterpreter::Auto),
            "electron" => Ok(NodejsInterpreter::Electron),
            _ => {
                // Treat as a path
                let path = std::path::PathBuf::from(s);
                Ok(NodejsInterpreter::Path(path))
            }
        }
    }
}

impl NodejsInterpreter {
    /// Returns the default interpreter as a string
    pub const fn default_str() -> &'static str {
        DEFAULT_NODEJS_INTERPRETER_STR
    }

    /// Check if this is the auto-detection mode
    pub const fn is_auto(&self) -> bool {
        matches!(self, NodejsInterpreter::Auto)
    }

    /// Check if this uses the Electron interpreter
    pub const fn is_electron(&self) -> bool {
        matches!(self, NodejsInterpreter::Electron)
    }

    /// Check if this is a custom path
    pub fn is_path(&self) -> bool {
        matches!(self, NodejsInterpreter::Path(_))
    }

    /// Get the path if this is a custom path interpreter
    pub fn as_path(&self) -> Option<&std::path::Path> {
        match self {
            NodejsInterpreter::Path(path) => Some(path),
            _ => None,
        }
    }
}

/// Task executor configuration combining executor engine and Node.js interpreter
///
/// This struct combines the executor selection with interpreter settings:
/// - `task_executor`: The execution engine (native vs agent-harbor)
/// - `nodejs_interpreter`: Node.js interpreter for the loop driver
///
/// The `nodejs_interpreter` setting is only relevant when `task_executor` is
/// set to `agent-harbor`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct TaskExecutorConfig {
    /// Task execution engine selection
    #[serde(rename = "task-executor", default)]
    pub task_executor: TaskExecutorEngine,
    /// Node.js interpreter for the loop driver (only relevant for agent-harbor executor)
    #[serde(rename = "nodejs-interpreter", default)]
    pub nodejs_interpreter: NodejsInterpreter,
}

impl TaskExecutorConfig {
    /// Create a new configuration with defaults
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a configuration for native execution
    pub fn native() -> Self {
        Self {
            task_executor: TaskExecutorEngine::Native,
            nodejs_interpreter: NodejsInterpreter::Auto,
        }
    }

    /// Create a configuration for agent-harbor execution with auto interpreter
    pub fn agent_harbor() -> Self {
        Self {
            task_executor: TaskExecutorEngine::AgentHarbor,
            nodejs_interpreter: NodejsInterpreter::Auto,
        }
    }

    /// Create a configuration for agent-harbor execution with Electron interpreter
    pub fn agent_harbor_with_electron() -> Self {
        Self {
            task_executor: TaskExecutorEngine::AgentHarbor,
            nodejs_interpreter: NodejsInterpreter::Electron,
        }
    }

    /// Check if the Node.js interpreter setting is relevant for this configuration
    pub fn nodejs_interpreter_is_relevant(&self) -> bool {
        self.task_executor.uses_loop_driver()
    }

    /// Validate the configuration and return any warnings
    pub fn validate(&self) -> Result<Vec<String>, String> {
        let mut warnings = Vec::new();

        // Warn if nodejs_interpreter is explicitly set but task_executor is native
        if self.task_executor == TaskExecutorEngine::Native
            && self.nodejs_interpreter != NodejsInterpreter::Auto
        {
            warnings.push(format!(
                "The --nodejs-interpreter setting ({}) is ignored when --task-executor is 'native'. \
                 It only applies when using the 'agent-harbor' executor.",
                self.nodejs_interpreter
            ));
        }

        // Validate that custom path exists (if specified)
        if let NodejsInterpreter::Path(path) = &self.nodejs_interpreter {
            if !path.exists() {
                return Err(format!(
                    "The specified Node.js interpreter path does not exist: {}",
                    path.display()
                ));
            }
            if !path.is_file() {
                return Err(format!(
                    "The specified Node.js interpreter path is not a file: {}",
                    path.display()
                ));
            }
        }

        Ok(warnings)
    }
}
