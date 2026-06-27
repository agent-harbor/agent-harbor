// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 resilience: killing the local task leaves no remote daemon, child, socket,
//! or scratch dir (SSH-Remote-Sessions §9). Runs over real `ssh localhost` via
//! the `ah_remote_exec::test_support::LocalSshd` fixture.
//!
//! @tag ah-remote-session ssh-remote-sessions m7 loopback layer2
//! @spec specs/Public/SSH-Remote-Sessions.md

#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

use ah_recorder::command_exec::{SpawnAck, SpawnRequest};
use ah_remote_exec::test_support::LocalSshd;
use ah_remote_exec::{RemoteExecutor, SshRemoteExecutor};
use ah_remote_session::{RemoteSession, RemoteSessionConfig};
use tokio::net::UnixStream;

/// Keep ControlMaster / forward sockets under the AF_UNIX path cap (mirrors the
/// M1 loopback suite).
fn use_short_socket_tmpdir() {
    // SAFETY: each test binary runs as its own process under nextest.
    unsafe {
        std::env::set_var("TMPDIR", "/tmp");
    }
}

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
        .expect("locate cargo target dir");
    for profile in &["debug", "release"] {
        let candidate = target_dir.join(profile).join("ah-remote-session-daemon");
        if candidate.exists() {
            return candidate;
        }
    }
    panic!("ah-remote-session-daemon binary not found; set AH_REMOTE_SESSION_DAEMON_BIN");
}

/// Killing the local task (here: dropping the command's forwarded connection
/// without a graceful `close()`) leaves no orphaned remote child, no surviving
/// daemon, and no scratch dir — the daemon kills in-flight children on client
/// disconnect, then idle-times-out and removes its scratch dir recursively.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_session_no_orphans_after_kill() {
    use_short_socket_tmpdir();
    let sshd = LocalSshd::start().expect("local sshd fixture");
    let daemon = require_daemon();

    // A short idle timeout so the daemon reaps itself promptly once the local
    // side goes away.
    let session = RemoteSession::open(RemoteSessionConfig {
        host: sshd.remote_host(),
        ssh_config: sshd.ssh_config(),
        daemon_binary: daemon,
        idle_timeout_secs: Some(2),
    })
    .await
    .expect("open remote session");

    // Provenance: the exact deployed binary's checksum is recorded locally (M7).
    assert_eq!(
        session.daemon_sha256().len(),
        64,
        "daemon binary sha256 provenance must be recorded"
    );

    let daemon_pid = session.daemon_pid();
    let scratch = session.scratch_dir().to_string();
    let local_cmd = session.local_command_exec_socket().to_path_buf();
    // A unique, silent, long-running remote command so we can detect an orphan.
    let marker = 2_100_000u64 + u64::from(std::process::id() % 100_000);
    // `[s]leep` so the pgrep process's own command line (which contains the
    // pattern text) does not self-match — a classic pgrep false positive.
    let pgrep = format!("pgrep -f '[s]leep {marker}' || true");

    // A separate probe connection that survives the simulated local "kill".
    let probe = SshRemoteExecutor::new(sshd.remote_host(), sshd.ssh_config())
        .await
        .expect("probe executor");

    // Start the silent command through the forwarded command-exec socket using
    // the raw Spawn handshake (a plain `UnixStream` is `Send`; the full recorder
    // future is not). Holding the stream open keeps the command alive.
    let mut stream = UnixStream::connect(&local_cmd).await.expect("connect command-exec");
    {
        let req = SpawnRequest::new("sleep", &[marker.to_string()], &[], None, 80, 24);
        let (mut rd, mut wr) = stream.split();
        req.write_to(&mut wr).await.expect("send SpawnRequest");
        let ack = SpawnAck::read_from(&mut rd).await.expect("read SpawnAck");
        assert!(ack.ok, "remote spawn must succeed: {}", ack.error_str());
    }

    // Wait until the command is actually running on the remote.
    let mut running = false;
    for _ in 0..60 {
        let out = probe.exec(&pgrep, Duration::from_secs(10)).await.unwrap();
        if !out.stdout_trimmed().is_empty() {
            running = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        running,
        "the remote command should be running before the kill"
    );

    // Simulate the local task being killed: drop the forwarded command-exec
    // connection without a graceful session close.
    drop(stream);

    // Nothing should remain: child reaped (disconnect-kill), daemon idle-timed-out
    // and exited, scratch dir removed recursively.
    let mut child_gone = false;
    let mut daemon_gone = false;
    let mut scratch_gone = false;
    for _ in 0..40 {
        let c = probe.exec(&pgrep, Duration::from_secs(10)).await.unwrap();
        let d = probe
            .exec(
                &format!("kill -0 {daemon_pid} 2>/dev/null && echo alive || echo dead"),
                Duration::from_secs(10),
            )
            .await
            .unwrap();
        let s = probe
            .exec(
                &format!("test -d '{scratch}' && echo yes || echo no"),
                Duration::from_secs(10),
            )
            .await
            .unwrap();
        child_gone = c.stdout_trimmed().is_empty();
        daemon_gone = d.stdout_trimmed() == "dead";
        scratch_gone = s.stdout_trimmed() == "no";
        if child_gone && daemon_gone && scratch_gone {
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    assert!(
        child_gone && daemon_gone && scratch_gone,
        "no orphans after local kill: child_gone={child_gone} (no orphaned remote command), \
         daemon_gone={daemon_gone} (daemon idle-timed-out), \
         scratch_gone={scratch_gone} (scratch dir removed)"
    );
}
