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

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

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

/// Serialized contents of the daemon PID file. The shape is the M2 subset
/// of the schema documented in `Auto-Daemonization.md` §_PID file_;
/// later milestones add `rest`, `task_manager_sock`, and `acp_sock`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonPidFile {
    pub pid: u32,
    pub version: String,
    pub started_at: String,
    pub control_sock: PathBuf,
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

    // Race the daemon's accept loop against the OS shutdown signals so
    // SIGTERM/SIGINT trigger a graceful exit. `lifecycle::run`'s
    // `SocketCleanup` Drop guard handles socket removal regardless of
    // which branch wins.
    let daemon_fut = ah_daemon::lifecycle::run(config, |stream| async move {
        // M2: control socket has no business logic yet. Connections are
        // accepted (which resets the idle timer in the lifecycle helper)
        // and immediately closed.
        drop(stream);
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

/// Atomically write the PID file via `write <path>.tmp` + `rename`.
pub fn write_pid_file_atomic(path: &Path, contents: &DaemonPidFile) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating PID file parent {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(contents).context("serializing PID file")?;
    let tmp = path.with_extension("pid.tmp");
    fs::write(&tmp, json.as_bytes())
        .with_context(|| format!("writing temporary PID file {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("renaming PID file into place {}", path.display()))?;
    Ok(())
}

/// Read and parse the PID file. Returns an error when the file exists but
/// cannot be parsed; returns `Ok(None)` when the file does not exist.
pub fn read_pid_file_opt(path: &Path) -> Result<Option<DaemonPidFile>> {
    match fs::read_to_string(path) {
        Ok(s) => {
            let parsed: DaemonPidFile = serde_json::from_str(&s)
                .with_context(|| format!("parsing PID file {}", path.display()))?;
            Ok(Some(parsed))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading PID file {}", path.display())),
    }
}

/// Strict variant: errors when the file is missing.
pub fn read_pid_file(path: &Path) -> Result<DaemonPidFile> {
    read_pid_file_opt(path)?.ok_or_else(|| anyhow!("PID file does not exist: {}", path.display()))
}

/// Liveness check via `kill(pid, 0)` on Unix. Treats `EPERM` as alive
/// (the process exists; we just lack permission to signal it). On
/// Windows, returns `true` unconditionally for now — the proper
/// `OpenProcess`/`GetExitCodeProcess` check lands when Windows daemon
/// support arrives.
pub fn is_pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        if pid == 0 {
            return false;
        }
        // `kill(pid, 0)` returns 0 on success, -1 on failure with errno set.
        // Errno `ESRCH` means no such process; `EPERM` means alive but we
        // can't signal it.
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        errno == libc::EPERM
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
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

    /// PID file round-trips through the atomic writer.
    #[test]
    fn pid_file_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.pid");
        let contents = DaemonPidFile {
            pid: 4242,
            version: "0.0.0-test".into(),
            started_at: Utc::now().to_rfc3339(),
            control_sock: PathBuf::from("/tmp/test.sock"),
        };
        write_pid_file_atomic(&path, &contents).unwrap();
        assert!(path.exists());
        let parsed = read_pid_file(&path).unwrap();
        assert_eq!(parsed, contents);
    }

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

    /// `is_pid_alive` returns true for the current process.
    #[cfg(unix)]
    #[test]
    fn is_pid_alive_for_self() {
        assert!(is_pid_alive(std::process::id()));
    }

    /// `is_pid_alive` returns false for an obviously-dead PID.
    #[cfg(unix)]
    #[test]
    fn is_pid_alive_rejects_invalid_pid() {
        // Any errno other than EPERM should be considered dead. Pick an
        // out-of-range PID that the kernel will report ESRCH for.
        // u32::MAX exceeds `pid_t` max on every supported platform; the
        // cast wraps to a negative value which `kill(2)` rejects with
        // ESRCH.
        assert!(!is_pid_alive(u32::MAX - 1));
    }
}
