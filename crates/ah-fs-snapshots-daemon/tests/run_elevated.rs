// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sudo-Broker M7 verification tests for the daemon `RunElevated` path.
//!
//! These run the daemon as the *test user* and target the *test user's own
//! uid/gid* as the elevation identity, so the full path — decision-token
//! mint+validate, SCM_RIGHTS FD / client-PTY passing, and the session-socket
//! signal/resize/exit relay — is exercised WITHOUT any real privilege. (The
//! daemon's `RunElevated` only attempts `setuid`/`setgid` when the target
//! differs from its own euid/egid; targeting the daemon's own identity skips
//! the transition that would require root.)

#![cfg(unix)]

use std::os::unix::io::{AsRawFd, IntoRawFd};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_fs_snapshots_daemon::server::{DaemonServer, DaemonState};
use ah_fs_snapshots_daemon::types::{DecisionTokenRegistration, RunElevatedRequest};
use tokio::net::UnixListener;

/// Build a `DaemonState` writing logs to a temp dir (no privilege needed).
fn test_state(tmp: &std::path::Path) -> Arc<DaemonState> {
    Arc::new(DaemonState::new(
        "info".to_string(),
        false,
        tmp.to_path_buf(),
        vec![],
        vec![],
    ))
}

/// Spawn the daemon server on `socket_path`, serving in the background until the
/// returned handle is aborted.
async fn spawn_daemon(
    socket_path: PathBuf,
    state: Arc<DaemonState>,
) -> tokio::task::JoinHandle<()> {
    let mut server = DaemonServer::new(socket_path, state).expect("create daemon server");
    tokio::spawn(async move {
        let _ = server.run().await;
    })
}

/// `e2e_daemon_runs_elevated_with_pty`: an approved command runs via the daemon
/// `RunElevated` path with a working interactive PTY and correct exit code. We
/// allocate a PTY pair on the client side, pass the *slave* FD to the daemon
/// (stdio_mode 3 — the client owns the master), and read the program's output
/// back through the PTY master while the exit status is relayed over the
/// session socket. Target identity = the test uid (no privilege required).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_daemon_runs_elevated_with_pty() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let socket_path = tmp.path().join("daemon.sock");
    let state = test_state(tmp.path());
    let daemon = spawn_daemon(socket_path.clone(), state).await;

    // Wait for the socket to exist.
    for _ in 0..100 {
        if socket_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Session socket the daemon relays signals/exit over.
    let session_sock = tmp.path().join("session.sock");
    let listener = UnixListener::bind(&session_sock).expect("bind session socket");

    // Background: accept the daemon's relay connection and collect the exit
    // status frame (output here goes through the PTY master, not the socket).
    let relay = tokio::spawn(async move {
        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .expect("relay accept timeout")
            .expect("relay accept");
        // Read frames until we see ExitStatus.
        loop {
            match TaskManagerMessage::read_from(&mut stream).await {
                Ok(TaskManagerMessage::ExitStatus(code)) => return code,
                Ok(_) => continue,
                Err(_) => return u32::MAX,
            }
        }
    });

    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    let canonical = b"/bin/sh -c 'printf PTYHELLO; exit 7'".to_vec();
    let token = b"tok-pty-12345".to_vec();

    // Register the decision token (in a blocking context: the client is sync).
    let client = DaemonClient::with_socket_path(&socket_path);
    let reg = DecisionTokenRegistration {
        decision_token: token.clone(),
        canonical_command: canonical.clone(),
        run_as_uid: uid,
        run_as_gid: gid,
    };
    let client2 = client.clone();
    tokio::task::spawn_blocking(move || client2.register_decision_token(reg))
        .await
        .expect("join")
        .expect("register token");

    // Allocate a PTY pair on the client side; pass the slave FD to the daemon.
    let pty = nix::pty::openpty(None, None).expect("openpty");
    let master_file: std::fs::File = pty.master.into();
    let slave_file: std::fs::File = pty.slave.into();
    let slave_fd = slave_file.as_raw_fd();

    let req = RunElevatedRequest {
        argv: vec![
            b"/bin/sh".to_vec(),
            b"-c".to_vec(),
            b"printf PTYHELLO; exit 7".to_vec(),
        ],
        env: vec![(b"PATH".to_vec(), b"/usr/bin:/bin".to_vec())],
        workdir: b"/".to_vec(),
        run_as_uid: uid,
        run_as_gid: gid,
        decision_token: token.clone(),
        canonical_command: canonical.clone(),
        stdio_mode: 3,
        fd_count: 1,
        session_socket: session_sock.as_os_str().as_encoded_bytes().to_vec(),
    };

    let fds = [slave_fd];
    let result = tokio::task::spawn_blocking(move || client.run_elevated_with_fds(req, &fds))
        .await
        .expect("join")
        .expect("run elevated");
    assert_eq!(result.status, 0, "spawn must succeed");
    assert_eq!(result.stdio_mode, 3);

    // Close our copy of the slave so EOF propagates once the child exits.
    drop(slave_file);

    // Read PTY master for the program's output.
    let mut master = master_file;
    let read_handle = tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 256];
        loop {
            match master.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(8).any(|w| w == b"PTYHELLO") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        buf
    });

    let output = tokio::time::timeout(Duration::from_secs(5), read_handle)
        .await
        .expect("pty read timeout")
        .expect("pty read join");
    let text = String::from_utf8_lossy(&output);
    assert!(
        text.contains("PTYHELLO"),
        "expected program output through the PTY, got: {text:?}"
    );

    let exit_code = tokio::time::timeout(Duration::from_secs(5), relay)
        .await
        .expect("exit relay timeout")
        .expect("exit relay join");
    assert_eq!(exit_code, 7, "exit status must be relayed faithfully");

    daemon.abort();
}

/// `test_daemon_rejects_invalid_decision_token`: a `RunElevated` request with a
/// bad / absent / already-consumed decision_token is refused by the daemon.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_daemon_rejects_invalid_decision_token() {
    let tmp = tempfile::tempdir().expect("tmpdir");
    let socket_path = tmp.path().join("daemon.sock");
    let state = test_state(tmp.path());
    let daemon = spawn_daemon(socket_path.clone(), state).await;
    for _ in 0..100 {
        if socket_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    // Use `/bin/sh -c :` (the no-op builtin) — `/bin/sh` exists on every POSIX
    // host including NixOS, where `/bin/true` does not.
    let canonical = b"/bin/sh -c :".to_vec();

    let make_req = |token: Vec<u8>| RunElevatedRequest {
        argv: vec![b"/bin/sh".to_vec(), b"-c".to_vec(), b":".to_vec()],
        env: vec![(b"PATH".to_vec(), b"/usr/bin:/bin".to_vec())],
        workdir: b"/".to_vec(),
        run_as_uid: uid,
        run_as_gid: gid,
        decision_token: token,
        canonical_command: canonical.clone(),
        stdio_mode: 1,
        fd_count: 3,
        session_socket: vec![],
    };

    fn devnull_fds() -> Vec<i32> {
        (0..3)
            .map(|_| std::fs::File::open("/dev/null").unwrap().into_raw_fd())
            .collect()
    }

    // 1. Absent / never-registered token -> refused.
    let client = DaemonClient::with_socket_path(&socket_path);
    let req = make_req(b"never-registered".to_vec());
    let fds = devnull_fds();
    let client_a = client.clone();
    let res = tokio::task::spawn_blocking(move || {
        let r = client_a.run_elevated_with_fds(req, &fds);
        for fd in fds {
            unsafe {
                libc::close(fd);
            }
        }
        r
    })
    .await
    .expect("join");
    assert!(
        res.is_err(),
        "an unregistered decision_token must be refused, got {res:?}"
    );

    // 2. Empty token -> refused.
    let req = make_req(vec![]);
    let fds = devnull_fds();
    let client_b = client.clone();
    let res = tokio::task::spawn_blocking(move || {
        let r = client_b.run_elevated_with_fds(req, &fds);
        for fd in fds {
            unsafe {
                libc::close(fd);
            }
        }
        r
    })
    .await
    .expect("join");
    assert!(res.is_err(), "an empty decision_token must be refused");

    // 3. Already-consumed token: register once, consume once (success), then a
    //    second identical RunElevated with the same token must be refused.
    let token = b"single-use-tok".to_vec();
    let reg = DecisionTokenRegistration {
        decision_token: token.clone(),
        canonical_command: canonical.clone(),
        run_as_uid: uid,
        run_as_gid: gid,
    };
    let client_c = client.clone();
    tokio::task::spawn_blocking(move || client_c.register_decision_token(reg))
        .await
        .expect("join")
        .expect("register");

    let req1 = make_req(token.clone());
    let fds = devnull_fds();
    let client_d = client.clone();
    let first = tokio::task::spawn_blocking(move || {
        let r = client_d.run_elevated_with_fds(req1, &fds);
        for fd in fds {
            unsafe {
                libc::close(fd);
            }
        }
        r
    })
    .await
    .expect("join");
    assert!(
        first.is_ok(),
        "first use of a valid token must succeed: {first:?}"
    );

    let req2 = make_req(token.clone());
    let fds = devnull_fds();
    let client_e = client.clone();
    let second = tokio::task::spawn_blocking(move || {
        let r = client_e.run_elevated_with_fds(req2, &fds);
        for fd in fds {
            unsafe {
                libc::close(fd);
            }
        }
        r
    })
    .await
    .expect("join");
    assert!(
        second.is_err(),
        "a second use of an already-consumed token must be refused, got {second:?}"
    );

    daemon.abort();
}

/// A registered decision token must authorize the argv the daemon actually
/// executes, not just a caller-supplied display string. This covers the attack
/// where a bearer of a token approved for a harmless command submits a matching
/// `canonical_command` label but swaps `argv` to run a different payload.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_daemon_rejects_argv_swap_for_valid_decision_token() {
    let log_dir = PathBuf::from("target/test-logs/ah-fs-snapshots-daemon");
    std::fs::create_dir_all(&log_dir).expect("create test log dir");
    let log_path = log_dir.join(format!(
        "run_elevated_argv_swap_{}_{}.log",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock before unix epoch")
            .as_nanos()
    ));
    std::fs::write(
        &log_path,
        "verifies RunElevated binds decision tokens to the executed argv\n",
    )
    .expect("write test log");

    let tmp = tempfile::tempdir().expect("tmpdir");
    let socket_path = tmp.path().join("daemon.sock");
    let marker = tmp.path().join("argv-swap-marker");
    let state = test_state(tmp.path());
    let daemon = spawn_daemon(socket_path.clone(), state).await;
    for _ in 0..100 {
        if socket_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    let canonical = b"/bin/sh -c :".to_vec();
    let token = b"argv-swap-token".to_vec();
    let client = DaemonClient::with_socket_path(&socket_path);
    let reg = DecisionTokenRegistration {
        decision_token: token.clone(),
        canonical_command: canonical.clone(),
        run_as_uid: uid,
        run_as_gid: gid,
    };
    let client_reg = client.clone();
    tokio::task::spawn_blocking(move || client_reg.register_decision_token(reg))
        .await
        .expect("join")
        .expect("register token");

    let req = RunElevatedRequest {
        argv: vec![
            b"/bin/sh".to_vec(),
            b"-c".to_vec(),
            format!("printf swapped > {}", marker.display()).into_bytes(),
        ],
        env: vec![(b"PATH".to_vec(), b"/usr/bin:/bin".to_vec())],
        workdir: b"/".to_vec(),
        run_as_uid: uid,
        run_as_gid: gid,
        decision_token: token,
        canonical_command: canonical,
        stdio_mode: 1,
        fd_count: 3,
        session_socket: vec![],
    };

    let fds: Vec<i32> = (0..3)
        .map(|_| std::fs::File::open("/dev/null").unwrap().into_raw_fd())
        .collect();
    let client_run = client.clone();
    let result = tokio::task::spawn_blocking(move || {
        let result = client_run.run_elevated_with_fds(req, &fds);
        for fd in fds {
            unsafe {
                libc::close(fd);
            }
        }
        result
    })
    .await
    .expect("join");

    assert!(
        result.is_err(),
        "argv swap must be refused before spawn; got {result:?}; log={} ({} bytes)",
        log_path.display(),
        std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
    );
    assert!(
        !marker.exists(),
        "unauthorized argv payload must not execute; marker={} log={} ({} bytes)",
        marker.display(),
        log_path.display(),
        std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0)
    );

    daemon.abort();
}
