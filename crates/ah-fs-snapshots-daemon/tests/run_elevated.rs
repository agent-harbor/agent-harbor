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

/// Audit SEC-720, end to end: a child spawned for one request never holds a
/// descriptor another request passed to the daemon.
///
/// PROBABILISTIC: this can only fail when request B's child is forked while
/// the daemon holds request A's received descriptors (from A's `recvmsg`
/// until A's handler returns), so it runs `ROUNDS` A/B pairs at once, each
/// pair released together. A pass on unfixed code is possible; the
/// deterministic proofs are `contain_fd_received_descriptor_is_close_on_exec`,
/// `contain_fd_duplicate_for_child_is_close_on_exec` (src/server.rs) and
/// `contain_fd_the_elevated_child_holds_nothing_beyond_its_stdio`
/// (tests/elevation_authority.rs).
///
/// Request A passes three descriptors of a file named `A-secret` as its
/// stdio (stdio_mode 1); its child stays alive, blocked reading a FIFO this
/// test holds open, until every B has finished. Request B, on another
/// connection, runs a child that checks each of its open descriptors
/// against `A-secret` with the `test` builtin's `-ef`. Both use only
/// `/bin/sh` builtins: the children's fixed PATH lacks coreutils on NixOS.
/// The daemon runs in this process, whose own copies of `A-secret` and of
/// the FIFO are close-on-exec (std opens files that way), so only the
/// daemon's copies could reach B's child.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn contain_fd_a_concurrent_request_never_sees_another_requests_descriptors() {
    use std::os::unix::ffi::OsStrExt;

    const ROUNDS: usize = 20;

    let tmp = tempfile::tempdir().expect("tmpdir");
    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-fs-snapshots-daemon");
    std::fs::create_dir_all(&log_dir).expect("create test log dir");
    let log_path = log_dir.join(format!(
        "contain_fd_concurrent_requests_{}.log",
        std::process::id()
    ));
    let socket_path = tmp.path().join("daemon.sock");
    let state = test_state(tmp.path());
    let daemon = spawn_daemon(socket_path.clone(), state).await;
    for _ in 0..100 {
        if socket_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let secret = tmp.path().join("A-secret");
    std::fs::write(&secret, b"request A's descriptor").expect("write A-secret");
    // A's children block reading this FIFO until the test closes `hold`, the
    // only writer, after the B checks are done.
    let fifo = tmp.path().join("a-hold");
    let fifo_c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).expect("fifo path");
    // SAFETY: mkfifo(3) on a NUL-terminated path in a fresh temp directory.
    let made = unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) };
    assert_eq!(made, 0, "mkfifo: {}", std::io::Error::last_os_error());
    // Opening a FIFO read-write does not wait for a peer on Linux.
    let hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo)
        .expect("hold the FIFO open");
    let started = tmp.path().join("a-started");

    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    let client = DaemonClient::with_socket_path(&socket_path);

    fn quote(path: &std::path::Path) -> String {
        shlex::try_quote(path.to_str().expect("UTF-8 temp path"))
            .expect("quotable temp path")
            .into_owned()
    }
    fn shell(script: &str) -> (Vec<Vec<u8>>, Vec<u8>) {
        let argv = ["/bin/sh", "-c", script];
        let canonical = shlex::try_join(argv).expect("canonical command").into_bytes();
        (
            argv.iter().map(|part| part.as_bytes().to_vec()).collect(),
            canonical,
        )
    }

    // A: record that it runs, then block until the test closes the FIFO.
    let a_script = format!(
        "{{ echo STARTED >> {started}; read -r line; }} < {fifo}",
        started = quote(&started),
        fifo = quote(&fifo),
    );
    let mut runs = Vec::new();
    let mut outputs = Vec::new();
    for round in 0..ROUNDS {
        let out = tmp.path().join(format!("b-fds-{round}"));
        outputs.push(out.clone());
        let barrier = Arc::new(std::sync::Barrier::new(2));
        // B: report every descriptor that is the same file as A-secret, and
        // its own stdout as the control.
        let b_script = format!(
            "{{ for f in /proc/self/fd/*; do [ \"$f\" -ef {secret} ] && echo \"LEAK $f\"; done; \
             [ /proc/self/fd/1 -ef {out} ] && echo SELF; echo DONE; }} > {out}",
            secret = quote(&secret),
            out = quote(&out),
        );
        let requests = [
            (
                format!("tok-a-{round}"),
                shell(&a_script),
                Some(secret.clone()),
            ),
            (format!("tok-b-{round}"), shell(&b_script), None),
        ];
        for (token, (argv, canonical), passed) in requests {
            let client = client.clone();
            let barrier = barrier.clone();
            runs.push(tokio::task::spawn_blocking(move || {
                let registered = client
                    .register_decision_token(DecisionTokenRegistration {
                        decision_token: token.clone().into_bytes(),
                        canonical_command: canonical.clone(),
                        run_as_uid: uid,
                        run_as_gid: gid,
                    })
                    .map(|_| ())
                    .map_err(|err| format!("register {token}: {err:?}"));
                let files: Vec<std::fs::File> = match &passed {
                    Some(path) => {
                        (0..3).map(|_| std::fs::File::open(path).expect("open A-secret")).collect()
                    }
                    None => Vec::new(),
                };
                let fds: Vec<i32> = files.iter().map(|file| file.as_raw_fd()).collect();
                let request = RunElevatedRequest {
                    argv,
                    env: vec![(b"PATH".to_vec(), b"/usr/bin:/bin".to_vec())],
                    workdir: b"/".to_vec(),
                    run_as_uid: uid,
                    run_as_gid: gid,
                    decision_token: token.clone().into_bytes(),
                    canonical_command: canonical,
                    stdio_mode: if passed.is_some() { 1 } else { 0 },
                    fd_count: fds.len() as u8,
                    session_socket: vec![],
                };
                // Both sides reach the barrier even when one failed, so
                // neither waits forever for the other.
                barrier.wait();
                registered?;
                let result = client.run_elevated_with_fds(request, &fds);
                drop(files);
                result.map(|_| ()).map_err(|err| format!("run {token}: {err:?}"))
            }));
        }
    }

    let mut failures = Vec::new();
    for run in runs {
        if let Err(err) = run.await.expect("join request") {
            failures.push(err);
        }
    }
    let mut listings = Vec::new();
    for out in &outputs {
        let mut text = None;
        for _ in 0..500 {
            if let Ok(current) = std::fs::read_to_string(out) {
                if current.lines().any(|line| line == "DONE") {
                    text = Some(current);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        listings.push((out.clone(), text));
    }
    // Release A's children only once each has opened the FIFO: one that
    // opened it after the last writer closed would block for good.
    let mut a_started = 0;
    for _ in 0..500 {
        a_started = std::fs::read_to_string(&started)
            .map(|text| text.lines().filter(|line| *line == "STARTED").count())
            .unwrap_or(0);
        if a_started >= ROUNDS {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(hold);
    std::fs::write(
        &log_path,
        format!("failures: {failures:?}\na_started: {a_started}\nlistings: {listings:#?}\n"),
    )
    .ok();
    daemon.abort();

    assert!(
        failures.is_empty(),
        "requests failed: {failures:?} (log {})",
        log_path.display()
    );
    assert_eq!(
        a_started,
        ROUNDS,
        "not every request A child ran (log {})",
        log_path.display()
    );
    for (out, text) in &listings {
        let text = text.as_deref().unwrap_or_else(|| {
            panic!(
                "request B's child did not finish {} (log {})",
                out.display(),
                log_path.display()
            )
        });
        assert!(
            text.lines().any(|line| line == "SELF"),
            "the -ef check did not recognise the child's own stdout, so it proves nothing:\n{text}"
        );
        assert!(
            !text.lines().any(|line| line.starts_with("LEAK ")),
            "request B's child inherited request A's descriptor:\n{text} (log {})",
            log_path.display()
        );
    }
}
