// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Launch step: start the deployed daemon detached and capture its ready line.
//!
//! The daemon prints a single machine-readable ready line on stdout once both
//! listeners are bound (`ah-remote-session-daemon ready fs=… command-exec=…`,
//! see `ah_remote_session_daemon::READY_LINE_PREFIX`). Because the daemon then
//! blocks serving, we cannot capture stdout from a foreground `exec`. Instead
//! we launch it **detached** with stdout redirected to a per-session file on
//! the remote, capture the daemon PID, then poll that file for the ready line
//! and parse the two socket paths out of it.

use ah_remote_exec::{RemoteExecutor, Result};
use ah_remote_session_daemon::READY_LINE_PREFIX;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tracing::{debug, info};

/// Default wall-clock budget for a deployed daemon to emit its ready line.
///
/// Full-suite runs can put loopback SSH startup under enough load that the old
/// 20s budget expired before a healthy daemon wrote `daemon.ready`.
pub const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(60);

/// A launched remote daemon: its PID and the remote socket paths parsed from
/// the ready line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchedDaemon {
    /// PID of the detached daemon process on the remote host.
    pub pid: u32,
    /// Remote AgentHarborFS (filesystem) socket path.
    pub fs_socket: PathBuf,
    /// Remote command-exec socket path.
    pub command_exec_socket: PathBuf,
    /// Remote path of the daemon's captured stdout (ready line).
    pub ready_file: String,
    /// Remote path of the daemon's captured stderr log.
    pub log_file: String,
}

/// Parse the `fs=…` / `command-exec=…` tokens out of a ready line. Returns
/// `None` if the line is not a ready line or is missing a token.
pub fn parse_ready_line(line: &str) -> Option<(PathBuf, PathBuf)> {
    if !line.starts_with(READY_LINE_PREFIX) {
        return None;
    }
    let mut fs = None;
    let mut cmd = None;
    for tok in line.split_whitespace() {
        if let Some(rest) = tok.strip_prefix("fs=") {
            fs = Some(PathBuf::from(rest));
        } else if let Some(rest) = tok.strip_prefix("command-exec=") {
            cmd = Some(PathBuf::from(rest));
        }
    }
    Some((fs?, cmd?))
}

/// Options for [`launch_daemon`].
#[derive(Debug, Clone)]
pub struct LaunchOptions {
    /// Remote path of the deployed daemon binary.
    pub remote_binary: String,
    /// Per-session remote scratch directory (must already exist).
    pub scratch_dir: String,
    /// Remote FS socket path the daemon should bind.
    pub fs_socket: String,
    /// Remote command-exec socket path the daemon should bind.
    pub command_exec_socket: String,
    /// Optional managed idle-timeout override in seconds.
    ///
    /// `None` resolves to [`crate::DEFAULT_MANAGED_IDLE_TIMEOUT_SECS`]. Every
    /// managed launch validates the resolved value and forwards a finite
    /// `--idle-timeout`; zero never disables cleanup through this API.
    pub idle_timeout_secs: Option<u64>,
    /// Remote path of the deployed FS interpose shared library, forwarded to the
    /// daemon's `--fs-shim-path` so command-exec children preload it and their
    /// file I/O interposes to the daemon's loopback FS socket (§4.6). `None`
    /// leaves command-exec children running without FS interpose.
    pub fs_shim_path: Option<String>,
    /// Server backend mode wired into the daemon's `--mode` flag
    /// (SSH-Remote-Sessions §1.1). `"in-place"` is the default.
    pub mode: String,
    /// Remote working directory wired into the daemon's `--workdir` (the
    /// in-place real-FS root / overlay root). `None` leaves the daemon's
    /// default.
    pub workdir: Option<String>,
    /// Optional routing-witness nonce wired into the daemon's
    /// `--command-exec-nonce`. The daemon injects it into every command-exec
    /// child's environment as `AH_REMOTE_EXEC_NONCE=<value>`. `None` (the
    /// default and production behavior) injects nothing.
    pub command_exec_nonce: Option<String>,
    /// How long to wait for the ready line to appear.
    pub ready_timeout: Duration,
}

/// Launch the daemon detached on the remote and capture its ready line.
///
/// Runs (roughly):
///
/// ```sh
/// nohup <binary> <fs_socket> --command-exec-socket <cmd_socket> \
///       --idle-timeout N > <ready_file> 2> <log_file> &
/// echo $!
/// ```
///
/// then polls `<ready_file>` (via `cat` over the executor) until the ready line
/// is present, parses the two socket paths, and returns a [`LaunchedDaemon`].
pub async fn launch_daemon(
    executor: &dyn RemoteExecutor,
    opts: &LaunchOptions,
) -> Result<LaunchedDaemon> {
    // `LaunchOptions` is public for custom orchestrators, so enforce the same
    // managed policy here before invoking the executor. `RemoteSession::open`
    // validates earlier still, before it creates any SSH state.
    let idle_timeout_secs = crate::resolve_managed_idle_timeout(opts.idle_timeout_secs)?;
    let ready_file = format!("{}/daemon.ready", opts.scratch_dir.trim_end_matches('/'));
    let log_file = format!("{}/daemon.log", opts.scratch_dir.trim_end_matches('/'));

    let daemon_cmd = build_daemon_command(opts, idle_timeout_secs);

    let launch = build_launch_command(&daemon_cmd, &ready_file, &log_file);

    debug!(launch = %launch, "launching remote daemon detached");
    let out = executor.exec(&launch, Duration::from_secs(30)).await?;
    let pid: u32 = out
        .stdout_trimmed()
        .lines()
        .next_back()
        .and_then(|s| s.trim().parse().ok())
        .ok_or_else(|| {
            ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                "could not parse daemon PID from launch output: {:?}",
                out.stdout
            ))
        })?;

    // Poll the ready file until the ready line shows up.
    let deadline = Instant::now() + opts.ready_timeout;
    loop {
        let cat = executor
            .exec(
                &format!("cat {} 2>/dev/null || true", shell_quote(&ready_file)),
                Duration::from_secs(15),
            )
            .await?;
        for line in cat.stdout.lines() {
            if let Some((fs_socket, command_exec_socket)) = parse_ready_line(line.trim()) {
                info!(pid, "remote daemon ready");
                return Ok(LaunchedDaemon {
                    pid,
                    fs_socket,
                    command_exec_socket,
                    ready_file,
                    log_file,
                });
            }
        }

        if Instant::now() >= deadline {
            // Surface the daemon log to make a startup failure debuggable.
            let log = executor
                .exec(
                    &format!("cat {} 2>/dev/null || true", shell_quote(&log_file)),
                    Duration::from_secs(15),
                )
                .await
                .map(|o| o.stdout)
                .unwrap_or_default();
            return Err(ah_remote_exec::RemoteExecError::Other(anyhow::anyhow!(
                "timed out waiting for remote daemon ready line (pid {}; ready file {}; log file {}); daemon log:\n{}",
                pid,
                ready_file,
                log_file,
                log.trim()
            )));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Build the daemon invocation (without the `setsid nohup … &` wrapper) from
/// [`LaunchOptions`]. Factored out so the flag wiring — in particular the
/// `--fs-shim-path` deployment flag (M8 Part 1, §4.6) — has lowest-layer test
/// coverage without a live SSH connection.
pub(super) fn build_daemon_command(opts: &LaunchOptions, idle_timeout_secs: u64) -> String {
    let mut daemon_cmd = format!(
        "{} {} --command-exec-socket {} --mode {}",
        shell_quote(&opts.remote_binary),
        shell_quote(&opts.fs_socket),
        shell_quote(&opts.command_exec_socket),
        shell_quote(&opts.mode),
    );
    if let Some(ref workdir) = opts.workdir {
        daemon_cmd.push_str(&format!(" --workdir {}", shell_quote(workdir)));
    }
    daemon_cmd.push_str(&format!(" --idle-timeout {idle_timeout_secs}"));
    // Wire the deployed FS interpose shim so the command-exec service injects it
    // into every remote child (loopback FS interpose, §4.6). Without this the
    // daemon runs command-exec children with no FS interpose and they would NOT
    // share the agent's forwarded FsCore.
    if let Some(ref shim) = opts.fs_shim_path {
        daemon_cmd.push_str(&format!(" --fs-shim-path {}", shell_quote(shim)));
    }
    // Wire the routing-witness nonce so the daemon injects `AH_REMOTE_EXEC_NONCE`
    // into every command-exec child (tests only; production leaves it unset).
    if let Some(ref nonce) = opts.command_exec_nonce {
        daemon_cmd.push_str(&format!(" --command-exec-nonce {}", shell_quote(nonce)));
    }
    // Hand the scratch dir to the daemon so it self-cleans on shutdown even if
    // the local side dies without calling `RemoteSession::close` (M7).
    daemon_cmd.push_str(&format!(
        " --cleanup-scratch-dir {}",
        shell_quote(opts.scratch_dir.trim_end_matches('/'))
    ));
    daemon_cmd
}

/// Build the remote shell wrapper that starts the daemon detached and prints
/// the background PID. `setsid` is used where available, but macOS and other
/// minimal remotes may not provide it.
fn build_launch_command(daemon_cmd: &str, ready_file: &str, log_file: &str) -> String {
    let ready = shell_quote(ready_file);
    let log = shell_quote(log_file);
    format!(
        "if command -v setsid >/dev/null 2>&1; then \
         setsid nohup {cmd} > {ready} 2> {log} < /dev/null & echo $!; \
         else nohup {cmd} > {ready} 2> {log} < /dev/null & echo $!; fi",
        cmd = daemon_cmd,
    )
}

/// Minimal single-quote shell escaping for paths embedded in remote commands.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_log::TestLog;
    use ah_remote_exec::mock::MockRemoteExecutor;

    /// @tag ah-remote-session ssh-remote-sessions m1 launch
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn parses_ready_line_paths() {
        let line = "ah-remote-session-daemon ready fs=/run/s/fs.sock command-exec=/run/s/cmd.sock";
        let (fs, cmd) = parse_ready_line(line).unwrap();
        assert_eq!(fs, PathBuf::from("/run/s/fs.sock"));
        assert_eq!(cmd, PathBuf::from("/run/s/cmd.sock"));
    }

    /// @tag ah-remote-session ssh-remote-sessions m1 launch
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn rejects_non_ready_line() {
        assert!(parse_ready_line("some other log line").is_none());
    }

    /// Keep the default startup budget above the full-suite loopback SSH latency
    /// observed under load.
    ///
    /// @tag ah-remote-session ssh-remote-sessions launch timeout
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn default_ready_timeout_allows_full_suite_startup_slack() {
        assert!(
            DEFAULT_READY_TIMEOUT >= Duration::from_secs(60),
            "default remote daemon ready timeout regressed: {DEFAULT_READY_TIMEOUT:?}"
        );
    }

    fn opts_with_shim(shim: Option<&str>) -> LaunchOptions {
        LaunchOptions {
            remote_binary: "/scratch/ah-remote-session-daemon".into(),
            scratch_dir: "/scratch".into(),
            fs_socket: "/scratch/fs.sock".into(),
            command_exec_socket: "/scratch/command-exec.sock".into(),
            idle_timeout_secs: Some(crate::DEFAULT_MANAGED_IDLE_TIMEOUT_SECS),
            fs_shim_path: shim.map(|s| s.to_string()),
            mode: "agentharborfs".into(),
            workdir: None,
            command_exec_nonce: None,
            ready_timeout: DEFAULT_READY_TIMEOUT,
        }
    }

    /// (M8 Part 1) When a deployed FS shim path is set, the daemon command wires
    /// it via `--fs-shim-path` so the command-exec service injects it into remote
    /// children (loopback FS interpose, §4.6).
    ///
    /// @tag ah-remote-session ssh-remote-sessions m8 launch fs-shim
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn daemon_command_includes_fs_shim_path_when_set() {
        let cmd = build_daemon_command(
            &opts_with_shim(Some("/scratch/agentharborfs-interpose-shim")),
            crate::DEFAULT_MANAGED_IDLE_TIMEOUT_SECS,
        );
        assert!(
            cmd.contains("--fs-shim-path '/scratch/agentharborfs-interpose-shim'"),
            "daemon command must wire the deployed shim via --fs-shim-path; got: {cmd}"
        );
        // Sanity: the FS + command-exec sockets are still wired.
        assert!(cmd.contains("--command-exec-socket '/scratch/command-exec.sock'"));
        assert!(cmd.contains("'/scratch/fs.sock'"));
    }

    /// (M8 Part 1) When no shim path is set, `--fs-shim-path` is absent (the
    /// daemon then runs command-exec children without FS interpose).
    ///
    /// @tag ah-remote-session ssh-remote-sessions m8 launch fs-shim
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn daemon_command_omits_fs_shim_path_when_unset() {
        let cmd = build_daemon_command(
            &opts_with_shim(None),
            crate::DEFAULT_MANAGED_IDLE_TIMEOUT_SECS,
        );
        assert!(
            !cmd.contains("--fs-shim-path"),
            "no shim path → no --fs-shim-path flag; got: {cmd}"
        );
    }

    /// The routing-witness nonce is wired via `--command-exec-nonce` when set,
    /// and omitted otherwise (production leaves it unset).
    ///
    /// @tag ah-remote-session ssh-remote-sessions launch command-exec-nonce
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn daemon_command_wires_command_exec_nonce_when_set() {
        let opts = LaunchOptions {
            command_exec_nonce: Some("nonce-abc123".into()),
            ..opts_with_shim(None)
        };
        let cmd = build_daemon_command(&opts, crate::DEFAULT_MANAGED_IDLE_TIMEOUT_SECS);
        assert!(
            cmd.contains("--command-exec-nonce 'nonce-abc123'"),
            "must wire --command-exec-nonce when set; got: {cmd}"
        );

        let cmd_none = build_daemon_command(
            &opts_with_shim(None),
            crate::DEFAULT_MANAGED_IDLE_TIMEOUT_SECS,
        );
        assert!(
            !cmd_none.contains("--command-exec-nonce"),
            "no nonce → no --command-exec-nonce flag; got: {cmd_none}"
        );
    }

    /// (M9) In-place mode wires `--mode in-place` + `--workdir` and, with no
    /// shim deployed (the in-place default), omits `--fs-shim-path`.
    ///
    /// @tag ah-remote-session ssh-remote-sessions m9 launch inplace
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn daemon_command_wires_inplace_mode_and_workdir() {
        let opts = LaunchOptions {
            mode: "in-place".into(),
            workdir: Some("/srv/checkout".into()),
            fs_shim_path: None,
            ..opts_with_shim(None)
        };
        let cmd = build_daemon_command(&opts, crate::DEFAULT_MANAGED_IDLE_TIMEOUT_SECS);
        assert!(
            cmd.contains("--mode 'in-place'"),
            "must wire --mode in-place; got: {cmd}"
        );
        assert!(
            cmd.contains("--workdir '/srv/checkout'"),
            "must wire --workdir; got: {cmd}"
        );
        assert!(
            !cmd.contains("--fs-shim-path"),
            "in-place default deploys no shim; got: {cmd}"
        );
    }

    /// Remote launches must not require Linux-only `setsid` on macOS remotes.
    ///
    /// @tag ah-remote-session ssh-remote-sessions launch portable-detach
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[test]
    fn launch_command_falls_back_when_setsid_is_missing() {
        let launch = build_launch_command(
            "'/scratch/ah-remote-session-daemon' '/scratch/fs.sock'",
            "/scratch/daemon.ready",
            "/scratch/daemon.log",
        );
        assert!(
            launch.contains("command -v setsid >/dev/null 2>&1"),
            "launch wrapper must probe setsid availability; got: {launch}"
        );
        assert!(
            launch.contains("then setsid nohup '/scratch/ah-remote-session-daemon'"),
            "setsid branch should preserve Linux detach behavior; got: {launch}"
        );
        assert!(
            launch.contains("else nohup '/scratch/ah-remote-session-daemon'"),
            "fallback branch should work on remotes without setsid; got: {launch}"
        );
        assert!(
            launch.contains("& echo $!"),
            "each launch branch must print the background daemon PID; got: {launch}"
        );
    }

    /// The lower-level launch API must reject invalid managed lifecycle policy
    /// before executing even the initial detached-launch command.
    ///
    /// @tag ah-remote-session ssh-remote-sessions lifecycle idle-timeout
    /// @spec specs/Public/SSH-Remote-Sessions.md
    #[tokio::test]
    async fn invalid_launch_timeout_is_rejected_before_remote_execution() {
        let mut log = TestLog::new("invalid_launch_timeout_is_rejected_before_remote_execution");
        let executor = MockRemoteExecutor::new("example.invalid", "test-user");
        let opts = LaunchOptions {
            idle_timeout_secs: Some(0),
            ..opts_with_shim(None)
        };

        let error = launch_daemon(&executor, &opts)
            .await
            .expect_err("zero must not disable cleanup for a managed launch");
        let commands = executor.recorded_commands();
        log.record(format!("launch error: {error}"));
        log.record(format!("recorded remote commands: {commands:?}"));

        assert!(
            matches!(error, ah_remote_exec::RemoteExecError::InvalidConfig { .. }),
            "invalid timeout must return InvalidConfig: {error}"
        );
        assert!(
            commands.is_empty(),
            "invalid timeout must be rejected before remote execution: {commands:?}"
        );
    }
}
