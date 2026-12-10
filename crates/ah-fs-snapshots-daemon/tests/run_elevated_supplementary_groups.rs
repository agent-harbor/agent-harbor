// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `RunElevated` starts its child as the requested identity with that
//! identity's supplementary groups, never the daemon's
//! (`specs/Sandboxing/Privileged-Daemon.md` § "3. Fork and pre-exec setup").
//!
//! The daemon runs in this test process, as root, while the process holds two
//! supplementary groups that no account is a member of
//! (`support::hold_foreign_groups`), as a root daemon holds `admin` or
//! `operator` on macOS, or on Linux whatever groups its parent gave it. Each
//! test asks it to run `/bin/sh` as another identity; the shell prints its
//! credentials from `/proc/self/status` into a pipe the test passes over
//! `SCM_RIGHTS` (stdio mode 1). A daemon that drops privileges with
//! `setgid`/`setuid` alone leaves the child both groups.
//!
//! Root and Linux only: the test process must be able to hold groups and the
//! daemon to start a child as another user, and the probe reads `/proc`.

#![cfg(target_os = "linux")]

#[path = "support/supplementary_groups.rs"]
mod support;

use std::collections::BTreeSet;
use std::io::Read as _;
use std::os::unix::io::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_fs_snapshots_daemon::server::{DaemonServer, DaemonState};
use ah_fs_snapshots_daemon::types::{DecisionTokenRegistration, RunElevatedRequest};
use support::TestLog;

/// Starts a daemon serving `dir/daemon.sock` in this process and waits for
/// the socket.
async fn start_daemon(dir: &Path) -> (PathBuf, tokio::task::JoinHandle<()>) {
    let socket = dir.join("daemon.sock");
    let state = Arc::new(DaemonState::new(
        "info".to_string(),
        false,
        dir.to_path_buf(),
        vec![],
        vec![],
    ));
    let mut server = DaemonServer::new(socket.clone(), state).expect("create daemon server");
    let task = tokio::spawn(async move {
        let _ = server.run().await;
    });
    for _ in 0..250 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        socket.exists(),
        "daemon socket {} never appeared",
        socket.display()
    );
    (socket, task)
}

/// A pipe whose ends are closed on exec, so only the daemon's child, which
/// gets the write end as its stdout, holds it open.
fn cloexec_pipe() -> (std::fs::File, OwnedFd) {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` has room for the two descriptors pipe2(2) returns.
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    assert_eq!(rc, 0, "pipe2: {}", std::io::Error::last_os_error());
    // SAFETY: pipe2 returned two fresh descriptors that nothing else owns.
    unsafe {
        (
            std::fs::File::from_raw_fd(fds[0]),
            OwnedFd::from_raw_fd(fds[1]),
        )
    }
}

/// Runs the credentials probe through `RunElevated` as `uid`/`gid` and returns
/// what it printed.
async fn run_elevated_probe(
    dir: &Path,
    uid: libc::uid_t,
    gid: libc::gid_t,
    log: &mut TestLog,
) -> String {
    let (socket, daemon) = start_daemon(dir).await;
    let client = DaemonClient::with_socket_path(&socket);

    let argv = support::probe_argv();
    let canonical = shlex::try_join(argv.iter().map(String::as_str))
        .expect("canonical command")
        .into_bytes();
    let token = format!("tok-supplementary-groups-{uid}-{gid}").into_bytes();
    let registration = DecisionTokenRegistration {
        decision_token: token.clone(),
        canonical_command: canonical.clone(),
        run_as_uid: uid,
        run_as_gid: gid,
    };
    let registering = client.clone();
    tokio::task::spawn_blocking(move || registering.register_decision_token(registration))
        .await
        .expect("join token registration")
        .expect("register decision token");

    let stdin = std::fs::File::open("/dev/null").expect("open /dev/null");
    let (stdout_reader, stdout_writer) = cloexec_pipe();
    let stderr_path = dir.join("child-stderr.log");
    let stderr = std::fs::File::create(&stderr_path).expect("create child stderr file");

    let request = RunElevatedRequest {
        argv: argv.iter().map(|arg| arg.as_bytes().to_vec()).collect(),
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
    let fds = [
        stdin.as_raw_fd(),
        stdout_writer.as_raw_fd(),
        stderr.as_raw_fd(),
    ];
    let result = tokio::task::spawn_blocking(move || client.run_elevated_with_fds(request, &fds))
        .await
        .expect("join RunElevated");
    log.line(format!("RunElevated as uid={uid} gid={gid}: {result:?}"));
    let result = result.unwrap_or_else(|err| {
        panic!(
            "the daemon must start the child: {err:?}; {}",
            log.locator()
        )
    });
    assert_eq!(result.status, 0, "spawn must succeed; {}", log.locator());

    // The child holds its own copies now; drop ours so EOF follows its exit.
    drop((stdin, stdout_writer, stderr));
    let mut reader = stdout_reader;
    let read = tokio::task::spawn_blocking(move || {
        let mut output = String::new();
        reader.read_to_string(&mut output).map(|_| output)
    });
    let output = tokio::time::timeout(Duration::from_secs(20), read)
        .await
        .unwrap_or_else(|_| panic!("the child never closed its stdout; {}", log.locator()))
        .expect("join stdout reader")
        .expect("read child stdout");
    log.line(format!(
        "child stderr: {:?}",
        std::fs::read_to_string(&stderr_path).unwrap_or_default()
    ));
    daemon.abort();
    output
}

/// A child dropped to an account gets that account's groups (its user
/// database groups and its primary group), and none of the daemon's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_elevated_child_takes_the_target_users_groups_not_the_daemons() {
    const TEST: &str = "run_elevated_child_takes_the_target_users_groups_not_the_daemons";
    if !support::running_as_root(TEST) {
        return;
    }
    let Some(target) = support::target_user() else {
        support::skip(TEST, "/etc/passwd lists no non-root account");
        return;
    };
    let foreign = support::hold_foreign_groups();
    let mut log = TestLog::create(TEST);
    log.line(format!(
        "daemon (this process) holds {:?}, of which {foreign:?} no account is in; \
         target {target:?}",
        support::own_groups()
    ));

    let dir = tempfile::tempdir().expect("tempdir");
    let output = run_elevated_probe(dir.path(), target.uid, target.gid, &mut log).await;
    support::assert_child_identity(&output, target.uid, target.gid, &target.groups, &mut log);
}

/// A child dropped to a uid that names no user has no supplementary groups:
/// there is no user to take them from, and the daemon's are not its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_elevated_child_of_a_uid_without_a_user_has_no_supplementary_groups() {
    const TEST: &str = "run_elevated_child_of_a_uid_without_a_user_has_no_supplementary_groups";
    if !support::running_as_root(TEST) {
        return;
    }
    let foreign = support::hold_foreign_groups();
    let (uid, gid) = support::identity_without_user();
    let mut log = TestLog::create(TEST);
    log.line(format!(
        "daemon (this process) holds {:?}, of which {foreign:?} no account is in; target uid={uid} \
         gid={gid} (no user)",
        support::own_groups()
    ));

    let dir = tempfile::tempdir().expect("tempdir");
    let output = run_elevated_probe(dir.path(), uid, gid, &mut log).await;
    support::assert_child_identity(&output, uid, gid, &BTreeSet::new(), &mut log);
}
