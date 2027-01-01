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
//!         ah_binary: None, // the first `ah` on PATH runs `ah sandbox`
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
//!     // Cleanup. `release` only succeeds once the command's physical
//!     // retirement is confirmed; a timeout keeps the terminal for a retry.
//!     executor.release(&execution_id).await?;
//!
//!     Ok(())
//! }
//! ```

use ah_config_types::sandbox::SandboxConfig;
use ah_core::task_manager::OutputStats;
use ah_recorder::passthrough_recorder::{
    ExitStatus, PassthroughRecorderShutdown, RecordingRetirement,
};
use ah_running_agent::CommandRedirect;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, oneshot, watch};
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

/// Why a terminal command cannot get the sandbox its configuration asks for:
/// on the platform `os`, or because it runs on a `remote` host. `None` where
/// `ah sandbox` wraps it.
fn terminal_sandbox_unavailable(os: &str, remote: bool) -> Option<String> {
    if remote {
        return Some("a command on a remote host runs outside this host's sandbox".into());
    }
    (os != "linux").then(|| format!("terminal commands cannot be confined on {os} yet"))
}

/// Configuration for the terminal command executor.
#[derive(Debug, Clone)]
pub struct TerminalExecConfig {
    /// Directory where session socket files will be created.
    /// Each terminal execution creates a unique socket file in this directory.
    pub session_socket_dir: PathBuf,

    /// Sandbox configuration (None = no sandbox enforcement).
    /// When provided, terminal commands are executed with the specified sandbox constraints,
    /// and refused where that is not possible (any platform but Linux, a remote host).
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

    /// The `ah` executable whose `ah sandbox` runs a sandboxed command.
    ///
    /// `None` resolves the first `ah` on `PATH` when the command is built. A
    /// caller that must run a specific build (a test exercising the binary built
    /// from its own checkout, not whichever `ah` the user installed) names it
    /// here. Ignored when `sandbox_config` is `None`.
    pub ah_binary: Option<PathBuf>,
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
            ah_binary: None,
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

    /// Monotonic recorder lifecycle. The initial `Starting` state lets a kill
    /// synchronize with shutdown-handle publication, while retained watch values
    /// prevent missed completion wakeups for already-exited terminals.
    lifecycle: watch::Receiver<TerminalLifecycle>,

    /// Retained ownership of the recorder worker. The lifecycle watch above
    /// reports *observed command state* (what `terminal/kill` and
    /// `terminal/wait_for_exit` need); this reports *physical cleanup
    /// evidence* (what `terminal/release` needs). They are deliberately
    /// separate: a published exit status is not proof that the owned process
    /// tree, capture tasks and follower socket were actually retired.
    ownership: Arc<TerminalOwnership>,
}

#[derive(Debug, Clone)]
enum TerminalLifecycle {
    Starting,
    Running(PassthroughRecorderShutdown),
    Finished(ExitStatus),
    Failed(Arc<str>),
}

/// Ownership outlives any single create/release RPC. A deadline only limits the
/// caller's wait; it never detaches the worker or erases its cleanup obligation.
#[derive(Debug, Default)]
struct TerminalOwnership {
    /// Latched so a stop requested before the recorder published its control
    /// handle still reaches that same recorder when publication happens.
    stop_requested: AtomicBool,
    /// Latched by the worker when a startup failure left nothing to retire and
    /// nothing to retry: the recorder was never constructed, no shutdown handle
    /// was ever published, and `retry_failed_start_retirement` recognised no
    /// cleanup capability in the typed error. It is stored *before* the worker
    /// returns, so `create_terminal` can classify the failure without racing
    /// the worker thread's exit.
    ///
    /// This is deliberately not a claim that the failed launch had no external
    /// effects — it is a claim that this terminal retains no capability that
    /// could ever act on them.
    start_left_nothing_to_retry: AtomicBool,
    shutdown: std::sync::Mutex<Option<PassthroughRecorderShutdown>>,
    worker: std::sync::Mutex<TerminalWorker>,
    /// Component-test seam that holds the real worker thread open after its
    /// runtime is gone, so a bounded release can be observed timing out
    /// against a still-owned worker. Never compiled into production.
    #[cfg(test)]
    completion_gate: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

#[derive(Debug, Default)]
struct TerminalWorker {
    thread: Option<std::thread::JoinHandle<Result<RecordingRetirement>>>,
    outcome: Option<Result<RecordingRetirement, String>>,
}

impl TerminalOwnership {
    fn request_stop(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
        // This private slot has no multi-field invariant; recover a poisoned
        // lock so an earlier panic cannot disable the retained stop capability.
        let shutdown = self.shutdown.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(shutdown) = shutdown.as_ref() {
            shutdown.shutdown();
        }
    }

    /// Record that this terminal's worker failed before the recorder existed
    /// and carried no cleanup capability, so no later attempt can change its
    /// outcome. See [`Self::start_left_nothing_to_retry`].
    fn mark_start_left_nothing_to_retry(&self) {
        self.start_left_nothing_to_retry.store(true, Ordering::SeqCst);
    }

    /// Whether this terminal is a tombstone: its worker has given up before
    /// allocating a recorder and retains nothing that a retry could act on.
    fn start_left_nothing_to_retry(&self) -> bool {
        self.start_left_nothing_to_retry.load(Ordering::SeqCst)
    }

    /// Publish the recorder's control handle, honouring a stop that was
    /// requested while startup was still in flight.
    fn publish_shutdown(&self, shutdown: PassthroughRecorderShutdown) {
        let mut slot = self.shutdown.lock().unwrap_or_else(|error| error.into_inner());
        if self.stop_requested.load(Ordering::SeqCst) {
            shutdown.shutdown();
        }
        *slot = Some(shutdown);
    }

    /// `Ok(None)` means the worker is still owned and running — explicitly not
    /// cleanup evidence. `Ok(Some(_))` is the joined worker's own retirement
    /// report; an `Err` keeps the terminal because cleanup stays unconfirmed.
    fn joined_outcome(&self) -> Result<Option<RecordingRetirement>> {
        let mut worker = self
            .worker
            .lock()
            .map_err(|_| anyhow::anyhow!("Terminal worker lock poisoned"))?;
        if worker.outcome.is_none()
            && worker.thread.as_ref().is_some_and(|thread| thread.is_finished())
        {
            if let Some(thread) = worker.thread.take() {
                worker.outcome = Some(match thread.join() {
                    Ok(result) => result.map_err(|error| format!("{error:#}")),
                    Err(_) => {
                        Err("Terminal recorder worker panicked; cleanup is unconfirmed".into())
                    }
                });
            }
        }
        match &worker.outcome {
            Some(Ok(retirement)) => Ok(Some(*retirement)),
            Some(Err(error)) => {
                anyhow::bail!("Terminal worker failed; cleanup remains unconfirmed: {error}")
            }
            None => Ok(None),
        }
    }

    // `#[cfg(test)]` alone is not enough: the single caller,
    // `terminal_kill_synchronizes_with_shutdown_handle_publication`, is itself
    // `#[cfg(unix)]`, so on a Windows test build this compiles with no callers
    // and trips the `-D warnings` clippy gate with `method is never used`.
    // Gate it exactly as its caller is gated.
    //
    /// Ownership for a hand-built fixture handle that never spawned a recorder
    /// worker. `create_terminal` always registers its worker before the handle
    /// becomes reachable, so this state cannot occur in production.
    #[cfg(all(test, unix))]
    fn unowned() -> Self {
        let ownership = Self::default();
        ownership.worker.lock().expect("fresh terminal worker lock").outcome =
            Some(Ok(RecordingRetirement::NoCommandRemaining));
        ownership
    }
}

/// Cancelling a startup future requests cleanup even before the recorder has
/// published its control handle. The registered lifecycle remains discoverable.
struct TerminalStartupGuard(Option<Arc<TerminalOwnership>>);

impl Drop for TerminalStartupGuard {
    fn drop(&mut self) {
        if let Some(ownership) = &self.0 {
            ownership.request_stop();
        }
    }
}

/// Backstop for the worker paths that never reach `recorder.run()`: the
/// terminal must not stay "running" forever when startup failed.
struct TerminalWorkerRunningGuard(Arc<Mutex<bool>>);

impl Drop for TerminalWorkerRunningGuard {
    fn drop(&mut self) {
        // Only ever dropped after the worker's runtime has been dropped, so
        // this cannot block a thread from inside a tokio runtime.
        *self.0.blocking_lock() = false;
    }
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

    /// Request termination and wait until all final terminal state is visible.
    ///
    /// The lifecycle watch deliberately covers recorder startup as well as
    /// completion. A kill that observes `Starting` waits for either a shutdown
    /// handle or a terminal startup failure instead of returning a transient
    /// "handle unavailable" error.
    pub(crate) async fn kill(&self) -> Result<ExitStatus> {
        let mut lifecycle = self.lifecycle.clone();
        let mut shutdown_requested = false;

        loop {
            match lifecycle.borrow().clone() {
                TerminalLifecycle::Starting => {}
                TerminalLifecycle::Running(shutdown) => {
                    if !shutdown_requested {
                        shutdown.shutdown();
                        shutdown_requested = true;
                    }
                }
                TerminalLifecycle::Finished(exit_status) => {
                    return Ok(exit_status);
                }
                TerminalLifecycle::Failed(error) => {
                    return Err(anyhow::anyhow!("terminal recorder failed: {error}"));
                }
            }

            lifecycle
                .changed()
                .await
                .context("Terminal recorder stopped without publishing a final lifecycle state")?;
        }
    }

    // `#[cfg(test)]` alone is not enough: the single caller,
    // `terminal_kill_confirms_completion_and_keeps_terminal_state`, is itself
    // `#[cfg(unix)]`, so on a Windows test build this compiles with no callers
    // and trips the `-D warnings` clippy gate with `method is never used`.
    // Gate it exactly as its caller is gated.
    #[cfg(all(test, unix))]
    async fn wait_for_completion(&self) -> Result<ExitStatus> {
        let mut lifecycle = self.lifecycle.clone();
        loop {
            match lifecycle.borrow().clone() {
                TerminalLifecycle::Finished(exit_status) => return Ok(exit_status),
                TerminalLifecycle::Failed(error) => {
                    return Err(anyhow::anyhow!("terminal recorder failed: {error}"));
                }
                TerminalLifecycle::Starting | TerminalLifecycle::Running(_) => {}
            }

            lifecycle
                .changed()
                .await
                .context("Terminal recorder stopped without publishing a final lifecycle state")?;
        }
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
    /// Component-test seam that parks the real recorder worker between
    /// allocation and shutdown-handle publication, so startup cancellation can
    /// be exercised at that exact point. Never compiled into production.
    #[cfg(test)]
    startup_gate: Option<(
        Arc<tokio::sync::Notify>,
        std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    )>,
    /// Component-test seam that parks the real recorder worker immediately
    /// after it reports a startup failure, so the create side can be observed
    /// waking on that report while the worker has made no further progress.
    /// Never compiled into production.
    #[cfg(test)]
    startup_failure_gate: Option<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
    /// Component-test seam that bounds the deadline of the public
    /// [`Self::release`] (the one the ACP `terminal/release` handler calls), so
    /// a dispatcher test can observe a release whose retirement is unconfirmed
    /// without waiting out the production deadline. Never compiled into
    /// production.
    #[cfg(test)]
    release_timeout_override: Option<Duration>,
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

impl Drop for TerminalCommandExecutor {
    fn drop(&mut self) {
        // Best-effort cancellation only: explicit release still owns the waited
        // proof. A lost caller must not leave an indefinite command untouched.
        if let Ok(terminals) = self.active_terminals.try_lock() {
            for handle in terminals.values() {
                handle.ownership.request_stop();
            }
        }
    }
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
            #[cfg(test)]
            startup_gate: None,
            #[cfg(test)]
            startup_failure_gate: None,
            #[cfg(test)]
            release_timeout_override: None,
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
    /// to execute inside a sandboxed environment using the `ah sandbox` CLI.
    /// This approach ensures proper namespace isolation while maintaining PTY support
    /// through PassthroughRecorder.
    ///
    /// When sandbox_config is None, returns the original command and arguments unchanged.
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

        // The configured `ah`, else the first one on PATH, else a bare `ah` the
        // spawn resolves (and reports as not found).
        let ah_binary = match &self.config.ah_binary {
            Some(path) => path.to_string_lossy().to_string(),
            None => which::which("ah")
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| "ah".to_string()),
        };

        // Build sandbox arguments
        // We add `--fs-snapshots disable` because the workspace is already prepared at the
        // agent session level. Per-command sandbox execution should only enforce network/process
        // isolation, not re-prepare workspace snapshots which is expensive and causes timeouts.
        //
        // The subcommand is the top-level `ah sandbox` (`specs/CLI/sandbox.md`);
        // the hidden `ah agent sandbox` alias was removed in af473ca23, and an
        // `ah` without it rejects the whole command line with exit code 2.
        let mut sandbox_args = vec![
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

        // The paths below are the configuration's, not a user's command line
        // (`ah_cli::sandbox_selection::SandboxOverrideArgs::configured_paths`).
        sandbox_args.push("--configured-paths".to_string());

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

    /// Returns the original command unchanged: [`Self::create_terminal`] has
    /// refused one that asks for a sandbox, which only Linux applies.
    #[cfg(not(target_os = "linux"))]
    fn build_sandboxed_command(
        &self,
        command: &str,
        args: &[String],
        _cwd: Option<&Path>,
    ) -> (String, Vec<String>) {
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
    /// - The configuration asks for a sandbox that cannot be applied here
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

        // Refused before anything is started: a caller that configured a
        // sandbox would otherwise believe that the command is confined.
        if self.config.sandbox_config.is_some() {
            if let Some(why) =
                terminal_sandbox_unavailable(std::env::consts::OS, remote_cmd_socket.is_some())
            {
                anyhow::bail!("sandbox_field_not_enforced: {why}, so the command was not run");
            }
        }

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
        // the command with `ah sandbox` (Linux). For REMOTE execution the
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
            // ACP `terminal/release` must be able to prove the command was
            // physically retired, not merely that recording finalized. This is
            // the strict branch: the recorder reports typed retirement
            // evidence and a release timeout keeps the running worker.
            require_confirmed_retirement: true,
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
        // Backstop for worker paths that never reach `recorder.run()`.
        let running_guard_slot = running.clone();
        // Explicit clear on the completion path, so a `kill` that returns on
        // the published final status already observes `running == false`.
        let running_completion = running.clone();
        let running_for_spawn_failure = running.clone();

        // Create exit status and output stats shared between executor and spawned thread
        let exit_status = Arc::new(Mutex::new(None));
        let exit_status_thread = exit_status.clone();
        let output_stats = Arc::new(Mutex::new(None));
        let output_stats_thread = output_stats.clone();
        let (lifecycle_tx, lifecycle) = watch::channel(TerminalLifecycle::Starting);

        // Retained recorder ownership, independent of the observable lifecycle.
        let ownership = Arc::new(TerminalOwnership::default());
        let thread_ownership = ownership.clone();
        // Cancelling this future before startup completes must still request
        // cleanup of whatever the worker already allocated.
        let mut startup_guard = TerminalStartupGuard(Some(ownership.clone()));

        // Clone values for the spawned thread
        let exec_id_clone = execution_id.clone();
        let full_cmd_clone = full_command.clone();
        let remote_cmd_socket_clone = remote_cmd_socket.clone();

        // Create terminal handle and register ownership BEFORE the worker can
        // allocate anything and before the first cancellable await below. A
        // failed or cancelled create must leave a discoverable, releasable id
        // rather than an untracked process.
        let handle = TerminalHandle {
            execution_id: execution_id.clone(),
            session_socket_path: session_socket_path.clone(),
            command: full_command,
            cwd: effective_cwd,
            running,
            exit_status,
            output_stats,
            output_buffer,
            lifecycle,
            ownership: ownership.clone(),
        };
        self.active_terminals.lock().await.insert(execution_id.clone(), handle);

        // Use a oneshot channel to signal when the recorder has started and socket is ready
        let (ready_tx, ready_rx) = oneshot::channel::<Result<()>>();

        #[cfg(test)]
        let startup_gate = self.startup_gate.take();
        #[cfg(test)]
        let startup_failure_gate = self.startup_failure_gate.take();

        // Spawn PassthroughRecorder in a dedicated thread with its own runtime.
        // PassthroughRecorder uses non-Send types internally, so it cannot be spawned
        // with tokio::spawn in the multi-threaded runtime. This matches the approach
        // used in access_point.rs (lines 527-612).
        //
        // The worker's return value is its retirement evidence: `release` joins
        // this thread rather than trusting the observed exit status.
        let worker = std::thread::Builder::new()
            .name(format!("terminal-{execution_id}"))
            .spawn(move || -> Result<RecordingRetirement> {
            let _running_guard = TerminalWorkerRunningGuard(running_guard_slot);
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    error!(
                        execution_id = %exec_id_clone,
                        error = %e,
                        "Failed to create runtime for terminal executor"
                    );
                    let error = anyhow::anyhow!("Failed to create runtime: {}", e);
                    lifecycle_tx.send_replace(TerminalLifecycle::Failed(Arc::<str>::from(
                        error.to_string(),
                    )));
                    let _ = ready_tx.send(Err(error));
                    // No recorder was constructed, so nothing was allocated.
                    return Ok(RecordingRetirement::NoCommandRemaining);
                }
            };

            let result = rt.block_on(async {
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
                let mut recorder = match recorder_start {
                    Ok(recorder) => recorder,
                    Err(error) => {
                        error!(
                            execution_id = %exec_id_clone,
                            command = %full_cmd_clone,
                            error = %error,
                            "Failed to start terminal execution"
                        );
                        lifecycle_tx.send_replace(TerminalLifecycle::Failed(Arc::<str>::from(
                            format!("{error:#}"),
                        )));
                        // Classify the failure BEFORE reporting readiness. The
                        // awaiting `create_terminal` wakes on that report and
                        // immediately inspects this latch, so latching after
                        // the send would race the create's own error path and
                        // intermittently leave the registration behind. The
                        // classification is deliberately the side-effect-free
                        // predicate: `retry_failed_start_retirement` retires as
                        // a side effect of answering, so calling it here would
                        // consume the capability the loop below still drives.
                        let carries_capability =
                            ah_recorder::passthrough_recorder::failed_start_carries_retirement_capability(
                                &error,
                            );
                        if !carries_capability {
                            // Nothing was retired, and nothing remains that
                            // could be: the recorder was never constructed, no
                            // shutdown handle was ever published, and this
                            // worker is about to return an error that no later
                            // attempt can change.
                            thread_ownership.mark_start_left_nothing_to_retry();
                        }
                        let _ = ready_tx.send(Err(anyhow::anyhow!(
                            "Terminal recorder failed to start: {error:#}"
                        )));
                        #[cfg(test)]
                        if let Some(gate) = startup_failure_gate {
                            let _ = gate.into_inner().unwrap_or_else(|error| error.into_inner()).recv();
                        }
                        if !carries_capability {
                            return Err(error);
                        }
                        // Reporting a startup failure is not cleanup: the typed
                        // error can still retain an allocated process/Job. Retry
                        // through that exact capability until it is retired,
                        // and never claim retirement for an error that carries
                        // no supported cleanup capability.
                        loop {
                            match ah_recorder::passthrough_recorder::retry_failed_start_retirement(
                                &error,
                            ) {
                                Some(Ok(())) => {
                                    return Ok(RecordingRetirement::NoCommandRemaining);
                                }
                                Some(Err(cleanup_error)) => {
                                    warn!(
                                        execution_id = %exec_id_clone,
                                        %cleanup_error,
                                        "Terminal startup cleanup remains pending"
                                    );
                                    tokio::time::sleep(Duration::from_millis(100)).await;
                                }
                                None => {
                                    // Unreachable while the two functions agree
                                    // on the same error set. Fail closed rather
                                    // than claim a retirement that never ran:
                                    // the terminal keeps its id and reports
                                    // cleanup as unconfirmed.
                                    error!(
                                        execution_id = %exec_id_clone,
                                        "Terminal startup cleanup capability vanished between \
                                         classification and retry"
                                    );
                                    return Err(error);
                                }
                            }
                        }
                    }
                };

                #[cfg(test)]
                if let Some((reached, resume)) = startup_gate {
                    reached.notify_one();
                    let _ = resume.into_inner().unwrap_or_else(|error| error.into_inner()).recv();
                }

                // Publish the shutdown handle before reporting startup.
                // A lifecycle waiter that arrived in `Starting` cannot
                // miss this transition even if completion follows at once.
                // `publish_shutdown` additionally applies any stop that was
                // requested while this startup was still in flight.
                thread_ownership.publish_shutdown(recorder.shutdown_handle());
                lifecycle_tx.send_replace(TerminalLifecycle::Running(recorder.shutdown_handle()));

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
                    if ready_tx.send(Ok(())).is_err() {
                        // The caller was cancelled while startup was publishing
                        // readiness. The allocated command is this worker's to
                        // retire; it must not survive the cancelled create.
                        thread_ownership.request_stop();
                    }
                } else {
                    lifecycle_tx.send_replace(TerminalLifecycle::Failed(Arc::<str>::from(
                        "session socket file was not created",
                    )));
                    let _ = ready_tx.send(Err(anyhow::anyhow!("Session socket file not created")));
                    // Do not return: the recorder already allocated the command,
                    // so run it to its confirmed retirement after stopping it.
                    thread_ownership.request_stop();
                }

                // Run the recorder until the command exits
                match recorder.run().await {
                    Ok(result) => {
                        info!(
                            execution_id = %exec_id_clone,
                            exit_code = ?result.exit_status.code,
                            total_output_bytes = result.stats.total_output_bytes,
                            total_lines = result.stats.total_lines,
                            retirement = ?result.retirement,
                            "Terminal execution completed"
                        );
                        if let Some(error) = &result.recording_error {
                            warn!(
                                execution_id = %exec_id_clone,
                                %error,
                                "Terminal capture failed; owned command cleanup completed separately"
                            );
                        }
                        // Capture the exit status
                        let completed_exit_status = result.exit_status;
                        *exit_status_thread.lock().await = Some(completed_exit_status);

                        // Convert recording stats to OutputStats
                        // Note: PTY output combines stdout/stderr, so we report all bytes
                        // as stdout_bytes (cannot distinguish in PTY mode)
                        *output_stats_thread.lock().await = Some(OutputStats {
                            stdout_bytes: result.stats.total_output_bytes,
                            stderr_bytes: 0, // PTY merges stdout/stderr
                            total_lines: result.stats.total_lines,
                            estimated_tokens: None, // Token estimation not implemented yet
                        });

                        // Publish only after every completion field is
                        // observable. `send_replace` retains the value
                        // for waiters that subscribe after this point.
                        *running_completion.lock().await = false;
                        // Branch on the retirement evidence, not on `run()`
                        // being `Ok`. Under `require_confirmed_retirement` a
                        // remote transport EOF returns `Ok` carrying
                        // `RemoteUnconfirmed { command_exit_observed: false }`
                        // — the command may still be alive. Reporting that as
                        // a finished terminal would silently lose the session.
                        if matches!(
                            result.retirement,
                            RecordingRetirement::RemoteUnconfirmed {
                                command_exit_observed: false
                            }
                        ) {
                            lifecycle_tx.send_replace(TerminalLifecycle::Failed(Arc::<str>::from(
                                format!(
                                    "terminal command exit is unconfirmed ({:?})",
                                    result.retirement
                                ),
                            )));
                        } else {
                            lifecycle_tx
                                .send_replace(TerminalLifecycle::Finished(completed_exit_status));
                        }
                        Ok(result.retirement)
                    }
                    Err(e) => {
                        warn!(
                            execution_id = %exec_id_clone,
                            error = %e,
                            "Terminal execution error"
                        );
                        // A recorder error cannot be represented as a
                        // successful ACP terminal exit. Wake every
                        // waiter with the concrete failure instead.
                        *running_completion.lock().await = false;
                        lifecycle_tx
                            .send_replace(TerminalLifecycle::Failed(Arc::<str>::from(e.to_string())));
                        Err(e)
                    }
                }
            });

            debug!(
                execution_id = %exec_id_clone,
                "Terminal execution completed, waiting for release()"
            );
            // Drop the runtime before the worker can be joined as retired:
            // owned reactor resources and cancelled socket tasks are gone.
            drop(rt);
            #[cfg(test)]
            if let Some(gate) =
                thread_ownership.completion_gate.lock().unwrap_or_else(|e| e.into_inner()).take()
            {
                let _ = gate.recv();
            }
            result
        });

        let worker = match worker {
            Ok(worker) => worker,
            Err(error) => {
                // No worker ran, hence no recorder/process/socket allocation.
                ownership
                    .worker
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Terminal worker lock poisoned"))?
                    .outcome = Some(Ok(RecordingRetirement::NoCommandRemaining));
                *running_for_spawn_failure.lock().await = false;
                return Err(error).context("Failed to spawn terminal recorder worker");
            }
        };
        ownership
            .worker
            .lock()
            .map_err(|_| anyhow::anyhow!("Terminal worker lock poisoned"))?
            .thread = Some(worker);

        // Wait for the recorder to start and socket to be created (with async timeout)
        let started = tokio::time::timeout(Duration::from_secs(5), ready_rx)
            .await
            .context("Timeout waiting for terminal recorder to start")
            .and_then(|received| received.context("Terminal recorder startup channel closed"))
            .and_then(|ready| ready.context("Terminal recorder failed to start"));

        if let Err(error) = started {
            // This call is returning an error, so the caller never learns the
            // id and nothing will ever release it. When the worker latched
            // that its startup left nothing to retire and nothing to retry,
            // the registration is a tombstone — no worker, no shutdown handle,
            // and every future release would report the same unconfirmed
            // result — so repeated failing creates would grow
            // `active_terminals` for the lifetime of the session. Drop exactly
            // that case.
            //
            // Every other failure keeps its id registered, because the worker
            // may still be running and may still own an allocated command; a
            // startup timeout is the motivating example. Dropping a tombstone
            // is also not a retirement claim: a remote command-exec launch
            // that failed after the daemon already spawned something is not
            // retired by this, and this terminal never held a capability that
            // could have retired it.
            if ownership.start_left_nothing_to_retry() {
                self.active_terminals.lock().await.remove(&execution_id);
                warn!(
                    execution_id = %execution_id,
                    "Discarded the registration of a terminal whose startup left nothing to retire"
                );
            }
            return Err(error);
        }

        // Startup completed, so cancellation can no longer be in flight.
        startup_guard.0 = None;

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

    /// Release a terminal after command exit, joined capture/followers, and
    /// qualified local descendant cleanup (ACP `terminal/release`).
    ///
    /// This is NOT whole-session obligation discharge or crash-safe allocation
    /// proof: it is exactly the evidence the joined recorder worker reports.
    /// Errors and timeouts keep the terminal id and its ownership for
    /// inspection and any available retry. Repeated successful releases are
    /// idempotent, and releasing an unknown id is a no-op.
    pub async fn release(&mut self, execution_id: &str) -> Result<()> {
        let timeout = Duration::from_secs(15);
        #[cfg(test)]
        let timeout = self.release_timeout_override.unwrap_or(timeout);
        self.release_with_timeout(execution_id, timeout).await
    }

    async fn release_with_timeout(&mut self, execution_id: &str, timeout: Duration) -> Result<()> {
        let Some(handle) = self.get_terminal(execution_id).await else {
            return Ok(());
        };
        let retirement = Self::stop_and_join(&handle, timeout).await?;
        // Branch on the retirement evidence itself. A worker that merely
        // returned `Ok` can still be reporting an unretired remote command.
        anyhow::ensure!(
            retirement.permits_command_release(),
            "Terminal command cleanup is unconfirmed ({retirement:?}); ownership retained"
        );
        self.active_terminals.lock().await.remove(execution_id);
        debug!(
            execution_id = %execution_id,
            ?retirement,
            "Released terminal execution"
        );
        Ok(())
    }

    /// Request a stop and wait for the ACTUAL owned worker to report its
    /// retirement. The deadline bounds only this wait: the worker, its
    /// recorder and its cleanup obligation are always retained, so a later
    /// attempt resumes against the same capability instead of a replacement.
    async fn stop_and_join(
        handle: &TerminalHandle,
        timeout: Duration,
    ) -> Result<RecordingRetirement> {
        handle.ownership.request_stop();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(retirement) = handle.ownership.joined_outcome()? {
                return Ok(retirement);
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "Terminal retirement timed out; original worker and cleanup ownership retained"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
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
    /// Returns only after the recorder publishes the terminal's final status.
    /// Missing terminals and recorder failures are returned to the ACP
    /// dispatcher instead of being acknowledged as successful kills.
    pub async fn kill(&self, execution_id: &str) -> Result<ExitStatus> {
        let handle = self
            .get_terminal(execution_id)
            .await
            .with_context(|| format!("Terminal {execution_id} does not exist"))?;
        let was_running = handle.is_running().await;
        let exit_status = handle.kill().await?;

        debug!(
            execution_id = %execution_id,
            was_running,
            exit_code = ?exit_status.code,
            "Terminal child stopped (kept terminal)"
        );
        Ok(exit_status)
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

// `pub(crate)` so the ACP dispatcher tests in `acp_session` can drive the same
// real listening workload through `terminal/release`.
#[cfg(test)]
pub(crate) mod retirement_test_support {
    use super::*;
    use std::io::Write;

    /// Opt-in marker for [`terminal_workload_fixture`]. Without it the fixture
    /// returns immediately, so `--run-ignored all` can never hang on it.
    pub(crate) const WORKLOAD_FIXTURE_ENV: &str = "AH_TERMINAL_WORKLOAD_FIXTURE";

    /// Fully qualified libtest name of [`terminal_workload_fixture`] within
    /// this crate's `--lib` test binary. A drift here makes the child exit
    /// immediately, which [`TerminalWorkload::start`] reports as an exited
    /// workload together with its captured output.
    const WORKLOAD_FIXTURE_TEST: &str =
        "terminal_executor::retirement_test_support::terminal_workload_fixture";

    /// The child half of [`TerminalWorkload`]: a real, long-lived process that
    /// owns a listening TCP socket, announces its PID and port, and then
    /// blocks until the recorder terminates it.
    ///
    /// It is `#[ignore]`d so an ordinary run never executes it, and it returns
    /// at once unless the parent explicitly asked for it through
    /// [`WORKLOAD_FIXTURE_ENV`].
    #[test]
    #[serial_test::parallel(env)]
    #[ignore = "child-process fixture spawned by the terminal retirement tests"]
    fn terminal_workload_fixture() {
        if std::env::var_os(WORKLOAD_FIXTURE_ENV).is_none() {
            return;
        }
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
            .expect("terminal workload listening socket");
        let port = listener.local_addr().expect("terminal workload socket address").port();
        let mut stdout = std::io::stdout().lock();
        // The leading newline separates the announcement from libtest's own
        // unterminated `test <name> ... ` progress prefix.
        writeln!(stdout, "\nTERMINAL_READY {} {port}", std::process::id())
            .expect("announce the terminal workload");
        stdout.flush().expect("flush the terminal workload announcement");
        drop(stdout);
        // Hold the socket for as long as this process lives; the recorder owns
        // that lifetime and is what the retirement tests are measuring.
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }

    /// Command line that re-executes THIS test binary as the fixture workload.
    ///
    /// The workload has to be a real process that holds a kernel socket on
    /// Windows, Linux and macOS alike. Re-executing the test binary is the
    /// only such program guaranteed to exist on all three: an interpreter is
    /// not (`python3` is absent from minimal Linux images and from a macOS
    /// without the Command Line Tools), and [`TerminalWorkload::start`]
    /// panics rather than skips when the program is missing.
    pub(crate) fn workload_argv() -> (String, Vec<String>) {
        let exe =
            std::env::current_exe().expect("test binary path for the terminal fixture workload");
        (
            exe.display().to_string(),
            vec![
                "--exact".into(),
                WORKLOAD_FIXTURE_TEST.into(),
                "--ignored".into(),
                "--nocapture".into(),
                "--test-threads=1".into(),
            ],
        )
    }

    /// A real terminal workload, not a third-party agent substitute. It holds
    /// a kernel socket indefinitely, until the recorder terminates the process.
    pub(crate) struct TerminalWorkload {
        pub handle: TerminalHandle,
        pub pid: u32,
        pub port: u16,
        log: std::fs::File,
        log_path: PathBuf,
    }

    impl TerminalWorkload {
        pub async fn start(executor: &mut TerminalCommandExecutor, name: &str) -> Self {
            let log_dir =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-agents");
            std::fs::create_dir_all(&log_dir).expect("create terminal test logs");
            let log_path = log_dir.join(format!("{name}-{}.log", Uuid::new_v4()));
            let mut log = std::fs::File::create(&log_path).expect("create unique terminal log");
            let (program, args) = workload_argv();
            let created = executor
                .create_terminal(
                    &program,
                    &args,
                    None,
                    &[(WORKLOAD_FIXTURE_ENV.to_string(), "1".to_string())],
                )
                .await;
            let (id, _) = match created {
                Ok(created) => created,
                Err(error) => {
                    writeln!(log, "startup failed: {error:#}").unwrap();
                    for id in executor.active_execution_ids().await {
                        writeln!(log, "cleanup {id}: {:?}", executor.release(&id).await).unwrap();
                    }
                    panic!(
                        "terminal startup failed: {} ({} bytes)",
                        log_path.display(),
                        log.metadata().map(|m| m.len()).unwrap_or(0)
                    );
                }
            };
            let handle = executor.get_terminal(&id).await.expect("owned terminal handle");
            let mut fixture = Self {
                handle,
                pid: 0,
                port: 0,
                log,
                log_path,
            };
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            let (pid, port) = loop {
                let output = fixture.handle.get_output();
                // The announcement is located by marker rather than by line
                // start: the fixture is a libtest binary, so its own
                // `test <name> ... ` progress prefix shares the line. Requiring
                // the terminating newline is what proves the PID and port were
                // captured whole rather than mid-write, and `split_whitespace`
                // absorbs the `\r` a PTY's ONLCR adds.
                let announcement = output
                    .split_once("TERMINAL_READY ")
                    .and_then(|(_, rest)| rest.split_once('\n'))
                    .map(|(line, _)| line);
                if let Some(line) = announcement {
                    let fields: Vec<_> = line.split_whitespace().collect();
                    assert_eq!(
                        fields.len(),
                        2,
                        "malformed terminal workload announcement {line:?}: {}",
                        fixture.log_path.display()
                    );
                    break (
                        fields[0].parse().expect("workload pid"),
                        fields[1].parse().expect("workload port"),
                    );
                }
                // A workload that has already exited can never announce
                // itself; report that (with its output) instead of burning the
                // whole deadline, since a drifted fixture test name looks
                // exactly like this.
                assert!(
                    fixture.handle.is_running().await,
                    "terminal workload exited before announcing itself: {} [{output}]",
                    fixture.log_path.display()
                );
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "terminal readiness timeout: {} [{output}]",
                    fixture.log_path.display()
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            fixture.pid = pid;
            fixture.port = port;
            writeln!(
                fixture.log,
                "ready pid={pid} port={port}\n{}",
                fixture.handle.get_output()
            )
            .unwrap();
            assert!(fixture.process_exists(), "workload must physically exist");
            assert!(
                fixture.listener_exists(),
                "workload must own its listening socket"
            );
            fixture
        }

        pub fn process_exists(&self) -> bool {
            sysinfo::System::new_all().process(sysinfo::Pid::from_u32(self.pid)).is_some()
        }

        pub fn listener_exists(&self) -> bool {
            std::net::TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], self.port)),
                Duration::from_millis(200),
            )
            .is_ok()
        }

        /// Clean up even on a RED implementation, which loses the map handle.
        /// The retained owned recorder capability never signals an arbitrary PID.
        pub async fn cleanup(&mut self) {
            self.handle.ownership.request_stop();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            while self.handle.ownership.joined_outcome().ok().flatten().is_none()
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            writeln!(
                self.log,
                "cleanup running={} process={} listener={}\n{}",
                self.handle.is_running().await,
                self.process_exists(),
                self.listener_exists(),
                self.handle.get_output()
            )
            .unwrap();
            assert!(
                !self.process_exists(),
                "owned test workload cleanup failed: {}",
                self.log_path.display()
            );
        }

        pub fn record(&mut self, observation: &str) {
            writeln!(self.log, "{observation}").unwrap();
        }

        /// Hold this workload's real worker open after its runtime is torn
        /// down, so its retirement cannot be confirmed until the returned
        /// sender is dropped. Must be called while the command is still live.
        pub fn withhold_retirement_confirmation(&self) -> std::sync::mpsc::Sender<()> {
            let (gate, wait) = std::sync::mpsc::channel();
            *self.handle.ownership.completion_gate.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(wait);
            gate
        }
    }

    impl TerminalCommandExecutor {
        /// Bound (or, with `None`, restore) the deadline of [`Self::release`].
        pub(crate) fn set_release_timeout_for_test(&mut self, timeout: Option<Duration>) {
            self.release_timeout_override = timeout;
        }
    }

    impl Drop for TerminalWorkload {
        fn drop(&mut self) {
            self.handle.ownership.request_stop();
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            // Worker owns a separate runtime, so synchronous unwind cleanup
            // cannot starve its stop/pipe-drain work on the test runtime.
            loop {
                match self.handle.ownership.joined_outcome() {
                    Ok(Some(_)) => break,
                    Err(error) => {
                        let _ = writeln!(self.log, "unwind cleanup unconfirmed: {error:#}");
                        break;
                    }
                    Ok(None) if std::time::Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    Ok(None) => {
                        let _ = writeln!(self.log, "unwind cleanup deadline exceeded");
                        break;
                    }
                }
            }
            let _ = writeln!(self.log, "final output: {}", self.handle.get_output());
            let _ = self.log.flush();
            if std::thread::panicking() {
                let bytes = self.log.metadata().map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "Terminal regression log: {} ({bytes} bytes)",
                    self.log_path.display()
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use retirement_test_support::{TerminalWorkload, WORKLOAD_FIXTURE_ENV, workload_argv};
    #[cfg(unix)]
    use std::io::Write as _;
    use std::time::Duration;

    /// Write a uniquely named diagnostic file and return a `path (size)` hint.
    fn write_retirement_log(name: &str, body: String) -> String {
        let log_dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-agents");
        std::fs::create_dir_all(&log_dir).expect("create ah-agents test log directory");
        let log = log_dir.join(format!("{name}-{}.log", Uuid::new_v4()));
        std::fs::write(&log, body).expect("write retirement diagnostics");
        format!(
            "{} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|metadata| metadata.len()).unwrap_or(0)
        )
    }

    fn retirement_executor(prefix: &str) -> (tempfile::TempDir, TerminalCommandExecutor) {
        let temp = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir()
            .expect("create terminal socket temp dir");
        let executor = TerminalCommandExecutor::new(TerminalExecConfig {
            session_socket_dir: temp.path().to_owned(),
            session_socket_grace_period: Duration::ZERO,
            ..Default::default()
        });
        (temp, executor)
    }

    /// ACP release must retire a real indefinite workload before invalidating
    /// its id; bookkeeping alone cannot prove the kernel resource was released.
    /// @spec specs/Public/ACP.md#command-execution--terminals
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_terminal_release_confirms_process_and_socket_retirement() {
        let (_temp, mut executor) = retirement_executor("ahtr-");
        let mut workload =
            TerminalWorkload::start(&mut executor, "terminal-release-retirement").await;
        let id = workload.handle.execution_id.clone();

        // Precondition: the real command and its listening socket are live
        // while the terminal is still registered.
        assert!(workload.process_exists() && workload.listener_exists());

        let released = executor.release(&id).await;
        let process_after_release = workload.process_exists();
        let socket_after_release = workload.listener_exists();
        let retirement = workload.handle.ownership.joined_outcome();
        workload.record(&format!(
            "release={released:?} process={process_after_release} listener={socket_after_release} retirement={retirement:?}"
        ));
        workload.cleanup().await;

        released.expect("release must confirm retirement");
        assert!(
            !process_after_release,
            "release acknowledged while the command was physically alive"
        );
        assert!(
            !socket_after_release,
            "release acknowledged while the command still owned its socket"
        );
        assert!(
            retirement
                .expect("joined worker outcome")
                .expect("release must have joined the worker")
                .permits_command_release(),
            "release acknowledged without qualified command-retirement evidence"
        );
        assert!(executor.get_terminal(&id).await.is_none());
        executor.release(&id).await.expect("repeated release is idempotent");
    }

    /// A release deadline is not cleanup completion and must preserve the SAME
    /// worker/terminal capability for a subsequent attempt (not a replacement).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_terminal_release_timeout_retains_owned_worker_for_retry() {
        let (_temp, mut executor) = retirement_executor("ahtr-");
        let mut workload = TerminalWorkload::start(&mut executor, "terminal-release-retry").await;
        let id = workload.handle.execution_id.clone();

        // Hold the real worker open past its runtime teardown so a bounded
        // release observes a still-owned worker rather than a finished one.
        let (gate, wait) = std::sync::mpsc::channel();
        *workload.handle.ownership.completion_gate.lock().unwrap() = Some(wait);

        let attempt = executor.release_with_timeout(&id, Duration::from_millis(20)).await;
        let retained = executor.get_terminal(&id).await;
        let joined = workload.handle.ownership.joined_outcome();
        workload.record(&format!(
            "bounded release={attempt:?}; retained={} joined={joined:?}",
            retained.is_some()
        ));
        drop(gate); // Also opens the gate if any subsequent assertion unwinds.
        let retry = executor.release(&id).await;
        workload.cleanup().await;

        let attempt_error = attempt.expect_err("a bounded release is not cleanup completion");
        assert!(
            attempt_error.to_string().contains("ownership retained"),
            "timeout must report retained ownership: {attempt_error:#}"
        );
        let retained = retained.expect("timed-out release must keep the terminal id");
        assert!(
            Arc::ptr_eq(&retained.ownership, &workload.handle.ownership),
            "retry must resume the SAME owned worker, not a replacement"
        );
        assert_eq!(
            joined.expect("worker outcome is inspectable"),
            None,
            "a still-owned worker is not completion proof"
        );
        retry.expect("same ownership should retire on retry");
        assert!(executor.get_terminal(&id).await.is_none());
    }

    /// `terminal/kill` stops the real command but, unlike `terminal/release`,
    /// keeps the id, its output and its exit status addressable afterwards.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_terminal_kill_retires_process_but_preserves_output_and_id() {
        let (_temp, mut executor) = retirement_executor("ahtr-");
        let mut workload = TerminalWorkload::start(&mut executor, "terminal-kill-retirement").await;
        let id = workload.handle.execution_id.clone();

        let killed = executor.kill(&id).await;
        let alive = workload.process_exists();
        let listener = workload.listener_exists();
        let output = workload.handle.get_output();
        let registered = executor.get_terminal(&id).await.is_some();
        let recorded_status = executor.get_exit_status(&id).await;
        workload.record(&format!(
            "kill={killed:?} alive={alive} listener={listener} registered={registered} status={recorded_status:?}"
        ));
        workload.cleanup().await;

        let status = killed.expect("kill should physically stop command");
        assert!(!alive, "kill returned while the command was still alive");
        assert!(
            !listener,
            "kill returned while the command still owned its listening socket"
        );
        assert!(registered, "kill must keep the TerminalId registered");
        assert!(
            output.contains("TERMINAL_READY"),
            "kill must preserve captured terminal output"
        );
        assert_eq!(
            recorded_status,
            Some(status),
            "kill must publish its retained exit status"
        );
        let repeated = executor.kill(&id).await.expect("second kill is safe");
        assert_eq!(repeated, status, "repeated kill must be idempotent");

        executor.release(&id).await.expect("kill then release");
        assert!(
            workload
                .handle
                .ownership
                .joined_outcome()
                .expect("joined worker outcome")
                .expect("release must have joined the worker")
                .permits_command_release(),
            "release after kill acknowledged without retirement evidence"
        );
        assert!(executor.get_terminal(&id).await.is_none());
        executor.release(&id).await.expect("release again");
    }

    /// Cancel the real create future after allocation but before publishing its
    /// shutdown handle. The pending stop must reach that SAME recorder when
    /// publication resumes; startup cancellation is not completed cleanup.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_terminal_create_cancellation_before_shutdown_publication() {
        let (_temp, mut executor) = retirement_executor("ahtc-");
        let reached = Arc::new(tokio::sync::Notify::new());
        let (resume, gate) = std::sync::mpsc::channel();
        executor.startup_gate = Some((reached.clone(), std::sync::Mutex::new(gate)));
        let (program, args) = workload_argv();
        let env = [(WORKLOAD_FIXTURE_ENV.to_string(), "1".to_string())];
        let reached_allocation = {
            let create = executor.create_terminal(&program, &args, None, &env);
            tokio::pin!(create);
            tokio::select! {
                _ = reached.notified() => true,
                _ = tokio::time::sleep(Duration::from_secs(10)) => false,
                _ = &mut create => false,
            }
            // The pinned create future is dropped here, triggering its actual
            // production cancellation guard before publication is allowed.
        };
        let ids = executor.active_execution_ids().await;
        let mut pending_stop = false;
        let mut unpublished = false;
        if let Some(id) = ids.first() {
            if let Some(handle) = executor.get_terminal(id).await {
                pending_stop = handle.ownership.stop_requested.load(Ordering::SeqCst);
                unpublished = handle.ownership.shutdown.lock().unwrap().is_none();
            }
        }
        drop(resume); // Always unblock the actual worker BEFORE any assertion.
        // Do not send another stop here: release/kill would mask broken
        // cancellation propagation by terminating the workload themselves.
        let spontaneous_retirement = tokio::time::timeout(Duration::from_secs(10), async {
            let id = ids.first()?;
            let handle = executor.get_terminal(id).await?;
            loop {
                match handle.ownership.joined_outcome() {
                    Ok(Some(evidence)) => break Some(evidence),
                    Err(_) => break None,
                    Ok(None) => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            }
        })
        .await;
        let mut cleanup = Vec::new();
        for id in &ids {
            cleanup.push(executor.release(id).await);
        }
        let hint = write_retirement_log(
            "terminal-start-cancel",
            format!(
                "allocated={reached_allocation} ids={ids:?} pending={pending_stop} \
                 unpublished={unpublished} spontaneous={spontaneous_retirement:?} \
                 cleanup={cleanup:?}\n"
            ),
        );
        assert!(
            reached_allocation && pending_stop && unpublished,
            "startup cancellation not exercised: {hint}"
        );
        assert_eq!(ids.len(), 1, "{hint}");
        assert!(
            matches!(spontaneous_retirement, Ok(Some(evidence)) if evidence.permits_command_release()),
            "startup cancellation did not itself retire the command: {hint}"
        );
        assert!(
            cleanup.iter().all(Result::is_ok),
            "cancelled real workload did not retire: {hint}"
        );
        assert_eq!(executor.active_count().await, 0, "{hint}");
    }

    /// A startup failure whose typed error carries no cleanup capability must
    /// not leave a terminal id behind.
    ///
    /// `create_terminal` registers the handle before the worker can allocate
    /// anything, and returns an error here — so the caller never learns the id
    /// and no `terminal/release` can ever reach it. Because the worker also
    /// returns an error, `joined_outcome` would report "cleanup remains
    /// unconfirmed" for as long as the process lives, and `active_terminals`
    /// would grow by one entry per failing create for the whole session.
    /// `retry_failed_start_retirement` recognises only
    /// `WindowsCommandSpawnError`, so on Unix that is *every* failing create.
    /// @spec specs/Public/ACP.md#command-execution--terminals
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_failed_start_without_cleanup_capability_leaves_no_terminal() {
        // Zero PTY columns are refused by `PassthroughRecorder::start` at its
        // very first statement — before a session socket, an AHR writer or a
        // child process exists — on every platform. The resulting error is a
        // plain `InvalidTerminalDimensions`, which is exactly the shape
        // `retry_failed_start_retirement` answers `None` for.
        let temp = tempfile::Builder::new()
            .prefix("ahtn-")
            .tempdir()
            .expect("create terminal socket temp dir");
        let mut executor = TerminalCommandExecutor::new(TerminalExecConfig {
            session_socket_dir: temp.path().to_owned(),
            session_socket_grace_period: Duration::ZERO,
            pty_cols: 0,
            ..Default::default()
        });

        let mut failures = Vec::new();
        for _ in 0..3 {
            let attempt = executor.create_terminal("echo", &["ok".into()], None, &[]).await;
            failures.push(match attempt {
                Ok((id, _)) => format!("unexpected success {id}"),
                Err(error) => format!("{error:#}"),
            });
        }
        let leaked = executor.active_execution_ids().await;
        let hint = write_retirement_log(
            "terminal-failed-start-no-leak",
            format!("failures={failures:?} leaked={leaked:?}\n"),
        );

        assert!(
            failures.iter().all(|failure| failure.contains("invalid terminal dimensions")),
            "the fixture must fail before any allocation: {hint}"
        );
        assert!(
            leaked.is_empty(),
            "a startup failure with nothing to retry must not leave a terminal id \
             no caller can ever release: {hint}"
        );
        assert_eq!(executor.active_count().await, 0, "{hint}");
    }

    /// The "nothing to retry" latch must be established BEFORE the worker
    /// reports its startup failure, not after.
    ///
    /// `create_terminal` wakes on exactly that report and inspects the latch
    /// immediately, so a latch written afterwards is a race the worker usually
    /// — but not always — wins, and losing it re-opens the unbounded leak.
    /// The worker is parked here the instant it reports the failure, so
    /// anything the create side can observe was established strictly before
    /// the report rather than merely soon after it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_failed_start_latches_before_reporting_readiness() {
        let temp = tempfile::Builder::new()
            .prefix("ahtl-")
            .tempdir()
            .expect("create terminal socket temp dir");
        let mut executor = TerminalCommandExecutor::new(TerminalExecConfig {
            session_socket_dir: temp.path().to_owned(),
            session_socket_grace_period: Duration::ZERO,
            pty_cols: 0,
            ..Default::default()
        });
        let (release, gate) = std::sync::mpsc::channel();
        executor.startup_failure_gate = Some(std::sync::Mutex::new(gate));

        let attempt = executor.create_terminal("echo", &["ok".into()], None, &[]).await;
        // The real worker is parked at the instant it reported the failure and
        // has executed nothing since, so this observation cannot be explained
        // by the worker catching up after the fact.
        let leaked = executor.active_execution_ids().await;
        drop(release); // Always release the parked worker before asserting.

        let hint = write_retirement_log(
            "terminal-failed-start-latch-order",
            format!(
                "attempt={:?} leaked={leaked:?}\n",
                attempt.as_ref().map(|(id, _)| id).map_err(|error| format!("{error:#}"))
            ),
        );
        assert!(attempt.is_err(), "the fixture must fail to start: {hint}");
        assert!(
            leaked.is_empty(),
            "the startup-failure latch was not established before the worker \
             reported readiness: {hint}"
        );
    }

    /// The strict Windows launcher distinguishes failure before command
    /// allocation from a pending Job cleanup capability. A missing executable
    /// must stay a startup error without leaving an unreleasable terminal ID.
    #[cfg(windows)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_terminal_failed_spawn_releases_confirmed_empty_allocation() {
        let (_temp, mut executor) = retirement_executor("ahtf-");
        let command = format!("ah-nonexistent-fixture-{}.exe", Uuid::new_v4());
        let start = executor.create_terminal(&command, &["--fixture".into()], None, &[]).await;
        let ids = executor.active_execution_ids().await;
        let mut cleanup = Vec::new();
        let mut evidence = Vec::new();
        for id in &ids {
            cleanup.push(executor.release(id).await);
            if let Some(handle) = executor.get_terminal(id).await {
                evidence.push(format!("{:?}", handle.ownership.joined_outcome()));
            }
        }
        let hint = write_retirement_log(
            "terminal-failed-start",
            format!("start={start:?} ids={ids:?} cleanup={cleanup:?} evidence={evidence:?}\n"),
        );
        assert!(
            start.is_err(),
            "missing executable must remain a startup error: {hint}"
        );
        assert_eq!(
            ids.len(),
            1,
            "failed start ownership must remain addressable until released: {hint}"
        );
        assert!(
            cleanup.iter().all(Result::is_ok),
            "known-empty allocation must be releasable: {hint}"
        );
        assert_eq!(executor.active_count().await, 0, "{hint}");
    }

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

    #[cfg(unix)]
    struct TerminalExecutorRegressionLog {
        path: PathBuf,
    }

    #[cfg(unix)]
    impl TerminalExecutorRegressionLog {
        fn new(path: PathBuf) -> Self {
            Self { path }
        }
    }

    #[cfg(unix)]
    impl Drop for TerminalExecutorRegressionLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {}",
                    terminal_executor_log_hint(&self.path)
                );
            }
        }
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
    #[serial_test::parallel(env)]
    async fn test_terminal_executor_config_default() {
        let config = TerminalExecConfig::default();
        assert_eq!(config.pty_cols, 120);
        assert_eq!(config.pty_rows, 40);
        assert_eq!(config.session_socket_grace_period, Duration::from_secs(5));
        assert_eq!(config.output_byte_limit, Some(4 * 1024 * 1024));
    }

    /// Verifies executor creation with zero active count.
    #[tokio::test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    async fn test_terminal_handle_running_state() {
        let running = Arc::new(Mutex::new(true));
        let (_lifecycle_tx, lifecycle) = watch::channel(TerminalLifecycle::Starting);
        let handle = TerminalHandle {
            execution_id: "test-123".to_string(),
            session_socket_path: PathBuf::from("/tmp/test.sock"),
            command: "echo test".to_string(),
            cwd: None,
            running: running.clone(),
            exit_status: Arc::new(Mutex::new(None)),
            output_stats: Arc::new(Mutex::new(None)),
            output_buffer: Arc::new(std::sync::Mutex::new(Vec::new())),
            lifecycle,
            ownership: Arc::new(TerminalOwnership::default()),
        };

        assert!(handle.is_running().await);

        *running.lock().await = false;
        assert!(!handle.is_running().await);
    }

    /// A kill already waiting in `Starting` must consume the subsequently
    /// published shutdown handle and observe final status/statistics.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn terminal_kill_synchronizes_with_shutdown_handle_publication() {
        use std::io::Write as _;
        use std::task::Poll;

        let log_path = unique_terminal_executor_test_log("terminal-kill-startup-race");
        let _log_guard = TerminalExecutorRegressionLog::new(log_path.clone());
        let mut log = std::fs::File::create(&log_path).unwrap_or_else(|error| {
            panic!("create startup-race log {}: {error}", log_path.display())
        });
        writeln!(log, "phase=setup").expect("write startup-race setup log");

        tokio::task::LocalSet::new()
            .run_until(async move {
                let output_buffer = Arc::new(std::sync::Mutex::new(Vec::new()));
                let recorder_config =
                    ah_recorder::passthrough_recorder::PassthroughRecorderConfig {
                        command: "sleep".to_string(),
                        args: vec!["30".to_string()],
                        output_buffer: Some(Arc::clone(&output_buffer)),
                        session_socket_grace_period_ms: 0,
                        ..Default::default()
                    };
                let mut recorder =
                    ah_recorder::passthrough_recorder::PassthroughRecorder::start(recorder_config)
                        .await
                        .unwrap_or_else(|error| {
                            panic!(
                                "start delayed-publication recorder: {error:#}; log={}",
                                terminal_executor_log_hint(&log_path)
                            )
                        });
                let shutdown = recorder.shutdown_handle();

                let running = Arc::new(Mutex::new(true));
                let exit_status = Arc::new(Mutex::new(None));
                let output_stats = Arc::new(Mutex::new(None));
                let (lifecycle_tx, lifecycle) = watch::channel(TerminalLifecycle::Starting);
                let terminal_id = "startup-race-terminal".to_string();
                let handle = TerminalHandle {
                    execution_id: terminal_id.clone(),
                    session_socket_path: PathBuf::new(),
                    command: "sleep 30".to_string(),
                    cwd: None,
                    running: Arc::clone(&running),
                    exit_status: Arc::clone(&exit_status),
                    output_stats: Arc::clone(&output_stats),
                    output_buffer,
                    lifecycle,
                    // This fixture drives the recorder itself, so its handle
                    // never owns a `create_terminal` worker thread.
                    ownership: Arc::new(TerminalOwnership::unowned()),
                };
                let mut executor = TerminalCommandExecutor::new(TerminalExecConfig::default());
                executor.active_terminals.lock().await.insert(terminal_id.clone(), handle);

                let mut kill = Box::pin(executor.kill(&terminal_id));
                assert!(
                    matches!(futures::poll!(kill.as_mut()), Poll::Pending),
                    "kill must wait while recorder lifecycle is Starting; log={}",
                    terminal_executor_log_hint(&log_path)
                );
                writeln!(log, "phase=kill-waiting-in-starting")
                    .expect("write startup-race pending log");

                let lifecycle_complete = lifecycle_tx.clone();
                let running_complete = Arc::clone(&running);
                let exit_status_complete = Arc::clone(&exit_status);
                let output_stats_complete = Arc::clone(&output_stats);
                let recorder_task = tokio::task::spawn_local(async move {
                    match recorder.run().await {
                        Ok(result) => {
                            let status = result.exit_status;
                            *exit_status_complete.lock().await = Some(status);
                            *output_stats_complete.lock().await = Some(OutputStats {
                                stdout_bytes: result.stats.total_output_bytes,
                                stderr_bytes: 0,
                                total_lines: result.stats.total_lines,
                                estimated_tokens: None,
                            });
                            *running_complete.lock().await = false;
                            lifecycle_complete.send_replace(TerminalLifecycle::Finished(status));
                        }
                        Err(error) => {
                            *running_complete.lock().await = false;
                            lifecycle_complete.send_replace(TerminalLifecycle::Failed(
                                Arc::<str>::from(error.to_string()),
                            ));
                        }
                    }
                });

                lifecycle_tx.send_replace(TerminalLifecycle::Running(shutdown));
                let result = kill.await.unwrap_or_else(|error| {
                    panic!(
                        "kill after shutdown publication failed: {error:#}; log={}",
                        terminal_executor_log_hint(&log_path)
                    )
                });
                recorder_task.await.expect("delayed-publication recorder task");
                writeln!(
                    log,
                    "phase=complete result={result:?} status={:?} stats={:?}",
                    executor.get_exit_status(&terminal_id).await,
                    executor.get_output_stats(&terminal_id).await
                )
                .expect("write startup-race completion log");
                log.flush().expect("flush startup-race log");
                let log_hint = terminal_executor_log_hint(&log_path);

                assert!(!executor.is_running(&terminal_id).await, "log={log_hint}");
                assert_eq!(
                    executor.get_exit_status(&terminal_id).await,
                    Some(result),
                    "log={log_hint}"
                );
                assert!(
                    executor.get_output_stats(&terminal_id).await.is_some(),
                    "final statistics must precede completion publication; log={log_hint}"
                );
                executor.release(&terminal_id).await.expect("release hand-built terminal");
            })
            .await;
    }

    /// Verifies exit code 0 captured correctly.
    /// Requires Unix PTY support (PassthroughRecorder uses Unix domain sockets and PTY).
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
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
        executor.release(&execution_id).await.expect("terminal cleanup must succeed");
        let _ = fs::remove_dir_all(&session_socket_dir);
    }

    /// Verifies non-zero exit code captured correctly.
    /// Requires Unix PTY support (PassthroughRecorder uses Unix domain sockets and PTY).
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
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
        executor.release(&execution_id).await.expect("terminal cleanup must succeed");
        let _ = fs::remove_dir_all(&session_socket_dir);
    }

    /// A kill requested immediately after startup must not return until the
    /// retained terminal exposes final status. Repeated and post-exit kills are
    /// idempotent, while an unknown id is an explicit error.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn terminal_kill_confirms_completion_and_keeps_terminal_state() {
        use std::io::Write as _;

        let log_path = unique_terminal_executor_test_log("terminal-kill-completion");
        let _log_guard = TerminalExecutorRegressionLog::new(log_path.clone());
        let mut log = std::fs::File::create(&log_path)
            .unwrap_or_else(|error| panic!("create test log {}: {error}", log_path.display()));
        let temp_dir = test_socket_tempdir();
        let config = TerminalExecConfig {
            session_socket_dir: temp_dir.path().to_path_buf(),
            session_socket_grace_period: Duration::from_millis(100),
            ..Default::default()
        };
        let mut executor = TerminalCommandExecutor::new(config);

        let (execution_id, _) = executor
            .create_terminal("sleep", &["30".to_string()], None, &[])
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "start terminal: {error}; log={}",
                    terminal_executor_log_hint(&log_path)
                )
            });
        assert!(
            executor.is_running(&execution_id).await,
            "fixture command must be running before the first kill; log={}",
            terminal_executor_log_hint(&log_path)
        );
        let first = executor.kill(&execution_id).await.unwrap_or_else(|error| {
            panic!(
                "kill running terminal: {error}; log={}",
                terminal_executor_log_hint(&log_path)
            )
        });
        writeln!(
            log,
            "first={first:?} running={} active={} status={:?}",
            executor.is_running(&execution_id).await,
            executor.active_count().await,
            executor.get_exit_status(&execution_id).await
        )
        .expect("write first kill diagnostics");
        log.flush().expect("flush first kill diagnostics");
        let log_hint = terminal_executor_log_hint(&log_path);
        assert!(
            !executor.is_running(&execution_id).await,
            "successful kill must publish completion before returning; log={log_hint}"
        );
        assert_eq!(
            executor.get_exit_status(&execution_id).await,
            Some(first),
            "successful kill must publish its retained exit status; log={log_hint}"
        );
        assert_eq!(
            executor.active_count().await,
            1,
            "kill must keep the TerminalId registered; log={log_hint}"
        );

        let repeated = executor
            .kill(&execution_id)
            .await
            .unwrap_or_else(|error| panic!("repeat terminal kill: {error}; log={log_hint}"));
        writeln!(log, "repeated={repeated:?}").expect("write repeated kill diagnostics");
        log.flush().expect("flush repeated kill diagnostics");
        let log_hint = terminal_executor_log_hint(&log_path);
        assert_eq!(repeated, first, "log={log_hint}");

        let (exited_id, _) = executor
            .create_terminal("sh", &["-c".to_string(), "exit 23".to_string()], None, &[])
            .await
            .unwrap_or_else(|error| panic!("start short terminal: {error}; log={log_hint}"));
        let natural_status = executor
            .get_terminal(&exited_id)
            .await
            .expect("short terminal remains registered")
            .wait_for_completion()
            .await
            .unwrap_or_else(|error| panic!("wait for short terminal: {error}; log={log_hint}"));
        let after_exit = executor
            .kill(&exited_id)
            .await
            .unwrap_or_else(|error| panic!("kill exited terminal: {error}; log={log_hint}"));
        writeln!(log, "natural={natural_status:?} after_exit={after_exit:?}")
            .expect("write natural exit diagnostics");
        log.flush().expect("flush natural exit diagnostics");
        let log_hint = terminal_executor_log_hint(&log_path);
        assert_eq!(natural_status.code, Some(23), "log={log_hint}");
        assert_eq!(after_exit, natural_status, "log={log_hint}");

        let missing_error = executor
            .kill("missing-terminal")
            .await
            .expect_err("unknown terminal kill must fail");
        writeln!(log, "missing_error={missing_error:#}")
            .expect("write missing-terminal diagnostics");
        log.flush().expect("flush missing-terminal diagnostics");
        let log_hint = terminal_executor_log_hint(&log_path);
        assert!(
            missing_error.to_string().contains("does not exist"),
            "unknown terminal error must be actionable: {missing_error:#}; log={log_hint}"
        );

        executor.release(&execution_id).await.expect("terminal cleanup must succeed");
        executor.release(&exited_id).await.expect("terminal cleanup must succeed");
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
    #[serial_test::parallel(env)]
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
        executor.release(&execution_id).await.expect("terminal cleanup must succeed");
    }

    /// A command sent to a remote host leaves the sandbox its configuration asks
    /// for, so it is refused before anything connects or is registered.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_sandboxed_terminal_on_a_remote_host_is_refused() {
        let temp = tempfile::tempdir().expect("socket directory");
        let mut executor = TerminalCommandExecutor::new(TerminalExecConfig {
            session_socket_dir: temp.path().to_path_buf(),
            sandbox_config: Some(ah_config_types::sandbox::stable_test_sandbox_config()),
            ..Default::default()
        });
        *executor.command_redirect_handle().lock().unwrap() = CommandRedirect::Remote {
            command_exec_socket: temp.path().join("no-such-daemon.sock"),
            exec_nonce: None,
        };

        let error = executor
            .create_terminal("echo", &["ok".to_string()], None, &[])
            .await
            .expect_err("nothing confines the remote command");
        let text = format!("{error:#}");
        assert!(
            text.contains("sandbox_field_not_enforced") && text.contains("remote host"),
            "{text}"
        );
        assert_eq!(executor.active_count().await, 0, "nothing was registered");
    }

    /// ACP agents such as Grok put a complete shell line in `command` and send
    /// an empty `args` array. It must be interpreted by a shell instead of being
    /// passed to `execve` as one space-containing executable pathname.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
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

        executor.release(&execution_id).await.expect("terminal cleanup must succeed");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

        // The subcommand is the top-level `ah sandbox`; the retired
        // `ah agent sandbox` spelling makes `ah` reject the command line.
        assert_eq!(
            args.first().map(String::as_str),
            Some("sandbox"),
            "Args should start with the `sandbox` subcommand: {:?}",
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

    /// A configured `ah_binary` runs the sandbox, whatever `ah` is on PATH.
    #[cfg(target_os = "linux")]
    #[test]
    fn test_build_sandboxed_command_uses_the_configured_ah_binary() {
        use ah_config_types::sandbox::stable_test_sandbox_config;

        let configured = PathBuf::from("/nonexistent/checkout/target/debug/ah");
        let executor = TerminalCommandExecutor::new(TerminalExecConfig {
            sandbox_config: Some(stable_test_sandbox_config()),
            ah_binary: Some(configured.clone()),
            ..Default::default()
        });

        let (cmd, args) = executor.build_sandboxed_command("echo", &["hello".to_string()], None);

        assert_eq!(PathBuf::from(cmd), configured);
        assert_eq!(args.first().map(String::as_str), Some("sandbox"));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

        // `ah sandbox` must not take them for paths its user named.
        assert!(
            args.contains(&"--configured-paths".to_string()),
            "Args should say that the paths are configured: {:?}",
            args
        );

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
    #[serial_test::parallel(env)]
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

    /// The platform and the remote host are parameters, so every platform runs
    /// this.
    #[test]
    fn only_a_local_linux_terminal_gets_its_sandbox() {
        assert_eq!(terminal_sandbox_unavailable("linux", false), None);
        for os in ["macos", "windows"] {
            let why = terminal_sandbox_unavailable(os, false)
                .expect("a platform that confines no terminal command refuses it");
            assert!(why.contains(os), "{why}");
        }
        let why = terminal_sandbox_unavailable("linux", true).expect("a remote host refuses it");
        assert!(why.contains("remote host"), "{why}");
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
