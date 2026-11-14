// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NI-M7 (4), Layer-2 loopback: a remote agent's signal death reads as a
//! local one (`specs/Session-Activity-States.md` § How an execution ends,
//! decision 4; `specs/SSH-Remote-Sessions.md` §4.5).
//!
//! The real `RemoteSession` orchestrator opens a session over a real
//! `ssh localhost` (the M1 local sshd fixture) with the real
//! `ah-remote-session-daemon`, and the real passthrough recorder runs its
//! command through the forwarded command-exec socket
//! (`PassthroughRecorder::from_remote_command_exec`). A remote child that a
//! signal kills ends the recording `signaled`, with the code `1` the PTY
//! backend reports for it, so the recorder reads it as the lost execution it
//! is rather than a crash; a remote child that exits with a code ends it with
//! that code and not `signaled`.
//!
//! Nothing is mocked: the sshd, the daemon, the PTY and the recorder are
//! real. The daemon binary is the one built for this checkout
//! (`AH_REMOTE_SESSION_DAEMON_BIN`, else `target/<profile>/`); a stale one
//! that predates `PtyExitSignal` fails the signal clause.
//!
//! @tag ah-remote-session ssh-remote-sessions loopback layer2
//! @spec specs/Session-Activity-States.md

#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

use ah_recorder::passthrough_recorder::{
    ExitStatus, PassthroughRecorder, PassthroughRecorderConfig,
};
use ah_remote_exec::test_support::LocalSshd;
use ah_remote_exec::{RemoteExecutor, SshRemoteExecutor};
use ah_remote_session::{RemoteSession, RemoteSessionConfig, ServerMode};
use tokio::net::UnixStream;

/// Keep ControlMaster / forward sockets under the AF_UNIX path cap.
fn use_short_socket_tmpdir() {
    // SAFETY: each test binary runs as its own process under nextest.
    unsafe {
        std::env::set_var("TMPDIR", "/tmp");
    }
}

/// The daemon binary this checkout built (see `m9_inplace_loopback.rs`).
fn require_daemon() -> PathBuf {
    if let Some(p) = std::env::var_os("AH_REMOTE_SESSION_DAEMON_BIN") {
        let p = PathBuf::from(p);
        if p.exists() {
            return p;
        }
    }
    let target_dir = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.ancestors().nth(3).map(|a| a.to_path_buf()))
    });
    if let Some(target_dir) = target_dir {
        for profile in &["debug", "release"] {
            let candidate = target_dir.join(profile).join("ah-remote-session-daemon");
            if candidate.exists() {
                return candidate;
            }
        }
    }
    panic!(
        "ah-remote-session-daemon binary not found; built by `just build-rust-test-binaries`; \
         set AH_REMOTE_SESSION_DAEMON_BIN to override."
    )
}

/// Record `script` (run by `sh -c`) through the session's command-exec
/// socket; the recording's exit status.
async fn record_remote(local_cmd: &std::path::Path, script: &str) -> ExitStatus {
    let dir = tempfile::tempdir().expect("tempdir");
    let stream = UnixStream::connect(local_cmd).await.expect("connect command-exec");
    let config = PassthroughRecorderConfig {
        command: "sh".to_string(),
        args: vec!["-c".to_string(), script.to_string()],
        session_socket_path: Some(dir.path().join("session.sock")),
        out_file: Some(dir.path().join("remote.ahr")),
        session_socket_grace_period_ms: 0,
        ..Default::default()
    };
    let mut recorder = PassthroughRecorder::from_remote_command_exec(stream, config)
        .await
        .expect("start the remote recorder");
    tokio::time::timeout(Duration::from_secs(60), recorder.run())
        .await
        .expect("the remote command ends within a minute")
        .expect("recorder run")
        .exit_status
}

/// A remote child killed by a signal ends its recording `signaled`; one
/// that exits with a code ends it with that code, not `signaled`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_ni_m7_4_a_remote_signal_death_reads_as_a_local_one() {
    use_short_socket_tmpdir();
    let sshd = LocalSshd::start().expect("local sshd fixture");
    let daemon = require_daemon();
    let probe = SshRemoteExecutor::new(sshd.remote_host(), sshd.ssh_config())
        .await
        .expect("probe executor");
    let workdir = format!("/tmp/ah-ni-m7-4-{}", std::process::id());
    probe
        .exec(&format!("mkdir -p '{workdir}'"), Duration::from_secs(15))
        .await
        .expect("create remote workdir");
    let session = RemoteSession::open(RemoteSessionConfig {
        host: sshd.remote_host(),
        ssh_config: sshd.ssh_config(),
        daemon_binary: daemon,
        fs_shim_binary: None,
        idle_timeout_secs: Some(30),
        mode: ServerMode::default(),
        workdir: Some(workdir.clone()),
        provision_source: Default::default(),
        command_exec_nonce: None,
    })
    .await
    .expect("open the remote session");
    let local_cmd = session.local_command_exec_socket().to_path_buf();

    let killed = record_remote(&local_cmd, "kill -KILL $$").await;
    assert!(
        killed.signaled,
        "a remote child killed by SIGKILL reads as a signal death, not a crash: {killed:?}"
    );

    let exited = record_remote(&local_cmd, "exit 3").await;
    assert_eq!(
        (exited.code, exited.signaled),
        (Some(3), false),
        "a remote exit with a code keeps its code: {exited:?}"
    );

    drop(session);
    let _ = probe.exec(&format!("rm -rf '{workdir}'"), Duration::from_secs(15)).await;
}
