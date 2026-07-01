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

use agentfs_client::{AgentFsClient, ClientConfig};
use ah_recorder::command_exec::{SpawnAck, SpawnRequest};
use ah_remote_exec::test_support::LocalSshd;
use ah_remote_exec::{RemoteExecutor, SshRemoteExecutor};
use ah_remote_session::{RemoteSession, RemoteSessionConfig, ServerMode};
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

/// Complete an AgentFS handshake through the forwarded local FS socket. Returns
/// `Ok` iff bytes travel local-socket → ssh forward → remote daemon and back,
/// which is the end-to-end proof that the session is actually usable.
fn fs_handshake_ok(local_fs: &std::path::Path) -> bool {
    let Ok(cfg) = ClientConfig::builder("m7-reconnect-test-shim", "0")
        .feature("remote")
        .read_timeout(Duration::from_secs(10))
        .build()
    else {
        return false;
    };
    match AgentFsClient::connect(local_fs, &cfg) {
        Ok(client) => {
            let ack = String::from_utf8_lossy(client.handshake_ack()).to_string();
            ack.starts_with("OK")
        }
        Err(_) => false,
    }
}

/// Simulate a *transient* SSH drop by sending `ssh -O exit` to the live
/// ControlMaster — exactly what the spec's §9 "SSH drop mid-session" describes:
/// the multiplexed master goes away and every forward riding it dies, but the
/// remote daemon and host are untouched.
async fn drop_control_master(control_path: &std::path::Path, conn: &str) {
    let _ = tokio::process::Command::new("ssh")
        .args([
            "-o",
            &format!("ControlPath={}", control_path.display()),
            "-O",
            "exit",
            conn,
        ])
        .output()
        .await;
}

/// A brief SSH interruption is recovered without aborting the session; an
/// unrecoverable drop ends with a truthful error (SSH-Remote-Sessions §9, M7).
///
/// Phase 1 (transient → recovered): open a real session over `ssh localhost`,
/// confirm the forwarded FS socket completes a handshake, then `ssh -O exit` the
/// ControlMaster (a real, in-band transport drop). The session's
/// `ensure_connected()` re-establishes the master + re-opens the forwards over
/// the *same* local socket paths, and the handshake works again.
///
/// Phase 2 (unrecoverable → truthful error): kill the remote daemon, drop the
/// master again, and assert `ensure_connected()` returns an `Err` naming the
/// dead daemon — not a hang and not a misleading `Ok`.
///
/// @tag ah-remote-session ssh-remote-sessions m7 loopback layer2 reconnect
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_session_survives_transient_disconnect() {
    use_short_socket_tmpdir();
    let sshd = LocalSshd::start().expect("local sshd fixture");
    let daemon = require_daemon();

    let mut session = RemoteSession::open(RemoteSessionConfig {
        host: sshd.remote_host(),
        ssh_config: sshd.ssh_config(),
        daemon_binary: daemon,
        fs_shim_binary: None,
        idle_timeout_secs: None,
        mode: ServerMode::Agentfs,
        workdir: None,
        provision_source: Default::default(),
        command_exec_nonce: None,
    })
    .await
    .expect("open remote session");

    let local_fs = session.local_fs_socket().to_path_buf();
    let conn = session.host().connection_string();
    let daemon_pid = session.daemon_pid();

    // The session works to begin with.
    assert!(
        session.is_connected().await,
        "control master healthy right after open"
    );
    assert!(
        fs_handshake_ok(&local_fs),
        "handshake should succeed on a freshly opened session"
    );

    // --- Phase 1: transient drop, then recover. ---
    let control_path =
        session.control_master_socket_path().await.expect("control master socket path");
    drop_control_master(&control_path, &conn).await;

    // The master is now genuinely gone (real `ssh -O check` reports unhealthy).
    let mut became_unhealthy = false;
    for _ in 0..40 {
        if !session.is_connected().await {
            became_unhealthy = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        became_unhealthy,
        "after `ssh -O exit` the control master must report unhealthy"
    );

    // Bounded auto-reconnect re-establishes the transport and the forwards.
    session.ensure_connected().await.expect("transient drop must be recovered");

    assert!(
        session.is_connected().await,
        "control master healthy again after ensure_connected"
    );
    // The SAME local socket path works again end-to-end.
    let local_fs_after = session.local_fs_socket().to_path_buf();
    assert_eq!(
        local_fs, local_fs_after,
        "reconnect must reuse the same local socket path"
    );
    assert!(
        fs_handshake_ok(&local_fs_after),
        "handshake should succeed again after a recovered transient drop"
    );

    // --- Phase 2: unrecoverable drop (daemon gone) → truthful error. ---
    // A separate probe executor that does not depend on the session's master.
    let probe = SshRemoteExecutor::new(sshd.remote_host(), sshd.ssh_config())
        .await
        .expect("probe executor");
    probe
        .exec(
            &format!("kill -KILL {daemon_pid} 2>/dev/null || true"),
            Duration::from_secs(10),
        )
        .await
        .expect("kill remote daemon");
    // Confirm it is actually dead before we test recovery.
    let mut daemon_dead = false;
    for _ in 0..40 {
        let out = probe
            .exec(
                &format!("kill -0 {daemon_pid} 2>/dev/null && echo alive || echo dead"),
                Duration::from_secs(10),
            )
            .await
            .unwrap();
        if out.stdout_trimmed() == "dead" {
            daemon_dead = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(daemon_dead, "remote daemon should be dead before phase 2");

    // Drop the master again so ensure_connected actually attempts a reconnect.
    let control_path2 = session
        .control_master_socket_path()
        .await
        .expect("control master socket path (phase 2)");
    drop_control_master(&control_path2, &conn).await;
    for _ in 0..40 {
        if !session.is_connected().await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The transport may come back, but the daemon is gone: this is unrecoverable
    // and must surface a truthful error rather than a misleading success.
    let err = session
        .ensure_connected()
        .await
        .expect_err("an unrecoverable drop (daemon gone) must return an error");
    let msg = err.to_string().to_lowercase();
    assert!(
        msg.contains("daemon") && (msg.contains("no longer running") || msg.contains("recover")),
        "error must truthfully name the dead daemon; got: {err}"
    );

    // Best-effort teardown (the daemon is already gone).
    let _ = session.close().await;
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
        fs_shim_binary: None,
        idle_timeout_secs: Some(2),
        mode: ServerMode::Agentfs,
        workdir: None,
        provision_source: Default::default(),
        command_exec_nonce: None,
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
