// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal command executor with sandbox enforcement and output capture.
//!
//! This component provides a unified terminal execution layer that can be used across
//! different modes (access point, TUI, etc.). It handles:
//! - Terminal command execution via PassthroughRecorder
//! - Sandbox configuration and enforcement (Linux only)
//! - Session socket management for multi-follower observation
//! - Unique execution ID generation and tracking
//!
//! # Sandbox Enforcement
//!
//! When `sandbox_config` is provided in `TerminalExecConfig`, commands are executed
//! inside a sandboxed environment using Linux namespaces (via `sandbox-core`). The
//! sandbox provides:
//!
//! - Network isolation (loopback only by default, internet via slirp4netns if enabled)
//! - Process isolation via PID namespace
//! - Filesystem isolation with read-only mounts and configurable RW paths
//! - Resource limits via cgroups v2
//!
//! On non-Linux platforms, sandbox configuration is logged but not enforced.
//!
//! # Architecture
//!
//! The TerminalCommandExecutor wraps the PassthroughRecorder from ah-recorder, which
//! handles the low-level PTY management and session socket creation. Since PassthroughRecorder
//! uses non-Send types, each terminal execution runs in its own dedicated thread with
//! its own tokio runtime (similar to the access_point.rs implementation).
//!
//! When sandboxing is enabled on Linux, commands are wrapped with the sandbox process
//! manager which creates the necessary namespaces before executing the command.
//!
//! # Example Usage
//!
//! ```no_run
//! use ah_agents::terminal_executor::{TerminalCommandExecutor, TerminalExecConfig};
//! use std::path::PathBuf;
//! use std::time::Duration;
//!
//! #[tokio::main]
//! async fn main() -> anyhow::Result<()> {
//!     let config = TerminalExecConfig {
//!         session_socket_dir: PathBuf::from("/tmp/sessions"),
//!         sandbox_config: None, // No sandbox - commands run directly
//!         default_cwd: Some(PathBuf::from("/workspace")),
//!         output_byte_limit: Some(4 * 1024 * 1024), // 4 MiB
//!         session_socket_grace_period: Duration::from_secs(5),
//!         pty_cols: 120,
//!         pty_rows: 40,
//!     };
//!
//!     let mut executor = TerminalCommandExecutor::new(config);
//!
//!     // Execute a command
//!     let (execution_id, socket_path) = executor.create_terminal(
//!         "bash",
//!         &["-c".to_string(), "echo Hello".to_string()],
//!         None,
//!         &[],
//!     ).await?;
//!
//!     println!("Terminal started: {} at {}", execution_id, socket_path.display());
//!
//!     // Check if still running
//!     while executor.is_running(&execution_id).await {
//!         tokio::time::sleep(Duration::from_millis(100)).await;
//!     }
//!
//!     // Cleanup
//!     executor.release(&execution_id).await;
//!
//!     Ok(())
//! }
//! ```

use ah_config_types::sandbox::SandboxConfig;
use ah_core::task_manager::OutputStats;
use ah_recorder::passthrough_recorder::ExitStatus;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, oneshot};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::paths::default_session_socket_dir;

/// Configuration for the terminal command executor.
#[derive(Debug, Clone)]
pub struct TerminalExecConfig {
    /// Directory where session socket files will be created.
    /// Each terminal execution creates a unique socket file in this directory.
    pub session_socket_dir: PathBuf,

    /// Sandbox configuration (None = no sandbox enforcement).
    /// When provided, terminal commands are executed with the specified sandbox constraints.
    pub sandbox_config: Option<SandboxConfig>,

    /// Default working directory for terminal commands.
    /// If None, commands use the current working directory of the executor process.
    pub default_cwd: Option<PathBuf>,

    /// Maximum bytes to keep in session socket backlog for late-joining followers.
    /// When None, uses the PassthroughRecorder default (4 MiB).
    pub output_byte_limit: Option<u64>,

    /// Grace period to keep session socket open after command exits.
    /// This allows late-joining followers to retrieve backlog even after completion.
    pub session_socket_grace_period: Duration,

    /// PTY columns (terminal width).
    pub pty_cols: u16,

    /// PTY rows (terminal height).
    pub pty_rows: u16,
}

impl Default for TerminalExecConfig {
    fn default() -> Self {
        Self {
            session_socket_dir: default_session_socket_dir(),
            sandbox_config: None,
            default_cwd: None,
            output_byte_limit: Some(4 * 1024 * 1024), // 4 MiB
            session_socket_grace_period: Duration::from_secs(5),
            pty_cols: 120,
            pty_rows: 40,
        }
    }
}

/// Handle to a running or completed terminal execution.
///
/// This handle provides information about the terminal execution and can be used
/// to check its status or access the session socket for follower connections.
#[derive(Debug, Clone)]
pub struct TerminalHandle {
    /// Unique execution ID (UUID).
    pub execution_id: String,

    /// Path to the session socket for follower connections.
    pub session_socket_path: PathBuf,

    /// The full command being executed (for display purposes).
    pub command: String,

    /// Working directory (if specified).
    pub cwd: Option<PathBuf>,

    /// Child process id when the PTY backend exposes it.
    pub process_id: Option<u32>,

    /// Whether the terminal is still running.
    /// This is updated by the executor when the command exits.
    running: Arc<Mutex<bool>>,

    /// Exit status of the command (available after completion).
    exit_status: Arc<Mutex<Option<ExitStatus>>>,

    /// Output statistics (available after completion).
    /// Contains total output bytes, line count, etc. Note that PTY output
    /// merges stdout/stderr, so stdout_bytes contains combined output.
    output_stats: Arc<Mutex<Option<OutputStats>>>,

    /// Captured output content from the terminal execution.
    /// This buffer is populated in real-time as the command runs.
    output_buffer: Arc<std::sync::Mutex<Vec<u8>>>,
}

impl TerminalHandle {
    /// Check if the terminal is still running.
    pub async fn is_running(&self) -> bool {
        *self.running.lock().await
    }

    /// Get the captured output content as a string.
    /// Returns empty string if output cannot be read or is not valid UTF-8.
    pub fn get_output(&self) -> String {
        self.output_buffer
            .lock()
            .ok()
            .map(|buf| String::from_utf8_lossy(&buf).into_owned())
            .unwrap_or_default()
    }

    /// Get the captured output content as raw bytes.
    pub fn get_output_bytes(&self) -> Vec<u8> {
        self.output_buffer.lock().ok().map(|buf| buf.clone()).unwrap_or_default()
    }
}

/// Executes terminal commands with sandbox enforcement and output capture.
///
/// This component manages multiple concurrent terminal executions, each running
/// in its own dedicated thread with PTY and session socket support.
///
/// # Sandbox Enforcement (Linux)
///
/// When `sandbox_config` is provided in the configuration, commands are automatically
/// wrapped to execute inside a sandboxed environment. On Linux, this uses the
/// `sandbox-core` crate to create namespace isolation (user, mount, PID, network).
///
/// The sandbox provides:
/// - **Network isolation**: Loopback only by default, internet access via slirp4netns
///   when `allow_network` is enabled
/// - **Process isolation**: Separate PID namespace prevents seeing host processes
/// - **Filesystem isolation**: Read-only mounts with configurable RW paths
/// - **Resource limits**: cgroups v2 limits on PIDs, memory, and CPU
///
/// On non-Linux platforms, sandbox configuration is logged but commands execute
/// without sandbox enforcement (sandboxing is not yet supported on other platforms).
pub struct TerminalCommandExecutor {
    config: TerminalExecConfig,
    active_terminals: Arc<Mutex<HashMap<String, TerminalHandle>>>,
}

impl TerminalCommandExecutor {
    /// Create a new terminal command executor with the given configuration.
    pub fn new(config: TerminalExecConfig) -> Self {
        // Ensure the session socket directory exists
        if let Err(e) = std::fs::create_dir_all(&config.session_socket_dir) {
            warn!(
                dir = %config.session_socket_dir.display(),
                error = %e,
                "Failed to create session socket directory"
            );
        }

        Self {
            config,
            active_terminals: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Build command and arguments for sandbox-wrapped execution (Linux only).
    ///
    /// When sandbox_config is provided on Linux, this wraps the original command
    /// to execute inside a sandboxed environment using the `ah agent sandbox` CLI.
    /// This approach ensures proper namespace isolation while maintaining PTY support
    /// through PassthroughRecorder.
    ///
    /// On non-Linux platforms or when sandbox_config is None, returns the original
    /// command and arguments unchanged.
    ///
    /// # Arguments
    ///
    /// * `command` - The original command to execute
    /// * `args` - The original arguments
    /// * `cwd` - Working directory for sandbox execution
    ///
    /// # Returns
    ///
    /// A tuple of (effective_command, effective_args) for PassthroughRecorder.
    #[cfg(target_os = "linux")]
    fn build_sandboxed_command(
        &self,
        command: &str,
        args: &[String],
        cwd: Option<&Path>,
    ) -> (String, Vec<String>) {
        let sandbox_config = match &self.config.sandbox_config {
            Some(cfg) => cfg,
            None => {
                // No sandbox config - return original command unchanged
                return (command.to_string(), args.to_vec());
            }
        };

        info!(
            command = %command,
            allow_network = sandbox_config.effective_allow_network(),
            "Wrapping command for sandbox execution"
        );

        // Find the `ah` binary path
        // First try to find it via which, then fall back to assuming it's in PATH
        let ah_binary = which::which("ah")
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "ah".to_string());

        // Build sandbox arguments
        // We add `--fs-snapshots disable` because the workspace is already prepared at the
        // agent session level. Per-command sandbox execution should only enforce network/process
        // isolation, not re-prepare workspace snapshots which is expensive and causes timeouts.
        let mut sandbox_args = vec![
            "agent".to_string(),
            "sandbox".to_string(),
            "--type".to_string(),
            "local".to_string(),
            "--fs-snapshots".to_string(),
            "disable".to_string(),
        ];

        // Add network flag if enabled
        if sandbox_config.effective_allow_network() {
            sandbox_args.push("--allow-network".to_string());
            sandbox_args.push("yes".to_string());
        }

        // Add container support if enabled
        if sandbox_config.effective_containers() {
            sandbox_args.push("--allow-containers".to_string());
            sandbox_args.push("yes".to_string());
        }

        // Add KVM support if enabled
        if sandbox_config.effective_allow_kvm() {
            sandbox_args.push("--allow-kvm".to_string());
            sandbox_args.push("yes".to_string());
        }

        // Add RW paths if configured
        for rw_path in &sandbox_config.rw_paths {
            sandbox_args.push("--mount-rw".to_string());
            sandbox_args.push(rw_path.clone());
        }

        // Add working directory RW mount (to allow writes in the working directory)
        if let Some(dir) = cwd {
            sandbox_args.push("--mount-rw".to_string());
            sandbox_args.push(dir.to_string_lossy().to_string());
        } else if let Some(ref default_cwd) = self.config.default_cwd {
            sandbox_args.push("--mount-rw".to_string());
            sandbox_args.push(default_cwd.to_string_lossy().to_string());
        }

        // Add overlay paths if configured
        for overlay_path in &sandbox_config.overlay_paths {
            sandbox_args.push("--overlay".to_string());
            sandbox_args.push(overlay_path.clone());
        }

        // Add tmpfs size if configured
        if let Some(ref tmpfs_size) = sandbox_config.tmpfs_size {
            sandbox_args.push("--tmpfs-size".to_string());
            sandbox_args.push(tmpfs_size.clone());
        }

        // Add command separator and the actual command
        sandbox_args.push("--".to_string());
        sandbox_args.push(command.to_string());
        sandbox_args.extend(args.iter().cloned());

        debug!(
            ah_binary = %ah_binary,
            sandbox_args = ?sandbox_args,
            "Built sandbox-wrapped command"
        );

        (ah_binary, sandbox_args)
    }

    /// Non-Linux fallback: returns original command unchanged.
    ///
    /// Sandbox enforcement is not yet supported on non-Linux platforms.
    /// When sandbox_config is provided, a warning is logged.
    #[cfg(not(target_os = "linux"))]
    fn build_sandboxed_command(
        &self,
        command: &str,
        args: &[String],
        _cwd: Option<&Path>,
    ) -> (String, Vec<String>) {
        if self.config.sandbox_config.is_some() {
            warn!(
                command = %command,
                "Sandbox configuration provided but sandboxing is not supported on this platform. \
                 Command will execute without sandbox enforcement."
            );
        }
        (command.to_string(), args.to_vec())
    }

    /// Check if sandboxing is enabled for this executor.
    pub fn is_sandboxed(&self) -> bool {
        self.config.sandbox_config.is_some()
    }

    /// Get a reference to the sandbox configuration, if any.
    pub fn sandbox_config(&self) -> Option<&SandboxConfig> {
        self.config.sandbox_config.as_ref()
    }

    /// Execute a terminal command.
    ///
    /// This spawns the command in a dedicated thread with a PassthroughRecorder,
    /// creates a session socket for follower connections, and returns the execution ID
    /// and socket path.
    ///
    /// # Arguments
    ///
    /// * `command` - The command to execute (e.g., "bash", "python3")
    /// * `args` - Arguments to pass to the command
    /// * `cwd` - Working directory (None = use default from config)
    /// * `env` - Environment variables to set (KEY=VALUE pairs)
    ///
    /// # Returns
    ///
    /// A tuple of (execution_id, session_socket_path) that can be used to:
    /// - Track the execution status
    /// - Connect followers to observe the terminal output
    /// - Generate follower commands for downstream clients
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The session socket directory doesn't exist and can't be created
    /// - The PassthroughRecorder fails to start
    /// - The session socket file can't be created
    pub async fn create_terminal(
        &mut self,
        command: &str,
        args: &[String],
        cwd: Option<&Path>,
        env: &[(String, String)],
    ) -> Result<(String, PathBuf)> {
        // Generate unique execution ID
        let execution_id = Uuid::new_v4().to_string();

        // Create session socket path
        let session_socket_path =
            self.config.session_socket_dir.join(format!("{}.sock", execution_id));

        // Build full command string for display (original command, not wrapped)
        let full_command = if args.is_empty() {
            command.to_string()
        } else {
            format!("{} {}", command, args.join(" "))
        };

        // Determine working directory
        let effective_cwd =
            cwd.map(|p| p.to_path_buf()).or_else(|| self.config.default_cwd.clone());

        // Build the effective command and args, potentially wrapping for sandbox
        // On Linux with sandbox_config, this wraps the command with `ah agent sandbox`
        let (effective_command, effective_args) = self.build_sandboxed_command(command, args, cwd);

        let is_sandboxed = self.config.sandbox_config.is_some();

        debug!(
            execution_id = %execution_id,
            original_command = %full_command,
            effective_command = %effective_command,
            sandboxed = is_sandboxed,
            cwd = ?effective_cwd,
            socket_path = %session_socket_path.display(),
            "Creating terminal execution"
        );

        // Create output buffer to capture terminal output for programmatic retrieval.
        // This is separate from the session socket backlog and can be read even after completion.
        let output_buffer = Arc::new(std::sync::Mutex::new(Vec::new()));
        let output_buffer_for_recorder = output_buffer.clone();

        // Create PassthroughRecorder config
        // Note: We import ah_recorder types here. The ah-recorder dependency
        // must be added to Cargo.toml
        let recorder_config = ah_recorder::passthrough_recorder::PassthroughRecorderConfig {
            command: effective_command,
            args: effective_args,
            env_vars: env.to_vec(),
            session_socket_path: Some(session_socket_path.clone()),
            pty_cols: self.config.pty_cols,
            pty_rows: self.config.pty_rows,
            out_file: None, // No file recording, only session socket
            session_socket_grace_period_ms: self.config.session_socket_grace_period.as_millis()
                as u64,
            session_socket_max_bytes: self.config.output_byte_limit.unwrap_or(4 * 1024 * 1024)
                as usize,
            output_buffer: Some(output_buffer_for_recorder),
            ..Default::default()
        };

        // Create running flag shared between executor and spawned thread
        let running = Arc::new(Mutex::new(true));
        let running_thread = running.clone();

        // Create exit status and output stats shared between executor and spawned thread
        let exit_status = Arc::new(Mutex::new(None));
        let exit_status_thread = exit_status.clone();
        let output_stats = Arc::new(Mutex::new(None));
        let output_stats_thread = output_stats.clone();

        // Clone values for the spawned thread
        let exec_id_clone = execution_id.clone();
        let full_cmd_clone = full_command.clone();
        let cwd_clone = effective_cwd.clone();

        // Use a oneshot channel to signal when the recorder has started and socket is ready
        let (ready_tx, ready_rx) = oneshot::channel::<Result<Option<u32>>>();

        // Spawn PassthroughRecorder in a dedicated thread with its own runtime.
        // PassthroughRecorder uses non-Send types internally, so it cannot be spawned
        // with tokio::spawn in the multi-threaded runtime. This matches the approach
        // used in access_point.rs (lines 527-612).
        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    error!(
                        execution_id = %exec_id_clone,
                        error = %e,
                        "Failed to create runtime for terminal executor"
                    );
                    let _ = ready_tx.send(Err(anyhow::anyhow!("Failed to create runtime: {}", e)));
                    return;
                }
            };

            rt.block_on(async {
                // Change to working directory if specified
                if let Some(ref dir) = cwd_clone {
                    if let Err(e) = std::env::set_current_dir(dir) {
                        warn!(
                            execution_id = %exec_id_clone,
                            cwd = %dir.display(),
                            error = %e,
                            "Failed to set working directory for terminal execution"
                        );
                    }
                }

                // Start the PassthroughRecorder
                match ah_recorder::passthrough_recorder::PassthroughRecorder::start(
                    recorder_config.clone(),
                )
                .await
                {
                    Ok(mut recorder) => {
                        let process_id = recorder.process_id();
                        // Verify the session socket is ready.
                        // On Unix, IpcListener creates a socket file on disk, so
                        // we verify it exists. On Windows, IpcListener creates a
                        // named pipe which has no file — if
                        // PassthroughRecorder::start() succeeded, the pipe is
                        // already listening.
                        let socket_ready =
                            if let Some(ref socket_path) = recorder_config.session_socket_path {
                                if cfg!(windows) {
                                    debug!(
                                        execution_id = %exec_id_clone,
                                        socket_path = %socket_path.display(),
                                        pipe_name = %ah_ipc::to_pipe_name(socket_path),
                                        "Session named pipe ready (bind succeeded)"
                                    );
                                    true
                                } else if socket_path.exists() {
                                    debug!(
                                        execution_id = %exec_id_clone,
                                        socket_path = %socket_path.display(),
                                        "Session socket file verified to exist"
                                    );
                                    true
                                } else {
                                    error!(
                                        execution_id = %exec_id_clone,
                                        socket_path = %socket_path.display(),
                                        "Session socket file does not exist after recorder start"
                                    );
                                    false
                                }
                            } else {
                                true
                            };

                        if socket_ready {
                            info!(
                                execution_id = %exec_id_clone,
                                process_id = ?process_id,
                                command = %full_cmd_clone,
                                "Terminal execution started successfully"
                            );
                            let _ = ready_tx.send(Ok(process_id));
                        } else {
                            let _ = ready_tx
                                .send(Err(anyhow::anyhow!("Session socket file not created")));
                            return;
                        }

                        // Run the recorder until the command exits
                        match recorder.run().await {
                            Ok(result) => {
                                info!(
                                    execution_id = %exec_id_clone,
                                    exit_code = ?result.exit_status.code,
                                    total_output_bytes = result.stats.total_output_bytes,
                                    total_lines = result.stats.total_lines,
                                    "Terminal execution completed"
                                );
                                // Capture the exit status
                                *exit_status_thread.lock().await = Some(result.exit_status);

                                // Convert recording stats to OutputStats
                                // Note: PTY output combines stdout/stderr, so we report all bytes
                                // as stdout_bytes (cannot distinguish in PTY mode)
                                *output_stats_thread.lock().await = Some(OutputStats {
                                    stdout_bytes: result.stats.total_output_bytes,
                                    stderr_bytes: 0, // PTY merges stdout/stderr
                                    total_lines: result.stats.total_lines,
                                    estimated_tokens: None, // Token estimation not implemented yet
                                });
                            }
                            Err(e) => {
                                warn!(
                                    execution_id = %exec_id_clone,
                                    error = %e,
                                    "Terminal execution error"
                                );
                                // Even on error, we might have partial exit status
                                // Leave it as None if we don't have it
                            }
                        }

                        // Mark as not running (but keep in active_terminals so exit status can be retrieved)
                        // The terminal is only removed when release() is called
                        *running_thread.lock().await = false;

                        debug!(
                            execution_id = %exec_id_clone,
                            "Terminal execution completed, waiting for release()"
                        );
                    }
                    Err(e) => {
                        error!(
                            execution_id = %exec_id_clone,
                            command = %full_cmd_clone,
                            error = %e,
                            "Failed to start terminal execution"
                        );
                        let _ = ready_tx.send(Err(e));
                    }
                }
            });
        });

        // Wait for the recorder to start and socket to be created (with async timeout)
        let process_id = tokio::time::timeout(Duration::from_secs(5), ready_rx)
            .await
            .context("Timeout waiting for terminal recorder to start")?
            .context("Terminal recorder startup channel closed")?;

        // Check if recorder started successfully
        let process_id = process_id.context("Terminal recorder failed to start")?;

        // Create terminal handle
        let handle = TerminalHandle {
            execution_id: execution_id.clone(),
            session_socket_path: session_socket_path.clone(),
            command: full_command,
            cwd: effective_cwd,
            process_id,
            running,
            exit_status,
            output_stats,
            output_buffer,
        };

        // Store in active terminals
        self.active_terminals.lock().await.insert(execution_id.clone(), handle);

        Ok((execution_id, session_socket_path))
    }

    /// Get a terminal handle by execution ID.
    ///
    /// Returns None if no terminal with the given ID exists.
    pub async fn get_terminal(&self, execution_id: &str) -> Option<TerminalHandle> {
        self.active_terminals.lock().await.get(execution_id).cloned()
    }

    /// Check if a terminal is still running.
    ///
    /// Returns false if the terminal doesn't exist or has exited.
    pub async fn is_running(&self, execution_id: &str) -> bool {
        if let Some(handle) = self.get_terminal(execution_id).await {
            handle.is_running().await
        } else {
            false
        }
    }

    /// Release a terminal execution.
    ///
    /// This removes the terminal from the active terminals map. If the terminal
    /// is still running, it will continue in the background until it exits naturally.
    ///
    /// Note: This does NOT kill the terminal process. The PassthroughRecorder thread
    /// will clean up automatically when the command exits.
    pub async fn release(&mut self, execution_id: &str) {
        if self.active_terminals.lock().await.remove(execution_id).is_some() {
            debug!(
                execution_id = %execution_id,
                "Released terminal execution"
            );
        }
    }

    /// Terminate a running terminal execution.
    ///
    /// This is intentionally separate from `release()`: callers use this when
    /// they need the supervised process to stop, then continue reading captured
    /// output and exit status until the recorder observes process exit.
    pub async fn terminate(&self, execution_id: &str) -> Result<()> {
        let handle = self
            .get_terminal(execution_id)
            .await
            .ok_or_else(|| anyhow::anyhow!("terminal execution '{execution_id}' not found"))?;
        let pid = handle.process_id.ok_or_else(|| {
            anyhow::anyhow!("terminal execution '{execution_id}' has no process id")
        })?;

        terminate_process(pid)?;
        debug!(
            execution_id = %execution_id,
            pid,
            "Requested terminal process termination"
        );
        Ok(())
    }

    /// Get the number of active terminal executions.
    pub async fn active_count(&self) -> usize {
        self.active_terminals.lock().await.len()
    }

    /// Get all active terminal execution IDs.
    pub async fn active_execution_ids(&self) -> Vec<String> {
        self.active_terminals.lock().await.keys().cloned().collect()
    }

    /// Get the exit status of a terminal execution.
    ///
    /// Returns None if:
    /// - The terminal doesn't exist
    /// - The terminal is still running
    /// - The command exited with an error before capturing the exit status
    pub async fn get_exit_status(&self, execution_id: &str) -> Option<ExitStatus> {
        if let Some(handle) = self.get_terminal(execution_id).await {
            *handle.exit_status.lock().await
        } else {
            None
        }
    }

    /// Get the output statistics of a terminal execution.
    ///
    /// Returns `Some(OutputStats)` after the command completes, containing:
    /// - `stdout_bytes`: Total bytes of PTY output (stdout and stderr combined, as PTY merges them)
    /// - `stderr_bytes`: Always 0 (PTY cannot distinguish stderr from stdout)
    /// - `total_lines`: Number of newlines seen in the output
    /// - `estimated_tokens`: None (token estimation not yet implemented)
    ///
    /// Returns None if:
    /// - The terminal doesn't exist
    /// - The terminal is still running
    /// - An error occurred before stats could be captured
    pub async fn get_output_stats(&self, execution_id: &str) -> Option<OutputStats> {
        if let Some(handle) = self.get_terminal(execution_id).await {
            handle.output_stats.lock().await.clone()
        } else {
            None
        }
    }

    /// Get the captured output content of a terminal execution as a string.
    ///
    /// This returns the accumulated output that has been captured from the PTY.
    /// The output is available in real-time (can be called while terminal is running)
    /// and persists after the terminal exits.
    ///
    /// Returns empty string if:
    /// - The terminal doesn't exist
    /// - Output cannot be read (lock contention)
    /// - Output is not valid UTF-8 (lossy conversion returns partial content)
    pub async fn get_output(&self, execution_id: &str) -> String {
        if let Some(handle) = self.get_terminal(execution_id).await {
            handle.get_output()
        } else {
            String::new()
        }
    }
}

#[cfg(unix)]
fn terminate_process(pid: u32) -> Result<()> {
    let status = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .context(format!("failed to execute kill for process {pid}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "kill failed for process {pid} with status {status}"
        ))
    }
}

#[cfg(not(unix))]
fn terminate_process(pid: u32) -> Result<()> {
    std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .status()
        .context(format!("failed to execute taskkill for process {pid}"))
        .and_then(|status| {
            if status.success() {
                Ok(())
            } else {
                Err(anyhow::anyhow!(
                    "taskkill failed for process {pid} with status {status}"
                ))
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Verifies default config has expected PTY size and limits.
    #[tokio::test]
    async fn test_terminal_executor_config_default() {
        let config = TerminalExecConfig::default();
        assert_eq!(config.pty_cols, 120);
        assert_eq!(config.pty_rows, 40);
        assert_eq!(config.session_socket_grace_period, Duration::from_secs(5));
        assert_eq!(config.output_byte_limit, Some(4 * 1024 * 1024));
    }

    /// Verifies executor creation with zero active count.
    #[tokio::test]
    async fn test_terminal_executor_creation() {
        let config = TerminalExecConfig {
            session_socket_dir: std::env::temp_dir().join("test-sessions"),
            ..Default::default()
        };

        let executor = TerminalCommandExecutor::new(config.clone());
        assert_eq!(executor.active_count().await, 0);

        // Cleanup
        let _ = std::fs::remove_dir_all(&config.session_socket_dir);
    }

    /// Verifies terminal handle running state tracking.
    #[tokio::test]
    async fn test_terminal_handle_running_state() {
        let running = Arc::new(Mutex::new(true));
        let handle = TerminalHandle {
            execution_id: "test-123".to_string(),
            session_socket_path: PathBuf::from("/tmp/test.sock"),
            command: "echo test".to_string(),
            cwd: None,
            process_id: Some(12345),
            running: running.clone(),
            exit_status: Arc::new(Mutex::new(None)),
            output_stats: Arc::new(Mutex::new(None)),
            output_buffer: Arc::new(std::sync::Mutex::new(Vec::new())),
        };

        assert!(handle.is_running().await);

        *running.lock().await = false;
        assert!(!handle.is_running().await);
    }

    /// Verifies exit code 0 captured correctly.
    /// Requires Unix PTY support (PassthroughRecorder uses Unix domain sockets and PTY).
    #[cfg(unix)]
    #[tokio::test]
    async fn test_terminal_executor_exit_code_capture() {
        use std::fs;
        use tempfile::TempDir;

        // Create a temporary directory for session sockets
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        let config = TerminalExecConfig {
            session_socket_dir: session_socket_dir.clone(),
            session_socket_grace_period: Duration::from_millis(100),
            ..Default::default()
        };

        let mut executor = TerminalCommandExecutor::new(config);

        // Execute a simple command that exits with code 0
        let (execution_id, _socket_path) = executor
            .create_terminal("sh", &["-c".to_string(), "exit 0".to_string()], None, &[])
            .await
            .expect("Failed to create terminal");

        // Wait for command to complete
        let mut attempts = 0;
        while executor.is_running(&execution_id).await && attempts < 50 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            attempts += 1;
        }

        // Verify command has exited
        assert!(
            !executor.is_running(&execution_id).await,
            "Command should have exited"
        );

        // Get exit status
        let handle = executor.get_terminal(&execution_id).await.unwrap();
        assert!(
            handle.process_id.is_some(),
            "child process id should be captured for supervised native agents"
        );
        let exit_status = executor.get_exit_status(&execution_id).await;
        assert!(exit_status.is_some(), "Exit status should be captured");
        let status = exit_status.unwrap();
        assert_eq!(status.code, Some(0), "Exit code should be 0");

        // Cleanup
        executor.release(&execution_id).await;
        let _ = fs::remove_dir_all(&session_socket_dir);
    }

    /// Verifies non-zero exit code captured correctly.
    /// Requires Unix PTY support (PassthroughRecorder uses Unix domain sockets and PTY).
    #[cfg(unix)]
    #[tokio::test]
    async fn test_terminal_executor_get_exit_status() {
        use std::fs;
        use tempfile::TempDir;

        // Create a temporary directory for session sockets
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        let config = TerminalExecConfig {
            session_socket_dir: session_socket_dir.clone(),
            session_socket_grace_period: Duration::from_millis(100),
            ..Default::default()
        };

        let mut executor = TerminalCommandExecutor::new(config);

        // Test non-zero exit code
        let (execution_id, _socket_path) = executor
            .create_terminal("sh", &["-c".to_string(), "exit 42".to_string()], None, &[])
            .await
            .expect("Failed to create terminal");

        // Wait for command to complete
        let mut attempts = 0;
        while executor.is_running(&execution_id).await && attempts < 50 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            attempts += 1;
        }

        // Get exit status
        let exit_status = executor.get_exit_status(&execution_id).await;
        assert!(exit_status.is_some(), "Exit status should be captured");
        let status = exit_status.unwrap();
        assert_eq!(status.code, Some(42), "Exit code should be 42");

        // Test get_exit_status for non-existent execution
        let non_existent_status = executor.get_exit_status("non-existent-id").await;
        assert!(
            non_existent_status.is_none(),
            "Should return None for non-existent execution"
        );

        // Test get_output_stats - should now return actual stats
        let output_stats = executor.get_output_stats(&execution_id).await;
        assert!(
            output_stats.is_some(),
            "Output stats should be populated after command execution"
        );
        let stats = output_stats.unwrap();
        // Exit 42 produces no output, so bytes and lines should be minimal/zero
        // But we still verify the stats structure is populated
        assert_eq!(
            stats.stderr_bytes, 0,
            "stderr_bytes should be 0 (PTY merges stdout/stderr)"
        );

        // Cleanup
        executor.release(&execution_id).await;
        let _ = fs::remove_dir_all(&session_socket_dir);
    }

    /// Verifies a caller can terminate a supervised PTY process before natural exit.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_terminal_executor_terminate_running_process() {
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        let config = TerminalExecConfig {
            session_socket_dir: session_socket_dir.clone(),
            session_socket_grace_period: Duration::from_millis(100),
            ..Default::default()
        };
        let mut executor = TerminalCommandExecutor::new(config);

        let (execution_id, _socket_path) = executor
            .create_terminal(
                "sh",
                &["-c".to_string(), "printf ready; sleep 30".to_string()],
                None,
                &[],
            )
            .await
            .expect("Failed to create terminal");

        let mut attempts = 0;
        while !executor.get_output(&execution_id).await.contains("ready") && attempts < 50 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            attempts += 1;
        }
        assert!(
            executor.get_output(&execution_id).await.contains("ready"),
            "command should have started before termination"
        );

        executor
            .terminate(&execution_id)
            .await
            .expect("terminate should signal child process");

        let mut attempts = 0;
        while executor.is_running(&execution_id).await && attempts < 50 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            attempts += 1;
        }

        assert!(
            !executor.is_running(&execution_id).await,
            "command should stop after terminate"
        );

        executor.release(&execution_id).await;
        let _ = std::fs::remove_dir_all(&session_socket_dir);
    }

    // Note: Full integration tests for TerminalCommandExecutor with actual
    // PassthroughRecorder execution should be in integration tests, not unit tests,
    // as they require spawning real processes and platform IPC endpoints.

    // =========================================================================
    // Sandbox Integration Tests
    // =========================================================================

    /// Requires Unix PTY support (PassthroughRecorder uses Unix domain sockets and PTY).
    #[cfg(unix)]
    #[tokio::test]
    async fn test_terminal_executor_no_sandbox_when_none() {
        // Test that commands execute without modification when sandbox_config is None
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        // Create executor without sandbox config
        let config = TerminalExecConfig {
            session_socket_dir: session_socket_dir.clone(),
            sandbox_config: None, // No sandboxing
            session_socket_grace_period: Duration::from_millis(100),
            ..Default::default()
        };

        let mut executor = TerminalCommandExecutor::new(config);

        // Verify that sandboxing is not enabled
        assert!(
            !executor.is_sandboxed(),
            "Executor should not be sandboxed when sandbox_config is None"
        );
        assert!(
            executor.sandbox_config().is_none(),
            "sandbox_config() should return None"
        );

        // Execute a command and verify it runs successfully
        let (execution_id, _socket_path) = executor
            .create_terminal(
                "sh",
                &["-c".to_string(), "echo hello".to_string()],
                None,
                &[],
            )
            .await
            .expect("Failed to create terminal");

        // Wait for command to complete
        let mut attempts = 0;
        while executor.is_running(&execution_id).await && attempts < 50 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            attempts += 1;
        }

        // Verify command completed successfully
        let exit_status = executor.get_exit_status(&execution_id).await;
        assert!(exit_status.is_some(), "Exit status should be captured");
        assert_eq!(
            exit_status.unwrap().code,
            Some(0),
            "Command should exit with code 0"
        );

        // Cleanup
        executor.release(&execution_id).await;
    }

    #[tokio::test]
    async fn test_build_sandboxed_command_no_config() {
        // Test that build_sandboxed_command returns original command when no sandbox config
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        let config = TerminalExecConfig {
            session_socket_dir,
            sandbox_config: None,
            ..Default::default()
        };

        let executor = TerminalCommandExecutor::new(config);

        let (cmd, args) = executor.build_sandboxed_command("echo", &["hello".to_string()], None);

        assert_eq!(cmd, "echo", "Command should be unchanged without sandbox");
        assert_eq!(
            args,
            vec!["hello".to_string()],
            "Args should be unchanged without sandbox"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_build_sandboxed_command_with_config() {
        // Test that build_sandboxed_command wraps command when sandbox config is present
        use ah_config_types::sandbox::SandboxConfig;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        let sandbox_config = SandboxConfig {
            allow_network: Some(false), // Network disabled
            ..Default::default()
        };

        let config = TerminalExecConfig {
            session_socket_dir,
            sandbox_config: Some(sandbox_config),
            ..Default::default()
        };

        let executor = TerminalCommandExecutor::new(config);

        assert!(
            executor.is_sandboxed(),
            "Executor should be sandboxed when sandbox_config is Some"
        );

        let (cmd, args) = executor.build_sandboxed_command("echo", &["hello".to_string()], None);

        // On Linux with sandbox config, command should be wrapped
        // The command should be "ah" (or full path to ah)
        assert!(
            cmd.ends_with("ah") || cmd == "ah",
            "Command should be 'ah' binary, got: {}",
            cmd
        );

        // Args should contain sandbox subcommand and the original command
        assert!(
            args.contains(&"agent".to_string()),
            "Args should contain 'agent': {:?}",
            args
        );
        assert!(
            args.contains(&"sandbox".to_string()),
            "Args should contain 'sandbox': {:?}",
            args
        );
        assert!(
            args.contains(&"--".to_string()),
            "Args should contain '--' separator: {:?}",
            args
        );
        assert!(
            args.contains(&"echo".to_string()),
            "Args should contain original command 'echo': {:?}",
            args
        );
        assert!(
            args.contains(&"hello".to_string()),
            "Args should contain original arg 'hello': {:?}",
            args
        );

        // Should NOT have --allow-network flag since we set it to false
        assert!(
            !args.windows(2).any(|w| w == ["--allow-network", "yes"]),
            "Args should not have --allow-network yes when disabled: {:?}",
            args
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_build_sandboxed_command_with_network_enabled() {
        // Test that network flag is passed when allow_network is true
        use ah_config_types::sandbox::SandboxConfig;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        let sandbox_config = SandboxConfig {
            allow_network: Some(true), // Network enabled
            ..Default::default()
        };

        let config = TerminalExecConfig {
            session_socket_dir,
            sandbox_config: Some(sandbox_config),
            ..Default::default()
        };

        let executor = TerminalCommandExecutor::new(config);

        let (_cmd, args) =
            executor.build_sandboxed_command("curl", &["https://example.com".to_string()], None);

        // Should have --allow-network yes flag
        let has_network_flag = args.windows(2).any(|w| w == ["--allow-network", "yes"]);
        assert!(
            has_network_flag,
            "Args should have --allow-network yes when network is enabled: {:?}",
            args
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_build_sandboxed_command_with_rw_paths() {
        // Test that RW paths are passed correctly
        use ah_config_types::sandbox::SandboxConfig;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        let sandbox_config = SandboxConfig {
            rw_paths: vec!["/tmp/test".to_string(), "/home/user/work".to_string()],
            ..Default::default()
        };

        let config = TerminalExecConfig {
            session_socket_dir,
            sandbox_config: Some(sandbox_config),
            ..Default::default()
        };

        let executor = TerminalCommandExecutor::new(config);

        let (_cmd, args) = executor.build_sandboxed_command("ls", &[], None);

        // Should have --mount-rw flags for each path
        let mount_rw_count = args.iter().filter(|a| *a == "--mount-rw").count();
        assert!(
            mount_rw_count >= 2,
            "Should have at least 2 --mount-rw flags for configured paths: {:?}",
            args
        );

        assert!(
            args.contains(&"/tmp/test".to_string()),
            "Should contain /tmp/test path: {:?}",
            args
        );
        assert!(
            args.contains(&"/home/user/work".to_string()),
            "Should contain /home/user/work path: {:?}",
            args
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_build_sandboxed_command_with_cwd() {
        // Test that working directory is added as RW mount
        use ah_config_types::sandbox::SandboxConfig;
        use std::path::Path;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        let sandbox_config = SandboxConfig::default();

        let config = TerminalExecConfig {
            session_socket_dir,
            sandbox_config: Some(sandbox_config),
            ..Default::default()
        };

        let executor = TerminalCommandExecutor::new(config);

        let cwd = Path::new("/workspace/project");
        let (_cmd, args) = executor.build_sandboxed_command("ls", &[], Some(cwd));

        // Should have --mount-rw flag for the working directory
        assert!(
            args.contains(&"/workspace/project".to_string()),
            "Should contain working directory as RW mount: {:?}",
            args
        );
    }

    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn test_build_sandboxed_command_non_linux_fallback() {
        // Test that on non-Linux platforms, sandbox config is ignored with a warning
        use ah_config_types::sandbox::SandboxConfig;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        let sandbox_config = SandboxConfig {
            allow_network: Some(false),
            ..Default::default()
        };

        let config = TerminalExecConfig {
            session_socket_dir,
            sandbox_config: Some(sandbox_config),
            ..Default::default()
        };

        let executor = TerminalCommandExecutor::new(config);

        // Even with sandbox config, is_sandboxed should return true
        // but the command should not be wrapped
        assert!(
            executor.is_sandboxed(),
            "is_sandboxed() should return true when sandbox_config is Some"
        );

        let (cmd, args) = executor.build_sandboxed_command("echo", &["hello".to_string()], None);

        // On non-Linux, command should be unchanged (sandboxing not supported)
        assert_eq!(cmd, "echo", "On non-Linux, command should be unchanged");
        assert_eq!(
            args,
            vec!["hello".to_string()],
            "On non-Linux, args should be unchanged"
        );
    }

    // Note: The following test requires the `ah` binary to be available in PATH
    // and is an integration test that actually executes a sandboxed command.
    // It should be run manually or as part of the full integration test suite.
    //
    // #[cfg(target_os = "linux")]
    // #[tokio::test]
    // #[ignore] // Run with: cargo test -- --ignored
    // async fn test_terminal_executor_sandbox_enforcement() {
    //     // This test verifies that commands actually execute inside a sandbox
    //     // when sandbox_config is provided. It requires the `ah` binary.
    //     //
    //     // To verify sandbox enforcement, we check that:
    //     // 1. Network is isolated (can't reach external hosts)
    //     // 2. Process is in a new namespace
    //     //
    //     // See the ah-agents integration tests for full e2e sandbox tests.
    // }
}
