// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task executor abstraction for native and agent-harbor execution modes.
//!
//! This module provides the core executor trait and implementations that enable
//! the CLI/TUI to execute agent tasks using different execution strategies:
//!
//! - **Native execution**: Direct agent execution (current behavior), where the
//!   agent runs with its native TUI and behavior.
//! - **Agent-Harbor execution**: Orchestrated execution via the TypeScript loop
//!   driver, which coordinates planning, implementation, and review phases.
//!
//! # Architecture
//!
//! The executor abstraction follows a strategy pattern, allowing the CLI to
//! select the appropriate execution mode at runtime:
//!
//! ```text
//! ┌──────────────────────────────────────────────────────────────────────┐
//! │                          CLI / TUI                                    │
//! │                              │                                        │
//! │                              ▼                                        │
//! │                      ┌───────────────┐                                │
//! │                      │  TaskExecutor │ (trait)                        │
//! │                      └───────────────┘                                │
//! │                          ▲       ▲                                    │
//! │           ┌──────────────┘       └──────────────┐                     │
//! │           │                                     │                     │
//! │  ┌────────────────┐                   ┌───────────────────┐           │
//! │  │ NativeExecutor │                   │ AgentHarborExecutor│          │
//! │  └────────────────┘                   └───────────────────┘           │
//! │           │                                     │                     │
//! │           ▼                                     ▼                     │
//! │    [Direct agent                         [Loop driver                 │
//! │     execution]                            orchestration]              │
//! └──────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Example Usage
//!
//! ```rust,ignore
//! use ah_core::task_executor::{create_executor, ExecutorConfig};
//! use ah_domain_types::{TaskExecutorEngine, NodejsInterpreter, AgentSoftware};
//!
//! // Create an executor based on configuration
//! let executor = create_executor(
//!     TaskExecutorEngine::Native,
//!     &NodejsInterpreter::Auto,
//! )?;
//!
//! // Configure and execute
//! let config = ExecutorConfig::builder()
//!     .working_dir("/path/to/repo".into())
//!     .task_prompt("Fix the bug in authentication".to_string())
//!     .agent(AgentSoftware::Claude)
//!     .build()?;
//!
//! let result = executor.execute(config).await?;
//! ```
//!
//! # Event Streaming
//!
//! Both executors support event streaming for real-time progress updates.
//! The `AgentHarborExecutor` streams events from the loop driver, while the
//! `NativeExecutor` provides basic lifecycle events.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};

use ah_domain_types::{AgentSoftware, NodejsInterpreter, TaskExecutorEngine};
use ah_rest_api_contract::types::LlmProviderConfig;
use async_trait::async_trait;
use thiserror::Error;
use tokio::process::Command;
use tracing::{debug, info, warn};

use crate::nodejs_interpreter::{
    NodejsCommand, NodejsInterpreterError, find_nodejs_interpreter, find_nodejs_interpreter_async,
};
use crate::server_lifecycle::{ServerLifecycle, ensure_server_running};

// =============================================================================
// Constants
// =============================================================================

/// Path to the TypeScript loop driver CLI script in packaged installations.
///
/// The loop driver is a Node.js package built to `dist/`. The `dist/index.js`
/// file is the library entry point (pure ES exports — no side effects), while
/// `dist/cli.js` is the actual CLI with the `program.parse()` invocation. The
/// task executor spawns the CLI, not the library entry point.
const PACKAGED_LOOP_DRIVER_SCRIPT: &str = "lib/loop-driver/cli.js";
const DEVELOPMENT_LOOP_DRIVER_SCRIPT: &str = "packages/loop-driver/dist/cli.js";
const LOOP_DRIVER_AUTO_STRATEGY: &str = "auto";

struct ExecutorTreeKillGuard {
    pid: Option<u32>,
    armed: bool,
}

impl ExecutorTreeKillGuard {
    fn arm(pid: Option<u32>) -> Self {
        Self { pid, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ExecutorTreeKillGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }

        #[cfg(windows)]
        if let Some(pid) = self.pid {
            let _ = std::process::Command::new("taskkill")
                .args(["/T", "/F", "/PID", &pid.to_string()])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }

        #[cfg(unix)]
        if let Some(pid) = self.pid.and_then(|pid| i32::try_from(pid).ok()) {
            // SAFETY: `kill` is used with a negative process id to target the
            // process group created for this executor child. It does not touch
            // Rust memory.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
}

async fn wait_for_executor_command(
    cmd: &mut Command,
    executable_label: &str,
    interpreter_label: &str,
) -> ExecutorResult<ExitStatus> {
    cmd.kill_on_drop(true);

    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = cmd.spawn().map_err(|e| {
        TaskExecutorError::SpawnError(format!(
            "Failed to spawn {executable_label} with interpreter '{interpreter_label}': {e}"
        ))
    })?;
    let mut guard = ExecutorTreeKillGuard::arm(child.id());
    let status = child.wait().await.map_err(|e| {
        TaskExecutorError::SpawnError(format!(
            "Failed to wait for {executable_label} with interpreter '{interpreter_label}': {e}"
        ))
    })?;
    guard.disarm();
    Ok(status)
}

// =============================================================================
// Error Types
// =============================================================================

/// Errors that can occur during task execution.
#[derive(Debug, Error)]
pub enum TaskExecutorError {
    /// Failed to find or validate the Node.js interpreter.
    #[error("Node.js interpreter error: {0}")]
    NodejsInterpreter(#[from] NodejsInterpreterError),

    /// Failed to spawn the executor process.
    #[error("Failed to spawn executor process: {0}")]
    SpawnError(String),

    /// The executor process failed with an exit code.
    #[error("Executor process failed with exit code {exit_code}: {message}")]
    ExecutionFailed { exit_code: i32, message: String },

    /// Failed to ensure the REST server is running.
    #[error("Failed to ensure REST server is running: {0}")]
    ServerError(String),

    /// Configuration error.
    #[error("Configuration error: {0}")]
    ConfigError(String),

    /// I/O error during execution.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Generic executor error.
    #[error("{0}")]
    Generic(String),
}

/// Result type for task executor operations.
pub type ExecutorResult<T> = std::result::Result<T, TaskExecutorError>;

// =============================================================================
// ExecutorConfig
// =============================================================================

/// Configuration for task execution.
///
/// This struct contains all the parameters needed to execute an agent task,
/// including the working directory, task prompt, agent type, and optional
/// advanced settings.
#[derive(Debug, Clone)]
pub struct ExecutorConfig {
    /// Working directory for the task (repository path).
    pub working_dir: PathBuf,

    /// The task prompt/description for the agent.
    pub task_prompt: String,

    /// The agent software to use for execution.
    pub agent: AgentSoftware,

    /// Model identifier (e.g., "claude-sonnet-4-20250514").
    pub model: Option<String>,

    /// Session ID for tracking and correlation.
    pub session_id: Option<String>,

    /// Task ID for loop-driver sub-session creation and monitoring.
    pub task_id: Option<String>,

    /// Human-facing task title forwarded to the loop driver for child sessions.
    pub task_title: Option<String>,

    /// Whether to run in non-interactive mode.
    pub non_interactive: bool,

    /// Whether the loop driver should record and propagate explicit no-sandbox intent.
    pub no_sandbox: bool,

    /// Optional server port to use (for agent-harbor executor).
    pub server_port: Option<u16>,

    /// Optional custom config file path.
    pub config_file: Option<PathBuf>,

    /// Optional MCP config file path.
    pub mcp_config_path: Option<PathBuf>,

    /// Optional LLM provider configuration (forwarded to the loop driver).
    pub llm_provider: Option<LlmProviderConfig>,

    /// Optional ACP agent command for the loop driver's `--acp-agent-cmd`.
    ///
    /// When set, the loop driver will use this command to spawn ACP agents
    /// instead of the default `ah agent record --passthrough`. Used in E2E
    /// tests to inject the mock-agent.
    pub acp_agent_cmd: Option<String>,

    /// Parent session ID for event fan-out. When set, the loop driver / manager
    /// harness passes this to all sub-session creation requests so child events
    /// are automatically broadcast to the parent session.
    pub parent_session_id: Option<String>,

    /// Manager consent boundary — the `--auto-answer` categories the loop
    /// driver's Manager may answer autonomously instead of escalating to a
    /// human. Sourced from `CreateTaskRequest.manager.auto_answer`. Empty means
    /// unspecified (the loop driver falls back to its legacy permissive
    /// behaviour); a non-empty set is forwarded verbatim as `--auto-answer`.
    pub auto_answer: Vec<ah_domain_types::AutoAnswerCategory>,

    /// When the Manager evaluates a waiting item
    /// (`CreateTaskRequest.manager.auto_answer_timing`; the schedule is
    /// `ah_manager_agent::decision::timing`). Carried so the Manager's
    /// evaluation scheduler can read it; the loop driver has no such
    /// scheduler yet, so it is not forwarded as a flag (agent-harbor
    /// `issues/2026-11-05-manager-has-no-evaluation-scheduler.org`).
    pub auto_answer_timing: ah_domain_types::AutoAnswerTiming,

    /// Additional environment variables to pass to the executor.
    pub env_vars: Vec<(String, String)>,
}

impl ExecutorConfig {
    /// Create a new builder for ExecutorConfig.
    pub fn builder() -> ExecutorConfigBuilder {
        ExecutorConfigBuilder::new()
    }
}

/// Builder for [`ExecutorConfig`].
#[derive(Debug, Default)]
pub struct ExecutorConfigBuilder {
    working_dir: Option<PathBuf>,
    task_prompt: Option<String>,
    agent: Option<AgentSoftware>,
    model: Option<String>,
    session_id: Option<String>,
    task_id: Option<String>,
    task_title: Option<String>,
    non_interactive: bool,
    no_sandbox: bool,
    server_port: Option<u16>,
    config_file: Option<PathBuf>,
    mcp_config_path: Option<PathBuf>,
    llm_provider: Option<LlmProviderConfig>,
    acp_agent_cmd: Option<String>,
    parent_session_id: Option<String>,
    auto_answer: Vec<ah_domain_types::AutoAnswerCategory>,
    auto_answer_timing: ah_domain_types::AutoAnswerTiming,
    env_vars: Vec<(String, String)>,
}

impl ExecutorConfigBuilder {
    /// Create a new builder with default values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the working directory.
    pub fn working_dir(mut self, path: PathBuf) -> Self {
        self.working_dir = Some(path);
        self
    }

    /// Set the task prompt.
    pub fn task_prompt(mut self, prompt: String) -> Self {
        self.task_prompt = Some(prompt);
        self
    }

    /// Set the agent software.
    pub fn agent(mut self, agent: AgentSoftware) -> Self {
        self.agent = Some(agent);
        self
    }

    /// Set the model identifier.
    pub fn model(mut self, model: String) -> Self {
        self.model = Some(model);
        self
    }

    /// Set the session ID.
    pub fn session_id(mut self, session_id: String) -> Self {
        self.session_id = Some(session_id);
        self
    }

    /// Set the task ID.
    pub fn task_id(mut self, task_id: String) -> Self {
        self.task_id = Some(task_id);
        self
    }

    /// Set the human-facing task title.
    pub fn task_title(mut self, task_title: String) -> Self {
        self.task_title = Some(task_title);
        self
    }

    /// Set non-interactive mode.
    pub fn non_interactive(mut self, non_interactive: bool) -> Self {
        self.non_interactive = non_interactive;
        self
    }

    /// Set explicit no-sandbox mode for loop-driver execution.
    pub fn no_sandbox(mut self, no_sandbox: bool) -> Self {
        self.no_sandbox = no_sandbox;
        self
    }

    /// Set the server port for agent-harbor executor.
    pub fn server_port(mut self, port: u16) -> Self {
        self.server_port = Some(port);
        self
    }

    /// Set the config file path.
    pub fn config_file(mut self, path: PathBuf) -> Self {
        self.config_file = Some(path);
        self
    }

    /// Set the MCP config file path.
    pub fn mcp_config_path(mut self, path: PathBuf) -> Self {
        self.mcp_config_path = Some(path);
        self
    }

    /// Set the LLM provider configuration.
    pub fn llm_provider(mut self, llm_provider: LlmProviderConfig) -> Self {
        self.llm_provider = Some(llm_provider);
        self
    }

    /// Set the ACP agent command for `--acp-agent-cmd`.
    pub fn acp_agent_cmd(mut self, cmd: String) -> Self {
        self.acp_agent_cmd = Some(cmd);
        self
    }

    /// Set the parent session ID for event fan-out.
    pub fn parent_session_id(mut self, id: String) -> Self {
        self.parent_session_id = Some(id);
        self
    }

    /// Set the Manager consent boundary (the `--auto-answer` categories the loop
    /// driver may answer autonomously). An empty set leaves the loop driver in
    /// its legacy permissive mode.
    pub fn auto_answer(mut self, categories: Vec<ah_domain_types::AutoAnswerCategory>) -> Self {
        self.auto_answer = categories;
        self
    }

    /// Set when the Manager evaluates a waiting item (`--auto-answer-timing`).
    pub fn auto_answer_timing(mut self, timing: ah_domain_types::AutoAnswerTiming) -> Self {
        self.auto_answer_timing = timing;
        self
    }

    /// Add an environment variable.
    pub fn env_var(mut self, key: String, value: String) -> Self {
        self.env_vars.push((key, value));
        self
    }

    /// Add multiple environment variables.
    pub fn env_vars(mut self, vars: Vec<(String, String)>) -> Self {
        self.env_vars.extend(vars);
        self
    }

    /// Build the ExecutorConfig.
    ///
    /// # Errors
    ///
    /// Returns an error if required fields are missing.
    pub fn build(self) -> ExecutorResult<ExecutorConfig> {
        let working_dir = self
            .working_dir
            .ok_or_else(|| TaskExecutorError::ConfigError("working_dir is required".into()))?;
        let task_prompt = self
            .task_prompt
            .ok_or_else(|| TaskExecutorError::ConfigError("task_prompt is required".into()))?;
        let agent = self
            .agent
            .ok_or_else(|| TaskExecutorError::ConfigError("agent is required".into()))?;

        Ok(ExecutorConfig {
            working_dir,
            task_prompt,
            agent,
            model: self.model,
            session_id: self.session_id,
            task_id: self.task_id,
            task_title: self.task_title,
            non_interactive: self.non_interactive,
            no_sandbox: self.no_sandbox,
            server_port: self.server_port,
            config_file: self.config_file,
            mcp_config_path: self.mcp_config_path,
            llm_provider: self.llm_provider,
            acp_agent_cmd: self.acp_agent_cmd,
            parent_session_id: self.parent_session_id,
            auto_answer: self.auto_answer,
            auto_answer_timing: self.auto_answer_timing,
            env_vars: self.env_vars,
        })
    }
}

// =============================================================================
// ExecutorOutput
// =============================================================================

/// Output from task execution.
///
/// Contains the result of a task execution, including exit status and
/// optional event data for streaming consumers.
#[derive(Debug, Clone)]
pub struct ExecutorOutput {
    /// The exit code from the executor process.
    pub exit_code: i32,

    /// Optional session ID assigned during execution.
    pub session_id: Option<String>,

    /// Optional final status message.
    pub status_message: Option<String>,
}

impl ExecutorOutput {
    /// Create a new successful output.
    pub fn success() -> Self {
        Self {
            exit_code: 0,
            session_id: None,
            status_message: None,
        }
    }

    /// Create a new output with an exit code.
    pub fn with_exit_code(exit_code: i32) -> Self {
        Self {
            exit_code,
            session_id: None,
            status_message: None,
        }
    }

    /// Set the session ID.
    pub fn with_session_id(mut self, session_id: String) -> Self {
        self.session_id = Some(session_id);
        self
    }

    /// Set the status message.
    pub fn with_status_message(mut self, message: String) -> Self {
        self.status_message = Some(message);
        self
    }

    /// Check if the execution was successful.
    pub fn is_success(&self) -> bool {
        self.exit_code == 0
    }
}

// =============================================================================
// TaskExecutor Trait
// =============================================================================

/// Core trait for task execution strategies.
///
/// Implementors of this trait provide different strategies for executing
/// agent tasks. The two main implementations are:
///
/// - [`NativeExecutor`]: Direct agent execution using the existing behavior.
/// - [`AgentHarborExecutor`]: Orchestrated execution via the TypeScript loop driver.
///
/// The trait is object-safe, allowing for dynamic dispatch when the execution
/// mode is determined at runtime.
#[async_trait]
pub trait TaskExecutor: Send + Sync {
    /// Execute a task with the given configuration.
    ///
    /// This method runs the task to completion and returns the result.
    /// For long-running tasks, consider using event streaming for progress updates.
    ///
    /// # Arguments
    ///
    /// * `config` - The configuration for the task execution.
    ///
    /// # Returns
    ///
    /// An [`ExecutorOutput`] containing the exit code and optional metadata.
    ///
    /// # Errors
    ///
    /// Returns a [`TaskExecutorError`] if execution fails.
    async fn execute(&self, config: ExecutorConfig) -> ExecutorResult<ExecutorOutput>;

    /// Get the type of this executor.
    ///
    /// Returns the [`TaskExecutorEngine`] variant that this executor implements.
    fn executor_type(&self) -> TaskExecutorEngine;

    /// Get a human-readable description of this executor.
    fn description(&self) -> &'static str;
}

// =============================================================================
// NativeExecutor
// =============================================================================

/// Direct agent execution (current behavior).
///
/// The native executor runs the agent directly without orchestration.
/// This is the default execution mode for the CLI and TUI, providing
/// the familiar interactive agent experience.
///
/// # Behavior
///
/// - Spawns the agent process directly using `ah agent start`
/// - The agent runs with its native TUI and behavior
/// - No planning or review phases are applied
/// - Suitable for interactive sessions and quick tasks
///
/// # Example
///
/// ```rust,ignore
/// use ah_core::task_executor::NativeExecutor;
///
/// let executor = NativeExecutor::new();
/// let result = executor.execute(config).await?;
/// ```
#[derive(Debug, Clone, Default)]
pub struct NativeExecutor;

impl NativeExecutor {
    /// Create a new NativeExecutor.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl TaskExecutor for NativeExecutor {
    async fn execute(&self, config: ExecutorConfig) -> ExecutorResult<ExecutorOutput> {
        info!(
            "NativeExecutor: executing task for agent {:?} in {}",
            config.agent,
            config.working_dir.display()
        );

        // Find the ah executable using the existing helper
        let ah_path = crate::agent_executor::ah_full_path()
            .map_err(|e| TaskExecutorError::SpawnError(e.to_string()))?;

        // Use the direct launcher command (e.g., `ah codex`) for agents that have
        // one, otherwise fall back to `ah agent start --agent <type>`.
        let agent_cli = config.agent.cli_arg();
        let has_launcher = config.agent.has_direct_launcher();

        let mut args = if has_launcher {
            // Launcher commands take prompt as a positional argument
            vec![
                agent_cli.to_string(),
                config.task_prompt.clone(),
                "--cwd".to_string(),
                config.working_dir.to_string_lossy().to_string(),
            ]
        } else {
            vec![
                "agent".to_string(),
                "start".to_string(),
                "--agent".to_string(),
                agent_cli.to_string(),
                "--prompt".to_string(),
                config.task_prompt.clone(),
                "--cwd".to_string(),
                config.working_dir.to_string_lossy().to_string(),
            ]
        };

        // Add model if specified
        if let Some(model) = &config.model {
            args.push("--model".to_string());
            args.push(model.clone());
        }

        // Add non-interactive flag if set
        if config.non_interactive {
            args.push("--non-interactive".to_string());
        }

        // Disable the sandbox when requested. Launcher agents were previously
        // hardcoded to `--no-sandbox`; this is now driven by the executor config
        // (the REST server sets it from the task request's `sandbox` field), so a
        // requested sandbox is honored instead of always being disabled.
        if config.no_sandbox {
            args.push("--no-sandbox".to_string());
        }

        // Add config file if specified
        if let Some(config_file) = &config.config_file {
            args.push("--config".to_string());
            args.push(config_file.to_string_lossy().to_string());
        }

        // Add MCP config file if specified
        if let Some(mcp_config_path) = &config.mcp_config_path {
            args.push("--mcp-config".to_string());
            args.push(mcp_config_path.to_string_lossy().to_string());
        }

        debug!("NativeExecutor: spawning {} with args {:?}", ah_path, args);

        // Spawn the agent process
        let mut cmd = Command::new(&ah_path);
        cmd.args(&args);
        cmd.current_dir(&config.working_dir);

        // Add environment variables
        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }

        // Inherit stdio for interactive execution
        cmd.stdin(Stdio::inherit());
        cmd.stdout(Stdio::inherit());
        cmd.stderr(Stdio::inherit());

        let status = cmd.status().await.map_err(|e| {
            TaskExecutorError::SpawnError(format!(
                "Failed to spawn agent process '{}': {}",
                ah_path, e
            ))
        })?;

        let exit_code = status.code().unwrap_or(-1);

        if status.success() {
            info!("NativeExecutor: task completed successfully");
            Ok(ExecutorOutput::success()
                .with_session_id(config.session_id.unwrap_or_default())
                .with_status_message("Task completed successfully".to_string()))
        } else {
            warn!("NativeExecutor: task failed with exit code {}", exit_code);
            Ok(ExecutorOutput::with_exit_code(exit_code)
                .with_status_message(format!("Task failed with exit code {}", exit_code)))
        }
    }

    fn executor_type(&self) -> TaskExecutorEngine {
        TaskExecutorEngine::Native
    }

    fn description(&self) -> &'static str {
        "Direct agent execution (native mode)"
    }
}

// =============================================================================
// AgentHarborExecutor
// =============================================================================

/// Orchestrated execution via the TypeScript loop driver.
///
/// The Agent Harbor executor runs tasks through the long-horizon loop driver,
/// which coordinates planning, implementation, and review phases. This mode
/// is the default for GUI applications and provides structured task execution
/// with checkpoints and recovery support.
///
/// # Behavior
///
/// - Ensures the REST server is running (on-demand launch)
/// - Resolves the Node.js interpreter (Electron or system node)
/// - Spawns the TypeScript loop driver with task configuration
/// - Streams events back to the caller for progress tracking
/// - Handles process cleanup on exit or error
///
/// # Requirements
///
/// - Node.js runtime (Electron or system node)
/// - REST server (started automatically if not running)
/// - Loop driver script at the expected location
///
/// # Example
///
/// ```rust,ignore
/// use ah_core::task_executor::AgentHarborExecutor;
/// use ah_domain_types::NodejsInterpreter;
///
/// let executor = AgentHarborExecutor::new(NodejsInterpreter::Auto, None);
/// let result = executor.execute(config).await?;
/// ```
#[derive(Debug, Clone)]
pub struct AgentHarborExecutor {
    /// The resolved Node.js command for spawning the loop driver.
    nodejs_command: NodejsCommand,

    /// Optional server port override.
    server_port: Option<u16>,
}

impl AgentHarborExecutor {
    /// Create a new AgentHarborExecutor.
    ///
    /// # Arguments
    ///
    /// * `interpreter` - The Node.js interpreter configuration to use.
    /// * `server_port` - Optional port for the REST server.
    ///
    /// # Errors
    ///
    /// Returns an error if the Node.js interpreter cannot be found or validated.
    pub fn new(interpreter: &NodejsInterpreter, server_port: Option<u16>) -> ExecutorResult<Self> {
        Ok(Self::with_nodejs_command(
            find_nodejs_interpreter(interpreter)?,
            server_port,
        ))
    }

    /// [`Self::new`] for async code: the interpreter lookup, which may probe
    /// a runtime for seconds, runs on Tokio's blocking pool
    /// ([`find_nodejs_interpreter_async`]).
    ///
    /// # Errors
    ///
    /// Returns an error if the Node.js interpreter cannot be found or validated.
    pub async fn new_async(
        interpreter: &NodejsInterpreter,
        server_port: Option<u16>,
    ) -> ExecutorResult<Self> {
        Ok(Self::with_nodejs_command(
            find_nodejs_interpreter_async(interpreter).await?,
            server_port,
        ))
    }

    fn with_nodejs_command(nodejs_command: NodejsCommand, server_port: Option<u16>) -> Self {
        debug!(
            "AgentHarborExecutor: using Node.js interpreter at {}{}",
            nodejs_command.path.display(),
            if nodejs_command.is_electron {
                " (Electron)"
            } else {
                ""
            }
        );

        Self {
            nodejs_command,
            server_port,
        }
    }

    /// Get the resolved Node.js command.
    pub fn nodejs_command(&self) -> &NodejsCommand {
        &self.nodejs_command
    }

    /// Get the configured server port.
    pub fn server_port(&self) -> Option<u16> {
        self.server_port
    }

    /// Resolve the path to the loop driver JavaScript entry point.
    ///
    /// Resolution order:
    /// 1. `AH_LOOP_DRIVER_SCRIPT` environment variable (for dev/test overrides).
    /// 2. `packages/loop-driver/dist/cli.js` relative to the current directory
    ///    (monorepo development checkout).
    /// 3. `lib/loop-driver/cli.js` relative to the current directory
    ///    (packaged installation).
    ///
    /// Note: the loop driver's library entry point is `index.js`, but the
    /// CLI with `program.parse()` lives in `cli.js`. The task executor must
    /// spawn the CLI — spawning `index.js` only loads exports and exits 0
    /// without ever orchestrating the multi-role pipeline.
    fn resolve_loop_driver_path(&self) -> ExecutorResult<PathBuf> {
        if let Ok(path) = std::env::var("AH_LOOP_DRIVER_SCRIPT") {
            let path = PathBuf::from(path);
            if path.exists() {
                tracing::debug!(path = %path.display(), "Using loop driver from AH_LOOP_DRIVER_SCRIPT");
                return Ok(path);
            }
            return Err(TaskExecutorError::ConfigError(format!(
                "AH_LOOP_DRIVER_SCRIPT points to missing loop driver CLI: {}",
                path.display()
            )));
        }

        let dev_path = PathBuf::from(DEVELOPMENT_LOOP_DRIVER_SCRIPT);
        if dev_path.exists() {
            tracing::debug!(path = %dev_path.display(), "Using development loop driver");
            return Ok(dev_path);
        }

        let packaged_path = PathBuf::from(PACKAGED_LOOP_DRIVER_SCRIPT);
        if packaged_path.exists() {
            tracing::debug!(path = %packaged_path.display(), "Using packaged loop driver");
            return Ok(packaged_path);
        }

        Err(TaskExecutorError::ConfigError(format!(
            "Loop driver CLI not found. Expected {} in a monorepo checkout or {} in a packaged installation",
            DEVELOPMENT_LOOP_DRIVER_SCRIPT, PACKAGED_LOOP_DRIVER_SCRIPT
        )))
    }

    fn build_loop_driver_args(
        &self,
        config: &ExecutorConfig,
        loop_driver_path: &Path,
        server_port: u16,
    ) -> Vec<OsString> {
        let mut args = vec![
            loop_driver_path.as_os_str().to_owned(),
            OsString::from("run"),
            OsString::from("--workspace"),
            config.working_dir.as_os_str().to_owned(),
            OsString::from("--prompt"),
            OsString::from(&config.task_prompt),
            OsString::from("--dump"),
            {
                // The loop-driver `--dump` argument is fed to a Node.js CLI
                // that treats the value as a plain string prefix; forward
                // slashes work on every platform Node runs on. Joining with
                // `PathBuf::join` here would emit `\` separators on Windows
                // (`C:\workspace\.ah\loop-state`), which is still valid for
                // Node but silently drifts from the documented shape the
                // spec pins down. Build the string with `/` explicitly so
                // the argument shape is stable across platforms.
                let ws = config.working_dir.to_string_lossy();
                let ws = ws.trim_end_matches(['/', '\\']);
                OsString::from(format!("{ws}/.ah/loop-state"))
            },
            OsString::from("--strategy"),
            OsString::from(LOOP_DRIVER_AUTO_STRATEGY),
            OsString::from("--agent"),
            OsString::from(config.agent.cli_arg()),
            OsString::from("--api-url"),
            OsString::from(format!("http://127.0.0.1:{server_port}/api/v1")),
        ];

        if let Some(model) = &config.model {
            args.push(OsString::from("--model"));
            args.push(OsString::from(model));
        }

        if config.no_sandbox {
            args.push(OsString::from("--no-sandbox"));
        }

        if let Some(task_id) = &config.task_id {
            args.push(OsString::from("--task-id"));
            args.push(OsString::from(task_id));
        }

        if let Some(task_title) = &config.task_title {
            args.push(OsString::from("--task-title"));
            args.push(OsString::from(task_title));
        }

        if let Some(ref llm) = config.llm_provider {
            args.push(OsString::from("--llm-base-url"));
            args.push(OsString::from(llm.base_url.as_str()));
            args.push(OsString::from("--llm-api-key"));
            args.push(OsString::from(&llm.api_key));
            args.push(OsString::from("--llm-api-style"));
            args.push(OsString::from(llm.api_style.as_str()));
            if let Some(ref model) = llm.model {
                args.push(OsString::from("--llm-model"));
                args.push(OsString::from(model));
            }
        }

        if let Some(ref acp_cmd) = config.acp_agent_cmd {
            args.push(OsString::from("--acp-agent-cmd"));
            args.push(OsString::from(acp_cmd));
        }

        if let Some(ref parent_id) = config.parent_session_id {
            args.push(OsString::from("--parent-session-id"));
            args.push(OsString::from(parent_id));
        }

        // Manager consent boundary: forward the resolved `--auto-answer` category
        // set so the loop driver's Manager enforces the same boundary the CLI /
        // REST caller requested. Empty = unspecified → legacy permissive mode.
        if !config.auto_answer.is_empty() {
            let joined =
                config.auto_answer.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(",");
            args.push(OsString::from("--auto-answer"));
            args.push(OsString::from(joined));
        }

        args
    }
}

#[async_trait]
impl TaskExecutor for AgentHarborExecutor {
    async fn execute(&self, config: ExecutorConfig) -> ExecutorResult<ExecutorOutput> {
        info!(
            "AgentHarborExecutor: executing task for agent {:?} in {}",
            config.agent,
            config.working_dir.display()
        );

        // Step 1: Ensure the REST server is running
        // When AH_SERVER_PORT is set, use that port directly without launching a subprocess.
        // This supports E2E tests that start an in-process server.
        let server_port = if let Ok(port_str) = std::env::var("AH_SERVER_PORT") {
            let port: u16 = port_str.parse().map_err(|e| {
                TaskExecutorError::ConfigError(format!("Invalid AH_SERVER_PORT: {e}"))
            })?;
            info!(
                port,
                "Using server port from AH_SERVER_PORT (skipping ensure_server_running)"
            );
            port
        } else if let Some(port) = config.server_port.or(self.server_port) {
            let lifecycle = ServerLifecycle::with_port(port);
            ensure_server_running(Some(&lifecycle))
                .await
                .map_err(|e| TaskExecutorError::ServerError(e.to_string()))?
        } else {
            ensure_server_running(None)
                .await
                .map_err(|e| TaskExecutorError::ServerError(e.to_string()))?
        };

        info!(
            "AgentHarborExecutor: REST server running on port {}",
            server_port
        );

        // Step 2: Resolve the loop driver script path
        let loop_driver_path = self.resolve_loop_driver_path()?;

        debug!(
            "AgentHarborExecutor: using loop driver at {}",
            loop_driver_path.display()
        );

        // Step 3: Build the command
        let mut cmd = Command::new(&self.nodejs_command.path);

        for arg in self.build_loop_driver_args(&config, &loop_driver_path, server_port) {
            cmd.arg(arg);
        }

        // Set working directory — OS cwd and `$PWD` together. The loop driver is
        // a Node program that shells out to the project's own build/test
        // commands, and those shells inherit whatever `PWD` we hand them. See
        // `crate::child_working_dir`.
        crate::child_working_dir::set_tokio_child_working_dir(&mut cmd, &config.working_dir);

        scrub_agent_harbor_env(&mut cmd);

        // Add environment variables from the Node.js command (e.g., ELECTRON_RUN_AS_NODE)
        for (key, value) in &self.nodejs_command.env_vars {
            cmd.env(key, value);
        }

        // Add environment variables from the config
        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }

        // Set up stdio for the loop driver
        // In the future, we may want to capture stdout/stderr for event streaming
        cmd.stdin(Stdio::inherit());
        cmd.stdout(Stdio::inherit());
        cmd.stderr(Stdio::inherit());

        debug!(
            "AgentHarborExecutor: spawning {} {}",
            self.nodejs_command.path.display(),
            loop_driver_path.display()
        );

        // Step 4: Spawn and wait for the process. The loop driver can outlive
        // cancelled executor futures unless it has its own process group and a
        // drop guard; IDE scenario tests exercise this through concurrent daemon
        // consumers.
        let status = wait_for_executor_command(
            &mut cmd,
            &format!("loop driver '{}'", loop_driver_path.display()),
            &self.nodejs_command.path.display().to_string(),
        )
        .await?;

        let exit_code = status.code().unwrap_or(-1);

        if status.success() {
            info!("AgentHarborExecutor: task completed successfully");
            Ok(ExecutorOutput::success()
                .with_session_id(config.session_id.unwrap_or_default())
                .with_status_message("Task completed successfully via loop driver".to_string()))
        } else {
            warn!(
                "AgentHarborExecutor: task failed with exit code {}",
                exit_code
            );
            Ok(ExecutorOutput::with_exit_code(exit_code)
                .with_status_message(format!("Loop driver exited with code {}", exit_code)))
        }
    }

    fn executor_type(&self) -> TaskExecutorEngine {
        TaskExecutorEngine::AgentHarbor
    }

    fn description(&self) -> &'static str {
        "Orchestrated execution via Agent Harbor loop driver"
    }
}

// =============================================================================
// ManagerHarnessExecutor
// =============================================================================

/// Path to the manager harness CLI script relative to the installation root.
const MANAGER_HARNESS_SCRIPT: &str = "packages/workspace-manager-harness/dist/cli.js";

/// The manager harness script this host runs: `AH_MANAGER_HARNESS_SCRIPT` when
/// it names an existing file, otherwise the development-checkout default
/// (`packages/workspace-manager-harness/dist/cli.js`, relative to the working
/// directory). The default is not part of any packaged install; a host that
/// runs the harness outside a checkout sets the variable.
pub fn resolve_manager_harness_script() -> PathBuf {
    if let Ok(path) = std::env::var("AH_MANAGER_HARNESS_SCRIPT") {
        let path = PathBuf::from(path);
        if path.exists() {
            tracing::debug!(path = %path.display(), "Using manager harness from AH_MANAGER_HARNESS_SCRIPT");
            return path;
        }
        tracing::warn!(
            path = %path.display(),
            "AH_MANAGER_HARNESS_SCRIPT set but file not found, falling back to default"
        );
    }
    PathBuf::from(MANAGER_HARNESS_SCRIPT)
}

/// One launch of the manager harness: the program, its arguments and the
/// environment the interpreter itself needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerHarnessInvocation {
    /// The Node.js (or Electron-as-Node) interpreter.
    pub program: PathBuf,
    /// The harness script followed by its options.
    pub args: Vec<String>,
    /// Interpreter environment (for example `ELECTRON_RUN_AS_NODE=1`).
    pub env: Vec<(String, String)>,
}

/// The command line that runs the manager harness for one task.
///
/// The ONE spelling of the harness's command line, shared by the in-server
/// `manager-harness` engine ([`ManagerHarnessExecutor`]) and by an executor
/// that runs the harness as its `manager-harness` agent when a hosted
/// deployment places the task there. `api_url` is the REST base the harness
/// calls (`.../api/v1`); `parent_session_id` is the session its sub-sessions
/// fan their events out to.
pub fn manager_harness_invocation(
    nodejs: &NodejsCommand,
    script: &Path,
    task: &str,
    workspace: &Path,
    api_url: &str,
    llm_endpoint: Option<&str>,
    parent_session_id: Option<&str>,
) -> ManagerHarnessInvocation {
    let mut args = vec![
        script.display().to_string(),
        "--task".to_string(),
        task.to_string(),
        "--workspace".to_string(),
        workspace.display().to_string(),
        "--api-url".to_string(),
        api_url.to_string(),
    ];
    if let Some(endpoint) = llm_endpoint {
        args.push("--llm-endpoint".to_string());
        args.push(endpoint.to_string());
    }
    if let Some(parent_id) = parent_session_id {
        args.push("--parent-session-id".to_string());
        args.push(parent_id.to_string());
    }
    ManagerHarnessInvocation {
        program: nodejs.path.clone(),
        args,
        env: nodejs.env_vars.clone(),
    }
}

/// Executor that runs the TypeScript manager harness.
///
/// The manager harness gives an LLM programmatic access to Agent Harbor's
/// REST API via code generation. It creates sessions, subscribes to events,
/// manages milestones, etc. — all driven by LLM-generated JavaScript.
///
/// This is an alternative to `AgentHarborExecutor` (the loop driver).
/// Both coexist — users choose via `taskExecutor.engine`.
#[derive(Debug, Clone)]
pub struct ManagerHarnessExecutor {
    /// The resolved Node.js command for spawning the manager harness.
    nodejs_command: NodejsCommand,

    /// Optional server port override.
    server_port: Option<u16>,
}

impl ManagerHarnessExecutor {
    /// Create a new ManagerHarnessExecutor.
    ///
    /// # Arguments
    ///
    /// * `interpreter` - The Node.js interpreter configuration to use.
    /// * `server_port` - Optional port for the REST server.
    ///
    /// # Errors
    ///
    /// Returns an error if the Node.js interpreter cannot be found or validated.
    pub fn new(interpreter: &NodejsInterpreter, server_port: Option<u16>) -> ExecutorResult<Self> {
        Ok(Self::with_nodejs_command(
            find_nodejs_interpreter(interpreter)?,
            server_port,
        ))
    }

    /// [`Self::new`] for async code: the interpreter lookup, which may probe
    /// a runtime for seconds, runs on Tokio's blocking pool
    /// ([`find_nodejs_interpreter_async`]).
    ///
    /// # Errors
    ///
    /// Returns an error if the Node.js interpreter cannot be found or validated.
    pub async fn new_async(
        interpreter: &NodejsInterpreter,
        server_port: Option<u16>,
    ) -> ExecutorResult<Self> {
        Ok(Self::with_nodejs_command(
            find_nodejs_interpreter_async(interpreter).await?,
            server_port,
        ))
    }

    fn with_nodejs_command(nodejs_command: NodejsCommand, server_port: Option<u16>) -> Self {
        debug!(
            "ManagerHarnessExecutor: using Node.js interpreter at {}{}",
            nodejs_command.path.display(),
            if nodejs_command.is_electron {
                " (Electron)"
            } else {
                ""
            }
        );

        Self {
            nodejs_command,
            server_port,
        }
    }

    /// Get the resolved Node.js command.
    pub fn nodejs_command(&self) -> &NodejsCommand {
        &self.nodejs_command
    }

    /// Get the configured server port.
    pub fn server_port(&self) -> Option<u16> {
        self.server_port
    }

    /// Resolve the path to the manager harness CLI JavaScript entry point
    /// ([`resolve_manager_harness_script`]).
    fn resolve_harness_script_path(&self) -> ExecutorResult<PathBuf> {
        Ok(resolve_manager_harness_script())
    }
}

#[async_trait]
impl TaskExecutor for ManagerHarnessExecutor {
    async fn execute(&self, config: ExecutorConfig) -> ExecutorResult<ExecutorOutput> {
        info!(
            "ManagerHarnessExecutor: executing task for agent {:?} in {}",
            config.agent,
            config.working_dir.display()
        );

        // Step 1: Ensure the REST server is running
        let server_port = if let Ok(port_str) = std::env::var("AH_SERVER_PORT") {
            let port: u16 = port_str.parse().map_err(|e| {
                TaskExecutorError::ConfigError(format!("Invalid AH_SERVER_PORT: {e}"))
            })?;
            info!(
                port,
                "Using server port from AH_SERVER_PORT (skipping ensure_server_running)"
            );
            port
        } else if let Some(port) = config.server_port.or(self.server_port) {
            let lifecycle = ServerLifecycle::with_port(port);
            ensure_server_running(Some(&lifecycle))
                .await
                .map_err(|e| TaskExecutorError::ServerError(e.to_string()))?
        } else {
            ensure_server_running(None)
                .await
                .map_err(|e| TaskExecutorError::ServerError(e.to_string()))?
        };

        info!(
            "ManagerHarnessExecutor: REST server running on port {}",
            server_port
        );

        // Step 2: Resolve the manager harness script path
        let harness_script_path = self.resolve_harness_script_path()?;

        debug!(
            "ManagerHarnessExecutor: using harness script at {}",
            harness_script_path.display()
        );

        // Step 3: Build the command
        let invocation = manager_harness_invocation(
            &self.nodejs_command,
            &harness_script_path,
            &config.task_prompt,
            &config.working_dir,
            // Tell the manager harness where the REST API is.
            &format!("http://127.0.0.1:{}/api/v1", server_port),
            config.llm_provider.as_ref().map(|llm| llm.base_url.as_str()),
            // Parent session ID for event fan-out
            config.parent_session_id.as_deref(),
        );
        let mut cmd = Command::new(&invocation.program);
        cmd.args(&invocation.args);

        // Set working directory — OS cwd and `$PWD` together. The loop driver is
        // a Node program that shells out to the project's own build/test
        // commands, and those shells inherit whatever `PWD` we hand them. See
        // `crate::child_working_dir`.
        crate::child_working_dir::set_tokio_child_working_dir(&mut cmd, &config.working_dir);

        scrub_agent_harbor_env(&mut cmd);

        // Add environment variables from the Node.js command (e.g., ELECTRON_RUN_AS_NODE)
        for (key, value) in &invocation.env {
            cmd.env(key, value);
        }

        // Add environment variables from the config
        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }

        // Set up stdio
        cmd.stdin(Stdio::inherit());
        cmd.stdout(Stdio::inherit());
        cmd.stderr(Stdio::inherit());

        debug!(
            "ManagerHarnessExecutor: spawning {} {}",
            self.nodejs_command.path.display(),
            harness_script_path.display()
        );

        // Step 4: Spawn and wait for the process with the same cancellation
        // cleanup as the loop driver.
        let status = wait_for_executor_command(
            &mut cmd,
            &format!("manager harness '{}'", harness_script_path.display()),
            &self.nodejs_command.path.display().to_string(),
        )
        .await?;

        let exit_code = status.code().unwrap_or(-1);

        if status.success() {
            info!("ManagerHarnessExecutor: task completed successfully");
            Ok(ExecutorOutput::success()
                .with_session_id(config.session_id.unwrap_or_default())
                .with_status_message("Task completed successfully via manager harness".to_string()))
        } else {
            warn!(
                "ManagerHarnessExecutor: task failed with exit code {}",
                exit_code
            );
            Ok(ExecutorOutput::with_exit_code(exit_code)
                .with_status_message(format!("Manager harness exited with code {}", exit_code)))
        }
    }

    fn executor_type(&self) -> TaskExecutorEngine {
        TaskExecutorEngine::ManagerHarness
    }

    fn description(&self) -> &'static str {
        "Orchestrated execution via the manager harness"
    }
}

fn scrub_agent_harbor_env(cmd: &mut Command) {
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("AH_") {
            cmd.env_remove(key);
        }
    }
}

// =============================================================================
// Factory Function
// =============================================================================

/// Create the appropriate executor based on the engine type.
///
/// This is the main entry point for creating executors. It handles the
/// resolution of the Node.js interpreter for the agent-harbor executor.
///
/// # Arguments
///
/// * `engine` - The task executor engine to use.
/// * `nodejs_interpreter` - The Node.js interpreter configuration (only used for agent-harbor).
///
/// # Returns
///
/// A boxed trait object implementing [`TaskExecutor`].
///
/// # Errors
///
/// Returns an error if the agent-harbor executor cannot be created (e.g.,
/// Node.js interpreter not found).
///
/// # Example
///
/// ```rust,ignore
/// use ah_core::task_executor::create_executor;
/// use ah_domain_types::{TaskExecutorEngine, NodejsInterpreter};
///
/// // Create a native executor
/// let native = create_executor(TaskExecutorEngine::Native, &NodejsInterpreter::Auto)?;
///
/// // Create an agent-harbor executor
/// let orchestrated = create_executor(TaskExecutorEngine::AgentHarbor, &NodejsInterpreter::Auto)?;
/// ```
pub fn create_executor(
    engine: TaskExecutorEngine,
    nodejs_interpreter: &NodejsInterpreter,
) -> ExecutorResult<Box<dyn TaskExecutor>> {
    match engine {
        TaskExecutorEngine::Native => {
            debug!("Creating NativeExecutor");
            Ok(Box::new(NativeExecutor::new()))
        }
        TaskExecutorEngine::AgentHarbor => {
            debug!("Creating AgentHarborExecutor");
            let executor = AgentHarborExecutor::new(nodejs_interpreter, None)?;
            Ok(Box::new(executor))
        }
        TaskExecutorEngine::ManagerHarness => {
            debug!("Creating ManagerHarnessExecutor");
            let executor = ManagerHarnessExecutor::new(nodejs_interpreter, None)?;
            Ok(Box::new(executor))
        }
    }
}

/// Create an executor with custom options.
///
/// This is an extended version of [`create_executor`] that allows specifying
/// additional options like server port.
///
/// # Arguments
///
/// * `engine` - The task executor engine to use.
/// * `nodejs_interpreter` - The Node.js interpreter configuration.
/// * `server_port` - Optional custom port for the REST server.
///
/// # Returns
///
/// A boxed trait object implementing [`TaskExecutor`].
pub fn create_executor_with_options(
    engine: TaskExecutorEngine,
    nodejs_interpreter: &NodejsInterpreter,
    server_port: Option<u16>,
) -> ExecutorResult<Box<dyn TaskExecutor>> {
    match engine {
        TaskExecutorEngine::Native => {
            debug!("Creating NativeExecutor (server_port ignored for native)");
            Ok(Box::new(NativeExecutor::new()))
        }
        TaskExecutorEngine::AgentHarbor => {
            debug!(
                "Creating AgentHarborExecutor with server_port {:?}",
                server_port
            );
            let executor = AgentHarborExecutor::new(nodejs_interpreter, server_port)?;
            Ok(Box::new(executor))
        }
        TaskExecutorEngine::ManagerHarness => {
            debug!(
                "Creating ManagerHarnessExecutor with server_port {:?}",
                server_port
            );
            let executor = ManagerHarnessExecutor::new(nodejs_interpreter, server_port)?;
            Ok(Box::new(executor))
        }
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;
    use std::sync::{Mutex, OnceLock};

    fn loop_driver_resolution_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(())).lock().unwrap()
    }

    struct EnvCwdGuard {
        cwd: PathBuf,
        ah_loop_driver_script: Option<OsString>,
    }

    impl EnvCwdGuard {
        fn capture() -> Self {
            Self {
                cwd: std::env::current_dir().expect("current dir"),
                ah_loop_driver_script: std::env::var_os("AH_LOOP_DRIVER_SCRIPT"),
            }
        }
    }

    impl Drop for EnvCwdGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.cwd);
            match &self.ah_loop_driver_script {
                Some(value) => std::env::set_var("AH_LOOP_DRIVER_SCRIPT", value),
                None => std::env::remove_var("AH_LOOP_DRIVER_SCRIPT"),
            }
        }
    }

    /// Test that NativeExecutor returns the correct type.
    #[test]
    #[serial_test::parallel(env)]
    fn test_native_executor_type() {
        let executor = NativeExecutor::new();
        assert_eq!(executor.executor_type(), TaskExecutorEngine::Native);
        assert!(!executor.description().is_empty());
    }

    /// Test that AgentHarborExecutor returns the correct type.
    /// Note: This test may fail if no Node.js interpreter is available.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_harbor_executor_type() {
        // Try to create an executor - this may fail if no interpreter is available
        let result = AgentHarborExecutor::new(&NodejsInterpreter::Auto, None);

        match result {
            Ok(executor) => {
                assert_eq!(executor.executor_type(), TaskExecutorEngine::AgentHarbor);
                assert!(!executor.description().is_empty());
            }
            Err(TaskExecutorError::NodejsInterpreter(_)) => {
                // Node.js interpreter not available, skip test
            }
            Err(e) => {
                panic!("Unexpected error: {:?}", e);
            }
        }
    }

    /// Test creating a native executor via the factory function.
    #[test]
    #[serial_test::parallel(env)]
    fn test_create_executor_native() {
        let result = create_executor(TaskExecutorEngine::Native, &NodejsInterpreter::Auto);
        assert!(result.is_ok());

        let executor = result.unwrap();
        assert_eq!(executor.executor_type(), TaskExecutorEngine::Native);
    }

    /// Test creating an agent-harbor executor via the factory function.
    #[test]
    #[serial_test::parallel(env)]
    fn test_create_executor_agent_harbor() {
        let result = create_executor(TaskExecutorEngine::AgentHarbor, &NodejsInterpreter::Auto);

        match result {
            Ok(executor) => {
                assert_eq!(executor.executor_type(), TaskExecutorEngine::AgentHarbor);
            }
            Err(TaskExecutorError::NodejsInterpreter(_)) => {
                // Node.js interpreter not available, skip test
            }
            Err(e) => {
                panic!("Unexpected error: {:?}", e);
            }
        }
    }

    /// Test that the Agent Harbor executor leaves strategy selection to the loop driver.
    #[test]
    #[serial_test::parallel(env)]
    fn agent_harbor_executor_uses_auto_loop_strategy() {
        let executor = AgentHarborExecutor {
            nodejs_command: NodejsCommand::new(PathBuf::from("node")),
            server_port: None,
        };
        let config = ExecutorConfig::builder()
            .working_dir(PathBuf::from("/repo"))
            .task_prompt("Fix all failing tests until green.".to_string())
            .agent(AgentSoftware::Codex)
            .model("gpt-5.5".to_string())
            .task_id("root-task".to_string())
            .task_title("Root task title".to_string())
            .parent_session_id("startup-session".to_string())
            .no_sandbox(true)
            .build()
            .expect("executor config");

        let args =
            executor.build_loop_driver_args(&config, Path::new("lib/loop-driver/cli.js"), 3001);
        let args: Vec<_> = args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();

        assert_eq!(args[0], "lib/loop-driver/cli.js");
        assert_eq!(args[1], "run");
        assert_eq!(
            args.windows(2)
                .find(|pair| pair[0] == "--strategy")
                .map(|pair| pair[1].as_str()),
            Some("auto")
        );
        assert_eq!(
            args.windows(2).find(|pair| pair[0] == "--dump").map(|pair| pair[1].as_str()),
            Some("/repo/.ah/loop-state")
        );
        assert_eq!(
            args.windows(2).find(|pair| pair[0] == "--agent").map(|pair| pair[1].as_str()),
            Some("codex")
        );
        assert_eq!(
            args.windows(2).find(|pair| pair[0] == "--model").map(|pair| pair[1].as_str()),
            Some("gpt-5.5")
        );
        assert!(
            args.iter().any(|arg| arg == "--no-sandbox"),
            "loop-driver launch should preserve explicit no-sandbox intent"
        );
        assert_eq!(
            args.windows(2).find(|pair| pair[0] == "--task-id").map(|pair| pair[1].as_str()),
            Some("root-task")
        );
        assert_eq!(
            args.windows(2)
                .find(|pair| pair[0] == "--task-title")
                .map(|pair| pair[1].as_str()),
            Some("Root task title")
        );
        assert_eq!(
            args.windows(2).find(|pair| pair[0] == "--api-url").map(|pair| pair[1].as_str()),
            Some("http://127.0.0.1:3001/api/v1")
        );
        assert_eq!(
            args.windows(2)
                .find(|pair| pair[0] == "--parent-session-id")
                .map(|pair| pair[1].as_str()),
            Some("startup-session")
        );
    }

    /// The resolved `--auto-answer` category set is forwarded to the loop driver
    /// so its Manager enforces the requested consent boundary; an empty set omits
    /// the flag entirely (legacy permissive mode).
    #[test]
    #[serial_test::parallel(env)]
    fn agent_harbor_executor_forwards_auto_answer_categories() {
        use ah_domain_types::AutoAnswerCategory;

        let executor = AgentHarborExecutor {
            nodejs_command: NodejsCommand::new(PathBuf::from("node")),
            server_port: None,
        };

        let with_boundary = ExecutorConfig::builder()
            .working_dir(PathBuf::from("/repo"))
            .task_prompt("Do the thing.".to_string())
            .agent(AgentSoftware::Claude)
            .auto_answer(vec![
                AutoAnswerCategory::Questions,
                AutoAnswerCategory::Feedback,
            ])
            .build()
            .expect("executor config");
        let args = executor
            .build_loop_driver_args(&with_boundary, Path::new("lib/loop-driver/cli.js"), 3001)
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            args.windows(2)
                .find(|pair| pair[0] == "--auto-answer")
                .map(|pair| pair[1].as_str()),
            Some("questions,feedback"),
            "resolved auto-answer categories must reach the loop driver"
        );

        // An empty set (unspecified boundary) must not emit the flag at all.
        let no_boundary = ExecutorConfig::builder()
            .working_dir(PathBuf::from("/repo"))
            .task_prompt("Do the thing.".to_string())
            .agent(AgentSoftware::Claude)
            .build()
            .expect("executor config");
        let args = executor
            .build_loop_driver_args(&no_boundary, Path::new("lib/loop-driver/cli.js"), 3001)
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(
            !args.iter().any(|arg| arg == "--auto-answer"),
            "an empty auto-answer set must leave the loop driver in legacy permissive mode"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn resolves_development_loop_driver_cli_from_repo_root() {
        let _lock = loop_driver_resolution_lock();
        let _guard = EnvCwdGuard::capture();
        std::env::remove_var("AH_LOOP_DRIVER_SCRIPT");

        let temp = tempfile::TempDir::new().expect("tempdir");
        let cli_path = temp.path().join(DEVELOPMENT_LOOP_DRIVER_SCRIPT);
        fs::create_dir_all(cli_path.parent().expect("cli parent")).expect("create cli parent");
        fs::write(&cli_path, "#!/usr/bin/env node\n").expect("write cli");
        std::env::set_current_dir(temp.path()).expect("set cwd");

        let executor = AgentHarborExecutor {
            nodejs_command: NodejsCommand::new(PathBuf::from("node")),
            server_port: None,
        };

        assert_eq!(
            executor.resolve_loop_driver_path().expect("resolve loop driver"),
            PathBuf::from(DEVELOPMENT_LOOP_DRIVER_SCRIPT)
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn missing_explicit_loop_driver_override_returns_config_error() {
        let _lock = loop_driver_resolution_lock();
        let _guard = EnvCwdGuard::capture();
        let temp = tempfile::TempDir::new().expect("tempdir");
        let missing = temp.path().join("missing-loop-driver.js");
        std::env::set_var("AH_LOOP_DRIVER_SCRIPT", &missing);

        let executor = AgentHarborExecutor {
            nodejs_command: NodejsCommand::new(PathBuf::from("node")),
            server_port: None,
        };

        let err = executor.resolve_loop_driver_path().expect_err("missing override should fail");
        assert!(
            matches!(err, TaskExecutorError::ConfigError(_)),
            "expected config error, got {err:?}"
        );
        assert!(
            err.to_string().contains(missing.to_string_lossy().as_ref()),
            "error should include missing override path: {err}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn wait_for_executor_command_kills_process_group_when_cancelled() {
        use tokio::time::{Duration, sleep};

        let temp = tempfile::TempDir::new().expect("tempdir");
        let child_pid_file = temp.path().join("grandchild.pid");
        let script = temp.path().join("spawn-grandchild.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\n(sleep 600) &\necho $! > '{}'\nwait\n",
                child_pid_file.display()
            ),
        )
        .expect("write script");

        let mut cmd = Command::new("/bin/sh");
        cmd.arg(&script);
        let handle = tokio::spawn(async move {
            let _ = wait_for_executor_command(&mut cmd, "test executor", "/bin/sh").await;
        });

        // Wait for a pid, not for the file. The script writes it with
        // `echo $! > file`, and the redirection creates the file before `echo`
        // puts anything in it, so `exists()` goes true on an empty file and the
        // parse below then fails with `ParseIntError { kind: Empty }`. The
        // window is invisible on an idle host and wide on a loaded one.
        let mut found = None;
        for _ in 0..1000 {
            if let Ok(text) = fs::read_to_string(&child_pid_file) {
                if let Ok(pid) = text.trim().parse::<i32>() {
                    found = Some(pid);
                    break;
                }
            }
            sleep(Duration::from_millis(10)).await;
        }
        let grandchild_pid: i32 =
            found.expect("the script never wrote a grandchild pid to its file");

        handle.abort();
        let _ = handle.await;

        for _ in 0..100 {
            // SAFETY: `kill(pid, 0)` only probes process existence.
            let exists = unsafe { libc::kill(grandchild_pid, 0) } == 0;
            if !exists {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }

        panic!("cancelled executor left grandchild process {grandchild_pid} running");
    }

    /// Test ExecutorConfigBuilder with required fields.
    #[test]
    #[serial_test::parallel(env)]
    fn test_executor_config_builder() {
        let config = ExecutorConfig::builder()
            .working_dir(PathBuf::from("/tmp/test"))
            .task_prompt("Test prompt".to_string())
            .agent(AgentSoftware::Claude)
            .build();

        assert!(config.is_ok());
        let config = config.unwrap();
        assert_eq!(config.working_dir, PathBuf::from("/tmp/test"));
        assert_eq!(config.task_prompt, "Test prompt");
        assert_eq!(config.agent, AgentSoftware::Claude);
        assert!(!config.non_interactive);
    }

    /// Test ExecutorConfigBuilder fails without required fields.
    #[test]
    #[serial_test::parallel(env)]
    fn test_executor_config_builder_missing_fields() {
        // Missing working_dir
        let result = ExecutorConfig::builder()
            .task_prompt("Test prompt".to_string())
            .agent(AgentSoftware::Claude)
            .build();
        assert!(matches!(result, Err(TaskExecutorError::ConfigError(_))));

        // Missing task_prompt
        let result = ExecutorConfig::builder()
            .working_dir(PathBuf::from("/tmp/test"))
            .agent(AgentSoftware::Claude)
            .build();
        assert!(matches!(result, Err(TaskExecutorError::ConfigError(_))));

        // Missing agent
        let result = ExecutorConfig::builder()
            .working_dir(PathBuf::from("/tmp/test"))
            .task_prompt("Test prompt".to_string())
            .build();
        assert!(matches!(result, Err(TaskExecutorError::ConfigError(_))));
    }

    /// Test ExecutorConfigBuilder with all optional fields.
    #[test]
    #[serial_test::parallel(env)]
    fn test_executor_config_builder_all_fields() {
        let config = ExecutorConfig::builder()
            .working_dir(PathBuf::from("/tmp/test"))
            .task_prompt("Test prompt".to_string())
            .agent(AgentSoftware::Claude)
            .model("claude-sonnet-4-20250514".to_string())
            .session_id("test-session".to_string())
            .task_id("root-task".to_string())
            .task_title("Test task title".to_string())
            .non_interactive(true)
            .server_port(8080)
            .config_file(PathBuf::from("/etc/ah/config.toml"))
            .mcp_config_path(PathBuf::from("/etc/ah/mcp.json"))
            .env_var("FOO".to_string(), "bar".to_string())
            .env_vars(vec![
                ("BAZ".to_string(), "qux".to_string()),
                ("QUUX".to_string(), "corge".to_string()),
            ])
            .build();

        assert!(config.is_ok());
        let config = config.unwrap();

        assert_eq!(config.model, Some("claude-sonnet-4-20250514".to_string()));
        assert_eq!(config.session_id, Some("test-session".to_string()));
        assert_eq!(config.task_id, Some("root-task".to_string()));
        assert_eq!(config.task_title, Some("Test task title".to_string()));
        assert!(config.non_interactive);
        assert_eq!(config.server_port, Some(8080));
        assert_eq!(
            config.config_file,
            Some(PathBuf::from("/etc/ah/config.toml"))
        );
        assert_eq!(
            config.mcp_config_path,
            Some(PathBuf::from("/etc/ah/mcp.json"))
        );
        assert_eq!(config.env_vars.len(), 3);
    }

    /// Test ExecutorOutput helper methods.
    #[test]
    #[serial_test::parallel(env)]
    fn test_executor_output() {
        let success = ExecutorOutput::success();
        assert!(success.is_success());
        assert_eq!(success.exit_code, 0);

        let failure = ExecutorOutput::with_exit_code(1);
        assert!(!failure.is_success());
        assert_eq!(failure.exit_code, 1);

        let with_session = ExecutorOutput::success().with_session_id("test-123".to_string());
        assert_eq!(with_session.session_id, Some("test-123".to_string()));

        let with_message = ExecutorOutput::success().with_status_message("All done!".to_string());
        assert_eq!(with_message.status_message, Some("All done!".to_string()));
    }

    /// Test NativeExecutor can be cloned.
    #[test]
    #[serial_test::parallel(env)]
    fn test_native_executor_clone() {
        let executor = NativeExecutor::new();
        let cloned = executor.clone();
        assert_eq!(executor.executor_type(), cloned.executor_type());
    }

    /// Test AgentHarborExecutor accessors.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_harbor_executor_accessors() {
        let result = AgentHarborExecutor::new(&NodejsInterpreter::Auto, Some(8080));

        match result {
            Ok(executor) => {
                assert_eq!(executor.server_port(), Some(8080));
                assert!(!executor.nodejs_command().path.as_os_str().is_empty());
            }
            Err(TaskExecutorError::NodejsInterpreter(_)) => {
                // Node.js interpreter not available, skip test
            }
            Err(e) => {
                panic!("Unexpected error: {:?}", e);
            }
        }
    }

    /// Test create_executor_with_options.
    #[test]
    #[serial_test::parallel(env)]
    fn test_create_executor_with_options() {
        // Native executor ignores server_port
        let native = create_executor_with_options(
            TaskExecutorEngine::Native,
            &NodejsInterpreter::Auto,
            Some(8080),
        );
        assert!(native.is_ok());

        // Agent-harbor executor uses server_port
        let result = create_executor_with_options(
            TaskExecutorEngine::AgentHarbor,
            &NodejsInterpreter::Auto,
            Some(8080),
        );

        match result {
            Ok(executor) => {
                assert_eq!(executor.executor_type(), TaskExecutorEngine::AgentHarbor);
            }
            Err(TaskExecutorError::NodejsInterpreter(_)) => {
                // Node.js interpreter not available, skip test
            }
            Err(e) => {
                panic!("Unexpected error: {:?}", e);
            }
        }
    }
}
