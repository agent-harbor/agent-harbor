// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M1 Layer-2 loopback integration tests for the SSH remote-session transport.
//!
//! These run the *real* `RemoteSession` orchestrator (and its deploy/launch/
//! forward steps) against a real `ssh localhost` provided by the local sshd
//! fixture (`ah_remote_exec::test_support::LocalSshd`). They are the
//! higher-layer proof that the Layer-1 unit tests' building blocks compose into
//! a working transport, mocking nothing but staying entirely on loopback.
//!
//! Covered M1 verification tests:
//!   * `remote_deploy_uploads_and_checksum_matches`
//!   * `remote_streamlocal_forward_roundtrip`
//!   * `remote_session_lifecycle_teardown`
//!
//! @tag ah-remote-session ssh-remote-sessions m1 loopback layer2
//! @spec specs/Public/SSH-Remote-Sessions.md

#![cfg(unix)]

use agentharborfs_client::{AgentHarborFsClient, ClientConfig};
use ah_remote_exec::test_support::LocalSshd;
use ah_remote_exec::{RemoteExecutor, SshConfig, SshRemoteExecutor};
use ah_remote_session::deploy::{DeployOutcome, deploy_daemon, sha256_file};
use ah_remote_session::{RemoteSession, RemoteSessionConfig, ServerMode};
use std::path::PathBuf;
use std::time::Duration;

/// Ensure SSH ControlMaster / forward sockets land under a short directory.
///
/// The test harness sets a long `TMPDIR` (e.g.
/// `/home/<user>/.aht-…/run-…/…`) for isolation, but AF_UNIX socket paths are
/// capped at ~104 chars; `ControlMaster` and the forwarded local sockets both
/// derive their paths from `TMPDIR`, so a long value makes the master fail with
/// "path too long for Unix domain socket". We point only the *socket* temp dir
/// at a short, unique path under `/tmp` for these loopback tests. This does not
/// touch the harness's resource isolation (cwd, target dir, etc.).
fn use_short_socket_tmpdir() {
    // `ControlMaster` builds its socket path as
    // `$TMPDIR/ah-remote-exec/ssh-<host>-<port>-<uuid32>` and OpenSSH then
    // appends its own ~17-char temp suffix; the AF_UNIX path cap is ~104 bytes,
    // so TMPDIR must be very short. `/tmp` itself is the shortest writable base.
    let dir = std::path::PathBuf::from("/tmp");
    // SAFETY: tests in this file run as independent processes under nextest
    // (--profile single), so setting an env var here does not race other tests.
    unsafe {
        std::env::set_var("TMPDIR", &dir);
    }
}

/// Locate the built `ah-remote-session-daemon` binary in the cargo target dir.
/// Honors `AH_REMOTE_SESSION_DAEMON_BIN` for an explicit override.
fn daemon_binary() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("AH_REMOTE_SESSION_DAEMON_BIN") {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
    }
    let target_dir = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).or_else(|| {
        // current_exe() is <target>/<profile>/deps/<test>-<hash>; up 3 → <target>.
        std::env::current_exe()
            .ok()
            .and_then(|p| p.ancestors().nth(3).map(|a| a.to_path_buf()))
    })?;
    for profile in &["debug", "release"] {
        let candidate = target_dir.join(profile).join("ah-remote-session-daemon");
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn require_daemon() -> PathBuf {
    daemon_binary().unwrap_or_else(|| {
        panic!(
            "ah-remote-session-daemon binary not found in target/{{debug,release}}/. \
             It is a workspace member and is built by `just build-rust-test-binaries`; \
             set AH_REMOTE_SESSION_DAEMON_BIN to override."
        )
    })
}

/// Daemon binary uploads via SCP and the remote checksum equals the local; a
/// second deploy with an unchanged binary skips re-upload — over real ssh.
///
/// @tag ah-remote-session ssh-remote-sessions m1 deploy loopback layer2
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test]
async fn remote_deploy_uploads_and_checksum_matches() {
    use_short_socket_tmpdir();
    let sshd = LocalSshd::start().expect("local sshd fixture");
    let daemon = require_daemon();
    let local_hash = sha256_file(&daemon).unwrap();

    let executor = SshRemoteExecutor::new(sshd.remote_host(), SshConfig::for_testing())
        .await
        .expect("ssh executor with control master");

    // Per-test remote scratch dir.
    let scratch = format!("/tmp/ah-deploy-test-{}", std::process::id());
    executor
        .exec(&format!("mkdir -p {scratch}"), Duration::from_secs(15))
        .await
        .unwrap();
    let remote_path = format!("{scratch}/ah-remote-session-daemon");

    // First deploy uploads and verifies the checksum.
    let first = deploy_daemon(&executor, &daemon, &remote_path).await.expect("first deploy");
    assert_eq!(first, DeployOutcome::Uploaded);

    // Confirm the remote checksum equals the local one.
    let remote_sum = executor
        .exec(&format!("sha256sum {remote_path}"), Duration::from_secs(30))
        .await
        .unwrap();
    let remote_hash = remote_sum.stdout_trimmed().split_whitespace().next().unwrap().to_string();
    assert_eq!(remote_hash, local_hash, "remote checksum must equal local");

    // Second deploy of the unchanged binary skips re-upload.
    let second = deploy_daemon(&executor, &daemon, &remote_path).await.expect("second deploy");
    assert_eq!(second, DeployOutcome::SkippedUpToDate);

    // Cleanup.
    let _ = executor.exec(&format!("rm -rf {scratch}"), Duration::from_secs(15)).await;
}

/// Over real `ssh localhost`, a local client connects through the forwarded
/// AF_UNIX socket to the remote daemon and completes an AgentHarborFS handshake.
///
/// @tag ah-remote-session ssh-remote-sessions m1 forward loopback layer2
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test]
async fn remote_streamlocal_forward_roundtrip() {
    use_short_socket_tmpdir();
    let sshd = LocalSshd::start().expect("local sshd fixture");
    let daemon = require_daemon();

    let mut session = RemoteSession::open(RemoteSessionConfig {
        host: sshd.remote_host(),
        ssh_config: SshConfig::for_testing(),
        daemon_binary: daemon,
        fs_shim_binary: None,
        // Bound cleanup after a panic/drop without constraining active sessions.
        idle_timeout_secs: Some(30),
        mode: ServerMode::default(),
        workdir: None,
        provision_source: Default::default(),
        command_exec_nonce: None,
    })
    .await
    .expect("open remote session over loopback ssh");

    // The local forwarded FS socket exists and the remote daemon answers an
    // AgentHarborFS handshake advertising the remote capability — proving the bytes
    // travel local-socket → ssh forward → remote socket → daemon and back.
    let local_fs = session.local_fs_socket().to_path_buf();
    assert!(local_fs.exists(), "local forwarded FS socket should exist");

    let cfg = ClientConfig::builder("remote-session-test-shim", "0")
        .feature("remote")
        .read_timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let client = AgentHarborFsClient::connect(&local_fs, &cfg)
        .expect("AgentHarborFS handshake through the forwarded socket should succeed");
    let ack = String::from_utf8_lossy(client.handshake_ack()).to_string();
    assert!(ack.starts_with("OK"), "handshake ack should be OK: {ack:?}");
    assert!(
        ack.contains("remote"),
        "ack advertises remote capability: {ack:?}"
    );
    drop(client);

    session.close().await.expect("close session");
}

/// `RemoteSession.close()` removes forwards, stops the remote daemon, and
/// leaves no scratch dir or orphan process.
///
/// @tag ah-remote-session ssh-remote-sessions m1 teardown loopback layer2
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test]
async fn remote_session_lifecycle_teardown() {
    use_short_socket_tmpdir();
    let sshd = LocalSshd::start().expect("local sshd fixture");
    let daemon = require_daemon();

    // A standalone executor to inspect remote state after teardown.
    let probe = SshRemoteExecutor::new(sshd.remote_host(), SshConfig::for_testing())
        .await
        .expect("probe executor");

    let mut session = RemoteSession::open(RemoteSessionConfig {
        host: sshd.remote_host(),
        ssh_config: SshConfig::for_testing(),
        daemon_binary: daemon,
        fs_shim_binary: None,
        // Bound cleanup after a panic/drop without constraining active sessions.
        idle_timeout_secs: Some(30),
        mode: ServerMode::default(),
        workdir: None,
        provision_source: Default::default(),
        command_exec_nonce: None,
    })
    .await
    .expect("open remote session");

    let local_fs = session.local_fs_socket().to_path_buf();
    let local_cmd = session.local_command_exec_socket().to_path_buf();
    let scratch = session.scratch_dir().to_string();
    let pid = session.daemon_pid();

    assert!(local_fs.exists(), "local fs socket present while open");
    // Scratch dir exists on the remote while the session is open.
    let exists = probe
        .exec(
            &format!("test -d {scratch} && echo yes || echo no"),
            Duration::from_secs(15),
        )
        .await
        .unwrap();
    assert_eq!(
        exists.stdout_trimmed(),
        "yes",
        "scratch dir present while open"
    );

    // Tear down.
    session.close().await.expect("close");

    // Local forward sockets are gone.
    assert!(!local_fs.exists(), "local fs socket removed after close");
    assert!(
        !local_cmd.exists(),
        "local command-exec socket removed after close"
    );

    // The remote daemon process is gone (no orphan) and the scratch dir is
    // removed. Allow a brief moment for SIGTERM teardown.
    let mut daemon_gone = false;
    let mut scratch_gone = false;
    for _ in 0..40 {
        let alive = probe
            .exec(
                &format!("kill -0 {pid} 2>/dev/null && echo alive || echo dead"),
                Duration::from_secs(15),
            )
            .await
            .unwrap();
        let dir = probe
            .exec(
                &format!("test -d {scratch} && echo yes || echo no"),
                Duration::from_secs(15),
            )
            .await
            .unwrap();
        daemon_gone = alive.stdout_trimmed() == "dead";
        scratch_gone = dir.stdout_trimmed() == "no";
        if daemon_gone && scratch_gone {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        daemon_gone,
        "remote daemon process should be reaped after close"
    );
    assert!(
        scratch_gone,
        "remote scratch dir should be removed after close"
    );

    // close() is idempotent.
    session.close().await.expect("second close is a no-op");
}
