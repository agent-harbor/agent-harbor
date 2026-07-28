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
use ah_recorder::passthrough_recorder::{ExitStatus, PassthroughRecorderShutdown};
use ah_running_agent::CommandRedirect;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, oneshot};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::paths::default_session_socket_dir;

/// Resolve the effective remote command-exec socket, giving a session-held
/// [`CommandRedirect`] precedence over the legacy
/// `AH_REMOTE_COMMAND_EXEC_SOCKET` environment variable.
///
/// Precedence:
/// 1. `CommandRedirect::Remote { command_exec_socket, .. }` → that socket.
/// 2. `CommandRedirect::Local` (the default) → the env var, when set/non-empty.
/// 3. neither → `None` (local execution).
///
/// This is the single source of truth shared by `create_terminal` and the ACP
/// `fs/*` handlers, so that setting a redirect on the session routes commands
/// and file ops consistently while an unset redirect preserves the historical
/// env-var behavior byte-for-byte.
pub(crate) fn resolve_remote_command_exec_socket(
    redirect: &std::sync::Mutex<CommandRedirect>,
) -> Option<PathBuf> {
    if let Ok(guard) = redirect.lock() {
        if let CommandRedirect::Remote {
            command_exec_socket,
            ..
        } = &*guard
        {
            return Some(command_exec_socket.clone());
        }
    }
    std::env::var_os("AH_REMOTE_COMMAND_EXEC_SOCKET")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Resolve an ACP terminal cwd in the namespace where the command will run.
///
/// Local execution uses `default_cwd` as the workspace root. Remote execution
/// must never forward that client-local root verbatim: real ACP agents commonly
/// echo their launch cwd back as an absolute `terminal/create` cwd. Translate a
/// requested path inside the local workspace into a remote-relative path, and
/// omit the workspace root itself so the daemon applies its configured remote
/// `--workdir`. Absolute paths outside the local workspace remain explicit
/// remote overrides.
fn resolve_terminal_cwd(
    default_cwd: Option<&Path>,
    requested_cwd: Option<&Path>,
    remote: bool,
) -> Option<PathBuf> {
    if remote {
        let requested = requested_cwd?;
        // The remote command-exec daemon runs on a POSIX host (Linux/macOS) and
        // resolves this cwd against its own `--workdir`, so a `/`-rooted path is
        // "absolute" in that namespace regardless of the OS this ACP client runs
        // on. `Path::is_absolute` is host-OS-dependent — on Windows it demands a
        // drive prefix like `C:\`, so a client-workspace path such as
        // `/client/workspace` would be treated as relative and forwarded
        // verbatim instead of relativized. `has_root` keys off the leading root
        // component and is host-OS-independent; on Unix it is identical to the
        // previous `is_absolute` check, preserving that behavior byte-for-byte.
        if requested.has_root() {
            if let Some(default) = default_cwd {
                if let Ok(relative) = requested.strip_prefix(default) {
                    return (!relative.as_os_str().is_empty()).then(|| relative.to_path_buf());
                }
            }
        }
        return Some(requested.to_path_buf());
    }

    match requested_cwd {
        Some(path) if path.is_relative() => {
            default_cwd.map(|base| base.join(path)).or_else(|| Some(path.to_path_buf()))
        }
        Some(path) => Some(path.to_path_buf()),
        None => default_cwd.map(Path::to_path_buf),
    }
}

/// Interpret ACP's `terminal/create` command representation.
///
/// ACP agents may either provide a program plus an explicit argument vector or
/// put a complete shell command line in `command` and leave `args` empty. The
/// latter form must run through a shell: passing it directly to `execve` makes
/// the whole line (including spaces and operators) look like an executable
/// pathname and deterministically fails with `ENOENT`.
fn terminal_command_argv(command: &str, args: &[String]) -> (String, Vec<String>) {
    if args.is_empty() {
        (
            "sh".to_string(),
            vec!["-c".to_string(), command.to_string()],
        )
    } else {
        (command.to_string(), args.to_vec())
    }
}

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

    /// Shutdown handle for the underlying `PassthroughRecorder`, populated once
    /// the recorder has started inside its dedicated thread. Used by
    /// `terminal/kill` (ACP) to terminate the running child WITHOUT releasing
    /// the terminal, so `terminal/output` / `terminal/wait_for_exit` can still
    /// return the recorded exit status afterwards.
    shutdown_handle: Arc<Mutex<Option<PassthroughRecorderShutdown>>>,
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
    /// Session-held command redirect. When [`CommandRedirect::Remote`], the
    /// agent's `terminal/create` commands are routed to the given command-exec
    /// socket instead of the `AH_REMOTE_COMMAND_EXEC_SOCKET` env var. When
    /// [`CommandRedirect::Local`] (the default) `create_terminal` falls back to
    /// the env var, preserving the legacy behavior byte-for-byte.
    ///
    /// Held behind a plain `std::sync::Mutex` (not a tokio mutex) because it is
    /// a tiny, rarely-written value read from both async and dedicated-thread
    /// (`create_terminal`) contexts.
    command_redirect: Arc<std::sync::Mutex<CommandRedirect>>,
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
            command_redirect: Arc::new(std::sync::Mutex::new(CommandRedirect::default())),
        }
    }

    /// Shared handle to this executor's command-redirect slot.
    ///
    /// `AcpAgentSession` grabs this at construction so its
    /// `set_command_redirect` mutates the same slot `create_terminal` reads,
    /// and so the ACP `fs/*` handlers (which also carry the executor) resolve
    /// the same redirect.
    pub fn command_redirect_handle(&self) -> Arc<std::sync::Mutex<CommandRedirect>> {
        Arc::clone(&self.command_redirect)
    }

    /// Resolve the effective remote command-exec socket for command routing.
    ///
    /// Precedence: the session-held [`CommandRedirect`] wins when it is
    /// [`CommandRedirect::Remote`]; otherwise (redirect still `Local`) fall
    /// back to the `AH_REMOTE_COMMAND_EXEC_SOCKET` env var. Returns `None` when
    /// neither is set — the plain local-PTY path.
    fn resolved_remote_socket(&self) -> Option<PathBuf> {
        resolve_remote_command_exec_socket(&self.command_redirect)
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

        // VM support currently maps to the local sandbox KVM flag. Preserve an
        // explicit allow-kvm=false override even when VM support is enabled.
        if sandbox_config.effective_allow_kvm()
            || (sandbox_config.effective_vm() && sandbox_config.allow_kvm != Some(false))
        {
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

    /// Return the completed-command follower grace window.
    #[cfg(test)]
    pub(crate) fn session_socket_grace_period(&self) -> Duration {
        self.config.session_socket_grace_period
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

        // SSH-Remote-Sessions M3/M12: when a remote command-exec socket is
        // active, the agent's ACP `terminal/create` command must execute on the
        // REMOTE host's filesystem via the daemon's command-exec service — NOT
        // in a local PTY. This mirrors the selection hook in
        // `crates/ah-tui/src/record.rs` (the native-exec passthrough path). We
        // connect to that socket below and drive the recorder via
        // `PassthroughRecorder::from_remote_command_exec`.
        //
        // The socket is resolved with the session-held `CommandRedirect` taking
        // precedence over the legacy `AH_REMOTE_COMMAND_EXEC_SOCKET` env var
        // (set by an `ah ssh` / `ah task --remote` in-place RemoteSession). When
        // no redirect has been set the resolution falls back to the env var, so
        // the historical behavior is preserved byte-for-byte.
        let remote_cmd_socket: Option<PathBuf> = self.resolved_remote_socket();

        // A local default cwd is meaningful only to this client process. Do
        // not send it to a remote command-exec daemon: the daemon owns the
        // remote session's resolved `--workdir` and applies that as its default
        // when the request omits cwd. Forward only a cwd the ACP agent actually
        // requested. Relative requested paths stay relative here so the daemon
        // can resolve them against its remote default rather than this
        // client's workspace.
        let effective_cwd = resolve_terminal_cwd(
            self.config.default_cwd.as_deref(),
            cwd,
            remote_cmd_socket.is_some(),
        );

        // Build the effective command and args. For LOCAL execution we may wrap
        // the command with `ah agent sandbox` (Linux). For REMOTE execution the
        // daemon's command-exec service owns process/filesystem isolation on the
        // remote host. Normalize ACP's command-line form before choosing either
        // route so local and remote terminals implement the same semantics.
        let (command, args) = terminal_command_argv(command, args);
        let (effective_command, effective_args) = if remote_cmd_socket.is_some() {
            // The command-exec daemon `exec()`s program+args directly, so the
            // common ACP command-line normalization above is required remotely
            // just as it is for a local PTY.
            (command, args)
        } else {
            self.build_sandboxed_command(&command, &args, cwd)
        };

        let is_sandboxed = self.config.sandbox_config.is_some();

        debug!(
            execution_id = %execution_id,
            original_command = %full_command,
            effective_command = %effective_command,
            sandboxed = is_sandboxed,
            remote = remote_cmd_socket.is_some(),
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
        //
        // SSH-Remote-Sessions M3/M12: when an agent runs a command via ACP
        // `terminal/create` (e.g. Claude via claude-agent-acp), it is intercepted
        // here. If `AH_REMOTE_COMMAND_EXEC_SOCKET` is wired into our process env
        // (an `ah ssh` / `ah task --remote` in-place RemoteSession), the spawn
        // below routes through `PassthroughRecorder::from_remote_command_exec`
        // (the `remote_cmd_socket` branch), so the command executes on the REMOTE
        // host via the daemon's command-exec service — mirroring the native-exec
        // selection hook in `crates/ah-tui/src/record.rs`. Otherwise it runs in a
        // LOCAL `PassthroughRecorder` PTY on this host (the `ah task` local-ACP
        // path, unchanged).
        let recorder_config = ah_recorder::passthrough_recorder::PassthroughRecorderConfig {
            command: effective_command,
            args: effective_args,
            env_vars: env.to_vec(),
            cwd: effective_cwd.clone(),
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

        // Shared slot for the recorder shutdown handle. Populated inside the
        // spawned thread once the recorder is created so `terminal/kill` can
        // request termination of the child without releasing the terminal.
        let shutdown_handle: Arc<Mutex<Option<PassthroughRecorderShutdown>>> =
            Arc::new(Mutex::new(None));
        let shutdown_handle_thread = shutdown_handle.clone();

        // Clone values for the spawned thread
        let exec_id_clone = execution_id.clone();
        let full_cmd_clone = full_command.clone();
        let remote_cmd_socket_clone = remote_cmd_socket.clone();

        // Use a oneshot channel to signal when the recorder has started and socket is ready
        let (ready_tx, ready_rx) = oneshot::channel::<Result<()>>();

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
                // Start the PassthroughRecorder. When a remote command-exec
                // socket is configured, connect to it and forward the command to
                // the daemon's command-exec service (remote execution); otherwise
                // spawn a local PTY. This mirrors `crates/ah-tui/src/record.rs`'s
                // `AH_REMOTE_COMMAND_EXEC_SOCKET` selection hook.
                let recorder_start = match remote_cmd_socket_clone {
                    Some(ref socket_path) => {
                        info!(
                            execution_id = %exec_id_clone,
                            socket = %socket_path.display(),
                            "Routing ACP terminal command to remote command-exec service"
                        );
                        // Use the cross-platform IPC connector (Unix socket on
                        // unix, named pipe on Windows) so this compiles and runs
                        // on every target rather than referencing the unix-only
                        // `tokio::net::UnixStream`.
                        match ah_ipc::connect(socket_path).await {
                            Ok(stream) => {
                                ah_recorder::passthrough_recorder::PassthroughRecorder::from_remote_command_exec(
                                    stream,
                                    recorder_config.clone(),
                                )
                                .await
                            }
                            Err(e) => Err(anyhow::anyhow!(
                                "Failed to connect to remote command-exec socket {}: {}",
                                socket_path.display(),
                                e
                            )),
                        }
                    }
                    None => {
                        ah_recorder::passthrough_recorder::PassthroughRecorder::start(
                            recorder_config.clone(),
                        )
                        .await
                    }
                };
                match recorder_start {
                    Ok(mut recorder) => {
                        // Publish the shutdown handle so `terminal/kill` can
                        // terminate this child without releasing the terminal.
                        *shutdown_handle_thread.lock().await =
                            Some(recorder.shutdown_handle());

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
                                command = %full_cmd_clone,
                                "Terminal execution started successfully"
                            );
                            let _ = ready_tx.send(Ok(()));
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
        let recorder_ready = tokio::time::timeout(Duration::from_secs(5), ready_rx)
            .await
            .context("Timeout waiting for terminal recorder to start")?
            .context("Terminal recorder startup channel closed")?;

        // Check if recorder started successfully
        recorder_ready.context("Terminal recorder failed to start")?;

        // Create terminal handle
        let handle = TerminalHandle {
            execution_id: execution_id.clone(),
            session_socket_path: session_socket_path.clone(),
            command: full_command,
            cwd: effective_cwd,
            running,
            exit_status,
            output_stats,
            output_buffer,
            shutdown_handle,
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

    /// Kill a terminal command WITHOUT releasing the terminal (ACP
    /// `terminal/kill`).
    ///
    /// This terminates the running child (via the recorder's shutdown handle,
    /// which sends SIGTERM / `kill_child`) but intentionally keeps the terminal
    /// in `active_terminals` so the Agent can still call `terminal/output` and
    /// `terminal/wait_for_exit` afterwards, matching the ACP semantics:
    ///
    /// > Kills the terminal command without releasing the terminal. While
    /// > `terminal/release` will also kill the command, this method will keep
    /// > the `TerminalId` valid so it can be used with other methods.
    ///
    /// When the child dies, the recorder's `run()` loop breaks and the executor
    /// thread records the (signal-terminated) exit status into the retained
    /// handle, so a subsequent `wait_for_exit` observes `running == false` and
    /// returns the recorded status.
    ///
    /// Returns `true` if a terminal with `execution_id` existed (whether or not
    /// a shutdown handle was available yet), `false` otherwise.
    pub async fn kill(&self, execution_id: &str) -> bool {
        let handle = match self.get_terminal(execution_id).await {
            Some(handle) => handle,
            None => return false,
        };
        // Request child termination if the recorder has started. The terminal is
        // NOT removed from the map — that is what distinguishes kill from release.
        if let Some(shutdown) = handle.shutdown_handle.lock().await.as_ref() {
            shutdown.shutdown();
            debug!(execution_id = %execution_id, "Killed terminal child (kept terminal)");
        } else {
            debug!(
                execution_id = %execution_id,
                "terminal/kill before recorder start; terminal retained"
            );
        }
        true
    }

    /// Get the number of active terminal executions.
    pub async fn active_count(&self) -> usize {
        self.active_terminals.lock().await.len()
    }

    /// Get the number of terminal executions whose child command is still running.
    pub async fn running_count(&self) -> usize {
        let handles: Vec<_> = self.active_terminals.lock().await.values().cloned().collect();
        let mut count = 0;
        for handle in handles {
            if handle.is_running().await {
                count += 1;
            }
        }
        count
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    // Only called from the `#[cfg(unix)]` tests below (the ones that need a
    // short unix socket dir), so gate the helpers alongside them.
    #[cfg(unix)]
    fn unique_terminal_executor_test_log(test_name: &str) -> PathBuf {
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target/test-logs/ah-agents");
        std::fs::create_dir_all(&log_dir).expect("create ah-agents test log directory");
        log_dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()))
    }

    #[cfg(unix)]
    fn terminal_executor_log_hint(log_path: &Path) -> String {
        let size = std::fs::metadata(log_path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("{} ({size} bytes)", log_path.display())
    }

    // Only called from `#[cfg(unix)]` tests below (the sun_path length
    // constraint the fn asserts is unix-specific), so gate the whole helper
    // on unix and drop the never-reached non-unix branch that used to live
    // inside the body.
    #[cfg(unix)]
    fn test_socket_tempdir() -> tempfile::TempDir {
        let temp_dir = tempfile::Builder::new()
            .prefix("ahte-")
            .tempdir_in("/tmp")
            .expect("Failed to create short socket temp dir");
        let example_socket = temp_dir.path().join("00000000-0000-0000-0000-000000000000.sock");
        assert!(
            example_socket.to_string_lossy().len() < 100,
            "test socket path must fit Unix sun_path: {}",
            example_socket.display()
        );
        temp_dir
    }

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

    #[test]
    fn remote_cwd_translates_client_workspace_paths() {
        let local_workspace = Path::new("/client/workspace");

        assert_eq!(
            resolve_terminal_cwd(Some(local_workspace), None, true),
            None
        );
        assert_eq!(
            resolve_terminal_cwd(Some(local_workspace), Some(local_workspace), true),
            None
        );
        assert_eq!(
            resolve_terminal_cwd(
                Some(local_workspace),
                Some(Path::new("/client/workspace/nested/source")),
                true,
            ),
            Some(PathBuf::from("nested/source"))
        );
        assert_eq!(
            resolve_terminal_cwd(
                Some(local_workspace),
                Some(Path::new("/explicit/remote/path")),
                true,
            ),
            Some(PathBuf::from("/explicit/remote/path"))
        );
        assert_eq!(
            resolve_terminal_cwd(
                Some(local_workspace),
                Some(Path::new("nested/source")),
                false,
            ),
            Some(PathBuf::from("/client/workspace/nested/source"))
        );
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
            running: running.clone(),
            exit_status: Arc::new(Mutex::new(None)),
            output_stats: Arc::new(Mutex::new(None)),
            output_buffer: Arc::new(std::sync::Mutex::new(Vec::new())),
            shutdown_handle: Arc::new(Mutex::new(None)),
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

        // Create a temporary directory for session sockets
        let temp_dir = test_socket_tempdir();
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

        // Create a temporary directory for session sockets
        let temp_dir = test_socket_tempdir();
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

        let temp_dir = test_socket_tempdir();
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

    /// ACP agents such as Grok put a complete shell line in `command` and send
    /// an empty `args` array. It must be interpreted by a shell instead of being
    /// passed to `execve` as one space-containing executable pathname.
    #[cfg(unix)]
    #[tokio::test]
    async fn terminal_command_line_without_args_uses_shell_semantics() {
        let log_path = unique_terminal_executor_test_log("terminal-command-line-shell");
        let command = "printf 'alpha beta\\n' | tr ' ' '_'";
        std::fs::write(&log_path, format!("command={command:?}\n"))
            .unwrap_or_else(|error| panic!("write regression log {}: {error}", log_path.display()));

        let temp_dir = test_socket_tempdir();
        let config = TerminalExecConfig {
            session_socket_dir: temp_dir.path().to_path_buf(),
            sandbox_config: None,
            session_socket_grace_period: Duration::from_millis(100),
            ..Default::default()
        };
        let mut executor = TerminalCommandExecutor::new(config);
        let (execution_id, _) =
            executor.create_terminal(command, &[], None, &[]).await.unwrap_or_else(|error| {
                panic!(
                    "start ACP command line: {error:#}; log={}",
                    terminal_executor_log_hint(&log_path)
                )
            });

        tokio::time::timeout(Duration::from_secs(5), async {
            while executor.is_running(&execution_id).await {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|error| {
            panic!(
                "ACP command line did not exit: {error}; log={}",
                terminal_executor_log_hint(&log_path)
            )
        });

        let output = executor.get_output(&execution_id).await;
        let exit_status = executor.get_exit_status(&execution_id).await;
        std::fs::write(
            &log_path,
            format!("command={command:?}\noutput={output:?}\nexit_status={exit_status:?}\n"),
        )
        .unwrap_or_else(|error| panic!("write regression log {}: {error}", log_path.display()));
        let log_hint = terminal_executor_log_hint(&log_path);

        assert_eq!(
            exit_status.and_then(|status| status.code),
            Some(0),
            "shell command line should exit successfully; log={log_hint}"
        );
        assert!(
            output.replace('\r', "").contains("alpha_beta\n"),
            "shell pipeline output missing; log={log_hint}"
        );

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
        use ah_config_types::sandbox::stable_test_sandbox_config;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        let mut sandbox_config = stable_test_sandbox_config();
        sandbox_config.allow_network = Some(false); // Network disabled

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
        use ah_config_types::sandbox::stable_test_sandbox_config;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        let mut sandbox_config = stable_test_sandbox_config();
        sandbox_config.allow_network = Some(true); // Network enabled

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
        use ah_config_types::sandbox::stable_test_sandbox_config;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        let mut sandbox_config = stable_test_sandbox_config();
        sandbox_config.rw_paths = vec!["/tmp/test".to_string(), "/home/user/work".to_string()];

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
        use ah_config_types::sandbox::stable_test_sandbox_config;
        use std::path::Path;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        let sandbox_config = stable_test_sandbox_config();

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
        use ah_config_types::sandbox::stable_test_sandbox_config;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let session_socket_dir = temp_dir.path().to_path_buf();

        let mut sandbox_config = stable_test_sandbox_config();
        sandbox_config.allow_network = Some(false);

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
