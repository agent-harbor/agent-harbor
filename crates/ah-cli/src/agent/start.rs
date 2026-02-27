// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent start command implementation

use clap::Args;
use serde_json::json;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tracing::info;
use uuid;

use anyhow::Context;
use reqwest::Client;

// Import snapshot types from parent and traits
use crate::tui::FsSnapshotsType;
use ah_agents::{AgentExecutor, AgentLaunchConfig, mcp_config::load_mcp_config_file};
use ah_core::agent_executor::ah_full_path;
use ah_domain_types::AcpLaunchCommand;
use ah_domain_types::{
    AgentOutputConfig, AgentSoftware, AgentUiStyle, NodejsInterpreter, OutputFormat,
    TaskExecutorConfig, TaskExecutorEngine, WorkspacePrepareOutput,
};
use ah_fs_snapshots::{PreparedWorkspace, WorkingCopyMode};

/// Agent start command arguments
#[derive(Args, Clone)]
pub struct AgentStartArgs {
    /// Agent type to start (includes `acp` to wrap an external ACP-compliant binary)
    #[arg(long, default_value = "mock")]
    pub agent: AgentSoftware,

    /// Output format: text (default), basic-text, json, or stream-json
    ///
    /// - text: Full animated TUI with human-readable text output
    /// - basic-text: Simple stdout appending without cursor movement or animations
    /// - json: Single JSON object at completion
    /// - stream-json: Newline-delimited JSON events streamed in real-time
    #[arg(long, default_value = "text")]
    pub output_format: OutputFormat,

    /// Non-interactive mode: agent executes a single turn and exits.
    ///
    /// When enabled, the agent will not wait for follow-up prompts after
    /// completing its first turn. This is equivalent to `codex exec`,
    /// `claude -p`, `cursor-agent -p`, etc. for third-party agents.
    #[arg(long)]
    pub non_interactive: bool,

    /// Agent UI style: native (default) or ah
    ///
    /// - native: Use the agent's native TUI and output schema
    /// - ah: Use Agent Harbor's unified TUI and schema. Aliases: "agent-harbor"
    ///   When combined with agents that support ACP, this enables the Agent Activity TUI.
    #[arg(long, value_name = "native|ah", default_value = "native")]
    pub agent_ui_style: AgentUiStyle,

    /// Strict output specification mode
    ///
    /// When enabled, the agent will fail immediately if the requested output
    /// configuration is not supported by the agent. Without this flag, the
    /// system will fallback to the closest supported mode.
    #[arg(long)]
    pub strict_output_spec: bool,

    /// Custom LLM API URI for agent backend
    #[arg(long, value_name = "URI")]
    pub llm_api: Option<String>,

    /// API key for custom LLM API
    #[arg(long, value_name = "KEY")]
    pub llm_api_key: Option<String>,

    /// LLM API proxy URL to use for routing requests
    #[arg(long, value_name = "URL")]
    pub llm_api_proxy_url: Option<String>,

    /// Working copy mode
    #[arg(long, value_enum, default_value = "auto")]
    pub working_copy: WorkingCopyMode,

    /// Filesystem snapshot provider to use
    #[arg(long, value_enum, default_value = "auto")]
    pub fs_snapshots: FsSnapshotsType,

    /// Working directory for agent execution
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Command to launch an external ACP-compliant agent (used when --agent acp)
    /// Examples: `mock-agent --scenario path.yaml`, `opencode-local acp`
    #[arg(long = "acp-agent-cmd", value_name = "CMD", env = "AH_ACP_AGENT_CMD")]
    pub acp_agent_cmd: Option<String>,

    /// Restore workspace from filesystem snapshot (enables fast task launch)
    #[arg(long)]
    pub from_snapshot: Option<String>,

    /// Enable sandbox mode
    #[arg(long)]
    pub sandbox: bool,

    /// Sandbox type (when sandbox is enabled)
    #[arg(long, default_value = "local")]
    pub sandbox_type: String,

    /// Allow network access in sandbox
    #[arg(long, value_parser = parse_bool)]
    pub allow_network: Option<bool>,

    /// Allow container access in sandbox
    #[arg(long, value_parser = parse_bool)]
    pub allow_containers: Option<bool>,

    /// Allow KVM access in sandbox
    #[arg(long, value_parser = parse_bool)]
    pub allow_kvm: Option<bool>,

    /// Enable seccomp filtering
    #[arg(long, value_parser = parse_bool)]
    pub seccomp: Option<bool>,

    /// Enable seccomp debugging
    #[arg(long, value_parser = parse_bool)]
    pub seccomp_debug: Option<bool>,

    /// Allow web search capabilities for agents that support it
    #[arg(long)]
    pub allow_web_search: bool,

    /// Model to use for the agent (can be overridden by agent-specific flags)
    #[arg(long)]
    pub model: Option<String>,

    /// Model to use specifically for Codex agent (overrides --model)
    #[arg(long)]
    pub codex_model: Option<String>,

    /// Model to use specifically for Copilot agent (overrides --model)
    #[arg(long)]
    pub copilot_model: Option<String>,

    /// Model to use specifically for Claude agent (overrides --model)
    #[arg(long)]
    pub claude_model: Option<String>,

    /// Model to use specifically for Gemini agent (overrides --model)
    #[arg(long)]
    pub gemini_model: Option<String>,

    /// Additional writable paths to bind mount
    #[arg(long)]
    pub mount_rw: Vec<PathBuf>,

    /// Paths to promote to copy-on-write overlays
    #[arg(long)]
    pub overlay: Vec<PathBuf>,

    /// Custom prompt text to pass to the agent (overrides task/session prompt)
    #[arg(long, value_name = "TEXT")]
    pub prompt: Option<String>,

    /// Additional flags to pass to the agent (space-separated)
    #[arg(long, value_name = "FLAGS")]
    pub agent_flags: Option<String>,

    /// Path to MCP configuration file (JSON format compatible with Claude Code)
    /// Servers from this file are merged with --mcp-server flags
    #[arg(long = "mcp-config", value_name = "PATH")]
    pub mcp_config: Option<PathBuf>,

    /// Path to task manager socket for direct event forwarding
    ///
    /// When specified, ACP-compliant agents will forward SessionEvents directly
    /// to the task manager socket, enabling structured event streaming without
    /// relying on PTY output parsing. This can also be set via the
    /// AH_TASK_MANAGER_SOCKET environment variable.
    #[arg(
        long = "task-manager-socket",
        value_name = "PATH",
        env = "AH_TASK_MANAGER_SOCKET"
    )]
    pub task_manager_socket: Option<PathBuf>,

    /// Session ID for task manager socket forwarding
    ///
    /// Used when `ah agent start` is launched by `ah agent record` to correlate events.
    /// This session ID will be sent to the task manager socket for event identification.
    /// This can also be set via the AH_SESSION_ID environment variable.
    #[arg(long = "session-id", value_name = "ID", env = "AH_SESSION_ID")]
    pub session_id: Option<String>,

    /// Task execution engine selection
    ///
    /// Controls how agent tasks are executed:
    /// - native: Direct agent execution (default). The agent runs with its native
    ///   behavior, executing commands and editing files directly.
    /// - agent-harbor: Orchestrated execution via Agent Harbor's long-horizon loop
    ///   driver. Uses a Start-Up Agent for planning and coordinates implementation
    ///   and review cycles.
    ///
    /// The agent-harbor executor is designed for complex, multi-step tasks that
    /// benefit from structured planning and iterative refinement.
    #[arg(
        long = "task-executor",
        value_enum,
        default_value = "native",
        value_name = "ENGINE"
    )]
    pub task_executor: TaskExecutorEngine,

    /// Node.js interpreter for the TypeScript loop driver
    ///
    /// When using the agent-harbor task executor, a Node.js runtime is required
    /// to execute the TypeScript loop driver. This option controls which
    /// interpreter is used:
    /// - auto: Automatically detect the best available interpreter (default).
    ///   Prefers Electron when available, falls back to system node.
    /// - electron: Use the Electron binary bundled with the GUI application.
    ///   Sets ELECTRON_RUN_AS_NODE=1 environment variable.
    /// - <path>: Use a specific Node.js executable at the given path.
    ///
    /// This option is only relevant when --task-executor is set to agent-harbor.
    /// When using native execution, this option is ignored.
    #[arg(
        long = "nodejs-interpreter",
        default_value = "auto",
        value_name = "INTERPRETER"
    )]
    pub nodejs_interpreter: String,
}

/// AH-internal env vars that must not leak to agent-spawned child processes.
///
/// The values have already been captured in CLI arg fields (`task_manager_socket`,
/// `session_id`). Leaving them in the environment causes interference when agents
/// run test suites or other tools that spawn `ah` binaries — those children read the
/// env fallback, connect to the REAL dashboard's task manager socket, and their eventual
/// exit/watchdog triggers corrupt the real agent's recorder socket connection.
///
/// See: DS-159 — agent crash caused by env var leakage to `just test-rust`.
/// See: DS-162 — agent SIGHUP caused by AH_TMUX_SOCKET leaking to test children.
const INTERNAL_ENV_VARS: &[&str] = &[
    "AH_TASK_MANAGER_SOCKET",
    "AH_SESSION_ID",
    // AH_TMUX_SOCKET is set by the dashboard launcher to direct tmux operations to
    // the correct named socket. If leaked to agent children (e.g. `just test-rust`),
    // test code calling `best_effort_kill_all_ah_tmux_sessions()` or
    // `take_exit_request()` would kill live agent panes on the production socket.
    "AH_TMUX_SOCKET",
];

/// Scrub AH-internal env vars so they don't leak to agent-spawned child processes.
///
/// Called early in [`AgentStartCommand::run`] after argument validation to prevent
/// grandchild processes from connecting to the dashboard's task manager socket.
#[allow(unused_unsafe)] // remove_var is unsafe in Rust 2024
fn scrub_internal_env_vars() {
    for var in INTERNAL_ENV_VARS {
        std::env::remove_var(var);
    }
}

/// Parse boolean values from command line (true/false, yes/no, 1/0, y/n)
fn parse_bool(s: &str) -> Result<bool, String> {
    match s.to_lowercase().as_str() {
        "true" | "yes" | "1" | "y" => Ok(true),
        "false" | "no" | "0" | "n" => Ok(false),
        _ => Err(format!(
            "Invalid boolean value: {}. Use true/false, yes/no, 1/0, or y/n",
            s
        )),
    }
}

impl AgentStartArgs {
    /// Resolve a usable Python interpreter name.
    /// Prefer `python`, fall back to `python3`. Honor `PYTHON` if set.
    #[allow(dead_code)] // Reserved for future use
    fn resolve_python_interpreter() -> anyhow::Result<String> {
        if let Ok(py) = std::env::var("PYTHON") {
            if !py.trim().is_empty() {
                return Ok(py);
            }
        }

        for candidate in ["python", "python3"] {
            let ok = Command::new(candidate)
                .arg("--version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if let Ok(status) = ok {
                if status.success() {
                    return Ok(candidate.to_string());
                }
            }
        }

        Err(anyhow::anyhow!(
            "No Python interpreter found. Install Python or set $PYTHON"
        ))
    }

    /// Prepare an isolated workspace using the configured snapshot provider
    ///
    /// If the cwd is already in an isolated workspace (detected by path patterns like
    /// ~/.cache/ah/git-worktrees/), this function skips preparation and returns None.
    async fn prepare_isolated_workspace(&self) -> anyhow::Result<Option<PreparedWorkspace>> {
        let repo_path = if let Some(ref cwd) = self.cwd {
            cwd.clone()
        } else {
            std::env::current_dir().context("Failed to get current directory")?
        };

        // Check if we're already in an isolated workspace by looking for common patterns
        let repo_path_str = repo_path.to_string_lossy();
        let is_already_isolated = repo_path_str.contains("/.cache/ah/git-worktrees/")
            || repo_path_str.contains("/.cache/ah/agentfs/")
            || repo_path_str.contains("/.cache/ah/zfs/")
            || repo_path_str.contains("/.cache/ah/btrfs/")
            || repo_path_str.contains("/ah-zfs-clones/")
            || repo_path_str.contains("/ah-btrfs-clones/")
            || repo_path_str.contains("/ah-git-worktrees/");

        if is_already_isolated {
            tracing::info!(
                "Already in isolated workspace at {}, skipping workspace preparation",
                repo_path.display()
            );
            return Ok(None);
        }

        tracing::debug!(
            "Preparing isolated workspace for {:?} with mode {:?}",
            repo_path,
            self.working_copy
        );

        // Build the workspace prepare command arguments
        let ah_path =
            ah_full_path().map_err(|e| anyhow::anyhow!("Failed to get ah binary path: {}", e))?;
        let mut cmd = Command::new(ah_path);
        cmd.arg("agent").arg("workspace").arg("prepare").arg("--json");

        // Add working copy mode if not auto
        if self.working_copy != WorkingCopyMode::Auto {
            cmd.arg("--working-copy").arg(self.working_copy.as_str());
        }

        // Add filesystem snapshot provider if not auto
        if self.fs_snapshots != FsSnapshotsType::Auto {
            cmd.arg("--fs-snapshots").arg(self.fs_snapshots.as_config_str());
        }

        // Add working directory if specified
        if let Some(ref cwd) = self.cwd {
            cmd.arg("--cwd").arg(cwd);
        }

        tracing::debug!("Executing workspace prepare command: {:?}", cmd);

        // Execute the command and capture output
        let output = cmd.output().context("Failed to execute workspace prepare command")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(anyhow::anyhow!(
                "Workspace prepare command failed: {}",
                stderr.trim()
            ));
        }

        // Parse the JSON output
        let stdout = String::from_utf8(output.stdout)
            .context("Failed to parse workspace prepare command output as UTF-8")?;

        let workspace_output: WorkspacePrepareOutput = serde_json::from_str(&stdout)
            .context("Failed to parse workspace prepare JSON output")?;

        tracing::info!(
            "Successfully prepared workspace at: {} (mode: {}, provider: {})",
            workspace_output.exec_path.display(),
            workspace_output.working_copy,
            workspace_output.provider
        );

        // Convert the output back to PreparedWorkspace struct
        // Note: working_copy field uses kebab-case strings to match WorkingCopyMode::as_str()
        let working_copy = match workspace_output.working_copy.as_str() {
            "auto" => WorkingCopyMode::Auto,
            "cow-overlay" => WorkingCopyMode::CowOverlay,
            "worktree" => WorkingCopyMode::Worktree,
            "in-place" => WorkingCopyMode::InPlace,
            _ => {
                tracing::warn!(
                    "Unknown working copy mode '{}', defaulting to Auto",
                    workspace_output.working_copy
                );
                WorkingCopyMode::Auto
            }
        };

        let provider = match workspace_output.provider.as_str() {
            "auto" => ah_fs_snapshots::SnapshotProviderKind::Auto,
            "git" => ah_fs_snapshots::SnapshotProviderKind::Git,
            "zfs" => ah_fs_snapshots::SnapshotProviderKind::Zfs,
            "btrfs" => ah_fs_snapshots::SnapshotProviderKind::Btrfs,
            "agentfs" => ah_fs_snapshots::SnapshotProviderKind::AgentFs,
            "disable" => ah_fs_snapshots::SnapshotProviderKind::Disable,
            _ => {
                tracing::warn!(
                    "Unknown provider '{}', defaulting to Auto",
                    workspace_output.provider
                );
                ah_fs_snapshots::SnapshotProviderKind::Auto
            }
        };

        let workspace = PreparedWorkspace {
            exec_path: workspace_output.exec_path,
            working_copy,
            provider,
            cleanup_token: workspace_output.cleanup_token.unwrap_or_default(),
        };

        Ok(Some(workspace))
    }

    /// Run the agent start command
    pub async fn run(self) -> anyhow::Result<()> {
        // Use agent software type directly
        let agent_software = self.agent;

        tracing::info!(
            agent = ?agent_software,
            task_manager_socket = ?self.task_manager_socket,
            "AgentStartArgs::run() called"
        );

        // Validate command-line arguments
        self.validate_args()?;

        scrub_internal_env_vars();

        // Get the agent executor from the abstraction layer
        let agent: Box<dyn AgentExecutor> = match agent_software {
            AgentSoftware::Claude => Box::new(ah_agents::claude()),
            AgentSoftware::Codex => Box::new(ah_agents::codex()),
            AgentSoftware::Copilot => Box::new(ah_agents::copilot_cli()),
            AgentSoftware::CursorCli => Box::new(ah_agents::cursor_cli()),
            AgentSoftware::Gemini => Box::new(ah_agents::gemini()),
            AgentSoftware::Acp => Box::new(ah_agents::acp()),
            // Cloud agents should use ACP protocol via TypeScript adapters
            AgentSoftware::CloudCodex
            | AgentSoftware::CloudCopilot
            | AgentSoftware::CloudCursor
            | AgentSoftware::CloudJules => {
                anyhow::bail!(
                    "Cloud agent {} should be launched via ACP protocol with TypeScript adapters. \
                     Use 'ah task --agent {}' instead of 'ah agent start'.",
                    agent_software.display_name(),
                    agent_software.cli_arg()
                );
            }
            AgentSoftware::Opencode => Box::new(ah_agents::opencode()),
            // For agents not yet implemented in ah-agents, fall back to old logic
            AgentSoftware::Qwen | AgentSoftware::Goose => {
                return self.run_legacy_agent(agent_software).await;
            }
        };

        // Check if we need to run an ACP agent with task manager socket forwarding.
        // When a task manager socket is provided, we cannot use exec() because we need
        // to forward ACP events to the socket. Instead, we spawn an AcpAgentSession.
        let is_acp_with_socket =
            agent_software == AgentSoftware::Acp && self.task_manager_socket.is_some();

        // Prepare isolated workspace if not in-place mode
        let prepared_workspace = if self.working_copy != WorkingCopyMode::InPlace {
            self.prepare_isolated_workspace().await?
        } else {
            None
        };

        // Handle LLM API proxy configuration
        let mut config = if let Some(proxy_url) = &self.llm_api_proxy_url {
            let session_api_key =
                self.prepare_proxy_session(proxy_url, agent.as_ref(), agent_software).await?;
            let mut config = self.build_agent_config(agent_software)?;
            config = config.api_server(proxy_url.clone());
            config = config.api_key(session_api_key);
            config
        } else {
            self.build_agent_config(agent_software)?
        };

        // If ACP with socket forwarding, use the special path
        if is_acp_with_socket {
            tracing::info!("Using ACP socket forwarding path");
            let result = self.run_acp_with_socket_forwarding(config).await;
            if let Err(ref e) = result {
                tracing::error!("ACP socket forwarding failed: {:?}", e);
            }
            return result;
        }

        tracing::info!("Using standard exec path (no socket forwarding)");

        // Override working directory if we prepared an isolated workspace
        if let Some(ref workspace) = prepared_workspace {
            tracing::info!(
                "Using isolated workspace at: {} (mode: {:?}, provider: {:?})",
                workspace.exec_path.display(),
                workspace.working_copy,
                workspace.provider
            );
            config = config.working_dir(workspace.exec_path.clone());
        }

        if self.should_use_codex_json_snapshot_path(agent_software) {
            tracing::info!("Using Codex JSON path with internal snapshot triggering");
            return self.run_codex_json_with_internal_snapshots(agent.as_ref(), config).await;
        }

        // Execute the agent (replace current process)
        if self.sandbox {
            #[cfg(target_os = "macos")]
            {
                use ah_macos_launcher::{MmapExecPolicy, launch_in_sandbox};

                // Prepare command to get env vars and args
                let cmd = agent.prepare_launch(config.clone()).await?;

                // Apply environment variables to current process so they propagate
                for (key, val) in cmd.as_std().get_envs() {
                    if let Some(val_str) = val {
                        std::env::set_var(key, val_str);
                    } else {
                        std::env::remove_var(key);
                    }
                }

                // Extract program and args
                let program = cmd.as_std().get_program().to_string_lossy().to_string();
                let args: Vec<String> =
                    cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();

                // Construct full command vector (program + args)
                let mut full_cmd = vec![program];
                full_cmd.extend(args);
                let unix_socket_allow: Vec<std::path::PathBuf> = Vec::new();

                let launcher_config = crate::sandbox::configure_macos_launcher(
                    full_cmd,
                    self.allow_network.unwrap_or(false),
                    Some(&config.working_dir),
                    None,
                    &self.mount_rw,
                    MmapExecPolicy::Allow,
                    &[],
                    &[],
                    &unix_socket_allow,
                );

                // Launch in sandbox
                launch_in_sandbox(launcher_config).context("Failed to launch agent in sandbox")?;

                // This should never return on success
                unreachable!("launch_in_sandbox should replace the current process")
            }

            #[cfg(target_os = "linux")]
            {
                // Linux sandbox implementation for real agents
                use sandbox_core::ProcessConfig;

                // Validate sandbox type
                if self.sandbox_type != "local" {
                    return Err(anyhow::anyhow!(
                        "Only 'local' sandbox type is currently supported, got '{}'",
                        self.sandbox_type
                    ));
                }

                // Create sandbox configuration from CLI parameters
                #[allow(deprecated)]
                let mut sandbox = crate::sandbox::create_sandbox_from_args(
                    self.allow_network.unwrap_or(false),
                    self.allow_containers.unwrap_or(false),
                    self.allow_kvm.unwrap_or(false),
                    self.seccomp.unwrap_or(false),
                    self.seccomp_debug.unwrap_or(false),
                    &self.mount_rw,
                    &self.overlay,
                    Some(&config.working_dir),
                )?;

                // Prepare command
                let cmd = agent.prepare_launch(config.clone()).await?;
                let program = cmd.as_std().get_program().to_string_lossy().to_string();
                let args: Vec<String> =
                    cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();
                let mut full_cmd = vec![program];
                full_cmd.extend(args);

                // Extract env vars
                let mut env_vars = Vec::new();
                for (key, val) in cmd.as_std().get_envs() {
                    if let Some(val_str) = val {
                        env_vars.push((
                            key.to_string_lossy().to_string(),
                            val_str.to_string_lossy().to_string(),
                        ));
                    }
                }

                let allow_network = self.allow_network.unwrap_or(false);
                let process_config = ProcessConfig {
                    command: full_cmd,
                    working_dir: Some(config.working_dir.to_string_lossy().to_string()),
                    env: env_vars,
                    tmpfs_size: None,    // Use default tmpfs size for /tmp isolation
                    net_isolation: true, // Network isolation enabled by default
                    allow_internet: allow_network, // Internet access via slirp4netns if requested
                    agentfs_overlay: None, // AgentFS bind-mount not configured for agent start
                    allow_containers: false, // Container workloads not configured for agent start
                };

                sandbox = sandbox.with_process_config(process_config);

                let exec_result = sandbox.exec_process().await;

                if let Err(err) = sandbox.stop() {
                    tracing::warn!(error = %err, "Sandbox stop cleanup encountered an error");
                }

                if let Err(err) = sandbox.cleanup().await {
                    tracing::warn!(error = %err, "Sandbox filesystem cleanup encountered an error");
                }

                exec_result.context("Failed to execute agent in sandbox")?;
                Ok(())
            }

            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                tracing::warn!(
                    "Sandboxing is not supported on this platform. Running without sandbox."
                );
                agent.exec(config).await?;
                unreachable!("exec() should replace the current process")
            }
        } else {
            agent.exec(config).await?;
            unreachable!("exec() should replace the current process")
        }
    }

    /// Determine whether Codex should run through the JSON stream handling path.
    ///
    /// This path is currently enabled only for non-sandboxed, non-interactive
    /// Codex runs that request JSON output, because snapshot triggering relies
    /// on consuming the `--json` event stream directly in-process.
    fn should_use_codex_json_snapshot_path(&self, agent_software: AgentSoftware) -> bool {
        if agent_software != AgentSoftware::Codex || self.sandbox || !self.non_interactive {
            return false;
        }

        matches!(
            self.output_format,
            OutputFormat::Json | OutputFormat::StreamJson
        )
    }

    /// Launch Codex with JSON output and trigger snapshots internally from event stream.
    async fn run_codex_json_with_internal_snapshots(
        &self,
        agent: &dyn AgentExecutor,
        config: AgentLaunchConfig,
    ) -> anyhow::Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let snapshot_cmd =
            config.snapshot_cmd.as_deref().map(ah_agents::snapshot::build_snapshot_command);

        let mut child = agent
            .launch(config.clone())
            .await
            .map_err(|e| anyhow::anyhow!("failed to launch codex process: {e}"))?;

        let stdout = child.stdout.take().context("codex process missing stdout pipe")?;
        let stderr = child.stderr.take().context("codex process missing stderr pipe")?;

        let working_dir = config.working_dir.clone();
        let stdout_snapshot_cmd = snapshot_cmd.clone();

        let stdout_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let mut stdout_writer = tokio::io::stdout();
            let mut seen_snapshot_keys = HashSet::<String>::new();

            while let Some(line) = lines.next_line().await? {
                stdout_writer.write_all(line.as_bytes()).await?;
                stdout_writer.write_all(b"\n").await?;
                stdout_writer.flush().await?;

                let Some(snapshot_cmd) = stdout_snapshot_cmd.as_deref() else {
                    continue;
                };
                let Some(snapshot_key) = codex_json_snapshot_trigger_key(&line) else {
                    continue;
                };

                if !seen_snapshot_keys.insert(snapshot_key.clone()) {
                    continue;
                }

                if let Err(err) = execute_snapshot_command(snapshot_cmd, &working_dir).await {
                    tracing::warn!(
                        snapshot_key = %snapshot_key,
                        error = %err,
                        "Failed to execute internal Codex snapshot command"
                    );
                } else {
                    tracing::debug!(
                        snapshot_key = %snapshot_key,
                        "Executed internal Codex snapshot command"
                    );
                }
            }

            anyhow::Ok(())
        });

        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut stderr_writer = tokio::io::stderr();

            while let Some(line) = lines.next_line().await? {
                stderr_writer.write_all(line.as_bytes()).await?;
                stderr_writer.write_all(b"\n").await?;
                stderr_writer.flush().await?;
            }

            anyhow::Ok(())
        });

        let status = child.wait().await.context("failed waiting for codex process")?;

        stdout_task.await.context("codex stdout forwarding task failed to join")??;
        stderr_task.await.context("codex stderr forwarding task failed to join")??;

        if status.success() {
            return Ok(());
        }

        if let Some(exit_code) = codex_child_exit_code(&status) {
            // Match the behavior of direct exec() path where the child exit code is
            // observable by callers (automation/scripting relies on this contract).
            std::process::exit(exit_code);
        }

        anyhow::bail!("Codex process exited with status {}", status)
    }

    /// Prepare a session with the LLM API proxy
    async fn prepare_proxy_session(
        &self,
        proxy_url: &str,
        agent: &dyn AgentExecutor,
        agent_software: AgentSoftware,
    ) -> anyhow::Result<String> {
        // Generate or use provided API key for session
        let session_api_key = self.llm_api_key.clone().unwrap_or_else(|| {
            // Generate a random API key for the session
            format!("sk-session-{}", uuid::Uuid::new_v4().simple())
        });

        // Get API key from the agent
        let api_key = agent.get_user_api_key().await?.unwrap_or_default();

        if api_key.is_empty() {
            return Err(anyhow::anyhow!(
                "No API credentials found for agent {:?}. Please ensure credentials are available.",
                agent_software
            ));
        }

        // Determine provider configuration based on agent type
        let (provider_name, base_url, model_mappings) = match agent_software {
            AgentSoftware::Codex => (
                "openai",
                "https://api.openai.com/v1",
                vec![
                    serde_json::json!({"source_pattern": "gpt-4", "provider": "openai", "model": "gpt-4o"}),
                    serde_json::json!({"source_pattern": "gpt-3.5", "provider": "openai", "model": "gpt-3.5-turbo"}),
                ],
            ),
            AgentSoftware::Claude => (
                "anthropic",
                "https://api.anthropic.com",
                vec![
                    serde_json::json!({"source_pattern": "claude", "provider": "anthropic", "model": "claude-opus-4-6"}),
                    serde_json::json!({"source_pattern": "haiku", "provider": "anthropic", "model": "claude-haiku-4-5-20251001"}),
                    serde_json::json!({"source_pattern": "opus", "provider": "anthropic", "model": "claude-opus-4-6"}),
                    serde_json::json!({"source_pattern": "sonnet", "provider": "anthropic", "model": "claude-sonnet-4-5-20250929"}),
                ],
            ),
            AgentSoftware::Copilot => (
                "github",
                "https://api.github.com",
                vec![
                    serde_json::json!({"source_pattern": "copilot", "provider": "github", "model": "claude-sonnet-4-5-20250929"}),
                ],
            ),
            AgentSoftware::Gemini => (
                "google",
                "https://generativelanguage.googleapis.com/v1beta",
                vec![
                    serde_json::json!({"source_pattern": "gemini", "provider": "google", "model": "gemini-2.5-pro"}),
                ],
            ),
            // For other agents, use OpenRouter as fallback
            _ => (
                "openrouter",
                "https://openrouter.ai/api/v1",
                vec![
                    serde_json::json!({"source_pattern": "gpt-4", "provider": "openrouter", "model": "openai/gpt-4o"}),
                ],
            ),
        };

        // Prepare session with proxy using new API format
        let client = Client::new();
        let prepare_url = format!("{}/prepare-session", proxy_url.trim_end_matches('/'));

        let request_body = json!({
            "api_key": session_api_key,
            "providers": [
                {
                    "name": provider_name,
                    "base_url": base_url,
                    "headers": {
                        "authorization": format!("Bearer {}", api_key)
                    }
                }
            ],
            "model_mappings": model_mappings,
            "default_provider": provider_name
        });

        let response = client
            .post(&prepare_url)
            .json(&request_body)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("Failed to prepare proxy session: {}", e))?;

        if !response.status().is_success() {
            let error_text = response.text().await.unwrap_or_default();
            return Err(anyhow::anyhow!(
                "Proxy session preparation failed: {}",
                error_text
            ));
        }

        let response_body: serde_json::Value = response
            .json()
            .await
            .map_err(|e| anyhow::anyhow!("Failed to parse proxy response: {}", e))?;

        tracing::info!("Proxy session prepared successfully");
        if let Some(session_id) = response_body.get("session_id").and_then(|v| v.as_str()) {
            tracing::info!(session_id = %session_id, "Proxy session created");
        }

        Ok(session_api_key)
    }

    /// Validate command-line arguments
    fn validate_args(&self) -> anyhow::Result<()> {
        // --non-interactive requires --prompt
        if self.non_interactive && self.prompt.is_none() {
            return Err(anyhow::anyhow!(
                "The --prompt parameter is required when --non-interactive is specified.\n\
                 In non-interactive mode, the agent needs a prompt to execute.\n\
                 Use --prompt \"your task description\" or remove --non-interactive."
            ));
        }

        // Validate task executor configuration
        let task_executor_config = self.build_task_executor_config()?;
        match task_executor_config.validate() {
            Ok(warnings) => {
                for warning in warnings {
                    tracing::warn!("{}", warning);
                }
            }
            Err(e) => {
                return Err(anyhow::anyhow!("Task executor configuration error: {}", e));
            }
        }

        Ok(())
    }

    /// Build TaskExecutorConfig from CLI arguments
    fn build_task_executor_config(&self) -> anyhow::Result<TaskExecutorConfig> {
        let nodejs_interpreter: NodejsInterpreter =
            self.nodejs_interpreter.parse().map_err(|e| anyhow::anyhow!("{}", e))?;

        Ok(TaskExecutorConfig {
            task_executor: self.task_executor,
            nodejs_interpreter,
        })
    }

    /// Get the task executor configuration
    pub fn task_executor_config(&self) -> anyhow::Result<TaskExecutorConfig> {
        self.build_task_executor_config()
    }

    /// Build AgentLaunchConfig from command line arguments
    fn build_agent_config(
        &self,
        agent_software: AgentSoftware,
    ) -> anyhow::Result<AgentLaunchConfig> {
        let mut config = AgentLaunchConfig::new(self.build_home_dir(agent_software)?);

        // Set prompt if provided
        if let Some(prompt) = &self.prompt {
            config = config.prompt(prompt.clone());
        }

        // Set interactive mode based on --non-interactive flag
        config = config.interactive(!self.non_interactive);

        // Set API server if provided (will be overridden if using proxy)
        if let Some(api) = &self.llm_api {
            config = config.api_server(api.clone());
        }

        // Set API key if provided (will be overridden if using proxy)
        if let Some(key) = &self.llm_api_key {
            config = config.api_key(key.clone());
        }

        // Set working directory
        let cwd = self
            .cwd
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")));
        config = config.working_dir(cwd);

        // Add additional environment variables from agent_flags if they look like KEY=VALUE
        if let Some(flags) = &self.agent_flags {
            for flag in flags.split_whitespace() {
                if let Some((key, value)) = flag.split_once('=') {
                    config = config.env(key, value);
                }
            }
        }

        // Enable credential copying by default
        config = config.copy_credentials(true);

        // Set unrestricted mode when running in sandbox
        // TODO: Remove this once sandbox is properly integrated
        //if self.sandbox {
        config = config.unrestricted(true);
        //}

        // Enable web search if requested
        if self.allow_web_search {
            config = config.web_search(true);
        }

        // Propagate command-trace passthrough env (shim) if available so agent
        // launches get rewritten under the recorder automatically. When a session
        // socket is present we also inject the shim into LD_PRELOAD/DYLD so
        // exec/posix_spawn calls are transparently wrapped.
        if let Ok(session_sock) = std::env::var("AH_CMDTRACE_SESSION_SOCKET") {
            config = config
                .env("AH_CMDTRACE_SESSION_SOCKET", &session_sock)
                .env("AH_CMDTRACE_PASSTHROUGH", "1");

            if let Ok(ah_path) = ah_full_path() {
                config = config.env("AH_CMDTRACE_AH_PATH", ah_path);
            }
            if let Ok(parent_sock) = std::env::var("AH_CMDTRACE_PARENT_SOCKET") {
                config = config.env("AH_CMDTRACE_PARENT_SOCKET", parent_sock);
            }

            if let Some(shim_path) = find_command_trace_shim() {
                let preload_var = if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                };
                let merged = prepend_path_var(preload_var, &shim_path);
                config = config.env(preload_var, merged);
            } else {
                tracing::warn!(
                    "AH_CMDTRACE_SESSION_SOCKET set but command-trace shim not found; \
                     passthrough rewrite will be skipped"
                );
            }
        }
        if let Ok(ah_path) = std::env::var("AH_CMDTRACE_AH_PATH") {
            config = config.env("AH_CMDTRACE_AH_PATH", ah_path);
        }

        if let Some(cmd) = &self.acp_agent_cmd {
            let launch = AcpLaunchCommand::from_command_string(cmd)
                .map_err(|e| anyhow::anyhow!("invalid --acp-agent-cmd: {e}"))?;
            config = config.acp_stdio_command(launch);
        }

        // Configure output settings (format, UI style, and non-interactive mode)
        let output_config = AgentOutputConfig {
            output_format: self.output_format,
            agent_ui_style: self.agent_ui_style,
            non_interactive: self.non_interactive,
        };
        config = config.output_config(output_config);

        // Set task manager socket path if provided
        if let Some(socket_path) = &self.task_manager_socket {
            config = config.task_manager_socket(socket_path.clone());
        }

        // Set model based on agent type and precedence rules
        let model = match agent_software {
            AgentSoftware::Codex => {
                // codex-model takes precedence over model
                self.codex_model
                    .clone()
                    .or_else(|| self.model.clone())
                    .unwrap_or_else(|| "gpt-5.1-codex".to_string())
            }
            AgentSoftware::Claude => {
                // claude-model takes precedence over model
                self.claude_model
                    .clone()
                    .or_else(|| self.model.clone())
                    .unwrap_or_else(|| "opus".to_string())
            }
            AgentSoftware::Copilot => {
                // copilot-model takes precedence over model
                self.copilot_model
                    .clone()
                    .or_else(|| self.model.clone())
                    .unwrap_or_else(|| "claude-sonnet-4.5".to_string())
            }

            AgentSoftware::Gemini => {
                // gemini-model takes precedence over model
                self.gemini_model
                    .clone()
                    .or_else(|| self.model.clone())
                    .unwrap_or_else(|| "gemini-2.5-pro".to_string())
            }
            AgentSoftware::Acp => self.model.clone().unwrap_or_default(),
            // For other agents, use the general model flag or None
            _ => self.model.clone().unwrap_or_default(),
        };

        if !model.is_empty() {
            config = config.model(model);
        }

        // Set snapshot command to use full path to ah agent fs snapshot.
        // Suppress stderr so that provider-unavailable errors (e.g. no AgentFS daemon,
        // no btrfs/zfs backing) don't pollute the agent's terminal output when the hook
        // fires but no snapshot provider is configured.
        if let Ok(ah_path) = ah_full_path() {
            config = config.snapshot_cmd(format!("{} agent fs snapshot 2>/dev/null", ah_path));
        }

        // Configure MCP servers
        let mut mcp_servers = Vec::new();

        if let Some(config_path) = &self.mcp_config {
            // Expand tilde in path (e.g., ~/file.json -> /home/user/file.json)
            let path_str = config_path.to_string_lossy();
            let expanded_path = if let Some(stripped) = path_str.strip_prefix("~/") {
                if let Some(home) = dirs::home_dir() {
                    home.join(stripped)
                } else {
                    return Err(anyhow::anyhow!(
                        "Cannot expand ~ in path '{}': home directory not found",
                        config_path.display()
                    ));
                }
            } else if path_str == "~" {
                if let Some(home) = dirs::home_dir() {
                    home
                } else {
                    return Err(anyhow::anyhow!("Cannot expand ~: home directory not found"));
                }
            } else {
                config_path.clone()
            };

            match load_mcp_config_file(&expanded_path) {
                Ok(servers) => mcp_servers = servers,
                Err(e) => {
                    return Err(anyhow::anyhow!("Failed to load MCP config file: {}", e));
                }
            }
        }

        for server in &mcp_servers {
            if let Err(e) = server.validate() {
                return Err(anyhow::anyhow!("Invalid MCP server configuration: {}", e));
            }
        }

        if !mcp_servers.is_empty() {
            config = config.mcp_servers(mcp_servers);
        }

        Ok(config)
    }

    /// Build the home directory path for the agent
    fn build_home_dir(&self, agent_software: AgentSoftware) -> anyhow::Result<PathBuf> {
        let base_dir = std::env::var("AH_HOME").map(PathBuf::from).unwrap_or_else(|_| {
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp")).join(".agent-harbor")
        });

        let agent_name = match agent_software {
            AgentSoftware::Claude => "claude",
            AgentSoftware::Codex => "codex",
            AgentSoftware::CursorCli => "cursor-cli",
            AgentSoftware::Copilot => "copilot",
            AgentSoftware::Gemini => "gemini",
            AgentSoftware::Acp => "acp",
            AgentSoftware::Opencode => "opencode",
            _ => "unknown",
        };

        Ok(base_dir.join("agents").join(agent_name))
    }

    /// Run an ACP agent with task manager socket forwarding.
    ///
    /// This is used when `--task-manager-socket` is provided. Instead of exec'ing
    /// the agent directly, we spawn an AcpAgentSession and forward events to the socket.
    async fn run_acp_with_socket_forwarding(
        &self,
        config: AgentLaunchConfig,
    ) -> anyhow::Result<()> {
        use ah_agents::AcpSessionConfig;
        use ah_core::task_manager::SessionEvent;
        use ah_core::task_manager_ipc::connect as ipc_connect;
        use ah_core::task_manager_wire::TaskManagerMessage;
        use ah_domain_types::{AgentActivitySink, AgentActivitySource};

        let socket_path = self.task_manager_socket.as_ref().unwrap();
        // Use the passed session ID, or generate a new one if not provided
        let session_id = self
            .session_id
            .clone()
            .unwrap_or_else(|| format!("acp-session-{}", uuid::Uuid::new_v4()));

        info!(
            session_id = %session_id,
            socket_path = %socket_path.display(),
            "Starting ACP agent with task manager socket forwarding"
        );

        // Connect to the task manager socket
        let mut socket = ipc_connect(socket_path)
            .await
            .context("Failed to connect to task manager socket")?;

        // Send session ID (length-prefixed) as expected by LocalTaskManager
        use tokio::io::AsyncWriteExt;
        let session_id_bytes = session_id.as_bytes();
        let session_id_len = (session_id_bytes.len() as u32).to_le_bytes();
        socket
            .write_all(&session_id_len)
            .await
            .context("Failed to write session ID length")?;
        socket.write_all(session_id_bytes).await.context("Failed to write session ID")?;

        let (_reader, writer) = tokio::io::split(socket);

        // Get the ACP agent command from config
        let acp_command = config
            .acp_stdio_command
            .ok_or_else(|| anyhow::anyhow!("No ACP agent command configured"))?;

        // Create ACP session configuration
        let session_config = AcpSessionConfig {
            agent_command: acp_command,
            workspace_dir: Some(config.working_dir.clone()),
            session_socket_dir: PathBuf::from("/tmp/ah-sessions"),
            sandbox_config: None,
            initial_prompt: config.prompt.clone(),
            protocol_version: 1,
            pty_cols: 120,
            pty_rows: 40,
            session_socket_grace_period_ms: 5000,
            backlog_size: 0,
            event_cache_size: 0,
            task_manager_socket: self.task_manager_socket.clone(),
            agent_env_vars: Vec::new(),
        };

        // Create and start ACP session
        info!("Creating AcpAgentSession with config: {:?}", session_config);
        let mut session = ah_agents::AcpAgentSession::new(session_id.clone(), session_config)
            .context("Failed to create ACP session")?;
        info!("AcpAgentSession created successfully");

        // Create channel for events
        let (event_tx, mut event_rx) =
            tokio::sync::mpsc::unbounded_channel::<(String, SessionEvent)>();

        // Spawn background task to write to socket
        let mut writer = writer;
        tokio::spawn(async move {
            while let Some((sid, event)) = event_rx.recv().await {
                if let Some(session_event) = task_event_to_session_event(&sid, &event) {
                    let msg = TaskManagerMessage::SessionEvent(session_event);
                    if let Err(e) = msg.write_to(&mut writer).await {
                        tracing::error!("Failed to forward event to task manager socket: {}", e);
                        break;
                    }
                }
            }
        });

        // Create simple sink that sends to channel
        struct ChannelSink {
            tx: tokio::sync::mpsc::UnboundedSender<(String, SessionEvent)>,
        }

        impl AgentActivitySink<SessionEvent> for ChannelSink {
            fn on_event(&mut self, session_id: &str, event: &SessionEvent) -> bool {
                self.tx.send((session_id.to_string(), event.clone())).is_ok()
            }

            fn on_session_ended(&mut self, _session_id: &str, _exit_code: Option<i32>) {
                // Channel will be dropped when sink is dropped
            }
        }

        // Attach the forwarding sink
        let sink = Box::new(ChannelSink { tx: event_tx });
        session.attach_sink(sink);

        // Start the session
        info!("Starting ACP session...");
        session.start().await.context("Failed to start ACP session")?;
        info!("ACP session started, waiting for completion...");

        // Wait for the session to complete
        session.run_until_ended().await.context("ACP session failed")?;
        info!("ACP session completed");

        info!(session_id = %session_id, "ACP session completed");

        Ok(())
    }

    /// Run legacy agent implementations (not yet migrated to ah-agents).
    ///
    /// This function is intentionally kept and may not have any current call sites.
    /// It serves as a placeholder for legacy agents that have not yet been
    /// migrated to the unified `ah-agents` framework. For the migration status
    /// and implementation plan of these agents, see `AGENTS.md`.
    ///
    /// The `#[allow(dead_code)]` attribute is used here to avoid compiler
    /// warnings while the migration is in progress. Once all legacy agents are
    /// either fully migrated or definitively dropped, this function should be
    /// revisited and either implemented or removed.
    #[allow(dead_code)]
    async fn run_legacy_agent(&self, agent_software: AgentSoftware) -> anyhow::Result<()> {
        match agent_software {
            AgentSoftware::Qwen => anyhow::bail!("Qwen agent is not yet implemented"),
            AgentSoftware::Goose => anyhow::bail!("Goose agent is not yet implemented"),
            _ => Ok(()),
        }
    }
}

/// Return a stable dedupe key when a Codex JSON event should trigger snapshotting.
///
/// Codex `--json` emits `{"id": "...", "msg": {"type": "...", ...}}` lines.
/// We trigger snapshots for tool completion events that can mutate workspace state.
fn codex_json_snapshot_trigger_key(line: &str) -> Option<String> {
    let json: serde_json::Value = serde_json::from_str(line).ok()?;
    let msg = json.get("msg")?;
    let event_type = msg.get("type")?.as_str()?;

    if !matches!(
        event_type,
        "exec_command_end" | "patch_apply_end" | "mcp_tool_call_end"
    ) {
        return None;
    }

    let call_id = msg
        .get("call_id")
        .and_then(|v| v.as_str())
        .or_else(|| json.get("id").and_then(|v| v.as_str()))
        .unwrap_or("missing-call-id");

    Some(format!("{event_type}:{call_id}"))
}

/// Convert a child process status to a shell-style numeric exit code.
fn codex_child_exit_code(status: &std::process::ExitStatus) -> Option<i32> {
    if let Some(code) = status.code() {
        return Some(code);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            // Shell convention for signal termination.
            return signal.checked_add(128);
        }
    }

    None
}

/// Execute snapshot command for a detected Codex tool-completion event.
async fn execute_snapshot_command(snapshot_cmd: &str, working_dir: &Path) -> anyhow::Result<()> {
    let output = tokio::process::Command::new("sh")
        .arg("-lc")
        .arg(snapshot_cmd)
        .current_dir(working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| format!("failed to run snapshot command: {snapshot_cmd}"))?;

    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    anyhow::bail!(
        "snapshot command failed with status {}: {}",
        output.status,
        stderr
    )
}

/// Convert SessionEvent to SessionEvent for task manager socket forwarding.
///
/// This function is based on the implementation in ah-tui/src/acp_client.rs
/// and performs the same conversions. Returns None for events that don't have
/// a corresponding SessionEvent representation.
fn task_event_to_session_event(
    _session_id: &str,
    event: &ah_core::task_manager::SessionEvent,
) -> Option<ah_rest_api_contract::types::SessionEvent> {
    use ah_core::task_manager::SessionEvent as CoreSessionEvent;
    use ah_rest_api_contract::types::{SessionEvent as ApiSessionEvent, SessionLogLevel};

    match event {
        CoreSessionEvent::Thought {
            thought,
            reasoning,
            ts,
        } => Some(ApiSessionEvent::thought(
            thought.clone(),
            reasoning.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::Status { status, ts } => Some(ApiSessionEvent::status(
            map_task_state_to_session_status(status),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::Log {
            level,
            message,
            tool_execution_id,
            ts,
        } => Some(ApiSessionEvent::log(
            map_log_level_to_session_level(level),
            message.clone(),
            tool_execution_id.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::ToolUse {
            tool_name,
            tool_args,
            tool_execution_id,
            status,
            ts,
        } => Some(ApiSessionEvent::tool_use(
            tool_name.clone(),
            tool_args.to_string(),
            tool_execution_id.clone(),
            map_tool_status_to_session_status(status),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::ToolResult {
            tool_name,
            tool_output,
            tool_execution_id,
            status,
            ts,
        } => Some(ApiSessionEvent::tool_result(
            tool_name.clone(),
            tool_output.clone(),
            tool_execution_id.clone(),
            map_tool_status_to_session_status(status),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::FileEdit {
            file_path,
            lines_added,
            lines_removed,
            description,
            ts,
        } => Some(ApiSessionEvent::file_edit(
            file_path.clone(),
            *lines_added,
            *lines_removed,
            description.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::FileRead { file_path, ts } => Some(ApiSessionEvent::file_read(
            file_path.clone(),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::UserInput { .. } => None,
        CoreSessionEvent::SandboxCommandStarted {
            execution_id,
            command,
            ts,
            ..
        } => Some(ApiSessionEvent::log(
            SessionLogLevel::Info,
            format!("[sandbox] Starting {}: {}", execution_id, command),
            Some(execution_id.clone()),
            ts.timestamp_millis() as u64,
        )),
        CoreSessionEvent::SandboxCommandCompleted {
            execution_id,
            exit_code,
            ts,
            ..
        } => Some(ApiSessionEvent::log(
            SessionLogLevel::Info,
            format!(
                "[sandbox] Completed {}: exit code {:?}",
                execution_id, exit_code
            ),
            Some(execution_id.clone()),
            ts.timestamp_millis() as u64,
        )),
        // RawAcpMessage status re-classification is intentionally disabled. The ACP bridge
        // already emits authoritative `SessionEvent::Status` events via prompt response
        // matching and translation. Re-parsing raw JSON here with recursive scanning could
        // find false `stopReason` values buried in content blocks and produce incorrect
        // status transitions (e.g. marking a session as Failed when a content block merely
        // contains the word "failed" as data).
        CoreSessionEvent::RawAcpMessage { .. } => None,
        // Fine-grained command trace events are not forwarded to REST API
        CoreSessionEvent::CommandStart { .. }
        | CoreSessionEvent::CommandChunk { .. }
        | CoreSessionEvent::CommandEnd { .. }
        | CoreSessionEvent::FileWrite { .. } => None,
        // AgentMessage events from PTY stream processing are not forwarded to REST API
        CoreSessionEvent::AgentMessage { .. } => None,
        // Plan and context usage events - convert to REST API format
        CoreSessionEvent::Plan {
            entries,
            is_update,
            ts,
        } => {
            let api_entries: Vec<ah_rest_api_contract::types::SessionPlanEntry> = entries
                .iter()
                .map(|e| {
                    let status_str = match e.status {
                        ah_core::task_manager::PlanEntryStatus::Pending => "pending",
                        ah_core::task_manager::PlanEntryStatus::InProgress => "in_progress",
                        ah_core::task_manager::PlanEntryStatus::Completed => "completed",
                    };
                    let priority_str = match e.priority {
                        Some(1) => "high",
                        Some(2) => "medium",
                        Some(3) => "low",
                        _ => "medium",
                    };
                    ah_rest_api_contract::types::SessionPlanEntry {
                        content: e.content.as_bytes().to_vec(),
                        priority: priority_str.as_bytes().to_vec(),
                        status: status_str.as_bytes().to_vec(),
                    }
                })
                .collect();
            Some(ApiSessionEvent::plan(
                api_entries,
                *is_update,
                ts.timestamp_millis() as u64,
            ))
        }
        CoreSessionEvent::TurnComplete {
            stop_reason,
            input_tokens,
            output_tokens,
            ts,
        } => Some(ApiSessionEvent::turn_complete(
            stop_reason,
            *input_tokens,
            *output_tokens,
            ts.timestamp_millis() as u64,
        )),
    }
}

/// Classify a RawAcpMessage as a terminal session status.
///
/// **Deprecated**: This function is intentionally no longer called from
/// `task_event_to_session_event`. The ACP bridge emits authoritative `Status`
/// events and re-parsing raw JSON with recursive scanning can produce false
/// positives from content blocks. Kept for reference and unit-test coverage of
/// the classification logic itself.
#[allow(dead_code)]
fn raw_acp_terminal_session_status(
    raw_json: &str,
    method: Option<&str>,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    let method_matches = method
        .map(|value| {
            let normalized = value.trim().to_ascii_lowercase();
            normalized.is_empty() || normalized.starts_with("session/update")
        })
        .unwrap_or(true);
    if !method_matches {
        return None;
    }

    let value = serde_json::from_str::<serde_json::Value>(raw_json).ok()?;
    raw_json_terminal_status(&value).or_else(|| raw_json_prompt_answer_status(&value, method))
}

#[allow(dead_code)]
fn raw_json_terminal_status(
    value: &serde_json::Value,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    match value {
        serde_json::Value::Object(map) => {
            let mut saw_completed = false;
            let mut saw_failed = false;
            let mut saw_paused = false;
            for (key, nested) in map {
                if key.eq_ignore_ascii_case("stopReason") || key.eq_ignore_ascii_case("stop_reason")
                {
                    if let Some(raw_reason) = nested.as_str() {
                        match stop_reason_to_terminal_status(raw_reason) {
                            Some(SessionStatus::Cancelled) => {
                                return Some(SessionStatus::Cancelled);
                            }
                            Some(SessionStatus::Failed) => saw_failed = true,
                            Some(SessionStatus::Completed) => saw_completed = true,
                            Some(SessionStatus::Paused) => saw_paused = true,
                            _ => {}
                        }
                    }
                }

                if (key.eq_ignore_ascii_case("sessionUpdate")
                    || key.eq_ignore_ascii_case("session_update"))
                    && nested.as_str().is_some()
                {
                    if let Some(update) = nested.as_str() {
                        match session_update_to_terminal_status(update, Some(map)) {
                            Some(SessionStatus::Cancelled) => {
                                return Some(SessionStatus::Cancelled);
                            }
                            Some(SessionStatus::Failed) => saw_failed = true,
                            Some(SessionStatus::Completed) => saw_completed = true,
                            Some(SessionStatus::Paused) => saw_paused = true,
                            _ => {}
                        }
                    }
                }

                match raw_json_terminal_status(nested) {
                    Some(SessionStatus::Cancelled) => return Some(SessionStatus::Cancelled),
                    Some(SessionStatus::Failed) => saw_failed = true,
                    Some(SessionStatus::Completed) => saw_completed = true,
                    Some(SessionStatus::Paused) => saw_paused = true,
                    _ => {}
                }
            }

            if saw_failed {
                Some(SessionStatus::Failed)
            } else if saw_completed {
                Some(SessionStatus::Completed)
            } else if saw_paused {
                Some(SessionStatus::Paused)
            } else {
                None
            }
        }
        serde_json::Value::Array(items) => {
            let mut saw_completed = false;
            let mut saw_failed = false;
            let mut saw_paused = false;
            for nested in items {
                match raw_json_terminal_status(nested) {
                    Some(SessionStatus::Cancelled) => return Some(SessionStatus::Cancelled),
                    Some(SessionStatus::Failed) => saw_failed = true,
                    Some(SessionStatus::Completed) => saw_completed = true,
                    Some(SessionStatus::Paused) => saw_paused = true,
                    _ => {}
                }
            }
            if saw_failed {
                Some(SessionStatus::Failed)
            } else if saw_completed {
                Some(SessionStatus::Completed)
            } else if saw_paused {
                Some(SessionStatus::Paused)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[allow(dead_code)]
fn raw_json_prompt_answer_status(
    value: &serde_json::Value,
    method: Option<&str>,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    // Prompt answers are JSON-RPC responses (`id` + `result`) with no method.
    if method.is_some_and(|value| !value.trim().is_empty()) {
        return None;
    }

    let map = value.as_object()?;
    if map.get("id").is_none() || map.get("result").is_none() {
        return None;
    }
    if map.get("error").is_some_and(|value| !value.is_null()) {
        return None;
    }
    if map.get("method").is_some_and(|value| !value.is_null()) {
        return None;
    }
    // stopReason-based mapping remains authoritative.
    if raw_json_terminal_status(value).is_some() {
        return None;
    }

    if map.get("result").is_some_and(result_contains_non_tool_answer_content) {
        // Prompt answer without stopReason maps to Paused (idle-repromptable).
        // Completed is reserved for process exit to avoid blocking reprompt transitions.
        Some(SessionStatus::Paused)
    } else {
        None
    }
}

#[allow(dead_code)]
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
        matches!(
            compact_type,
            "tooluse"
                | "toolcall"
                | "functioncall"
                | "functiontoolcall"
                | "computeruse"
                | "computercall"
                | "mcpcall"
        )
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

#[allow(dead_code)]
fn stop_reason_to_terminal_status(
    value: &str,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();

    match compact.as_str() {
        // Non-terminal stop reasons should keep the task running.
        "tooluse" => None,
        // Explicit cancellation should map to cancelled status.
        "cancelled" | "canceled" => Some(SessionStatus::Cancelled),
        // Explicit failures should map to failed status.
        "failed" | "error" | "aborted" => Some(SessionStatus::Failed),
        // Turn-complete stop reasons map to Paused (idle-repromptable).
        // We use Paused (not Completed) because the TUI treats Completed as a
        // sticky final state that blocks subsequent Running transitions on reprompt.
        // Only process exit should emit Completed.
        "endturn" | "maxtokens" | "maxturnrequests" | "refusal" | "completed" | "contextlimit"
        | "stopsequence" => Some(SessionStatus::Paused),
        // Unknown stop reasons default to idle-repromptable.
        _ => Some(SessionStatus::Paused),
    }
}

#[allow(dead_code)]
fn session_update_to_terminal_status(
    value: &str,
    context: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<ah_rest_api_contract::types::SessionStatus> {
    use ah_rest_api_contract::types::SessionStatus;

    let compact = normalize_stop_reason(value)
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>();

    match compact.as_str() {
        // Turn-complete / idle session updates map to Paused (idle-repromptable).
        // We use Paused (not Completed) because the TUI treats Completed as a
        // sticky final state that blocks Running transitions on reprompt.
        "sessioncomplete"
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
        | "readyforreprompt" => Some(SessionStatus::Paused),
        // Access point emits session_ended with success/exitCode metadata.
        "sessionended" => {
            if let Some(map) = context {
                if let Some(success) = map.get("success").and_then(|v| v.as_bool()) {
                    return Some(if success {
                        SessionStatus::Completed
                    } else {
                        SessionStatus::Failed
                    });
                }
                if let Some(exit_code) = map
                    .get("exitCode")
                    .and_then(|v| v.as_i64())
                    .or_else(|| map.get("exit_code").and_then(|v| v.as_i64()))
                {
                    return Some(if exit_code == 0 {
                        SessionStatus::Completed
                    } else {
                        SessionStatus::Failed
                    });
                }
                if let Some(reason) = map.get("reason").and_then(|v| v.as_str()) {
                    let reason_compact = normalize_stop_reason(reason)
                        .chars()
                        .filter(|ch| ch.is_ascii_alphanumeric())
                        .collect::<String>();
                    if matches!(
                        reason_compact.as_str(),
                        "cancelled" | "canceled" | "sessioncancelled" | "sessioncanceled"
                    ) {
                        return Some(SessionStatus::Cancelled);
                    }
                    if matches!(
                        reason_compact.as_str(),
                        "failed"
                            | "error"
                            | "processerror"
                            | "sessionfailed"
                            | "sessionerror"
                            | "aborted"
                    ) {
                        return Some(SessionStatus::Failed);
                    }
                }
            }
            Some(SessionStatus::Completed)
        }
        // Explicit cancellation/failure updates.
        "cancelled" | "canceled" | "sessioncancelled" | "sessioncanceled" => {
            Some(SessionStatus::Cancelled)
        }
        "failed" | "error" | "sessionfailed" | "sessionerror" | "aborted" => {
            Some(SessionStatus::Failed)
        }
        _ => None,
    }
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

/// Map TaskState to SessionStatus
fn map_task_state_to_session_status(
    state: &ah_domain_types::TaskState,
) -> ah_rest_api_contract::types::SessionStatus {
    use ah_domain_types::TaskState;
    use ah_rest_api_contract::types::SessionStatus;

    match state {
        TaskState::Draft => SessionStatus::Queued,
        TaskState::Queued => SessionStatus::Queued,
        TaskState::Provisioning => SessionStatus::Provisioning,
        TaskState::Running => SessionStatus::Running,
        TaskState::Pausing => SessionStatus::Pausing,
        TaskState::Paused => SessionStatus::Paused,
        TaskState::Resuming => SessionStatus::Resuming,
        TaskState::Stopping => SessionStatus::Stopping,
        TaskState::Stopped => SessionStatus::Stopped,
        TaskState::Completed => SessionStatus::Completed,
        TaskState::Failed => SessionStatus::Failed,
        TaskState::Cancelled => SessionStatus::Cancelled,
        TaskState::Merged => SessionStatus::Completed,
    }
}

/// Map LogLevel to SessionLogLevel
fn map_log_level_to_session_level(
    level: &ah_domain_types::LogLevel,
) -> ah_rest_api_contract::types::SessionLogLevel {
    use ah_domain_types::LogLevel;
    use ah_rest_api_contract::types::SessionLogLevel;

    match level {
        LogLevel::Error => SessionLogLevel::Error,
        LogLevel::Warn => SessionLogLevel::Warn,
        LogLevel::Info => SessionLogLevel::Info,
        LogLevel::Debug => SessionLogLevel::Debug,
        LogLevel::Trace => SessionLogLevel::Debug,
    }
}

/// Map ToolStatus to SessionToolStatus
fn map_tool_status_to_session_status(
    status: &ah_domain_types::task::ToolStatus,
) -> ah_rest_api_contract::types::SessionToolStatus {
    use ah_domain_types::task::ToolStatus;
    use ah_rest_api_contract::types::SessionToolStatus;

    match status {
        ToolStatus::Started => SessionToolStatus::Started,
        ToolStatus::Completed => SessionToolStatus::Completed,
        ToolStatus::Failed => SessionToolStatus::Failed,
    }
}

/// Locate the command-trace shim cdylib on the current host.
///
/// Search order:
/// 1. `AH_CMDTRACE_SHIM_PATH` (explicit override)
/// 2. Sibling directories of the current executable (binary distributions)
/// 3. The workspace `target/<profile>/deps` (dev builds)
fn find_command_trace_shim() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("AH_CMDTRACE_SHIM_PATH") {
        let candidate = PathBuf::from(path);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let mut search_dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            search_dirs.push(dir.to_path_buf());
            if let Some(parent) = dir.parent() {
                search_dirs.push(parent.to_path_buf());
                search_dirs.push(parent.join("lib"));
                search_dirs.push(parent.join("deps"));
            }
        }
    }

    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
        search_dirs
            .push(Path::new(manifest_dir).join("..").join("target").join(profile).join("deps"));
    }

    for dir in search_dirs {
        if let Some(found) = scan_for_shim(&dir) {
            return Some(found);
        }
    }

    None
}

/// Merge a shim path into an existing preload variable, avoiding duplicates.
fn prepend_path_var(var: &str, shim_path: &Path) -> String {
    let shim = shim_path.to_string_lossy();
    let existing = std::env::var(var).unwrap_or_default();
    if existing.split(':').any(|entry| entry == shim) {
        return existing;
    }
    if existing.is_empty() {
        shim.into_owned()
    } else {
        format!("{shim}:{existing}")
    }
}

/// Scan a directory for a shim artifact.
fn scan_for_shim(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        let is_shim = name.starts_with("libah_command_trace_shim")
            && (name.ends_with(".so") || name.ends_with(".dylib"));
        if is_shim {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// Tests parse_bool handles yes/no, true/false, 1/0, y/n values.
    #[test]
    fn test_parse_bool() {
        assert!(parse_bool("true").unwrap());
        assert!(!parse_bool("false").unwrap());
        assert!(parse_bool("yes").unwrap());
        assert!(!parse_bool("no").unwrap());
        assert!(parse_bool("1").unwrap());
        assert!(!parse_bool("0").unwrap());
        assert!(parse_bool("y").unwrap());
        assert!(!parse_bool("n").unwrap());

        assert!(parse_bool("invalid").is_err());
    }

    /// Verifies Codex JSON exec command completion events trigger snapshot key extraction.
    #[test]
    fn test_codex_json_snapshot_trigger_key_exec_command_end() {
        let line =
            r#"{"id":"sub-1","msg":{"type":"exec_command_end","call_id":"call-42","exit_code":0}}"#;
        let key = codex_json_snapshot_trigger_key(line);
        assert_eq!(key.as_deref(), Some("exec_command_end:call-42"));
    }

    /// Verifies non-tool JSON lines are ignored by snapshot trigger detection.
    #[test]
    fn test_codex_json_snapshot_trigger_key_ignores_non_tool_events() {
        let task_started =
            r#"{"id":"sub-1","msg":{"type":"task_started","model_context_window":272000}}"#;
        let config_summary = r#"{"sandbox":"danger-full-access","model":"gpt-5-codex"}"#;

        assert_eq!(codex_json_snapshot_trigger_key(task_started), None);
        assert_eq!(codex_json_snapshot_trigger_key(config_summary), None);
    }

    /// Verifies snapshot dedupe key stays stable for duplicate event retransmits.
    #[test]
    fn test_codex_json_snapshot_trigger_key_supports_dedupe() {
        let line1 =
            r#"{"id":"sub-1","msg":{"type":"patch_apply_end","call_id":"patch-7","success":true}}"#;
        let line2 = r#"{"id":"sub-1","msg":{"type":"patch_apply_end","call_id":"patch-7","success":true,"stdout":"ok"}}"#;

        let key1 = codex_json_snapshot_trigger_key(line1).expect("line1 should trigger snapshot");
        let key2 = codex_json_snapshot_trigger_key(line2).expect("line2 should trigger snapshot");

        assert_eq!(key1, key2);

        let mut seen = HashSet::new();
        assert!(seen.insert(key1));
        assert!(!seen.insert(key2));
    }

    /// Verifies Codex JSON snapshot path requires non-interactive mode.
    #[test]
    fn test_should_use_codex_json_snapshot_path_requires_non_interactive() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let interactive =
            Wrapper::parse_from(["cmd", "--agent", "codex", "--output-format", "json"]);
        assert!(!interactive.args.should_use_codex_json_snapshot_path(AgentSoftware::Codex));

        let non_interactive = Wrapper::parse_from([
            "cmd",
            "--agent",
            "codex",
            "--output-format",
            "json",
            "--non-interactive",
            "--prompt",
            "test",
        ]);
        assert!(non_interactive.args.should_use_codex_json_snapshot_path(AgentSoftware::Codex));
    }

    /// Verifies child exit code mapping preserves normal non-zero codes.
    #[cfg(unix)]
    #[test]
    fn test_codex_child_exit_code_preserves_non_zero_exit() {
        use std::os::unix::process::ExitStatusExt;

        let status = std::process::ExitStatus::from_raw(42 << 8);
        assert_eq!(codex_child_exit_code(&status), Some(42));
    }

    /// Verifies signal exits map to shell-style 128+signal convention.
    #[cfg(unix)]
    #[test]
    fn test_codex_child_exit_code_maps_signal() {
        use std::os::unix::process::ExitStatusExt;

        let status = std::process::ExitStatus::from_raw(9);
        assert_eq!(codex_child_exit_code(&status), Some(137));
    }

    /// Verifies --acp-agent-cmd flag parses binary path and arguments.
    #[test]
    fn parse_acp_agent_cmd_flag() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "acp",
            "--acp-agent-cmd",
            "/tmp/acp-agent --flag-a foo",
            "--prompt",
            "hello",
            "--non-interactive",
        ]);

        let config = wrapper.args.build_agent_config(AgentSoftware::Acp).expect("config builds");

        let launch = config.acp_stdio_command.expect("command parsed");
        assert_eq!(launch.binary, PathBuf::from("/tmp/acp-agent"));
        assert_eq!(launch.args, vec!["--flag-a", "foo"]);
    }

    /// Tests prepend_path_var deduplicates existing paths in LD_PRELOAD.
    #[test]
    fn prepend_path_var_dedupes() {
        let path = PathBuf::from("/tmp/libah_command_trace_shim.so");
        std::env::set_var(
            "LD_PRELOAD",
            "/tmp/other.so:/tmp/libah_command_trace_shim.so",
        );
        let merged = prepend_path_var("LD_PRELOAD", &path);
        assert_eq!(merged, "/tmp/other.so:/tmp/libah_command_trace_shim.so");
    }

    /// Verifies find_command_trace_shim prefers AH_CMDTRACE_SHIM_PATH override.
    #[test]
    fn find_shim_prefers_override() {
        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("libah_command_trace_shim.so");
        std::fs::write(&shim, b"shim").unwrap();
        let prev = std::env::var("AH_CMDTRACE_SHIM_PATH").ok();
        std::env::set_var("AH_CMDTRACE_SHIM_PATH", shim.to_string_lossy().to_string());

        let found = super::find_command_trace_shim();
        assert_eq!(found.as_deref(), Some(shim.as_path()));

        if let Some(v) = prev {
            std::env::set_var("AH_CMDTRACE_SHIM_PATH", v);
        } else {
            std::env::remove_var("AH_CMDTRACE_SHIM_PATH");
        }
    }

    /// Tests MCP config path with tilde expands to home directory.
    #[test]
    fn test_mcp_config_tilde_expansion() {
        // Create a temporary MCP config file in home directory
        let home = dirs::home_dir().expect("Home directory should be available in tests");
        let test_file = home.join("test_mcp_config_tilde.json");

        let mcp_config = r#"{
  "mcpServers": {
    "test": {
      "type": "http",
      "url": "http://localhost:8080",
      "timeout": 30000
    }
  }
}"#;
        std::fs::write(&test_file, mcp_config).expect("Failed to write test config");

        // Manually construct AgentStartArgs with minimal fields
        let args = AgentStartArgs {
            agent: AgentSoftware::Claude,
            non_interactive: false,
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            strict_output_spec: false,
            llm_api: None,
            llm_api_key: None,
            llm_api_proxy_url: None,
            working_copy: WorkingCopyMode::Auto,
            fs_snapshots: FsSnapshotsType::Auto,
            cwd: None,
            acp_agent_cmd: None,
            from_snapshot: None,
            sandbox: false,
            sandbox_type: "local".to_string(),
            allow_network: None,
            allow_containers: None,
            allow_kvm: None,
            seccomp: None,
            seccomp_debug: None,
            allow_web_search: false,
            model: None,
            codex_model: None,
            copilot_model: None,
            claude_model: None,
            gemini_model: None,
            mount_rw: vec![],
            overlay: vec![],
            prompt: Some("test".to_string()),
            agent_flags: None,
            mcp_config: Some(PathBuf::from("~/test_mcp_config_tilde.json")),
            task_manager_socket: None,
            session_id: None,
            task_executor: TaskExecutorEngine::Native,
            nodejs_interpreter: "auto".to_string(),
        };

        let result = args.build_agent_config(AgentSoftware::Claude);

        // Clean up
        std::fs::remove_file(&test_file).ok();

        // Verify the config loaded successfully
        assert!(
            result.is_ok(),
            "Should successfully load config with tilde path: {:?}",
            result.err()
        );
        let config = result.unwrap();
        assert_eq!(
            config.mcp_servers.len(),
            1,
            "Should have loaded 1 MCP server"
        );
        assert_eq!(config.mcp_servers[0].name, "test");
    }

    /// Tests MCP config with absolute path loads servers correctly.
    #[test]
    fn test_mcp_config_absolute_path() {
        use std::io::Write;
        use tempfile::NamedTempFile;

        // Create a temporary MCP config file
        let mut temp_file = NamedTempFile::new().expect("Failed to create temp file");
        let mcp_config = r#"{
  "mcpServers": {
    "test": {
      "type": "stdio",
      "command": "node",
      "args": ["server.js"]
    }
  }
}"#;
        temp_file
            .write_all(mcp_config.as_bytes())
            .expect("Failed to write to temp file");
        temp_file.flush().expect("Failed to flush temp file");

        let config_path = temp_file.path().to_path_buf();

        // Manually construct AgentStartArgs with minimal fields
        let args = AgentStartArgs {
            agent: AgentSoftware::Claude,
            non_interactive: false,
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            strict_output_spec: false,
            llm_api: None,
            llm_api_key: None,
            llm_api_proxy_url: None,
            working_copy: WorkingCopyMode::Auto,
            fs_snapshots: FsSnapshotsType::Auto,
            cwd: None,
            acp_agent_cmd: None,
            from_snapshot: None,
            sandbox: false,
            sandbox_type: "local".to_string(),
            allow_network: None,
            allow_containers: None,
            allow_kvm: None,
            seccomp: None,
            seccomp_debug: None,
            allow_web_search: false,
            model: None,
            codex_model: None,
            copilot_model: None,
            claude_model: None,
            gemini_model: None,
            mount_rw: vec![],
            overlay: vec![],
            prompt: Some("test".to_string()),
            agent_flags: None,
            mcp_config: Some(config_path),
            task_manager_socket: None,
            session_id: None,
            task_executor: TaskExecutorEngine::Native,
            nodejs_interpreter: "auto".to_string(),
        };

        let result = args.build_agent_config(AgentSoftware::Claude);

        // Verify the config loaded successfully
        assert!(
            result.is_ok(),
            "Should successfully load config with absolute path: {:?}",
            result.err()
        );
        let config = result.unwrap();
        assert_eq!(
            config.mcp_servers.len(),
            1,
            "Should have loaded 1 MCP server"
        );
        assert_eq!(config.mcp_servers[0].name, "test");
        assert_eq!(config.mcp_servers[0].command, Some("node".to_string()));
    }

    /// RawAcpMessage events are intentionally NOT re-classified into Status events by
    /// `task_event_to_session_event`. The ACP bridge emits authoritative Status events
    /// via prompt response matching and translation. Re-parsing raw JSON here with
    /// recursive scanning could find false `stopReason` values in content blocks.
    #[test]
    fn raw_acp_message_is_not_re_classified_as_status() {
        // end_turn stop reason — previously mapped to Paused, now returns None.
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "update": {
                        "stopReason": "end_turn"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };
        assert!(
            task_event_to_session_event("sess-1", &event).is_none(),
            "RawAcpMessage should not be re-classified (bridge emits authoritative Status)"
        );

        // cancelled stop reason — previously mapped to Cancelled, now returns None.
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "result": {
                    "stopReason": "cancelled"
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };
        assert!(
            task_event_to_session_event("sess-1", &event).is_none(),
            "RawAcpMessage should not be re-classified (bridge emits authoritative Status)"
        );

        // session_complete update — previously mapped to Paused, now returns None.
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "sess-1",
                    "update": {
                        "sessionUpdate": "session_complete"
                    }
                }
            })
            .to_string(),
            method: Some("session/update".to_string()),
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };
        assert!(
            task_event_to_session_event("sess-1", &event).is_none(),
            "RawAcpMessage should not be re-classified (bridge emits authoritative Status)"
        );

        // Prompt answer without stop reason — previously mapped to Paused, now returns None.
        let event = ah_core::task_manager::SessionEvent::RawAcpMessage {
            raw_json: serde_json::json!({
                "jsonrpc": "2.0",
                "id": "req-1",
                "result": {
                    "content": [
                        {
                            "type": "text",
                            "text": "All set. I completed the requested change."
                        }
                    ]
                }
            })
            .to_string(),
            method: None,
            session_id: Some("sess-1".to_string()),
            ts: chrono::Utc::now(),
        };
        assert!(
            task_event_to_session_event("sess-1", &event).is_none(),
            "RawAcpMessage should not be re-classified (bridge emits authoritative Status)"
        );
    }

    /// The deprecated `raw_acp_terminal_session_status` classification function still works
    /// correctly in isolation — these tests verify the helper for reference.
    #[test]
    fn raw_acp_terminal_session_status_helper_still_classifies_correctly() {
        // end_turn → Paused
        assert_eq!(
            raw_acp_terminal_session_status(
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": { "update": { "stopReason": "end_turn" } }
                })
                .to_string(),
                Some("session/update"),
            ),
            Some(ah_rest_api_contract::types::SessionStatus::Paused),
        );

        // cancelled → Cancelled
        assert_eq!(
            raw_acp_terminal_session_status(
                &serde_json::json!({ "result": { "stopReason": "cancelled" } }).to_string(),
                None,
            ),
            Some(ah_rest_api_contract::types::SessionStatus::Cancelled),
        );

        // tool_use → None (non-terminal)
        assert_eq!(
            raw_acp_terminal_session_status(
                &serde_json::json!({
                    "method": "session/update",
                    "params": { "update": { "stopReason": "tool_use" } }
                })
                .to_string(),
                Some("session/update"),
            ),
            None,
        );
    }

    // =========================================================================
    // Task Executor CLI Parsing Tests
    // =========================================================================

    /// Tests --task-executor CLI flag parses native value correctly.
    #[test]
    fn test_task_executor_cli_parsing_native() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--task-executor",
            "native",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.task_executor, TaskExecutorEngine::Native);
    }

    /// Tests --task-executor CLI flag parses agent-harbor value correctly.
    #[test]
    fn test_task_executor_cli_parsing_agent_harbor() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--task-executor",
            "agent-harbor",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.task_executor, TaskExecutorEngine::AgentHarbor);
    }

    /// Tests --task-executor defaults to native when not specified.
    #[test]
    fn test_task_executor_cli_default() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.task_executor, TaskExecutorEngine::Native);
    }

    /// Tests --nodejs-interpreter CLI flag parses auto value correctly.
    #[test]
    fn test_nodejs_interpreter_cli_parsing_auto() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--nodejs-interpreter",
            "auto",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.nodejs_interpreter, "auto");
        let config = wrapper.args.build_task_executor_config().unwrap();
        assert_eq!(config.nodejs_interpreter, NodejsInterpreter::Auto);
    }

    /// Tests --nodejs-interpreter CLI flag parses electron value correctly.
    #[test]
    fn test_nodejs_interpreter_cli_parsing_electron() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--nodejs-interpreter",
            "electron",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.nodejs_interpreter, "electron");
        let config = wrapper.args.build_task_executor_config().unwrap();
        assert_eq!(config.nodejs_interpreter, NodejsInterpreter::Electron);
    }

    /// Tests --nodejs-interpreter CLI flag parses custom path correctly.
    #[test]
    fn test_nodejs_interpreter_cli_parsing_path() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--nodejs-interpreter",
            "/usr/local/bin/node",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.nodejs_interpreter, "/usr/local/bin/node");
        let config = wrapper.args.build_task_executor_config().unwrap();
        assert_eq!(
            config.nodejs_interpreter,
            NodejsInterpreter::Path(PathBuf::from("/usr/local/bin/node"))
        );
    }

    /// Tests --nodejs-interpreter defaults to auto when not specified.
    #[test]
    fn test_nodejs_interpreter_cli_default() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        assert_eq!(wrapper.args.nodejs_interpreter, "auto");
        let config = wrapper.args.build_task_executor_config().unwrap();
        assert_eq!(config.nodejs_interpreter, NodejsInterpreter::Auto);
    }

    // =========================================================================
    // Task Executor Validation Tests
    // =========================================================================

    /// Tests validation warns when nodejs-interpreter is set with native executor.
    #[test]
    fn test_task_executor_validation_warning_nodejs_with_native() {
        let config = TaskExecutorConfig {
            task_executor: TaskExecutorEngine::Native,
            nodejs_interpreter: NodejsInterpreter::Electron,
        };

        let result = config.validate();
        assert!(result.is_ok());
        let warnings = result.unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("ignored when --task-executor is 'native'"));
    }

    /// Tests validation passes with agent-harbor executor and nodejs-interpreter.
    #[test]
    fn test_task_executor_validation_valid_agent_harbor() {
        let config = TaskExecutorConfig {
            task_executor: TaskExecutorEngine::AgentHarbor,
            nodejs_interpreter: NodejsInterpreter::Electron,
        };

        let result = config.validate();
        assert!(result.is_ok());
        let warnings = result.unwrap();
        assert!(warnings.is_empty());
    }

    /// Tests validation passes with native executor and auto interpreter (no warning).
    #[test]
    fn test_task_executor_validation_native_auto() {
        let config = TaskExecutorConfig {
            task_executor: TaskExecutorEngine::Native,
            nodejs_interpreter: NodejsInterpreter::Auto,
        };

        let result = config.validate();
        assert!(result.is_ok());
        let warnings = result.unwrap();
        assert!(warnings.is_empty());
    }

    /// Tests validation fails when custom path does not exist.
    #[test]
    fn test_task_executor_validation_invalid_path() {
        let config = TaskExecutorConfig {
            task_executor: TaskExecutorEngine::AgentHarbor,
            nodejs_interpreter: NodejsInterpreter::Path(PathBuf::from("/nonexistent/path/to/node")),
        };

        let result = config.validate();
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.contains("does not exist"));
    }

    // =========================================================================
    // Task Executor Configuration Building Tests
    // =========================================================================

    /// Tests task_executor_config() builds correct configuration from CLI args.
    #[test]
    fn test_task_executor_config_building() {
        #[derive(Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: AgentStartArgs,
        }

        let wrapper = Wrapper::parse_from([
            "cmd",
            "--agent",
            "claude",
            "--task-executor",
            "agent-harbor",
            "--nodejs-interpreter",
            "electron",
            "--prompt",
            "test",
            "--non-interactive",
        ]);

        let config = wrapper.args.task_executor_config().unwrap();
        assert_eq!(config.task_executor, TaskExecutorEngine::AgentHarbor);
        assert_eq!(config.nodejs_interpreter, NodejsInterpreter::Electron);
        assert!(config.nodejs_interpreter_is_relevant());
    }

    /// Tests TaskExecutorEngine display names are correct.
    #[test]
    fn test_task_executor_engine_display() {
        assert_eq!(TaskExecutorEngine::Native.display_name(), "Native");
        assert_eq!(
            TaskExecutorEngine::AgentHarbor.display_name(),
            "Agent Harbor"
        );
        assert_eq!(TaskExecutorEngine::Native.to_string(), "native");
        assert_eq!(TaskExecutorEngine::AgentHarbor.to_string(), "agent-harbor");
    }

    /// Tests NodejsInterpreter display format is correct.
    #[test]
    fn test_nodejs_interpreter_display() {
        assert_eq!(NodejsInterpreter::Auto.to_string(), "auto");
        assert_eq!(NodejsInterpreter::Electron.to_string(), "electron");
        assert_eq!(
            NodejsInterpreter::Path(PathBuf::from("/usr/bin/node")).to_string(),
            "/usr/bin/node"
        );
    }

    /// Tests TaskExecutorEngine::uses_loop_driver() returns correct values.
    #[test]
    fn test_task_executor_uses_loop_driver() {
        assert!(!TaskExecutorEngine::Native.uses_loop_driver());
        assert!(TaskExecutorEngine::AgentHarbor.uses_loop_driver());
    }

    /// Tests NodejsInterpreter helper methods.
    #[test]
    fn test_nodejs_interpreter_helpers() {
        assert!(NodejsInterpreter::Auto.is_auto());
        assert!(!NodejsInterpreter::Electron.is_auto());

        assert!(NodejsInterpreter::Electron.is_electron());
        assert!(!NodejsInterpreter::Auto.is_electron());

        let path_interp = NodejsInterpreter::Path(PathBuf::from("/usr/bin/node"));
        assert!(path_interp.is_path());
        assert!(!NodejsInterpreter::Auto.is_path());

        assert_eq!(
            path_interp.as_path(),
            Some(std::path::Path::new("/usr/bin/node"))
        );
        assert_eq!(NodejsInterpreter::Auto.as_path(), None);
    }

    /// DS-159: `run()` scrubs AH-internal environment variables so they don't
    /// leak to agent-spawned child processes.
    ///
    /// The cleanup code runs early in `run()` right after argument validation.
    /// This test verifies that `scrub_internal_env_vars()` actually removes
    /// `AH_TASK_MANAGER_SOCKET`, `AH_SESSION_ID`, and `AH_TMUX_SOCKET` from
    /// the environment, and that `INTERNAL_ENV_VARS` covers all three.
    #[test]
    fn agent_start_removes_internal_env_vars() {
        let _log = std::fs::File::create("/tmp/ah-test-agent-start-removes-env-vars.log").unwrap();

        let sentinel = "ds159-test-sentinel";

        // Save originals, set sentinels.
        let originals: Vec<Option<String>> = INTERNAL_ENV_VARS
            .iter()
            .map(|v| {
                let orig = std::env::var(v).ok();
                std::env::set_var(v, sentinel);
                orig
            })
            .collect();

        // Call the PRODUCTION cleanup function (not a reimplementation).
        scrub_internal_env_vars();

        // Verify all vars from INTERNAL_ENV_VARS are removed.
        for var in INTERNAL_ENV_VARS {
            assert!(
                std::env::var(var).is_err(),
                "{var} must be removed from the environment after scrub_internal_env_vars()"
            );
        }

        // Also verify the constant covers the three specific vars from DS-159/DS-162.
        let expected = ["AH_TASK_MANAGER_SOCKET", "AH_SESSION_ID", "AH_TMUX_SOCKET"];
        for var in &expected {
            assert!(
                INTERNAL_ENV_VARS.contains(var),
                "INTERNAL_ENV_VARS must include {var}"
            );
        }

        // Restore originals.
        for (var, orig) in INTERNAL_ENV_VARS.iter().zip(originals.iter()) {
            if let Some(v) = orig {
                std::env::set_var(var, v);
            }
        }
    }
}
