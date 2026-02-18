// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent execution engine for spawning and managing agent processes
//!
//! This module provides the core functionality for spawning agent processes.
//! It is used by both REST server and local task managers for basic agent execution.

use ah_domain_types::WorkingCopyMode;
use ah_local_db::Database;
use anyhow::Result;
use chrono::{Datelike, Utc};
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use tokio::task::JoinHandle;
use tracing::{error, info};

/// Configuration for agent execution
#[derive(Debug, Clone)]
pub struct AgentExecutionConfig {
    /// Optional config file to pass to agent commands
    pub config_file: Option<String>,
    /// Optional MCP config file path to pass to agent commands
    pub mcp_config_path: Option<String>,
    /// Whether recording is disabled (e.g., when fs-snapshots is set to disable)
    pub recording_disabled: bool,
}

/// Agent executor for spawning and managing agent processes
#[derive(Debug)]
pub struct AgentExecutor {
    config: std::sync::Mutex<AgentExecutionConfig>,
}

#[derive(Debug)]
pub struct AgentCommandContext<'a> {
    pub session_id: &'a str,
    pub cwd: Option<&'a Path>,
    pub snapshot_id: Option<String>,
    pub task_manager_socket_path: Option<&'a str>,
    pub session_socket_path: Option<&'a Path>,
}

fn normalize_model_id_for_launch(model_id: &str) -> &str {
    let trimmed = model_id.trim();
    trimmed.strip_prefix("openai/").unwrap_or(trimmed)
}

/// Get the full path to the `ah` CLI binary.
///
/// # Resolution Order
///
/// 1. If the current executable is named `ah`, use it
/// 2. Look for `ah` in PATH using `which`
/// 3. Fall back to current executable (legacy behavior)
///
/// This allows tests to run correctly since test binaries are not named `ah`
/// and cannot handle the `agent` subcommand. By looking up `ah` in PATH,
/// we can use the actual Agent Harbor CLI for spawning agents.
/// Resolve an executable path, handling the Linux-specific case where
/// `/proc/self/exe` returns `"<path> (deleted)"` after the binary has been
/// replaced on disk (e.g., by `cargo build` while the process is running).
///
/// When `canonicalize()` succeeds, the canonical path is returned directly.
/// When it fails and the raw path ends with `" (deleted)"`:
/// - If a file exists at the stripped path (the replacement binary), use it.
/// - Otherwise, return the raw path unchanged so callers can fall back to
///   other lookup strategies (e.g., PATH search).
///
/// For non-`(deleted)` canonicalization failures, an error is returned.
///
/// Ref: <https://man7.org/linux/man-pages/man5/proc_pid_exe.5.html>
fn resolve_exe_path(raw_exe: PathBuf) -> Result<PathBuf, String> {
    match raw_exe.canonicalize() {
        Ok(canonical) => Ok(canonical),
        Err(_) => {
            let raw_str = raw_exe.to_string_lossy();
            if let Some(stripped) = raw_str.strip_suffix(" (deleted)") {
                let stripped_path = PathBuf::from(stripped);
                if stripped_path.exists() {
                    tracing::info!(
                        "Binary was replaced on disk; using replacement at: {}",
                        stripped
                    );
                    Ok(stripped_path)
                } else {
                    tracing::warn!(
                        "Binary was deleted and no replacement found at: {}",
                        stripped
                    );
                    // Return the raw path so the caller can fall back to PATH lookup
                    Ok(raw_exe)
                }
            } else {
                Err(format!(
                    "Failed to canonicalize executable path: {}",
                    raw_exe.display()
                ))
            }
        }
    }
}

pub fn ah_full_path() -> Result<String, String> {
    // First, get the current executable path
    let raw_exe = std::env::current_exe()
        .map_err(|e| format!("Failed to get current executable path: {}", e))?;

    let current_exe = resolve_exe_path(raw_exe)?;

    // Check if the current executable is named 'ah'
    let exe_name = current_exe.file_name().and_then(|n| n.to_str()).unwrap_or("");

    if exe_name == "ah" {
        // Current exe is the ah binary, use it directly
        return Ok(current_exe.to_string_lossy().to_string());
    }

    // Current exe is not 'ah' (e.g., we're running in a test), look in PATH
    if let Ok(ah_path) = which::which("ah") {
        let canonical = ah_path
            .canonicalize()
            .map_err(|e| format!("Failed to canonicalize ah path: {}", e))?;
        tracing::debug!(
            "Using 'ah' from PATH: {} (current_exe was: {})",
            canonical.display(),
            current_exe.display()
        );
        return Ok(canonical.to_string_lossy().to_string());
    }

    // Fallback to current exe (legacy behavior)
    tracing::warn!(
        "Could not find 'ah' in PATH, falling back to current executable: {}",
        current_exe.display()
    );
    Ok(current_exe.to_string_lossy().to_string())
}

impl AgentExecutor {
    /// Create a new agent executor
    pub fn new(config: AgentExecutionConfig) -> Self {
        Self {
            config: std::sync::Mutex::new(config),
        }
    }

    /// Get the configuration
    pub fn config(&self) -> std::sync::MutexGuard<'_, AgentExecutionConfig> {
        self.config.lock().unwrap()
    }

    /// Update the MCP config path in the configuration
    pub fn set_mcp_config_path(&self, mcp_config_path: Option<String>) {
        let mut config = self.config.lock().unwrap();
        config.mcp_config_path = mcp_config_path;
    }

    /// Get the recordings directory path based on AH_HOME or platform defaults.
    ///
    /// This follows the same logic as the database path (see State-Persistence.md):
    /// Uses the same base directory as the database and appends "recordings/".
    /// - AH_HOME environment variable (custom)
    /// - Platform-specific defaults:
    ///   - Linux: `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/recordings/`
    ///   - macOS: `~/Library/Application Support/agent-harbor/recordings/`
    ///   - Windows: `%LOCALAPPDATA%\agent-harbor\recordings\`
    pub fn get_recordings_dir() -> Result<PathBuf> {
        Ok(Database::default_base_dir()?.join("recordings"))
    }

    /// Find the AHR recording file for a given session ID.
    ///
    /// Searches the recordings directory (`{base}/recordings/YYYY/MM/{session_id}.ahr`)
    /// by scanning all year/month subdirectories for a matching filename.
    /// Returns the path if found, or `Ok(None)` if no recording exists.
    pub fn find_recording_for_session(session_id: &str) -> Result<Option<PathBuf>> {
        let recordings_dir = Self::get_recordings_dir()?;
        let filename = format!("{}.ahr", session_id);

        if recordings_dir.exists() {
            for year_entry in std::fs::read_dir(&recordings_dir)? {
                let year_path = year_entry?.path();
                if year_path.is_dir() {
                    for month_entry in std::fs::read_dir(&year_path)? {
                        let month_path = month_entry?.path();
                        if month_path.is_dir() {
                            let candidate = month_path.join(&filename);
                            if candidate.exists() {
                                return Ok(Some(candidate));
                            }
                        }
                    }
                }
            }
        }

        Ok(None)
    }

    /// Get the command line for executing the agent
    ///
    /// Returns the command arguments that should be executed to run the agent.
    /// This follows the pattern where core traits provide commands to be executed,
    /// and thin wrappers handle the execution in different contexts (direct spawn,
    /// multiplexer, SSH, etc.).
    ///
    /// # Recording Parameters
    ///
    /// - `with_recording`: Whether to wrap the agent command with `ah agent record`
    ///   for capturing output and providing session viewer UI
    /// - `persist_recording`: Whether to save the recording to a file on disk
    ///   (only effective when `with_recording` is true)
    /// - `headless`: Whether to run in headless mode (no TTY required, useful for tests)
    #[allow(clippy::too_many_arguments)]
    pub fn get_agent_command(
        &self,
        session_id: &str,
        agent_type: &str,
        model: &str,
        prompt: &str,
        working_copy_mode: WorkingCopyMode,
        cwd: Option<&Path>,
        snapshot_id: Option<String>,
        with_recording: bool,
        persist_recording: bool,
        task_manager_socket_path: Option<&str>,
        session_socket_path: Option<&Path>,
        headless: bool,
    ) -> Result<Vec<String>, String> {
        let exe_path = ah_full_path()?;

        let mut agent_args = vec![
            exe_path.clone(),
            "agent".to_string(),
            "start".to_string(),
            "--agent".to_string(),
            agent_type.to_string(),
            // "--non-interactive".to_string(),
        ];

        // Add working copy mode
        match working_copy_mode {
            WorkingCopyMode::Auto => {
                agent_args.push("--working-copy".to_string());
                // Use "auto" to let the agent CLI select the best available snapshot provider
                // (AgentFS, ZFS, Btrfs, or Git worktree as fallback)
                agent_args.push("auto".to_string());
            }
            WorkingCopyMode::CowOverlay => {
                agent_args.push("--working-copy".to_string());
                agent_args.push("cow-overlay".to_string());
            }
            WorkingCopyMode::Worktree => {
                agent_args.push("--working-copy".to_string());
                agent_args.push("worktree".to_string());
            }
            WorkingCopyMode::InPlace => {
                agent_args.push("--working-copy".to_string());
                agent_args.push("in-place".to_string());
            }
        }

        // Add either --from-snapshot or --prompt based on whether we have a cached snapshot
        if let Some(snapshot_id) = &snapshot_id {
            agent_args.push("--from-snapshot".to_string());
            agent_args.push(snapshot_id.clone());
        } else {
            agent_args.push("--prompt".to_string());
            agent_args.push(prompt.to_string());
        }

        let config = self.config.lock().unwrap();

        // Add config file to start command if specified
        let config_file_clone = config.config_file.clone();
        let mcp_config_path_clone = config.mcp_config_path.clone();

        // Drop the lock before using the cloned values
        drop(config);

        if let Some(ref config_file) = config_file_clone {
            agent_args.push("--config".to_string());
            agent_args.push(config_file.clone());
        }

        // Add MCP config file to start command if specified
        if let Some(ref mcp_config_path) = mcp_config_path_clone {
            agent_args.push("--mcp-config".to_string());
            agent_args.push(mcp_config_path.clone());
        }

        // Add model argument
        agent_args.push("--model".to_string());
        agent_args.push(normalize_model_id_for_launch(model).to_string());

        // Add workspace path if available
        if let Some(cwd) = cwd {
            agent_args.push("--cwd".to_string());
            agent_args.push(cwd.to_string_lossy().to_string());
        }

        // Add task manager socket path if available (needed for ACP event forwarding)
        if let Some(socket_path) = task_manager_socket_path {
            agent_args.push("--task-manager-socket".to_string());
            agent_args.push(socket_path.to_string());

            // Pass session ID to ah agent start for socket forwarding
            agent_args.push("--session-id".to_string());
            agent_args.push(session_id.to_string());
        }

        if with_recording {
            // Get the full path to the current executable
            // Construct the full command: <exe_path> agent record --session-id <id> --task-manager-socket <path> --out-file <path> -- <agent_args...>
            let mut cmd_parts = vec![
                exe_path,
                "agent".to_string(),
                "record".to_string(),
                "--session-id".to_string(),
                session_id.to_string(),
            ];

            if session_socket_path.is_some() {
                cmd_parts.push("--passthrough".to_string());
            }

            // Add headless flag for test environments without TTY
            if headless {
                cmd_parts.push("--headless".to_string());
            }

            // Pass task-manager-socket and session-socket to record.rs for native
            // agents so it can forward PtyData/PtyExit events to the dashboard.
            // ACP agents handle socket forwarding from within ah-agent-start
            // (run_acp_with_socket_forwarding), so skip to avoid dual-connection
            // conflicts (recorder_sender replacement, duplicate events).
            let is_acp = agent_type == "acp";
            if !is_acp {
                if let Some(socket_name) = task_manager_socket_path {
                    cmd_parts.push("--task-manager-socket".to_string());
                    cmd_parts.push(socket_name.to_string());
                }
                if let Some(session_sock) = session_socket_path {
                    cmd_parts.push("--session-socket".to_string());
                    cmd_parts.push(session_sock.to_string_lossy().to_string());
                }
            }

            // Add --out-file parameter with the default recordings path only when persistence is requested
            if persist_recording {
                let recordings_dir = Self::get_recordings_dir().map_err(|e| e.to_string())?;
                let now = Utc::now();
                let year_month = format!("{:04}/{:02}", now.year(), now.month());
                let recording_path =
                    recordings_dir.join(year_month).join(format!("{}.ahr", session_id));
                cmd_parts.push("--out-file".to_string());
                cmd_parts.push(recording_path.to_string_lossy().to_string());
            }

            // NOTE: --config is already included in agent_args (lines above) which
            // go after the `--` separator. Do NOT add it to cmd_parts — the `record`
            // subcommand does not accept a --config flag and clap will reject it.

            // Add the agent start command as the command to record
            cmd_parts.push("--".to_string());
            cmd_parts.extend(agent_args);

            Ok(cmd_parts)
        } else {
            Ok(agent_args)
        }
    }

    /// Get the command line as a string for executing the agent
    ///
    /// Returns the full command line string that should be executed to run the agent.
    /// This is a convenience method that wraps get_agent_command and joins the arguments.
    #[allow(clippy::too_many_arguments)]
    pub fn get_agent_command_string(
        &self,
        session_id: &str,
        agent_type: &str,
        model: &str,
        prompt: &str,
        working_copy_mode: WorkingCopyMode,
        cwd: Option<&Path>,
        snapshot_id: Option<String>,
        with_recording: bool,
        persist_recording: bool,
        task_manager_socket_path: Option<&str>,
        session_socket_path: Option<&Path>,
    ) -> Result<String, String> {
        let cmd_args = self.get_agent_command(
            session_id,
            agent_type,
            model,
            prompt,
            working_copy_mode,
            cwd,
            snapshot_id,
            with_recording,
            persist_recording,
            task_manager_socket_path,
            session_socket_path,
            false, // headless: default false for backwards compatibility
        )?;

        Ok(cmd_args
            .into_iter()
            .map(|arg| Self::shell_escape(&arg))
            .collect::<Vec<_>>()
            .join(" "))
    }

    /// Get the full agent command with advanced launch options
    #[allow(clippy::too_many_arguments)]
    pub fn get_agent_command_with_options(
        &self,
        params: &crate::task_manager::TaskLaunchParams,
        model: &ah_domain_types::AgentChoice,
        context: AgentCommandContext<'_>,
    ) -> Result<Vec<String>, String> {
        // Use the specific model passed as parameter instead of hardcoded first model
        let AgentCommandContext {
            session_id,
            cwd,
            snapshot_id,
            task_manager_socket_path,
            session_socket_path,
        } = context;
        let acp_stdio_command = model.acp_stdio_launch_command.as_ref();
        let output_config = params.output_config();

        // Only use ACP mode when we have an ACP command AND we're in Ah UI style
        let agent_cli_arg = if acp_stdio_command.is_some()
            && output_config.agent_ui_style == ah_domain_types::AgentUiStyle::Ah
        {
            // Use ACP mode for Agent Harbor unified TUI
            ah_domain_types::AgentSoftware::Acp.cli_arg()
        } else {
            // Use the model's native agent software (claude, codex, etc.)
            model.agent.software.cli_arg()
        };

        let mut agent_args = self.get_agent_command(
            session_id,
            agent_cli_arg,
            &model.model,
            params.description(),
            *params.working_copy_mode(),
            cwd,
            snapshot_id,
            params.record(),
            params.record() && params.record_output().unwrap_or(false),
            task_manager_socket_path,
            session_socket_path,
            params.headless(),
        )?;

        if let Some(acp_cmd) = acp_stdio_command {
            agent_args.push("--acp-agent-cmd".to_string());
            agent_args.push(acp_cmd.to_command_string());
        }

        // Add advanced launch options that are actually supported by the CLI

        // Web search capability
        if let Some(allow_web_search) = params.allow_web_search() {
            if allow_web_search {
                agent_args.push("--allow-web-search".to_string());
            }
        }

        // Output configuration (maps to --output-format, --output-flavor, --non-interactive flags)
        let output_config = params.output_config();
        let mut non_interactive_requested = output_config.non_interactive;

        // Interactive mode (inverse of non-interactive)
        if let Some(interactive_mode) = params.interactive_mode() {
            if !interactive_mode {
                non_interactive_requested = true;
            }
        }

        // Output format (text, basic-text, json, stream-json)
        match output_config.output_format {
            ah_domain_types::OutputFormat::BasicText => {
                agent_args.push("--output-format".to_string());
                agent_args.push("basic-text".to_string());
            }
            ah_domain_types::OutputFormat::Json => {
                agent_args.push("--output-format".to_string());
                agent_args.push("json".to_string());
            }
            ah_domain_types::OutputFormat::StreamJson => {
                agent_args.push("--output-format".to_string());
                agent_args.push("stream-json".to_string());
            }
            ah_domain_types::OutputFormat::Text => {
                // Text is the default, no flag needed
            }
        }

        // Agent UI style
        if output_config.agent_ui_style == ah_domain_types::AgentUiStyle::Ah {
            agent_args.push("--agent-ui-style".to_string());
            agent_args.push("ah".to_string());
        }

        // Non-interactive mode
        if non_interactive_requested {
            agent_args.push("--non-interactive".to_string());
        }

        // LLM provider/API settings
        if let Some(llm_provider) = params.llm_provider() {
            if !llm_provider.is_empty() {
                agent_args.push("--llm-api".to_string());
                agent_args.push(llm_provider.to_string());
            }
        }

        // Environment variables (passed via --agent-flags as KEY=VALUE)
        if let Some(env_vars) = params.environment_variables() {
            if !env_vars.is_empty() {
                // Add environment variables as agent flags
                for (key, value) in env_vars {
                    // Use --agent-flags to pass environment variables
                    // This is a bit of a hack, but it's how the CLI currently handles env vars
                    agent_args.push("--agent-flags".to_string());
                    agent_args.push(format!("{}={}", key, value));
                }
            }
        }

        // Sandbox settings (only basic sandbox support exists)
        if let Some(sandbox_profile) = params.sandbox_profile() {
            if sandbox_profile == "disabled" {
                // No sandbox - don't add any sandbox flags
            } else if !sandbox_profile.is_empty() && sandbox_profile != "local" {
                // Enable sandbox with custom type
                agent_args.push("--sandbox".to_string());
                agent_args.push("--sandbox-type".to_string());
                agent_args.push(sandbox_profile.to_string());
            } else {
                // Enable basic sandbox
                agent_args.push("--sandbox".to_string());
            }
        }

        // Container and KVM permissions — these CLI flags use `value_parser = parse_bool`
        // and require an explicit value (e.g. `--allow-containers true`).
        if let Some(allow_containers) = params.allow_containers() {
            if allow_containers {
                agent_args.push("--allow-containers".to_string());
                agent_args.push("true".to_string());
            }
        }

        if let Some(allow_vms) = params.allow_vms() {
            if allow_vms {
                agent_args.push("--allow-kvm".to_string());
                agent_args.push("true".to_string());
            }
        }

        // Network access — also uses `value_parser = parse_bool`, requires explicit value.
        if let Some(allow_egress) = params.allow_egress() {
            if allow_egress {
                agent_args.push("--allow-network".to_string());
                agent_args.push("true".to_string());
            }
        }

        // TODO: Add support for the following options when CLI flags are implemented:
        // - devcontainer_path: --devcontainer-path (devcontainer integration)
        // - fs_snapshots: --fs-snapshots (filesystem snapshot provider selection)
        // - record_output: --no-record-output (disable output recording)
        // - timeout: --timeout (execution timeout setting)
        // - delivery_method: --delivery-method (PR/branch/patch delivery)
        // - target_branch: --target-branch (target branch for delivery)
        // - create_task_files: --no-create-task-files (disable task file creation)
        // - create_metadata_commits: --no-create-metadata-commits (disable metadata commits)
        // - notifications: --notifications (enable notifications)
        // - labels: --label KEY=VALUE (task labeling)
        // - fleet: --fleet (fleet selection for distributed execution)

        Ok(agent_args)
    }

    /// Escape a string for safe use in shell commands
    pub fn shell_escape(s: &str) -> String {
        if s.is_empty() {
            return "''".to_string();
        }

        // If the string contains only safe characters, return as-is.
        if s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
        {
            return s.to_string();
        }

        // Single-quote escape for safe shell usage (prevents expansion and preserves newlines).
        let mut escaped = String::with_capacity(s.len() + 2);
        escaped.push('\'');
        for ch in s.chars() {
            if ch == '\'' {
                escaped.push_str("'\\''");
            } else {
                escaped.push(ch);
            }
        }
        escaped.push('\'');
        escaped
    }

    /// Spawn the agent process using `ah agent record` wrapping `ah agent start`
    ///
    /// This method is kept for backward compatibility but is deprecated in favor
    /// of the pattern where core traits provide command lines and thin wrappers
    /// handle execution in different contexts.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_agent_process(
        &self,
        session_id: &str,
        agent_type: &str,
        model: &str,
        prompt: &str,
        working_copy_mode: WorkingCopyMode,
        cwd: Option<&Path>,
        snapshot_id: Option<String>,
        task_manager_socket_path: Option<std::path::PathBuf>,
        session_socket_path: Option<std::path::PathBuf>,
    ) -> Result<JoinHandle<()>> {
        // Delegate to the new method with empty environment variables
        self.spawn_agent_process_with_env(
            session_id,
            agent_type,
            model,
            prompt,
            working_copy_mode,
            cwd,
            snapshot_id,
            task_manager_socket_path,
            session_socket_path,
            Vec::new(),
        )
        .await
    }

    /// Spawn the agent process with additional environment variables.
    ///
    /// This extends `spawn_agent_process` to allow callers to pass custom environment
    /// variables to the spawned agent process. This is useful for features like
    /// command tracing where the `AH_CMDTRACE_SOCKET` environment variable needs
    /// to be set for the shim to communicate with the trace server.
    ///
    /// # Arguments
    ///
    /// * `env_vars` - Additional environment variables to set for the spawned process.
    ///   Each entry is a (key, value) tuple.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_agent_process_with_env(
        &self,
        session_id: &str,
        agent_type: &str,
        model: &str,
        prompt: &str,
        working_copy_mode: WorkingCopyMode,
        cwd: Option<&Path>,
        snapshot_id: Option<String>,
        task_manager_socket_path: Option<std::path::PathBuf>,
        session_socket_path: Option<std::path::PathBuf>,
        env_vars: Vec<(String, String)>,
    ) -> Result<JoinHandle<()>> {
        let session_id = session_id.to_string();
        let agent_type = agent_type.to_string();
        let model = model.to_string();
        let prompt = prompt.to_string();
        let cwd = cwd.map(|p| p.to_path_buf());
        let config = self.config.lock().unwrap();
        let config_file = config.config_file.clone();
        let mcp_config_path = config.mcp_config_path.clone();
        let session_socket_path = session_socket_path.clone();

        // Build the command: ah agent record --session-id <id> -- <agent_command>
        let handle = tokio::spawn(async move {
            info!("Spawning agent process for session {}", session_id);

            // Get the command arguments from the shared method
            let command_args = {
                // Create a temporary executor to get the command (since we can't call async methods in spawn)
                let temp_config = AgentExecutionConfig {
                    config_file: config_file.clone(),
                    mcp_config_path: mcp_config_path.clone(),
                    recording_disabled: false, // Not relevant for temp executor
                };
                let temp_executor = AgentExecutor::new(temp_config);
                match temp_executor.get_agent_command(
                    &session_id,
                    &agent_type,
                    &model,
                    &prompt,
                    working_copy_mode,
                    cwd.as_deref(),
                    snapshot_id,
                    true, // spawn_agent_process always uses recording
                    true, // spawn_agent_process always persists recording
                    task_manager_socket_path
                        .as_ref()
                        .map(|p| p.to_string_lossy().to_string())
                        .as_deref(),
                    session_socket_path.as_deref(),
                    false, // spawn_agent_process: headless default false for backwards compatibility
                ) {
                    Ok(args) => args,
                    Err(e) => {
                        error!("Failed to get agent command: {}", e);
                        return;
                    }
                }
            };

            info!("Executing command: {}", command_args.join(" "));

            if command_args.is_empty() {
                error!("Empty command arguments for session {}", session_id);
                return;
            }

            let mut cmd = Command::new(&command_args[0]);
            cmd.args(&command_args[1..]);

            // Set additional environment variables for the spawned process
            for (key, value) in env_vars {
                cmd.env(key, value);
            }

            match cmd.status() {
                Ok(status) => {
                    if status.success() {
                        info!(
                            "Agent process completed successfully for session {}",
                            session_id
                        );
                    } else {
                        error!(
                            "Agent process failed with exit code {:?} for session {}",
                            status.code(),
                            session_id
                        );
                    }
                }
                Err(e) => {
                    error!(
                        "Failed to spawn agent process for session {}: {}",
                        session_id, e
                    );
                }
            }
        });

        Ok(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn get_agent_command_preserves_openai_effort_suffixes() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        let temp = TempDir::new().expect("tempdir");
        let bin_dir = temp.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("create bin dir");

        let ah_path = bin_dir.join("ah");
        fs::write(&ah_path, "#!/bin/sh\nexit 0\n").expect("write fake ah");
        let mut perms = fs::metadata(&ah_path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&ah_path, perms).expect("chmod fake ah");

        let old_path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{}", bin_dir.display(), old_path));
        struct ResetPath(String);
        impl Drop for ResetPath {
            fn drop(&mut self) {
                std::env::set_var("PATH", &self.0);
            }
        }
        let _reset = ResetPath(old_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        let args = executor
            .get_agent_command(
                "sess",
                "codex",
                "openai/gpt-5.2-codex/xhigh",
                "prompt",
                WorkingCopyMode::InPlace,
                None,
                None,
                false,
                false,
                None,
                None,
                false,
            )
            .expect("command args");

        assert!(
            args.windows(2).any(|w| w == ["--model", "gpt-5.2-codex/xhigh"]),
            "expected --model gpt-5.2-codex/xhigh, got args={args:?}"
        );
    }

    /// Regression test: when `config_file` is set and `with_recording` is true,
    /// the `--config` flag must only appear in the inner `agent start` args (after
    /// `--`), NOT in the outer `record` command. The `record` subcommand does not
    /// accept `--config` and clap will reject it with "try '--help'".
    #[cfg(unix)]
    #[test]
    fn config_flag_only_in_agent_start_not_record_command() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("mkdir bin");
        let ah_path = bin_dir.join("ah");
        fs::write(&ah_path, "#!/bin/sh\nexit 0\n").expect("write fake ah");
        let mut perms = fs::metadata(&ah_path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&ah_path, perms).expect("chmod");

        let old_path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{}", bin_dir.display(), old_path));
        struct ResetPath(String);
        impl Drop for ResetPath {
            fn drop(&mut self) {
                std::env::set_var("PATH", &self.0);
            }
        }
        let _reset = ResetPath(old_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: Some("/tmp/my-config.json".to_string()),
            mcp_config_path: None,
            recording_disabled: false,
        });

        let args = executor
            .get_agent_command(
                "sess-123",
                "acp",
                "opus",
                "do stuff",
                WorkingCopyMode::InPlace,
                Some(Path::new("/tmp/work")),
                None,
                true,  // with_recording
                false, // persist_recording
                None,
                None,
                false,
            )
            .expect("command args");

        // Find the `--` separator that divides record args from agent start args.
        let separator_pos = args.iter().position(|a| a == "--").expect("should have -- separator");

        let record_args = &args[..separator_pos];
        let start_args = &args[separator_pos + 1..];

        // --config must NOT appear in record args
        assert!(
            !record_args.iter().any(|a| a == "--config"),
            "record command must not contain --config, got: {record_args:?}"
        );

        // --config MUST appear in agent start args
        assert!(
            start_args
                .windows(2)
                .any(|w| w[0] == "--config" && w[1] == "/tmp/my-config.json"),
            "agent start args should contain --config /tmp/my-config.json, got: {start_args:?}"
        );
    }

    /// Regression test: `--allow-network`, `--allow-containers`, and `--allow-kvm`
    /// use `value_parser = parse_bool` in the CLI, which requires an explicit value
    /// (e.g. `--allow-network true`). A bare `--allow-network` flag without a value
    /// causes clap to reject the command with "a value is required for
    /// '--allow-network <ALLOW_NETWORK>'".
    #[cfg(unix)]
    #[test]
    fn sandbox_permission_flags_include_explicit_true_value() {
        use ah_domain_types::WorkingCopyMode;
        use ah_domain_types::agent::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("mkdir bin");
        let ah_path = bin_dir.join("ah");
        fs::write(&ah_path, "#!/bin/sh\nexit 0\n").expect("write fake ah");
        let mut perms = fs::metadata(&ah_path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&ah_path, perms).expect("chmod");

        let old_path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{}", bin_dir.display(), old_path));
        struct ResetPath(String);
        impl Drop for ResetPath {
            fn drop(&mut self) {
                std::env::set_var("PATH", &self.0);
            }
        }
        let _reset = ResetPath(old_path);

        let executor = AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        });

        // Build TaskLaunchParams with all three permission flags enabled.
        let params = crate::task_manager::TaskLaunchParams::builder()
            .starting_point(crate::task_manager::StartingPoint::RepositoryBranch {
                repository: "https://example.com/repo.git".to_string(),
                branch: "main".to_string(),
            })
            .working_copy_mode(WorkingCopyMode::InPlace)
            .description("test sandbox flags".to_string())
            .agents(vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.2-codex".to_string(),
                count: 1,
                settings: Default::default(),
                display_name: None,
                acp_stdio_launch_command: None,
            }])
            .task_id("test-task-1".to_string())
            .allow_egress(true)
            .allow_containers(true)
            .allow_vms(true)
            .build()
            .expect("build params");

        let model = &params.models()[0];
        let context = AgentCommandContext {
            session_id: "sess-sandbox-test",
            cwd: Some(Path::new("/tmp")),
            snapshot_id: None,
            task_manager_socket_path: None,
            session_socket_path: None,
        };

        let args = executor
            .get_agent_command_with_options(&params, model, context)
            .expect("command args");

        // Each flag must be followed by "true" as a separate argument.
        for flag in ["--allow-network", "--allow-containers", "--allow-kvm"] {
            let pos = args.iter().position(|a| a == flag);
            assert!(pos.is_some(), "expected {flag} in args, got: {args:?}");
            let next = &args[pos.unwrap() + 1];
            assert_eq!(
                next, "true",
                "{flag} must be followed by explicit \"true\" value, \
                 but got {next:?}. Args: {args:?}"
            );
        }
    }

    /// Test that `resolve_exe_path` returns the canonical path for a valid file.
    #[test]
    fn resolve_exe_path_returns_canonical_for_valid_file() {
        let tmp = tempfile::NamedTempFile::new().expect("create tempfile");
        let path = tmp.path().to_path_buf();

        let result = resolve_exe_path(path.clone()).expect("should resolve");
        // Canonical path should be absolute and point to the same file
        assert!(result.is_absolute());
        assert!(result.exists());
    }

    /// Test that `resolve_exe_path` strips " (deleted)" suffix and returns the
    /// replacement binary path when the file exists at the stripped location.
    /// This simulates the Linux /proc/self/exe behavior after `cargo build`
    /// replaces a binary while the process is running.
    #[cfg(unix)]
    #[test]
    fn resolve_exe_path_handles_deleted_suffix_with_replacement() {
        use std::fs;

        let tmp_dir = tempfile::TempDir::new().expect("create tempdir");
        let real_binary = tmp_dir.path().join("ah");
        fs::write(&real_binary, b"#!/bin/sh\nexit 0\n").expect("write fake binary");

        // Simulate the Linux " (deleted)" path — the file at the *deleted* path
        // doesn't exist, but the stripped path does (the replacement binary).
        let deleted_path = PathBuf::from(format!("{} (deleted)", real_binary.display()));
        // The deleted_path itself must NOT exist on disk (that's the whole point)
        assert!(
            !deleted_path.exists(),
            "deleted_path should not exist on disk"
        );

        let result = resolve_exe_path(deleted_path).expect("should resolve via stripping");
        assert_eq!(result, real_binary);
    }

    /// Test that `resolve_exe_path` returns the raw path when the " (deleted)"
    /// suffix is present but no replacement binary exists at the stripped path.
    /// This allows the caller to fall back to PATH lookup.
    #[cfg(unix)]
    #[test]
    fn resolve_exe_path_returns_raw_when_deleted_and_no_replacement() {
        let deleted_path = PathBuf::from("/tmp/nonexistent-ah-binary-for-test-12345 (deleted)");
        // Neither the deleted path nor the stripped path should exist
        assert!(!deleted_path.exists());
        assert!(!PathBuf::from("/tmp/nonexistent-ah-binary-for-test-12345").exists());

        let result = resolve_exe_path(deleted_path.clone()).expect("should return raw path");
        assert_eq!(result, deleted_path);
    }

    /// Test that `resolve_exe_path` returns an error for a non-existent path
    /// that does NOT have the " (deleted)" suffix — this is a genuine failure.
    #[test]
    fn resolve_exe_path_errors_on_nonexistent_without_deleted_suffix() {
        let bad_path = PathBuf::from("/tmp/definitely-does-not-exist-73821");
        assert!(!bad_path.exists());

        let result = resolve_exe_path(bad_path);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Failed to canonicalize executable path"));
    }

    // ────────────────────────────────────────────────────────────────────────
    // Shared test harness: fake `ah` binary in temp PATH
    // ────────────────────────────────────────────────────────────────────────

    /// Set up a temporary `ah` binary on PATH so `ah_full_path()` resolves.
    /// Returns a guard that restores the original PATH on drop and the temp dir.
    #[cfg(unix)]
    fn setup_fake_ah_on_path() -> (tempfile::TempDir, impl Drop) {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("mkdir bin");

        let ah_path = bin_dir.join("ah");
        fs::write(&ah_path, "#!/bin/sh\nexit 0\n").expect("write fake ah");
        let mut perms = fs::metadata(&ah_path).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&ah_path, perms).expect("chmod");

        let old_path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{}", bin_dir.display(), old_path));

        struct ResetPath(String);
        impl Drop for ResetPath {
            fn drop(&mut self) {
                std::env::set_var("PATH", &self.0);
            }
        }
        let guard = ResetPath(old_path);
        (tmp, guard)
    }

    /// Build a `TaskLaunchParams` from a `TaskLaunchParamsBuilder` with sensible defaults.
    /// Callers customize via the returned builder before calling `.build()`.
    #[cfg(unix)]
    fn default_builder() -> crate::task_manager::TaskLaunchParamsBuilder {
        use ah_domain_types::agent::{AgentChoice, AgentSoftware, AgentSoftwareBuild};

        crate::task_manager::TaskLaunchParams::builder()
            .starting_point(crate::task_manager::StartingPoint::RepositoryBranch {
                repository: "https://example.com/repo.git".to_string(),
                branch: "main".to_string(),
            })
            .working_copy_mode(WorkingCopyMode::InPlace)
            .description("test task".to_string())
            .agents(vec![AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Codex,
                    version: "latest".to_string(),
                },
                model: "gpt-5.2-codex".to_string(),
                count: 1,
                settings: Default::default(),
                display_name: None,
                acp_stdio_launch_command: None,
            }])
            .task_id("test-task".to_string())
    }

    /// Build an `AgentExecutor` with a default (no-op) configuration.
    #[cfg(unix)]
    fn default_executor() -> AgentExecutor {
        AgentExecutor::new(AgentExecutionConfig {
            config_file: None,
            mcp_config_path: None,
            recording_disabled: false,
        })
    }

    /// Build an `AgentCommandContext` with typical test values.
    #[cfg(unix)]
    fn default_context<'a>() -> AgentCommandContext<'a> {
        AgentCommandContext {
            session_id: "sess-test",
            cwd: Some(Path::new("/tmp")),
            snapshot_id: None,
            task_manager_socket_path: None,
            session_socket_path: None,
        }
    }

    // ────────────────────────────────────────────────────────────────────────
    // Batch 1: sandbox_profile_variations
    // ────────────────────────────────────────────────────────────────────────

    /// Test all sandbox profile combinations: "disabled" (no flags), "local"
    /// (`--sandbox` only), custom type (`--sandbox --sandbox-type custom`),
    /// combined with permission flags.
    #[cfg(unix)]
    #[test]
    fn sandbox_profile_variations() {
        let (_tmp, _guard) = setup_fake_ah_on_path();
        let executor = default_executor();

        // 1. sandbox_profile = "disabled" — NO sandbox flags at all
        {
            let params = default_builder()
                .sandbox_profile("disabled".to_string())
                .build()
                .expect("build disabled");
            let model = &params.models()[0];
            let args = executor
                .get_agent_command_with_options(&params, model, default_context())
                .expect("disabled args");

            assert!(
                !args.iter().any(|a| a == "--sandbox"),
                "disabled sandbox should produce no --sandbox flag, got: {args:?}"
            );
            assert!(
                !args.iter().any(|a| a == "--sandbox-type"),
                "disabled sandbox should produce no --sandbox-type flag, got: {args:?}"
            );
        }

        // 2. sandbox_profile = "local" — only `--sandbox`
        {
            let params = default_builder()
                .sandbox_profile("local".to_string())
                .build()
                .expect("build local");
            let model = &params.models()[0];
            let args = executor
                .get_agent_command_with_options(&params, model, default_context())
                .expect("local args");

            assert!(
                args.iter().any(|a| a == "--sandbox"),
                "local sandbox should produce --sandbox, got: {args:?}"
            );
            assert!(
                !args.iter().any(|a| a == "--sandbox-type"),
                "local sandbox should NOT produce --sandbox-type, got: {args:?}"
            );
        }

        // 3. sandbox_profile = "gvisor" (custom type) — `--sandbox --sandbox-type gvisor`
        {
            let params = default_builder()
                .sandbox_profile("gvisor".to_string())
                .build()
                .expect("build gvisor");
            let model = &params.models()[0];
            let args = executor
                .get_agent_command_with_options(&params, model, default_context())
                .expect("gvisor args");

            assert!(
                args.iter().any(|a| a == "--sandbox"),
                "custom sandbox should produce --sandbox, got: {args:?}"
            );
            assert!(
                args.windows(2).any(|w| w == ["--sandbox-type", "gvisor"]),
                "custom sandbox should produce --sandbox-type gvisor, got: {args:?}"
            );
        }

        // 4. sandbox_profile = "local" + permission flags
        {
            let params = default_builder()
                .sandbox_profile("local".to_string())
                .allow_egress(true)
                .allow_containers(true)
                .allow_vms(true)
                .build()
                .expect("build local+perms");
            let model = &params.models()[0];
            let args = executor
                .get_agent_command_with_options(&params, model, default_context())
                .expect("local+perms args");

            assert!(
                args.iter().any(|a| a == "--sandbox"),
                "local+perms should produce --sandbox, got: {args:?}"
            );
            for flag in ["--allow-network", "--allow-containers", "--allow-kvm"] {
                let pos = args.iter().position(|a| a == flag);
                assert!(pos.is_some(), "expected {flag} in args, got: {args:?}");
                assert_eq!(
                    args[pos.unwrap() + 1],
                    "true",
                    "{flag} must be followed by 'true', got: {args:?}"
                );
            }
        }

        // 5. Empty sandbox profile (same as "local")
        {
            let params =
                default_builder().sandbox_profile(String::new()).build().expect("build empty");
            let model = &params.models()[0];
            let args = executor
                .get_agent_command_with_options(&params, model, default_context())
                .expect("empty args");

            // Empty string matches the `else` branch: basic sandbox
            assert!(
                args.iter().any(|a| a == "--sandbox"),
                "empty sandbox should produce --sandbox, got: {args:?}"
            );
        }
    }

    // ────────────────────────────────────────────────────────────────────────
    // Batch 1: output_format_and_interactive_mode_combinations
    // ────────────────────────────────────────────────────────────────────────

    /// Each OutputFormat variant with interactive_mode true/false/None, verifying
    /// `--non-interactive` appears only when expected and `--output-format` flags
    /// are correct for non-default formats.
    #[cfg(unix)]
    #[test]
    fn output_format_and_interactive_mode_combinations() {
        use ah_domain_types::task::{AgentOutputConfig, AgentUiStyle, OutputFormat};

        let (_tmp, _guard) = setup_fake_ah_on_path();
        let executor = default_executor();

        let formats = [
            (OutputFormat::Text, None), // default → no --output-format
            (OutputFormat::BasicText, Some("basic-text")),
            (OutputFormat::Json, Some("json")),
            (OutputFormat::StreamJson, Some("stream-json")),
        ];
        let interactive_modes: [Option<bool>; 3] = [None, Some(true), Some(false)];

        for (format, expected_format_arg) in &formats {
            for interactive in &interactive_modes {
                let mut builder = default_builder().output_config(AgentOutputConfig {
                    output_format: *format,
                    agent_ui_style: AgentUiStyle::Native,
                    non_interactive: false,
                });
                if let Some(mode) = interactive {
                    builder = builder.interactive_mode(*mode);
                }
                let params = builder.build().expect("build output combo");
                let model = &params.models()[0];
                let args = executor
                    .get_agent_command_with_options(&params, model, default_context())
                    .expect("output combo args");

                // Check --output-format presence/value
                if let Some(expected_val) = expected_format_arg {
                    assert!(
                        args.windows(2).any(|w| w[0] == "--output-format" && w[1] == *expected_val),
                        "expected --output-format {expected_val} for {format:?}, got: {args:?}"
                    );
                } else {
                    assert!(
                        !args.iter().any(|a| a == "--output-format"),
                        "Text format should not produce --output-format, got: {args:?}"
                    );
                }

                // Check --non-interactive presence
                let expect_non_interactive = *interactive == Some(false);
                let has_non_interactive = args.iter().any(|a| a == "--non-interactive");
                assert_eq!(
                    has_non_interactive, expect_non_interactive,
                    "interactive={interactive:?}, format={format:?}: \
                     expected non_interactive={expect_non_interactive}, got {has_non_interactive}. \
                     Args: {args:?}"
                );
            }
        }
    }

    // ────────────────────────────────────────────────────────────────────────
    // Batch 1: environment_variables_with_special_characters
    // ────────────────────────────────────────────────────────────────────────

    /// Env vars containing spaces, equals signs, quotes, and empty values are
    /// passed through as `--agent-flags KEY=VALUE` without mangling.
    #[cfg(unix)]
    #[test]
    fn environment_variables_with_special_characters() {
        let (_tmp, _guard) = setup_fake_ah_on_path();
        let executor = default_executor();

        let env_vars = vec![
            ("SIMPLE".to_string(), "hello".to_string()),
            ("WITH_SPACES".to_string(), "hello world".to_string()),
            ("WITH_EQUALS".to_string(), "key=value".to_string()),
            ("WITH_QUOTES".to_string(), r#"say "hi""#.to_string()),
            ("EMPTY_VALUE".to_string(), String::new()),
        ];

        let params = default_builder()
            .environment_variables(env_vars.clone())
            .build()
            .expect("build env vars");
        let model = &params.models()[0];
        let args = executor
            .get_agent_command_with_options(&params, model, default_context())
            .expect("env vars args");

        // Each env var should produce `--agent-flags KEY=VALUE` pair
        for (key, value) in &env_vars {
            let expected = format!("{key}={value}");
            assert!(
                args.windows(2).any(|w| w[0] == "--agent-flags" && w[1] == expected),
                "expected --agent-flags '{expected}' in args, got: {args:?}"
            );
        }

        // Count occurrences of --agent-flags should match env var count
        let flag_count = args.iter().filter(|a| *a == "--agent-flags").count();
        assert_eq!(
            flag_count,
            env_vars.len(),
            "expected {} --agent-flags, got {flag_count}. Args: {args:?}",
            env_vars.len()
        );
    }

    // ────────────────────────────────────────────────────────────────────────
    // Batch 1: recording_with_and_without_persistence
    // ────────────────────────────────────────────────────────────────────────

    /// Test recording flag combinations: `with_recording=true` + various
    /// `persist_recording`, `headless`, and `passthrough` (session_socket_path)
    /// settings.
    #[cfg(unix)]
    #[test]
    fn recording_with_and_without_persistence() {
        let (_tmp, _guard) = setup_fake_ah_on_path();
        let executor = default_executor();

        // 1. with_recording=true, persist=false, headless=false
        {
            let args = executor
                .get_agent_command(
                    "sess-rec1",
                    "codex",
                    "gpt-5",
                    "prompt",
                    WorkingCopyMode::InPlace,
                    Some(Path::new("/tmp")),
                    None,
                    true,  // with_recording
                    false, // persist_recording
                    None,
                    None,
                    false, // headless
                )
                .expect("rec1 args");

            // Should have `agent record` wrapper
            assert!(
                args.windows(2).any(|w| w == ["agent", "record"]),
                "with_recording should wrap in 'agent record', got: {args:?}"
            );
            // Should NOT have --out-file when persist=false
            assert!(
                !args.iter().any(|a| a == "--out-file"),
                "persist=false should not produce --out-file, got: {args:?}"
            );
            // Should NOT have --headless
            assert!(
                !args.iter().any(|a| a == "--headless"),
                "headless=false should not produce --headless, got: {args:?}"
            );
        }

        // 2. with_recording=true, persist=true
        {
            let args = executor
                .get_agent_command(
                    "sess-rec2",
                    "codex",
                    "gpt-5",
                    "prompt",
                    WorkingCopyMode::InPlace,
                    None,
                    None,
                    true, // with_recording
                    true, // persist_recording
                    None,
                    None,
                    false,
                )
                .expect("rec2 args");

            assert!(
                args.iter().any(|a| a == "--out-file"),
                "persist=true should produce --out-file, got: {args:?}"
            );
            // --out-file value should contain session ID
            let out_pos = args.iter().position(|a| a == "--out-file").unwrap();
            assert!(
                args[out_pos + 1].contains("sess-rec2"),
                "out-file path should contain session id, got: {}",
                args[out_pos + 1]
            );
        }

        // 3. with_recording=true, headless=true
        {
            let args = executor
                .get_agent_command(
                    "sess-rec3",
                    "codex",
                    "gpt-5",
                    "prompt",
                    WorkingCopyMode::InPlace,
                    None,
                    None,
                    true,  // with_recording
                    false, // persist
                    None,
                    None,
                    true, // headless
                )
                .expect("rec3 args");

            // --headless should appear in record args (before --)
            let sep_pos = args.iter().position(|a| a == "--").expect("should have --");
            let record_args = &args[..sep_pos];
            assert!(
                record_args.iter().any(|a| a == "--headless"),
                "headless=true should produce --headless in record args, got: {args:?}"
            );
        }

        // 4. with_recording=true + session_socket_path → --passthrough
        {
            let args = executor
                .get_agent_command(
                    "sess-rec4",
                    "codex",
                    "gpt-5",
                    "prompt",
                    WorkingCopyMode::InPlace,
                    None,
                    None,
                    true,  // with_recording
                    false, // persist
                    None,
                    Some(Path::new("/tmp/session.sock")), // session_socket_path
                    false,
                )
                .expect("rec4 args");

            let sep_pos = args.iter().position(|a| a == "--").expect("should have --");
            let record_args = &args[..sep_pos];
            assert!(
                record_args.iter().any(|a| a == "--passthrough"),
                "session_socket_path should produce --passthrough in record args, got: {args:?}"
            );
        }

        // 5. with_recording=false — no wrapping at all
        {
            let args = executor
                .get_agent_command(
                    "sess-rec5",
                    "codex",
                    "gpt-5",
                    "prompt",
                    WorkingCopyMode::InPlace,
                    None,
                    None,
                    false, // with_recording
                    false,
                    None,
                    None,
                    false,
                )
                .expect("rec5 args");

            assert!(
                !args.windows(2).any(|w| w == ["agent", "record"]),
                "with_recording=false should NOT wrap in 'agent record', got: {args:?}"
            );
            // Should still have 'agent start'
            assert!(
                args.windows(2).any(|w| w == ["agent", "start"]),
                "should still have 'agent start', got: {args:?}"
            );
        }
    }

    // ────────────────────────────────────────────────────────────────────────
    // Batch 1: acp_vs_native_agent_cli_arg_selection
    // ────────────────────────────────────────────────────────────────────────

    /// Verify that `acp_stdio_launch_command` with different `AgentUiStyle`
    /// values selects the correct CLI arg ("acp" vs native agent type).
    #[cfg(unix)]
    #[test]
    fn acp_vs_native_agent_cli_arg_selection() {
        use ah_domain_types::agent::{
            AcpLaunchCommand, AgentChoice, AgentSoftware, AgentSoftwareBuild,
        };
        use ah_domain_types::task::{AgentOutputConfig, AgentUiStyle, OutputFormat};

        let (_tmp, _guard) = setup_fake_ah_on_path();
        let executor = default_executor();

        let acp_cmd =
            AcpLaunchCommand::from_command_string("mock-agent --scenario foo").expect("parse");

        // Case 1: ACP command + AgentUiStyle::Ah → should use "acp" as agent arg
        {
            let params = crate::task_manager::TaskLaunchParams::builder()
                .starting_point(crate::task_manager::StartingPoint::RepositoryBranch {
                    repository: "https://example.com/repo.git".to_string(),
                    branch: "main".to_string(),
                })
                .working_copy_mode(WorkingCopyMode::InPlace)
                .description("test acp".to_string())
                .agents(vec![AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Claude,
                        version: "latest".to_string(),
                    },
                    model: "sonnet".to_string(),
                    count: 1,
                    settings: Default::default(),
                    display_name: None,
                    acp_stdio_launch_command: Some(acp_cmd.clone()),
                }])
                .task_id("test-acp-1".to_string())
                .output_config(AgentOutputConfig {
                    output_format: OutputFormat::Text,
                    agent_ui_style: AgentUiStyle::Ah,
                    non_interactive: false,
                })
                .build()
                .expect("build acp+ah");

            let model = &params.models()[0];
            let args = executor
                .get_agent_command_with_options(&params, model, default_context())
                .expect("acp+ah args");

            // Should use "acp" as --agent value
            assert!(
                args.windows(2).any(|w| w == ["--agent", "acp"]),
                "AgentUiStyle::Ah + ACP command should use --agent acp, got: {args:?}"
            );
            // Should have --acp-agent-cmd
            assert!(
                args.iter().any(|a| a == "--acp-agent-cmd"),
                "should have --acp-agent-cmd, got: {args:?}"
            );
            // Should have --agent-ui-style ah
            assert!(
                args.windows(2).any(|w| w == ["--agent-ui-style", "ah"]),
                "should have --agent-ui-style ah, got: {args:?}"
            );
        }

        // Case 2: ACP command + AgentUiStyle::Native → should use native agent ("claude")
        {
            let params = crate::task_manager::TaskLaunchParams::builder()
                .starting_point(crate::task_manager::StartingPoint::RepositoryBranch {
                    repository: "https://example.com/repo.git".to_string(),
                    branch: "main".to_string(),
                })
                .working_copy_mode(WorkingCopyMode::InPlace)
                .description("test native".to_string())
                .agents(vec![AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Claude,
                        version: "latest".to_string(),
                    },
                    model: "sonnet".to_string(),
                    count: 1,
                    settings: Default::default(),
                    display_name: None,
                    acp_stdio_launch_command: Some(acp_cmd.clone()),
                }])
                .task_id("test-native-1".to_string())
                .output_config(AgentOutputConfig {
                    output_format: OutputFormat::Text,
                    agent_ui_style: AgentUiStyle::Native,
                    non_interactive: false,
                })
                .build()
                .expect("build acp+native");

            let model = &params.models()[0];
            let args = executor
                .get_agent_command_with_options(&params, model, default_context())
                .expect("acp+native args");

            // Should use "claude" as --agent value (native agent type)
            assert!(
                args.windows(2).any(|w| w == ["--agent", "claude"]),
                "AgentUiStyle::Native should use --agent claude, got: {args:?}"
            );
            // Should NOT have --agent-ui-style (native is default)
            assert!(
                !args.iter().any(|a| a == "--agent-ui-style"),
                "Native UI style should not produce --agent-ui-style, got: {args:?}"
            );
        }

        // Case 3: No ACP command + AgentUiStyle::Ah → still uses native agent
        {
            let params = default_builder()
                .output_config(AgentOutputConfig {
                    output_format: OutputFormat::Text,
                    agent_ui_style: AgentUiStyle::Ah,
                    non_interactive: false,
                })
                .build()
                .expect("build no-acp+ah");

            let model = &params.models()[0];
            let args = executor
                .get_agent_command_with_options(&params, model, default_context())
                .expect("no-acp+ah args");

            // Without acp_stdio_launch_command, should use native agent type even with Ah style
            assert!(
                args.windows(2).any(|w| w == ["--agent", "codex"]),
                "No ACP command should use native agent (codex), got: {args:?}"
            );
            assert!(
                !args.iter().any(|a| a == "--acp-agent-cmd"),
                "No ACP command should not produce --acp-agent-cmd, got: {args:?}"
            );
        }
    }
}
