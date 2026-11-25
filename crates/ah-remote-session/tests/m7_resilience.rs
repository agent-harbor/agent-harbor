// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 resilience: dropping an unclosed managed session leaves no remote daemon,
//! child, socket, or scratch dir after its finite idle timeout
//! (SSH-Remote-Sessions §9). This does not cover the intentionally detached
//! `ah task --remote` transport, whose local agent-exit supervision remains
//! pending. Runs over real `ssh localhost` via the
//! `ah_remote_exec::test_support::LocalSshd` fixture.
//!
//! @tag ah-remote-session ssh-remote-sessions m7 loopback layer2
//! @spec specs/SSH-Remote-Sessions.md

#![cfg(unix)]

use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agentharborfs_client::{AgentHarborFsClient, ClientConfig};
use ah_domain_types::OperatingSystem;
use ah_recorder::command_exec::{SpawnAck, SpawnRequest};
use ah_remote_exec::test_support::LocalSshd;
use ah_remote_exec::{RemoteExecError, RemoteExecutor, RemoteHost, SshConfig, SshRemoteExecutor};
use ah_remote_session::{RemoteSession, RemoteSessionConfig, ServerMode};
use tokio::net::UnixStream;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("test clock before epoch")
            .as_nanos();
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-remote-session");
        fs::create_dir_all(&dir).expect("create remote-session test log directory");
        let path = dir.join(format!("{test_name}-{}-{unique}.log", std::process::id()));
        let file = File::create(&path).expect("create unique remote-session test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl std::fmt::Display) {
        writeln!(self.file, "{message}").expect("write remote-session test log");
        self.file.flush().expect("flush remote-session test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "remote-session test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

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

/// Complete an AgentHarborFS handshake through the forwarded local FS socket. Returns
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
    match AgentHarborFsClient::connect(local_fs, &cfg) {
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

/// Invalid managed lifecycle policies are rejected before SSH key validation,
/// ControlMaster construction, scratch creation, deployment, or daemon launch.
///
/// @tag ah-remote-session ssh-remote-sessions m7 lifecycle idle-timeout
/// @spec specs/SSH-Remote-Sessions.md
#[tokio::test]
async fn invalid_managed_idle_timeout_is_rejected_before_remote_side_effects() {
    let mut log =
        TestLog::new("invalid_managed_idle_timeout_is_rejected_before_remote_side_effects");
    let missing_key = PathBuf::from(format!(
        "/tmp/ah-remote-session-missing-key-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("test clock before epoch")
            .as_nanos()
    ));
    let host = RemoteHost::with_key_file(
        "127.0.0.1",
        "invalid-timeout-test",
        missing_key.clone(),
        OperatingSystem::Linux,
    )
    .with_port(1);
    let result = RemoteSession::open(RemoteSessionConfig {
        host,
        ssh_config: SshConfig::for_testing(),
        daemon_binary: PathBuf::from("/missing/ah-remote-session-daemon"),
        fs_shim_binary: None,
        idle_timeout_secs: Some(0),
        mode: ServerMode::InPlace,
        workdir: None,
        provision_source: Default::default(),
        command_exec_nonce: None,
    })
    .await;

    let error = match result {
        Ok(mut session) => {
            let _ = session.close().await;
            panic!("zero timeout unexpectedly opened a managed remote session")
        }
        Err(error) => error,
    };
    log.record(format!("open rejected before SSH: {error}"));
    assert!(
        matches!(error, RemoteExecError::InvalidConfig { .. }),
        "timeout validation must win over the deliberately invalid SSH key/host: {error}"
    );
    assert!(
        !missing_key.exists(),
        "validation must not create or modify the configured SSH key path"
    );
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
/// @spec specs/SSH-Remote-Sessions.md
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
    let mut log = TestLog::new("remote_session_no_orphans_after_kill");
    use_short_socket_tmpdir();
    let sshd = LocalSshd::start().expect("local sshd fixture");
    let daemon = require_daemon();
    log.record(format!("daemon binary: {}", daemon.display()));

    // A short idle timeout so the daemon reaps itself promptly once the local
    // side goes away.
    let session = RemoteSession::open(RemoteSessionConfig {
        host: sshd.remote_host(),
        ssh_config: sshd.ssh_config(),
        daemon_binary: daemon,
        fs_shim_binary: None,
        idle_timeout_secs: Some(2),
        mode: ServerMode::AgentHarborFs,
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
    let deployed_binary = format!("{scratch}/ah-remote-session-daemon");
    let remote_fs_socket = session.remote_fs_socket().display().to_string();
    let remote_command_socket = session.remote_command_exec_socket().display().to_string();
    let local_fs = session.local_fs_socket().to_path_buf();
    let local_cmd = session.local_command_exec_socket().to_path_buf();
    let local_socket_dir = local_fs.parent().expect("local socket parent").to_path_buf();
    let control_socket = session
        .control_master_socket_path()
        .await
        .expect("managed session ControlMaster path");
    log.record(format!(
        "opened pid={daemon_pid} scratch={scratch} local_fs={} local_cmd={} control={}",
        local_fs.display(),
        local_cmd.display(),
        control_socket.display()
    ));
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
    let running_deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < running_deadline {
        let out = probe.exec(&pgrep, Duration::from_secs(10)).await.unwrap();
        log.record(format!(
            "child startup probe stdout={:?} stderr={:?}",
            out.stdout_trimmed(),
            out.stderr.trim()
        ));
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

    // Simulate an unclosed managed-session owner disappearing: drop the
    // forwarded command-exec connection and then the session without calling
    // close(). Drop
    // synchronously removes local forwarding ownership; the mandatory finite
    // daemon policy provides remote cleanup after the last connection closes.
    drop(stream);
    drop(session);
    log.record("dropped command stream and RemoteSession without close()".to_string());

    let local_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < local_deadline
        && (local_fs.exists()
            || local_cmd.exists()
            || local_socket_dir.exists()
            || control_socket.exists())
    {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    log.record(format!(
        "local cleanup fs={} cmd={} dir={} control={}",
        local_fs.exists(),
        local_cmd.exists(),
        local_socket_dir.exists(),
        control_socket.exists()
    ));
    assert!(
        !local_fs.exists()
            && !local_cmd.exists()
            && !local_socket_dir.exists()
            && !control_socket.exists(),
        "dropping a managed session must tear down both forwards, their socket directory, \
         and its ControlMaster"
    );

    // Nothing remote should remain: child reaped (disconnect-kill), daemon
    // idle-timed-out, and the sockets/deployed binary/scratch removed recursively.
    let mut child_gone = false;
    let mut daemon_gone = false;
    let mut scratch_gone = false;
    let mut remote_artifacts_gone = false;
    let cleanup_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < cleanup_deadline {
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
        let artifacts = probe
            .exec(
                &format!(
                    "for path in '{scratch}' '{remote_fs_socket}' '{remote_command_socket}' \
                     '{deployed_binary}'; do test ! -e \"$path\" || exit 1; done"
                ),
                Duration::from_secs(10),
            )
            .await
            .unwrap();
        child_gone = c.stdout_trimmed().is_empty();
        daemon_gone = d.stdout_trimmed() == "dead";
        scratch_gone = s.stdout_trimmed() == "no";
        remote_artifacts_gone = artifacts.exit_code == 0;
        log.record(format!(
            "cleanup probe child={:?} daemon={:?} scratch={:?} artifact_exit={} \
             artifact_stderr={:?}",
            c.stdout_trimmed(),
            d.stdout_trimmed(),
            s.stdout_trimmed(),
            artifacts.exit_code,
            artifacts.stderr.trim()
        ));
        if child_gone && daemon_gone && remote_artifacts_gone {
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    assert!(
        child_gone && daemon_gone && scratch_gone && remote_artifacts_gone,
        "no orphans after local kill: child_gone={child_gone} (no orphaned remote command), \
         daemon_gone={daemon_gone} (daemon idle-timed-out), \
         scratch_gone={scratch_gone} (scratch dir removed), \
         remote_artifacts_gone={remote_artifacts_gone} (sockets and deployed binary removed)"
    );
}

/// Poll the remote daemon's liveness through an independent SSH connection.
async fn daemon_is_alive(probe: &SshRemoteExecutor, daemon_pid: u32) -> bool {
    probe
        .exec(
            &format!("kill -0 {daemon_pid} 2>/dev/null && echo alive || echo dead"),
            Duration::from_secs(10),
        )
        .await
        .map(|out| out.stdout_trimmed() == "alive")
        .unwrap_or(false)
}

/// A managed session that is open but idle — its agent still starting, or a
/// loaded host delaying the first routed command — must not lose its daemon to
/// the idle timeout (SSH-Remote-Sessions §7 "Managed timeout policy"; the
/// regression behind the remote agent matrix's `Connection refused` cells).
///
/// The session is opened with a 2 s idle timeout and then left with no FS or
/// command-exec traffic for three times that long. Before the session hold the
/// daemon idled out in that window and the first command found its socket
/// refused. Now the command still runs through the daemon and lands on the
/// remote disk. Releasing the hold restores the bound: with nothing connected
/// the daemon reclaims itself within the timeout.
///
/// @tag ah-remote-session ssh-remote-sessions m7 loopback layer2 lifecycle idle-timeout
/// @spec specs/SSH-Remote-Sessions.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_session_outlives_idle_timeout_until_its_first_command() {
    let mut log = TestLog::new("held_session_outlives_idle_timeout_until_its_first_command");
    use_short_socket_tmpdir();
    let sshd = LocalSshd::start().expect("local sshd fixture");
    let daemon = require_daemon();
    let probe = SshRemoteExecutor::new(sshd.remote_host(), sshd.ssh_config())
        .await
        .expect("probe executor");

    let workdir = tempfile::Builder::new()
        .prefix("ah-m7-hold-")
        .tempdir_in("/tmp")
        .expect("create remote workdir");
    let workdir_path = workdir.path().canonicalize().expect("canonical workdir");

    const IDLE_TIMEOUT_SECS: u64 = 2;
    let mut session = RemoteSession::open(RemoteSessionConfig {
        host: sshd.remote_host(),
        ssh_config: sshd.ssh_config(),
        daemon_binary: daemon,
        fs_shim_binary: None,
        idle_timeout_secs: Some(IDLE_TIMEOUT_SECS),
        mode: ServerMode::InPlace,
        workdir: Some(workdir_path.display().to_string()),
        provision_source: Default::default(),
        command_exec_nonce: None,
    })
    .await
    .expect("open remote session");
    let daemon_pid = session.daemon_pid();
    let local_cmd = session.local_command_exec_socket().to_path_buf();
    log.record(format!(
        "opened pid={daemon_pid} workdir={} local_cmd={}",
        workdir_path.display(),
        local_cmd.display()
    ));
    assert!(
        session.holds_daemon(),
        "an open managed session must hold the daemon's idle clock"
    );

    // The delayed first command: no traffic at all for 3x the idle timeout.
    tokio::time::sleep(Duration::from_secs(3 * IDLE_TIMEOUT_SECS)).await;
    let alive_after_wait = daemon_is_alive(&probe, daemon_pid).await;
    log.record(format!("daemon alive after idle wait: {alive_after_wait}"));
    assert!(
        alive_after_wait,
        "the daemon idled out while its session was still open"
    );
    assert!(session.holds_daemon(), "the hold must still be connected");

    // The first routed command reaches the daemon and runs on the remote disk.
    let marker = workdir_path.join("held-marker");
    let mut stream = UnixStream::connect(&local_cmd).await.expect("connect command-exec");
    {
        let req = SpawnRequest::new(
            "sh",
            &["-c".to_string(), "printf held > held-marker".to_string()],
            &[],
            None,
            80,
            24,
        );
        let (mut rd, mut wr) = stream.split();
        req.write_to(&mut wr).await.expect("send SpawnRequest");
        let ack = SpawnAck::read_from(&mut rd).await.expect("read SpawnAck");
        log.record(format!(
            "spawn ack ok={} error={:?}",
            ack.ok,
            ack.error_str()
        ));
        assert!(ack.ok, "remote spawn must succeed: {}", ack.error_str());
    }
    let marker_deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < marker_deadline && !marker.exists() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let contents = fs::read_to_string(&marker).unwrap_or_default();
    log.record(format!("marker contents: {contents:?}"));
    assert_eq!(
        contents, "held",
        "the first command must run through the daemon"
    );
    drop(stream);

    // Releasing the hold restores the bound: nothing is connected, so the
    // daemon reclaims itself after the idle timeout.
    session.release_hold();
    assert!(
        !session.holds_daemon(),
        "a released session no longer holds the daemon"
    );

    // Over a healthy transport `ensure_connected` retakes a missing hold on the
    // existing forwards (the local socket paths do not change), then the hold
    // is released again for the reclaim check below.
    session.ensure_connected().await.expect("retake the session hold");
    assert!(
        session.holds_daemon(),
        "ensure_connected must retake a released hold"
    );
    session.release_hold();

    let mut daemon_gone = false;
    let gone_deadline = Instant::now() + Duration::from_secs(IDLE_TIMEOUT_SECS + 15);
    while Instant::now() < gone_deadline {
        if !daemon_is_alive(&probe, daemon_pid).await {
            daemon_gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    log.record(format!("daemon gone after release: {daemon_gone}"));
    assert!(
        daemon_gone,
        "with the hold released and no connection open, the idle timeout must reclaim the daemon"
    );

    let _ = session.close().await;
}

/// The forwarded local sockets must keep accepting for as long as the remote
/// daemon may still be serving them, also when nothing holds the session
/// (SSH-Remote-Sessions §7 "Session hold", §9 "Detached `ah task --remote`
/// local transport").
///
/// The local end of each forward is a listener inside the SSH ControlMaster:
/// the `ssh -N -L` process that requests it hands it to the master and exits.
/// A master with `ControlPersist` exits once that long has passed with no
/// channel open, and takes the listeners with it while their socket files stay
/// behind, so the next connect is refused (`ECONNREFUSED`) although the daemon
/// is alive. That was the remote agent matrix's qwen failure (2026-11-18,
/// resolved with this test; see the 2026-11-03 remote-agent-matrix issue's
/// qwen row): before the session hold, a
/// session whose first routed command came more than the test transport's 30 s
/// `ControlPersist` after its last exec found its command-exec socket refused.
/// The hold keeps one channel open, but a released session (the detached
/// `ah task --remote` launcher) still has none between commands.
///
/// The session's master is started with a 2 s `ControlPersist` and a 120 s
/// idle timeout; the hold is released and nothing connects for 4x the persist
/// time. The command-exec socket must still accept and run a command on the
/// remote disk.
///
/// @tag ah-remote-session ssh-remote-sessions m7 loopback layer2 lifecycle forwards
/// @spec specs/SSH-Remote-Sessions.md
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn released_session_forwards_outlive_control_persist() {
    let mut log = TestLog::new("released_session_forwards_outlive_control_persist");
    use_short_socket_tmpdir();
    let sshd = LocalSshd::start().expect("local sshd fixture");
    let daemon = require_daemon();

    let workdir = tempfile::Builder::new()
        .prefix("ah-m7-persist-")
        .tempdir_in("/tmp")
        .expect("create remote workdir");
    let workdir_path = workdir.path().canonicalize().expect("canonical workdir");

    const CONTROL_PERSIST: Duration = Duration::from_secs(2);
    let mut ssh_config = sshd.ssh_config();
    ssh_config.control_master_persist = CONTROL_PERSIST;
    let mut session = RemoteSession::open(RemoteSessionConfig {
        host: sshd.remote_host(),
        ssh_config,
        daemon_binary: daemon,
        fs_shim_binary: None,
        // Far longer than the wait below: the daemon itself stays up.
        idle_timeout_secs: Some(120),
        mode: ServerMode::InPlace,
        workdir: Some(workdir_path.display().to_string()),
        provision_source: Default::default(),
        command_exec_nonce: None,
    })
    .await
    .expect("open remote session");
    let local_cmd = session.local_command_exec_socket().to_path_buf();
    log.record(format!(
        "opened pid={} workdir={} local_cmd={}",
        session.daemon_pid(),
        workdir_path.display(),
        local_cmd.display()
    ));

    // What the detached launcher does before handing the session over.
    session.release_hold();
    tokio::time::sleep(4 * CONTROL_PERSIST).await;
    log.record(format!(
        "after {:?} with no channel: master healthy={} socket file present={}",
        4 * CONTROL_PERSIST,
        session.is_connected().await,
        local_cmd.exists()
    ));

    let connected = UnixStream::connect(&local_cmd).await;
    log.record(format!("connect: {:?}", connected.as_ref().map(|_| ())));
    let mut stream = connected.unwrap_or_else(|e| {
        panic!(
            "the command-exec forward stopped accepting {:?} after the hold was released \
             (the daemon's idle timeout is 120 s): {e}",
            4 * CONTROL_PERSIST
        )
    });
    let marker = workdir_path.join("persist-marker");
    {
        let req = SpawnRequest::new(
            "sh",
            &[
                "-c".to_string(),
                "printf persisted > persist-marker".to_string(),
            ],
            &[],
            None,
            80,
            24,
        );
        let (mut rd, mut wr) = stream.split();
        req.write_to(&mut wr).await.expect("send SpawnRequest");
        let ack = SpawnAck::read_from(&mut rd).await.expect("read SpawnAck");
        log.record(format!(
            "spawn ack ok={} error={:?}",
            ack.ok,
            ack.error_str()
        ));
        assert!(ack.ok, "remote spawn must succeed: {}", ack.error_str());
    }
    let marker_deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < marker_deadline && !marker.exists() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let contents = fs::read_to_string(&marker).unwrap_or_default();
    log.record(format!("marker contents: {contents:?}"));
    assert_eq!(
        contents, "persisted",
        "the command must run through the daemon"
    );
    drop(stream);

    let _ = session.close().await;
}
