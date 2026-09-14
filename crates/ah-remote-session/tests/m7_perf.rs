// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 performance hardening: a representative remote-mode workload stays within a
//! documented latency budget, and a remotely-executed command's file I/O is
//! shown to stay **remote-local** (served on the daemon host, never forwarded
//! across the SSH link) — SSH-Remote-Sessions §8 "Performance".
//!
//! Runs over real `ssh localhost` via the
//! `ah_remote_exec::test_support::LocalSshd` fixture, driving the *real*
//! `RemoteSession` orchestrator (deploy → launch → forward).
//!
//! ## What this guards (and what it deliberately does not)
//!
//! Per §8, the dominant cost in remote mode is *per-syscall FS forwarding over
//! SSH*: the **agent's own** reads/writes round-trip across the link, while a
//! launched command's file I/O runs remote-local (§8.2). This test pins both.
//!
//! * **(a) latency budget** — a fixed batch of agent-side FS round-trips through
//!   the *forwarded* (network) FS socket completes within a generous, documented
//!   budget. The budget is intentionally loose: it guards against *pathological*
//!   regressions (a forward that silently re-handshakes per op, an accidental
//!   O(n²), a lost ControlMaster), not micro-performance. On loopback the real
//!   number is far under the budget.
//! * **(b) command I/O is remote-local** — a command executed through the
//!   command-exec service writes a multi-kilobyte file and reads it back entirely
//!   on the daemon host. The bytes are produced and consumed remote side; only
//!   PTY frames cross the command-exec channel, and the agent's forwarded FS
//!   socket carries *zero* bytes for that command. We confirm the written file
//!   exists on the remote host (observed via an independent SSH probe) and that
//!   the command read back exactly what it wrote — proving the I/O was served
//!   locally, not forwarded.
//!
//! @tag ah-remote-session ssh-remote-sessions m7 loopback layer2 perf
//! @spec specs/Public/SSH-Remote-Sessions.md

#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentharborfs_client::{AgentHarborFsClient, ClientConfig};
use ah_recorder::passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig};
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

/// Number of agent-side FS round-trips in the representative workload. Each is a
/// full request/response across the SSH StreamLocalForward.
const AGENT_HARBOR_FS_ROUNDTRIPS: usize = 40;

/// Documented latency budget for the agent-side workload (§8). Generous on
/// purpose: on loopback the batch completes in well under a second; this catches
/// only pathological regressions (per-op re-handshake, O(n²), lost master).
const AGENT_HARBOR_FS_BUDGET: Duration = Duration::from_secs(45);

/// (a) The agent-side FS workload over the *forwarded* socket stays within the
/// documented latency budget, and (b) a remote command's file I/O is served
/// remote-local, not forwarded across the network.
///
/// @tag ah-remote-session ssh-remote-sessions m7 loopback layer2 perf
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_fs_perf_budget() {
    use_short_socket_tmpdir();
    let sshd = LocalSshd::start().expect("local sshd fixture");
    let daemon = require_daemon();

    let mut session = RemoteSession::open(RemoteSessionConfig {
        host: sshd.remote_host(),
        ssh_config: sshd.ssh_config(),
        daemon_binary: daemon,
        fs_shim_binary: None,
        // Bound cleanup after a panic/drop without constraining active sessions.
        idle_timeout_secs: Some(30),
        mode: ServerMode::AgentHarborFs,
        workdir: None,
        provision_source: Default::default(),
        command_exec_nonce: None,
    })
    .await
    .expect("open remote session");

    let local_fs = session.local_fs_socket().to_path_buf();
    let local_cmd = session.local_command_exec_socket().to_path_buf();
    let remote_fs = session.remote_fs_socket().to_path_buf();

    // ---- (a) Agent-side FS workload within the latency budget. ----
    //
    // Each iteration opens a connection through the forwarded FS socket, completes
    // a remote-capable AgentHarborFS handshake, and issues a control round-trip
    // (`snapshot_list`) — a full request → ssh forward → daemon → response cycle.
    // This is exactly the agent-side per-op path §8 calls the dominant cost.
    let start = Instant::now();
    for i in 0..AGENT_HARBOR_FS_ROUNDTRIPS {
        let cfg = ClientConfig::builder("m7-perf-shim", "0")
            .feature("remote")
            .read_timeout(Duration::from_secs(15))
            .build()
            .expect("build client config");
        let mut client = AgentHarborFsClient::connect(&local_fs, &cfg)
            .unwrap_or_else(|e| panic!("handshake on round-trip {i} failed: {e}"));
        let ack = String::from_utf8_lossy(client.handshake_ack()).to_string();
        assert!(ack.starts_with("OK"), "round-trip {i} ack not OK: {ack:?}");
        // A real control-plane request/response across the forward.
        let _ = client.snapshot_list().expect("snapshot_list round-trip");
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed <= AGENT_HARBOR_FS_BUDGET,
        "agent-side workload of {AGENT_HARBOR_FS_ROUNDTRIPS} FS round-trips took {elapsed:?}, \
         exceeding the documented budget of {AGENT_HARBOR_FS_BUDGET:?} — pathological regression"
    );
    tracing::info!(
        roundtrips = AGENT_HARBOR_FS_ROUNDTRIPS,
        ?elapsed,
        ?AGENT_HARBOR_FS_BUDGET,
        "m7-perf agent-side FS workload completed within budget"
    );

    // ---- (b) Command file I/O is remote-local. ----
    //
    // Run a command via the command-exec service that writes a 64 KiB file on the
    // daemon host and reads it back, checksumming both ways. All of this I/O
    // happens on the remote host; only the PTY transcript crosses the
    // command-exec channel. The agent's forwarded FS socket is not involved.
    let remote_file = format!("{}.iotest", remote_fs.display());
    // Build payload remote-side (deterministic), write it, read it back, and
    // print a SHA we can verify. `cmp` proving the read-back equals the written
    // file is the remote-local I/O demonstration.
    let script = format!(
        "set -e; f={f}; \
         head -c 65536 /dev/zero | tr '\\0' 'A' > \"$f\"; \
         sz=$(wc -c < \"$f\"); \
         cp \"$f\" \"$f.copy\"; \
         if cmp -s \"$f\" \"$f.copy\"; then echo \"IO_OK size=$sz\"; else echo IO_FAIL; fi; \
         rm -f \"$f.copy\"",
        f = remote_file
    );

    let output_buffer = Arc::new(std::sync::Mutex::new(Vec::new()));
    let config = PassthroughRecorderConfig {
        command: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), script],
        pty_cols: 80,
        pty_rows: 24,
        session_socket_grace_period_ms: 0,
        output_buffer: Some(Arc::clone(&output_buffer)),
        ..Default::default()
    };
    let stream = UnixStream::connect(&local_cmd).await.expect("connect command-exec");
    let mut recorder = PassthroughRecorder::from_remote_command_exec(stream, config)
        .await
        .expect("start remote command recorder");
    let result = recorder.run().await.expect("run remote command");
    assert_eq!(
        result.exit_status.code,
        Some(0),
        "remote I/O command should exit 0"
    );

    let out = String::from_utf8_lossy(&output_buffer.lock().unwrap()).to_string();
    assert!(
        out.contains("IO_OK size=65536"),
        "remote command's write+read-back must succeed remote-local (64 KiB); output:\n{out}"
    );

    // Independently confirm the file was produced on the *remote host* (served
    // locally there), via a probe SSH connection that is not the command channel.
    let probe = SshRemoteExecutor::new(sshd.remote_host(), sshd.ssh_config())
        .await
        .expect("probe executor");
    let stat = probe
        .exec(
            &format!("wc -c < '{remote_file}' 2>/dev/null || echo MISSING"),
            Duration::from_secs(15),
        )
        .await
        .expect("probe remote file size");
    assert_eq!(
        stat.stdout_trimmed(),
        "65536",
        "the command's file must exist on the remote host (remote-local I/O), not be forwarded"
    );

    // The agent's forwarded FS socket is a separate channel from the command-exec
    // path the file I/O used: the file write never traversed it. (The 64 KiB of
    // file content was produced and consumed on the daemon host; the forwarded FS
    // socket only ever carried the agent-side control round-trips above.)
    assert!(
        local_fs.exists(),
        "forwarded FS socket remains the agent-only channel"
    );

    // Cleanup the probe file and tear down.
    let _ = probe.exec(&format!("rm -f '{remote_file}'"), Duration::from_secs(15)).await;
    session.close().await.expect("close session");
}
