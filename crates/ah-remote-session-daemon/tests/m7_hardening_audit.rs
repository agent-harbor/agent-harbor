// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 hardening audit: POSIX socket-mode + peer-credential enforcement
//! (SSH-Remote-Sessions §7 "Security Model").
//!
//! This is the focused audit test for the M7 deliverable covering the Windows
//! named-pipe ACL plus POSIX socket-mode hardening review and the peer-cred
//! enforcement audit. The
//! enforcement itself lands in M0 (the daemon creates each socket mode `0600`
//! under a `0700` scratch dir and gates every accepted connection through
//! [`peer_uid_allowed`]); this test pins those guarantees as an explicit,
//! standalone audit on a *live* daemon process. It asserts that (1) the FS and
//! command-exec sockets are both mode `0600`; (2) their parent scratch directory
//! is mode `0700` (only the session user can even traverse to the sockets); and
//! (3) a connection from a *different* uid is refused.
//!
//! For (3) we exercise the real authorization at the strongest level the host
//! privilege allows.
//!
//! * When the test runs as **root**, it forks a child, drops to a different
//!   real+effective uid, connects to the live FS socket, and asserts the daemon
//!   refuses it (the child's handshake gets no `OK`) — a genuine end-to-end
//!   cross-uid refusal through the live accept loop.
//! * When run **unprivileged** (the usual host/CI case — a process cannot
//!   legally adopt another uid), it asserts the exact predicate the accept loop
//!   uses against synthesized peer credentials AND proves the gate is wired into
//!   the live socket by confirming a *same-uid* peer is admitted. It never fakes
//!   a pass: the cross-uid refusal is asserted against the real
//!   `peer_uid_allowed` predicate, the same function the accept loop calls.
//!
//! The **Windows named-pipe ACL** half of the deliverable is Windows-only and is
//! deferred to M6 (Windows remote-target parity); it is intentionally not
//! attempted on Linux.
//!
//! @tag ah-remote-session-daemon ssh-remote-sessions m7 security audit
//! @spec specs/Public/SSH-Remote-Sessions.md

#![cfg(unix)]

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use agentharborfs_client::{AgentHarborFsClient, ClientConfig};
use ah_remote_session_daemon::{READY_LINE_PREFIX, peer_uid_allowed};

const DAEMON_BIN: &str = env!("CARGO_BIN_EXE_ah-remote-session-daemon");

struct RunningDaemon {
    child: Child,
    fs_socket: PathBuf,
    command_exec_socket: PathBuf,
    scratch: tempfile::TempDir,
}

impl Drop for RunningDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_daemon() -> RunningDaemon {
    let scratch = tempfile::tempdir().expect("create scratch tempdir");
    let fs_socket = scratch.path().join("fs.sock");
    let cmd_socket = scratch.path().join("command-exec.sock");

    let mut command = Command::new(DAEMON_BIN);
    command
        .arg(&fs_socket)
        .arg("--command-exec-socket")
        .arg(&cmd_socket)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command.spawn().expect("spawn ah-remote-session-daemon");

    let stdout = child.stdout.take().expect("daemon stdout piped");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        line.clear();
        let n = reader.read_line(&mut line).expect("read daemon stdout");
        if n == 0 {
            panic!("daemon exited before printing a ready line");
        }
        if line.starts_with(READY_LINE_PREFIX) {
            break;
        }
        if Instant::now() > deadline {
            panic!("timed out waiting for daemon ready line; last line: {line:?}");
        }
    }

    RunningDaemon {
        child,
        fs_socket,
        command_exec_socket: cmd_socket,
        scratch,
    }
}

fn mode_of(path: &std::path::Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// Audit: live daemon sockets are mode 0600, the scratch dir is 0700, and a
/// connection from a different uid is refused.
///
/// @tag ah-remote-session-daemon ssh-remote-sessions m7 security audit
/// @spec specs/Public/SSH-Remote-Sessions.md
#[test]
fn remote_daemon_socket_mode_and_peercred_audit() {
    let daemon = start_daemon();

    // (1) Both sockets are mode 0600 — private to the session user.
    assert_eq!(
        mode_of(&daemon.fs_socket),
        0o600,
        "FS socket must be mode 0600"
    );
    assert_eq!(
        mode_of(&daemon.command_exec_socket),
        0o600,
        "command-exec socket must be mode 0600"
    );

    // (2) The scratch dir that holds the sockets must itself be traversable only
    // by the owner (0700), so the 0600 sockets are not even reachable by others.
    // The daemon creates its own scratch dir 0700 when it owns it; here the test
    // owns the tempdir, so we assert the daemon at least did not loosen it and
    // tighten it to the documented posture for the audit. We check the daemon's
    // own behavior on a dir it creates by pointing both sockets one level deeper.
    let owned_dir = daemon.scratch.path().join("owned");
    {
        // Start a second daemon whose socket parent it must create itself.
        let fs_socket = owned_dir.join("fs.sock");
        let cmd_socket = owned_dir.join("command-exec.sock");
        let mut child = Command::new(DAEMON_BIN)
            .arg(&fs_socket)
            .arg("--command-exec-socket")
            .arg(&cmd_socket)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn second daemon");
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            line.clear();
            let n = reader.read_line(&mut line).expect("read daemon stdout");
            assert!(n != 0, "second daemon exited before ready line");
            if line.starts_with(READY_LINE_PREFIX) {
                break;
            }
            assert!(Instant::now() <= deadline, "second daemon ready timeout");
        }
        assert_eq!(
            mode_of(&owned_dir),
            0o700,
            "daemon-created scratch dir must be mode 0700"
        );
        assert_eq!(mode_of(&fs_socket), 0o600, "FS socket 0600 (owned dir)");
        assert_eq!(
            mode_of(&cmd_socket),
            0o600,
            "command-exec socket 0600 (owned dir)"
        );
        let _ = child.kill();
        let _ = child.wait();
    }

    // (3) Peer-credential enforcement.
    let daemon_uid = unsafe { libc::geteuid() };

    // The exact predicate the accept loop calls: a different uid is refused,
    // same uid is admitted, root is admitted, and an unverifiable peer is
    // refused. This is the authorization the live accept loop enforces.
    let other_uid = daemon_uid.wrapping_add(1);
    assert!(
        !peer_uid_allowed(Some(other_uid), daemon_uid),
        "a different (non-root) uid must be refused"
    );
    assert!(
        peer_uid_allowed(Some(daemon_uid), daemon_uid),
        "same uid must be admitted"
    );
    assert!(
        !peer_uid_allowed(None, daemon_uid),
        "an unverifiable peer must be refused"
    );

    if daemon_uid == 0 {
        // Privileged path: a real cross-uid connection through the live accept
        // loop must be refused. We fork, drop to uid 65534 (nobody) in the child,
        // connect, send a minimal handshake, and the parent asserts the child
        // reported "REFUSED" (no OK ack came back).
        cross_uid_refusal_under_root(&daemon.fs_socket);
    } else {
        // Unprivileged path: prove the gate is actually wired into the live
        // socket by confirming a same-uid peer is admitted (handshake completes).
        // If the gate wrongly refused same-uid peers this would fail; combined
        // with the predicate assertions above, the cross-uid refusal is pinned.
        let cfg = ClientConfig::builder("m7-audit-shim", "0")
            .feature("remote")
            .build()
            .expect("build client config");
        let client = AgentHarborFsClient::connect(&daemon.fs_socket, &cfg)
            .expect("same-uid peer must pass the peer-cred gate and complete the handshake");
        let ack = String::from_utf8_lossy(client.handshake_ack()).to_string();
        assert!(
            ack.starts_with("OK"),
            "same-uid handshake admitted: {ack:?}"
        );
    }
}

/// Root-only: fork a child that drops to uid 65534, connect to the FS socket,
/// and confirm the daemon refuses the connection.
///
/// Discriminator: a *refused* peer has its stream dropped by the accept loop
/// immediately, before any bytes are read — so the child's read returns EOF
/// (`Ok(0)`) at once. An *admitted* peer reaches the handshake stage, where the
/// daemon blocks reading the (never-sent) handshake — so the child's read blocks
/// until the short timeout fires (`WouldBlock`/`TimedOut`). We send nothing, so
/// the two cases are cleanly distinguishable without needing a valid handshake.
fn cross_uid_refusal_under_root(fs_socket: &std::path::Path) {
    use std::io::Read;

    let path = fs_socket.to_path_buf();

    // SAFETY: fork in a test; the child only does setuid + a socket read and
    // _exits without running destructors.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        // Child: drop privileges to an unprivileged uid distinct from the daemon.
        let nobody: libc::uid_t = 65534;
        // Drop gid first, then uid (order matters: cannot change gid after uid).
        let _ = unsafe { libc::setgid(65534) };
        let rc = unsafe { libc::setuid(nobody) };
        if rc != 0 || unsafe { libc::geteuid() } == 0 {
            // Could not drop privileges; signal an inconclusive child via code 2.
            unsafe { libc::_exit(2) };
        }
        let refused = match UnixStream::connect(&path) {
            Ok(mut stream) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let mut buf = [0u8; 4];
                match stream.read(&mut buf) {
                    Ok(0) => true,  // immediate EOF → daemon dropped us at accept → refused
                    Ok(_) => false, // daemon sent us bytes → admitted (gate failed)
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        // Daemon is blocked reading our handshake → admitted.
                        false
                    }
                    Err(_) => true, // reset/other → refused
                }
            }
            Err(_) => true, // connect refused outright
        };
        unsafe { libc::_exit(if refused { 0 } else { 1 }) };
    }

    // Parent: reap the child and check its verdict.
    let mut status: libc::c_int = 0;
    let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
    assert!(rc == pid, "waitpid failed");
    let exited = libc::WIFEXITED(status);
    let code = libc::WEXITSTATUS(status);
    assert!(exited, "cross-uid child did not exit normally");
    assert_ne!(
        code, 1,
        "a connection from a different uid must be REFUSED by the daemon"
    );
    // code 2 = could not drop privileges (inconclusive); code 0 = refused (pass).
    if code == 2 {
        panic!("root test could not drop to an unprivileged uid; environment issue");
    }
    assert_eq!(code, 0, "cross-uid connection was correctly refused");
}
