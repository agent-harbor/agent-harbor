// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah daemon` subcommand group: lifecycle management for the unified
//! Agent Harbor daemon.
//!
//! M2 of the Auto-Daemonization plan introduces the skeleton: `serve`
//! binds the control socket via the `ah_daemon` lifecycle helper and
//! manages the PID file; `status` reports liveness based on the PID
//! file contents. The control socket has no business logic yet — it
//! accepts and immediately closes connections. Subsequent milestones
//! graft the TaskManager RPC, REST/SSE server, and ACP gateway onto
//! this skeleton.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use clap::{Args, Subcommand};
use tracing::{info, warn};

pub use ah_daemon::pidfile::{
    DaemonPidFile, is_pid_alive, read_pid_file, read_pid_file_opt, write_pid_file_atomic,
};

/// Top-level `ah daemon` arguments.
#[derive(Args, Debug, Clone)]
pub struct DaemonArgs {
    #[command(subcommand)]
    pub command: DaemonSubcommands,
}

#[derive(Subcommand, Debug, Clone)]
pub enum DaemonSubcommands {
    /// Run the unified Agent Harbor daemon (M2 skeleton).
    Serve(ServeArgs),
    /// Print whether the daemon is running based on the PID file.
    Status(StatusArgs),
}

/// Arguments for `ah daemon serve`.
#[derive(Args, Debug, Clone)]
pub struct ServeArgs {
    /// Idle shutdown timer in seconds. The daemon exits after this many
    /// seconds without any activity on the control socket.
    #[arg(long, default_value = "86400")]
    pub idle_timeout: u64,

    /// Internal: marks the process as a detached daemon child spawned by
    /// the auto-daemonize path. Currently a placeholder; M3 wires the
    /// auto-spawn integration.
    #[arg(long, hide = true)]
    pub daemon_child: bool,

    /// Override the PID file path (test/dev helper). When unset, the
    /// platform-specific default from `ah_daemon::paths` is used.
    #[arg(long, hide = true)]
    pub pid_file: Option<PathBuf>,

    /// Override the control socket path (test/dev helper). When unset,
    /// the platform-specific default is used.
    #[arg(long, hide = true)]
    pub control_sock: Option<PathBuf>,
}

/// Arguments for `ah daemon status`.
#[derive(Args, Debug, Clone)]
pub struct StatusArgs {
    /// Override the PID file path; mirrors the `ah daemon serve` flag.
    #[arg(long, hide = true)]
    pub pid_file: Option<PathBuf>,
}

impl DaemonArgs {
    pub async fn run(self) -> Result<()> {
        match self.command {
            DaemonSubcommands::Serve(args) => args.run().await,
            DaemonSubcommands::Status(args) => args.run().await,
        }
    }
}

/// Resolve the PID file path: explicit override > `AH_DAEMON_PID_FILE` env
/// > platform default (which itself honors `AH_HOME`).
pub fn resolve_pid_file_path(override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return p.to_path_buf();
    }
    if let Ok(p) = std::env::var("AH_DAEMON_PID_FILE") {
        return PathBuf::from(p);
    }
    ah_daemon::paths::default_pid_file_path()
}

/// Resolve the control socket path: explicit override > `AH_DAEMON_CONTROL_SOCK`
/// env > platform default.
pub fn resolve_control_socket_path(override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return p.to_path_buf();
    }
    if let Ok(p) = std::env::var("AH_DAEMON_CONTROL_SOCK") {
        return PathBuf::from(p);
    }
    ah_daemon::paths::default_control_socket_path()
}

impl ServeArgs {
    pub async fn run(self) -> Result<()> {
        run_serve(self).await
    }
}

#[cfg(not(unix))]
async fn run_serve(args: ServeArgs) -> Result<()> {
    let _ = args;
    bail!("ah daemon serve is not yet supported on this platform");
}

#[cfg(unix)]
async fn run_serve(args: ServeArgs) -> Result<()> {
    let pid_file_path = resolve_pid_file_path(args.pid_file.as_deref());
    let control_sock_path = resolve_control_socket_path(args.control_sock.as_deref());

    // Convert to absolute paths so the PID file always records canonical
    // locations (consumers of `control_sock` should not need to know our cwd).
    let control_sock_path = absolutize(&control_sock_path);

    ah_daemon::paths::ensure_parent_dir(&pid_file_path)
        .with_context(|| format!("creating parent dir for {}", pid_file_path.display()))?;
    ah_daemon::paths::ensure_parent_dir(&control_sock_path)
        .with_context(|| format!("creating parent dir for {}", control_sock_path.display()))?;

    // Reject startup if a live daemon already owns the PID file; otherwise
    // unlink the stale file so we can claim it.
    if let Some(existing) = read_pid_file_opt(&pid_file_path)? {
        if is_pid_alive(existing.pid) {
            bail!(
                "daemon already running at {} (pid {})",
                pid_file_path.display(),
                existing.pid
            );
        }
        warn!(
            pid = existing.pid,
            path = %pid_file_path.display(),
            "stale daemon PID file detected; replacing"
        );
        let _ = fs::remove_file(&pid_file_path);
    }

    // Pre-clean any stale socket so `lifecycle::run` can bind without
    // racing against itself; `lifecycle::run` also clears it but doing
    // it here keeps the PID file write and socket bind consistent.
    if control_sock_path.exists() {
        let _ = fs::remove_file(&control_sock_path);
    }

    let contents = DaemonPidFile {
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        started_at: Utc::now().to_rfc3339(),
        control_sock: control_sock_path.clone(),
    };
    write_pid_file_atomic(&pid_file_path, &contents)
        .with_context(|| format!("writing PID file {}", pid_file_path.display()))?;
    info!(path = %pid_file_path.display(), pid = contents.pid, "daemon PID file written");

    let pid_for_cleanup = pid_file_path.clone();
    let cleanup = scopeguard::guard(pid_for_cleanup, |p| {
        if let Err(err) = fs::remove_file(&p) {
            if err.kind() != ErrorKind::NotFound {
                warn!(path = %p.display(), error = %err, "failed to remove PID file");
            }
        }
    });

    let config = ah_daemon::lifecycle::DaemonConfig {
        socket_path: control_sock_path.clone(),
        idle_timeout: Duration::from_secs(args.idle_timeout),
    };

    // Construct the LocalTaskManager once at startup. M4 reuses the
    // daemon-default config (recording enabled, no MCP, tmux multiplexer).
    // If construction fails we cannot serve, so propagate the error.
    let task_manager = ah_core::create_local_task_manager_with_multiplexer(
        ah_core::TaskManagerConfig {
            recording_disabled: false,
            config_file: None,
            mcp_config_path: None,
            tui_user_shell: None,
            snapshot_provider: None,
        },
        ah_domain_types::MultiplexerType::Tmux,
    )
    .await
    .map_err(|e| anyhow::anyhow!("daemon failed to construct LocalTaskManager: {e}"))?;

    // Race the daemon's accept loop against the OS shutdown signals so
    // SIGTERM/SIGINT trigger a graceful exit. `lifecycle::run`'s
    // `SocketCleanup` Drop guard handles socket removal regardless of
    // which branch wins.
    let task_manager_for_loop = task_manager.clone();
    let daemon_fut = ah_daemon::lifecycle::run(config, move |stream| {
        let tm = task_manager_for_loop.clone();
        async move {
            if let Err(err) = ah_daemon::rpc::server::serve_control_socket(tm, stream).await {
                warn!(?err, "control-socket session ended with error");
            }
        }
    });

    let result = tokio::select! {
        res = daemon_fut => res,
        sig = wait_for_shutdown_signal() => {
            info!(signal = sig, "received shutdown signal; exiting daemon");
            Ok(())
        }
    };

    drop(cleanup);
    result
}

#[cfg(unix)]
async fn wait_for_shutdown_signal() -> &'static str {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).expect("install SIGTERM handler");
    let mut int = signal(SignalKind::interrupt()).expect("install SIGINT handler");
    tokio::select! {
        _ = term.recv() => "SIGTERM",
        _ = int.recv() => "SIGINT",
    }
}

fn absolutize(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

impl StatusArgs {
    pub async fn run(self) -> Result<()> {
        let path = resolve_pid_file_path(self.pid_file.as_deref());
        let outcome = compute_status(&path);
        let (stdout_text, exit_code) = render_status(&outcome);
        // Direct stdout write; this is a user-facing CLI command.
        #[allow(clippy::disallowed_methods)]
        {
            print!("{stdout_text}");
        }
        if exit_code == 0 {
            Ok(())
        } else {
            std::process::exit(exit_code)
        }
    }
}

/// Result of inspecting the PID file for `ah daemon status`.
#[derive(Debug)]
pub enum StatusOutcome {
    Running {
        pid: u32,
        control_sock: PathBuf,
        uptime_ms: u128,
    },
    NotRunning(String),
}

/// Inspect the PID file and decide whether the daemon is alive.
pub fn compute_status(path: &Path) -> StatusOutcome {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return StatusOutcome::NotRunning(format!("no PID file at {}", path.display()));
        }
        Err(e) => {
            return StatusOutcome::NotRunning(format!(
                "failed to read PID file {}: {}",
                path.display(),
                e
            ));
        }
    };
    let parsed: DaemonPidFile = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            return StatusOutcome::NotRunning(format!("unparseable PID file: {}", e));
        }
    };
    if !is_pid_alive(parsed.pid) {
        return StatusOutcome::NotRunning(format!("pid {} not alive", parsed.pid));
    }
    let uptime_ms = chrono::DateTime::parse_from_rfc3339(&parsed.started_at)
        .ok()
        .map(|started| {
            let now = Utc::now();
            now.signed_duration_since(started.with_timezone(&Utc)).num_milliseconds().max(0) as u128
        })
        .unwrap_or(0);
    StatusOutcome::Running {
        pid: parsed.pid,
        control_sock: parsed.control_sock,
        uptime_ms,
    }
}

/// Convert a `StatusOutcome` into the human-readable lines documented in
/// acceptance criterion B7 plus an exit code (0 = running, 1 otherwise).
pub fn render_status(outcome: &StatusOutcome) -> (String, i32) {
    match outcome {
        StatusOutcome::Running {
            pid,
            control_sock,
            uptime_ms,
        } => {
            let s = format!(
                "running\npid={pid}\ncontrol_sock={}\nrest=\nuptime={uptime_ms}\n",
                control_sock.display()
            );
            (s, 0)
        }
        StatusOutcome::NotRunning(reason) => (format!("not running\n({reason})\n"), 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Missing PID file is reported as not-running.
    #[test]
    fn status_handles_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("does-not-exist.pid");
        let outcome = compute_status(&path);
        assert!(matches!(outcome, StatusOutcome::NotRunning(_)));
        let (text, exit) = render_status(&outcome);
        assert!(text.starts_with("not running\n"));
        assert_eq!(exit, 1);
    }

    /// Unparseable PID file is reported as not-running.
    #[test]
    fn status_handles_garbage_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("garbage.pid");
        std::fs::write(&path, b"not json").unwrap();
        let outcome = compute_status(&path);
        match outcome {
            StatusOutcome::NotRunning(reason) => {
                assert!(reason.contains("unparseable"), "got: {reason}");
            }
            other => panic!("expected NotRunning, got {other:?}"),
        }
    }

    /// Live PID file produces a `running` payload.
    #[cfg(unix)]
    #[test]
    fn status_running_payload_for_self_pid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alive.pid");
        let contents = DaemonPidFile {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            started_at: Utc::now().to_rfc3339(),
            control_sock: PathBuf::from("/tmp/sock"),
        };
        write_pid_file_atomic(&path, &contents).unwrap();
        let outcome = compute_status(&path);
        match &outcome {
            StatusOutcome::Running {
                pid, control_sock, ..
            } => {
                assert_eq!(*pid, std::process::id());
                assert_eq!(control_sock, &PathBuf::from("/tmp/sock"));
            }
            other => panic!("expected Running, got {other:?}"),
        }
        let (text, exit) = render_status(&outcome);
        assert!(text.contains("running\n"));
        assert!(text.contains(&format!("pid={}", std::process::id())));
        assert!(text.contains("control_sock=/tmp/sock"));
        assert!(text.contains("uptime="));
        assert_eq!(exit, 0);
    }
}
