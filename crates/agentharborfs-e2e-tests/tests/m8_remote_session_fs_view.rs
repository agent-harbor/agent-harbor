// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//! M8 Part 1 verification: a single shared `FsCore` across the **full**
//! `RemoteSession` path (SSH-Remote-Sessions §4.6).
//!
//! This is the real-session analog of the M3 `remote_child_shares_agent_harbor_fs_view`
//! test, which used an *in-process* daemon with a directly-supplied
//! `fs_shim_path`. Here the topology is the production one:
//!
//! ```text
//!   "agent" interpose process ─(AGENTHARBORFS_INTERPOSE_REMOTE=1, FD-less)─┐
//!         (local host)                                               │ forwarded
//!                                                                    ▼ FS socket
//!                                                           ssh localhost (M1 fixture)
//!                                                                    │
//!                                                          ah-remote-session-daemon
//!                                                            (deployed over SSH)
//!                                                            └── one FsCore ──
//!                                                                    ▲
//!   remote command (command-exec service) ─(loopback FD-less, deployed shim)─┘
//! ```
//!
//! The agent writes a file through the *forwarded* FS socket (its own file
//! syscalls cross the SSH link); a command run through the *forwarded*
//! command-exec service — which the daemon spawns with the **deployed** FS
//! interpose shim injected via `--fs-shim-path` — reads it back, and vice-versa.
//! Both observe the same bytes, proving one shared `FsCore` across the whole
//! `RemoteSession` (the gap this milestone closes: before the fix the daemon was
//! launched WITHOUT `--fs-shim-path`, so the remote command had no FS interpose
//! and could not see the agent's forwarded writes).
//!
//! @tag agentharborfs-e2e ssh-remote-sessions m8 loopback layer2
//! @spec specs/SSH-Remote-Sessions.md

#![cfg(all(unix, not(target_os = "windows")))]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_recorder::passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig};
use ah_remote_exec::test_support::LocalSshd;
use ah_remote_exec::{RemoteExecutor, SshRemoteExecutor};
use ah_remote_session::{RemoteSession, RemoteSessionConfig, ServerMode};
use tokio::net::UnixStream;

const HELPER_BIN: &str = env!("CARGO_BIN_EXE_agentharborfs-e2e-test-helper");

/// Point AF_UNIX socket paths (ControlMaster + forwards) at a short base so they
/// stay under the ~104-byte `sun_path` cap even when the harness sets a long
/// `TMPDIR`. Mirrors the M1/M4 loopback suites.
fn use_short_socket_tmpdir() {
    // SAFETY: each test binary runs as its own process under nextest; setting an
    // env var here does not race other tests.
    unsafe {
        std::env::set_var("TMPDIR", "/tmp");
    }
}

/// Locate the built `ah-remote-session-daemon` binary in the cargo target dir.
fn require_daemon() -> PathBuf {
    if let Some(p) = std::env::var_os("AH_REMOTE_SESSION_DAEMON_BIN") {
        let p = PathBuf::from(p);
        if p.exists() {
            return p;
        }
    }
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.ancestors().nth(3).map(|a| a.to_path_buf()))
        })
        .expect("resolve target dir");
    for profile in &["debug", "release"] {
        let candidate = target_dir.join(profile).join("ah-remote-session-daemon");
        if candidate.exists() {
            return candidate;
        }
    }
    panic!(
        "ah-remote-session-daemon binary not found in target/{{debug,release}}/. \
         Build it with `just build-rust-test-binaries` or set \
         AH_REMOTE_SESSION_DAEMON_BIN."
    )
}

/// Run the helper as the *agent's forwarded FS* process: FD-less remote mode
/// (`AGENTHARBORFS_INTERPOSE_REMOTE=1`) against the **forwarded** FS socket — the path
/// the agent's own file syscalls take in a real remote session.
fn run_agent_interpose(
    local_fs_socket: &Path,
    shim: &Path,
    scenario: &str,
    scenario_args: &[&str],
) -> std::process::Output {
    use ah_process_output::ReliableOutput;
    let mut cmd = Command::new(HELPER_BIN);
    cmd.env("LD_PRELOAD", shim)
        .env("DYLD_INSERT_LIBRARIES", shim)
        .env("AGENTHARBORFS_INTERPOSE_SOCKET", local_fs_socket)
        .env("AGENTHARBORFS_INTERPOSE_REMOTE", "1")
        .env("AGENTHARBORFS_INTERPOSE_ALLOWLIST", "*")
        .env("AGENTHARBORFS_INTERPOSE_FAIL_FAST", "1")
        .arg(scenario);
    for a in scenario_args {
        cmd.arg(a);
    }
    cmd.reliable_output().expect("run agent interpose helper")
}

/// Run the helper as a *remote command* through the **forwarded** command-exec
/// service. The daemon injects the deployed loopback FS interpose shim itself
/// (via `--fs-shim-path`); we only supply argv via the passthrough recorder —
/// exactly as the agent's command-trace shim does in a real session.
async fn run_remote_command(
    local_command_exec_socket: &Path,
    scenario: &str,
    scenario_args: &[&str],
) -> (Option<u32>, String) {
    let mut args = vec![scenario.to_string()];
    args.extend(scenario_args.iter().map(|s| s.to_string()));

    // Under heavy parallel load the daemon can transiently drop a connection
    // before its SpawnAck; retry the connect+spawn a few times to stay
    // non-flaky. Each attempt re-runs the same idempotent scenario.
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
            let stream = UnixStream::connect(local_command_exec_socket)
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

/// Across the full `RemoteSession` path (deploy daemon + shim → forward sockets),
/// a file written by the agent through the *forwarded* FS socket is visible to a
/// remotely-executed command, and a file the remote command writes is visible
/// back to the agent — within one session, proving one shared `FsCore` reached
/// over the daemon's loopback socket with the **deployed** shim injected.
///
/// `remote_child_shares_agent_harbor_fs_view` (M3) proved this with an in-process
/// daemon; this is its real-`RemoteSession` analog (M8 Part 1).
///
/// @tag agentharborfs-e2e ssh-remote-sessions m8 loopback layer2
/// @spec specs/SSH-Remote-Sessions.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_session_child_shares_agent_harbor_fs_view() {
    use_short_socket_tmpdir();

    let shim = agentharborfs_e2e_tests::find_shim_path();
    let sshd = LocalSshd::start().expect("local sshd fixture");

    // Open the full RemoteSession: connect → deploy daemon AND shim → launch the
    // daemon with `--fs-shim-path` → forward both sockets locally.
    let mut session = RemoteSession::open(RemoteSessionConfig {
        host: sshd.remote_host(),
        ssh_config: sshd.ssh_config(),
        daemon_binary: require_daemon(),
        fs_shim_binary: Some(shim.clone()),
        // Bound cleanup if the E2E test aborts before explicit close.
        idle_timeout_secs: Some(60),
        // This e2e asserts the AgentHarborFS overlay FS view (the M2/M3/M8 path).
        mode: ServerMode::AgentHarborFs,
        workdir: None,
        provision_source: Default::default(),
        command_exec_nonce: None,
    })
    .await
    .expect("open remote session over loopback ssh");

    let local_fs = session.local_fs_socket().to_path_buf();
    let local_cmd = session.local_command_exec_socket().to_path_buf();

    // Root-level paths: the daemon launched by RemoteSession has a fresh
    // in-memory FsCore (no lower-dir/workdir overlay), whose only directory is
    // `/`, so we address files directly under it.
    let agent_file = format!("/ah_m8_from_agent_{}.txt", std::process::id());
    let cmd_file = format!("/ah_m8_from_cmd_{}.txt", std::process::id());

    // Direction 1: agent (forwarded FS, FD-less remote mode) writes; the remote
    // command (loopback FD-less via the deployed shim) reads it back.
    let agent_text = "from-agent-forwarded-fs";
    let write_out = run_agent_interpose(&local_fs, &shim, "m3-write", &[&agent_file, agent_text]);
    assert!(
        write_out.status.success(),
        "agent interpose write failed: stdout={} stderr={}",
        String::from_utf8_lossy(&write_out.stdout),
        String::from_utf8_lossy(&write_out.stderr)
    );

    let (read_code, read_out) = run_remote_command(&local_cmd, "m3-read", &[&agent_file]).await;
    assert_eq!(read_code, Some(0), "remote read command should exit 0");
    assert!(
        read_out.contains(&format!("READ {agent_text}")),
        "remote command (deployed shim, loopback interpose) must see the \
         agent's forwarded-FS write; output was:\n{read_out}"
    );

    // Direction 2: the remote command writes; the agent (forwarded FS) reads it.
    let cmd_text = "from-remote-command";
    let (write_code, _wout) =
        run_remote_command(&local_cmd, "m3-write", &[&cmd_file, cmd_text]).await;
    assert_eq!(write_code, Some(0), "remote write command should exit 0");

    let read_back = run_agent_interpose(&local_fs, &shim, "m3-read", &[&cmd_file]);
    assert!(
        read_back.status.success(),
        "agent interpose read failed: stdout={} stderr={}",
        String::from_utf8_lossy(&read_back.stdout),
        String::from_utf8_lossy(&read_back.stderr)
    );
    let read_back_str = String::from_utf8_lossy(&read_back.stdout);
    assert!(
        read_back_str.contains(&format!("READ {cmd_text}")),
        "agent must see the remote-command write through the shared FsCore; \
         output was:\n{read_back_str}"
    );

    // The shared state lives in the daemon's FsCore (in-memory), NOT on the
    // remote disk: confirm the command's write did not land as a real file on
    // the remote host (it was served by the loopback interpose, not the kernel).
    let probe = SshRemoteExecutor::new(sshd.remote_host(), sshd.ssh_config())
        .await
        .expect("probe executor");
    let real_disk = probe
        .exec(
            &format!("test -e '{cmd_file}' && echo EXISTS || echo ABSENT"),
            Duration::from_secs(15),
        )
        .await
        .expect("probe remote disk");
    assert_eq!(
        real_disk.stdout_trimmed(),
        "ABSENT",
        "the FsCore-served file must NOT exist on the remote real disk; \
         its presence would mean the shim was bypassed"
    );

    session.close().await.expect("close session");
}
