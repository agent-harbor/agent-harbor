// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//! M3 verification: a remotely-executed command and the agent's *forwarded* FS
//! share one `FsCore` via the daemon's loopback socket (SSH-Remote-Sessions
//! §4.6).
//!
//! Topology under test (no SSH — everything loopback on one host):
//!
//! ```text
//!   "agent" interpose process  ──(AGENTFS_INTERPOSE_REMOTE=1, FD-less)──┐
//!                                                                       ▼
//!                                                          RemoteSessionDaemon
//!                                                            └── one FsCore ──
//!                                                                       ▲
//!   remote command (via command-exec service) ──(loopback FD-passing)──┘
//! ```
//!
//! The agent writes a file through the *remote-mode* (network-style) interpose
//! path; a command executed through the command-exec service reads it back
//! through the *loopback* interpose path — and vice-versa. Both observe the
//! same bytes, proving a single shared `FsCore`.
//!
//! @tag agentfs-e2e ssh-remote-sessions m3
//! @spec specs/Public/SSH-Remote-Sessions.md

#![cfg(all(unix, not(target_os = "windows")))]

use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_recorder::passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig};
use ah_remote_session_daemon::{RemoteSessionConfig, RemoteSessionDaemon, ServerMode};
use tokio::net::UnixStream;

#[cfg(target_os = "linux")]
const SHIM_EXT: &str = "so";
#[cfg(target_os = "macos")]
const SHIM_EXT: &str = "dylib";

const HELPER_BIN: &str = env!("CARGO_BIN_EXE_agentfs-e2e-test-helper");

/// Locate the built interpose shim (mirrors `agentfs-e2e-tests::find_shim_path`).
fn find_shim_path() -> PathBuf {
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join(&profile);
    let direct = root.join(format!("libagentfs_interpose_shim.{}", SHIM_EXT));
    if direct.exists() {
        return direct;
    }
    let deps = root.join("deps");
    if let Ok(entries) = std::fs::read_dir(&deps) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(OsStr::to_str) {
                if name.starts_with("libagentfs_interpose_shim")
                    && name.ends_with(&format!(".{}", SHIM_EXT))
                {
                    return path;
                }
            }
        }
    }
    panic!(
        "interpose shim not found at {}; build test deps first",
        direct.display()
    );
}

/// Run the helper as the *agent's forwarded FS* process: FD-less remote mode
/// (`AGENTFS_INTERPOSE_REMOTE=1`) against the daemon's FS socket — the path the
/// agent's own file syscalls take in a real remote session.
fn run_agent_interpose(
    fs_socket: &std::path::Path,
    shim: &std::path::Path,
    scenario: &str,
    scenario_args: &[&str],
) -> std::process::Output {
    let mut cmd = Command::new(HELPER_BIN);
    cmd.env("LD_PRELOAD", shim)
        .env("DYLD_INSERT_LIBRARIES", shim)
        .env("AGENTFS_INTERPOSE_SOCKET", fs_socket)
        .env("AGENTFS_INTERPOSE_REMOTE", "1")
        .env("AGENTFS_INTERPOSE_ALLOWLIST", "*")
        .env("AGENTFS_INTERPOSE_FAIL_FAST", "1")
        .arg(scenario);
    for a in scenario_args {
        cmd.arg(a);
    }
    cmd.output().expect("run agent interpose helper")
}

/// Run the helper as a *remote command* through the daemon's command-exec
/// service. The daemon injects the loopback FS interpose env (FD-passing)
/// itself; we only supply argv via the recorder.
async fn run_remote_command(
    command_exec_socket: &std::path::Path,
    scenario: &str,
    scenario_args: &[&str],
) -> (Option<u32>, String) {
    let mut args = vec![scenario.to_string()];
    args.extend(scenario_args.iter().map(|s| s.to_string()));

    // The command-exec spawn handshake itself is proven by the isolated
    // `m3_command_exec` suite. Under the full agentfs-e2e suite's heavy parallel
    // load the daemon can transiently drop a connection before its SpawnAck
    // (resource pressure), so retry the connect+spawn a few times to keep this
    // integration test non-flaky under load. Every attempt re-runs the same
    // idempotent scenario (read, or truncating overwrite); assertions on the
    // command's behaviour are unchanged.
    let mut last_err = String::new();
    for attempt in 0u32..8 {
        let output_buffer = Arc::new(std::sync::Mutex::new(Vec::new()));
        let config = PassthroughRecorderConfig {
            command: HELPER_BIN.to_string(),
            args: args.clone(),
            pty_cols: 80,
            pty_rows: 24,
            session_socket_grace_period_ms: 0,
            output_buffer: Some(Arc::clone(&output_buffer)),
            ..Default::default()
        };
        let attempt_result = async {
            let stream = UnixStream::connect(command_exec_socket)
                .await
                .map_err(|e| format!("connect: {e}"))?;
            let mut recorder = PassthroughRecorder::from_remote_command_exec(stream, config)
                .await
                .map_err(|e| format!("handshake: {e:#}"))?;
            let result = recorder.run().await.map_err(|e| format!("run: {e:#}"))?;
            let out = String::from_utf8_lossy(&output_buffer.lock().unwrap()).to_string();
            Ok::<(Option<u32>, String), String>((result.exit_status.code, out))
        }
        .await;
        match attempt_result {
            Ok(ok) => return ok,
            Err(e) => {
                last_err = e;
                tokio::time::sleep(Duration::from_millis(50 * u64::from(attempt + 1))).await;
            }
        }
    }
    panic!("remote command failed after retries: {last_err}");
}

/// A file written by the agent (forwarded FS) is visible to a remotely-executed
/// command, and a file the remote command writes is visible back to the agent —
/// within one session, proving they share one FsCore via the loopback socket.
///
/// @tag agentfs-e2e ssh-remote-sessions m3
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_child_shares_agent_fs_view() {
    let shim = find_shim_path();
    let scratch = tempfile::tempdir().expect("scratch tempdir");
    let fs_socket = scratch.path().join("fs.sock");
    let command_exec_socket = scratch.path().join("command-exec.sock");

    // Workspace root backing the shared FsCore. Both the agent's forwarded FS
    // and the remote command address files *under* this directory, so the
    // parent exists in the FsCore (a fresh in-memory FsCore only has `/`).
    let workdir = scratch.path().join("ws");
    std::fs::create_dir(&workdir).expect("create workspace dir");
    let agent_file = workdir.join("from_agent.txt").to_string_lossy().to_string();
    let cmd_file = workdir.join("from_cmd.txt").to_string_lossy().to_string();

    // Start the full remote-session daemon (FS + command-exec) on a dedicated
    // thread. The command-exec service injects the loopback FS shim against
    // *this* daemon's fs.sock for the children it spawns.
    let config = RemoteSessionConfig {
        fs_socket: fs_socket.clone(),
        command_exec_socket: Some(command_exec_socket.clone()),
        lower_dir: Some(workdir.clone()),
        upper_dir: None,
        workdir: Some(workdir.clone()),
        idle_timeout: None,
        fs_shim_path: Some(shim.clone()),
        cleanup_scratch_dir: None,
        // This e2e exercises the AgentFS overlay backend (the M2/M3 path).
        mode: ServerMode::Agentfs,
        confine: true,
        command_exec_nonce: None,
    };
    let daemon = RemoteSessionDaemon::bind(config).expect("bind remote-session daemon");
    let shutdown = daemon.shutdown_handle();
    let daemon_thread = std::thread::spawn(move || {
        daemon.run().expect("daemon run");
    });

    // Wait for both sockets to be bound.
    for _ in 0..200 {
        if fs_socket.exists() && command_exec_socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(fs_socket.exists(), "FS socket not bound");
    assert!(
        command_exec_socket.exists(),
        "command-exec socket not bound"
    );

    // Direction 1: agent (forwarded FS, remote mode) writes; remote command reads.
    let agent_text = "from-agent-forwarded-fs";
    let write_out = run_agent_interpose(&fs_socket, &shim, "m3-write", &[&agent_file, agent_text]);
    assert!(
        write_out.status.success(),
        "agent interpose write failed: stdout={} stderr={}",
        String::from_utf8_lossy(&write_out.stdout),
        String::from_utf8_lossy(&write_out.stderr)
    );

    let (read_code, read_out) =
        run_remote_command(&command_exec_socket, "m3-read", &[&agent_file]).await;
    assert_eq!(read_code, Some(0), "remote read command should exit 0");
    assert!(
        read_out.contains(&format!("READ {agent_text}")),
        "remote command must see the agent-written file; output was:\n{read_out}"
    );

    // Direction 2: remote command writes; agent (forwarded FS) reads it back.
    let cmd_text = "from-remote-command";
    let (write_code, _wout) =
        run_remote_command(&command_exec_socket, "m3-write", &[&cmd_file, cmd_text]).await;
    assert_eq!(write_code, Some(0), "remote write command should exit 0");

    let read_back = run_agent_interpose(&fs_socket, &shim, "m3-read", &[&cmd_file]);
    assert!(
        read_back.status.success(),
        "agent interpose read failed: stdout={} stderr={}",
        String::from_utf8_lossy(&read_back.stdout),
        String::from_utf8_lossy(&read_back.stderr)
    );
    let read_back_str = String::from_utf8_lossy(&read_back.stdout);
    assert!(
        read_back_str.contains(&format!("READ {cmd_text}")),
        "agent must see the remote-command-written file; output was:\n{read_back_str}"
    );

    // Teardown.
    shutdown.request_shutdown();
    let _ = tokio::task::spawn_blocking(move || daemon_thread.join()).await;
}
