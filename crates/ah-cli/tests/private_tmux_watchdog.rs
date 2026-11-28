// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A test that is killed leaves no private tmux server behind (HL16 follow-up
//! of milestones/2026-10-16-Host-Home-Launch-Composition.milestones.org).
//!
//! A tmux server daemonizes out of the process group of the test that
//! started it, so when nextest kills a timed-out test (its whole process
//! group, with SIGKILL at the latest) no `Drop` runs and the server, with the
//! agent in its pane, used to stay. `common/private_tmux.rs` gives every
//! server an owner watchdog for that case. This test starts a server through
//! the helper from a child process (this binary, running its ignored child
//! half), kills the child's process group with SIGKILL as nextest does, and
//! requires the server and its pane's process to be gone within a few
//! seconds — while a server whose test is alive keeps running.
//!
//! No mocks: real tmux, real processes, real signals. The pane runs `sleep`
//! instead of an agent because only the pane's process lifetime matters.

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

#[path = "common/private_tmux.rs"]
mod private_tmux;

use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use private_tmux::{PrivateTmux, server_command, shell_quote, tmux_available};

/// Set for the child half: the directory it starts its server in and
/// reports to.
const CHILD_DIR_ENV: &str = "AH_PRIVATE_TMUX_WATCHDOG_CHILD_DIR";
const CHILD_TEST: &str = "private_tmux_server_of_a_child_that_is_killed";

/// How long a server may outlive its killed owner: the watchdog polls every
/// second, and a loaded host may take a few more to schedule it.
const REAP_LIMIT: Duration = Duration::from_secs(10);

/// The child half: start a private server whose pane records its PID, report
/// the socket, and wait to be killed. Ignored, so only the parent runs it.
#[test]
#[ignore = "the child half of a_killed_test_leaves_no_private_tmux_server, which runs it"]
fn private_tmux_server_of_a_child_that_is_killed() {
    let Some(dir) = std::env::var_os(CHILD_DIR_ENV).map(PathBuf::from) else {
        return;
    };
    let pane_pid = dir.join("pane.pid");
    let script = format!(
        "echo $$ > {}\nexec sleep 600\n",
        shell_quote(&pane_pid.display().to_string())
    );
    let tmux = PrivateTmux::start(&dir.join("t"), "wd", &script, 80, 24);
    std::fs::write(dir.join("socket.tmp"), tmux.socket()).expect("report the socket");
    std::fs::rename(dir.join("socket.tmp"), dir.join("socket")).expect("publish the socket");
    // Held until the parent kills this process; `Drop` never runs.
    std::thread::sleep(Duration::from_secs(600));
    drop(tmux);
}

fn process_exists(pid: i32) -> bool {
    // SAFETY: `kill` with signal 0 sends nothing and takes no pointers.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn server_answers(tmpdir: &Path, socket: &str) -> bool {
    server_command(tmpdir, socket)
        .arg("list-sessions")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Poll `check` every 100 ms until it holds or `limit` passes.
fn eventually(limit: Duration, check: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if check() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_killed_test_leaves_no_private_tmux_server() {
    if !tmux_available() {
        eprintln!("skipping a_killed_test_leaves_no_private_tmux_server: tmux is not installed");
        return;
    }
    // Short, under /tmp: the socket path must fit `sun_path`.
    let dir = tempfile::Builder::new().prefix("ahwd").tempdir_in("/tmp").expect("temp dir");
    let tmpdir = dir.path().join("t");
    let log = dir.path().join("child.log");
    let child_log = std::fs::File::create(&log).expect("child log");
    let mut child = Command::new(std::env::current_exe().expect("this test binary"))
        .args([CHILD_TEST, "--exact", "--ignored", "--nocapture"])
        .env(CHILD_DIR_ENV, dir.path())
        .stdin(Stdio::null())
        .stdout(child_log.try_clone().expect("child log"))
        .stderr(child_log)
        // Its own process group, which is how nextest runs a test and what
        // it kills on a timeout.
        .process_group(0)
        .spawn()
        .expect("start the child half");
    let child_pid = i32::try_from(child.id()).expect("pid");
    let child_log = || std::fs::read_to_string(&log).unwrap_or_default();

    let socket_file = dir.path().join("socket");
    let pane_pid_file = dir.path().join("pane.pid");
    let ready = eventually(Duration::from_secs(30), || {
        socket_file.exists()
            && std::fs::read_to_string(&pane_pid_file).is_ok_and(|pid| !pid.trim().is_empty())
    });
    if !ready {
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "the child never started its server; its log:\n{}",
            child_log()
        );
    }
    let socket = std::fs::read_to_string(&socket_file).expect("socket name");
    let pane_pid: i32 = std::fs::read_to_string(&pane_pid_file)
        .expect("pane pid")
        .trim()
        .parse()
        .expect("pane pid is a number");
    // Whatever the outcome, this test leaves nothing behind either.
    struct KillServer<'a>(&'a Path, &'a str);
    impl Drop for KillServer<'_> {
        fn drop(&mut self) {
            let _ = server_command(self.0, self.1)
                .arg("kill-server")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    let _cleanup = KillServer(&tmpdir, &socket);

    assert!(
        socket.starts_with(&format!("{}{child_pid}-", private_tmux::TEST_SOCKET_PREFIX)),
        "the socket name must carry its owner's PID ({child_pid}), which \
         scripts/check-test-tmux-servers.sh reads: {socket}"
    );
    // While its test lives, the server stays: the watchdog waits for the
    // owner, not for a fixed time (it polls every second; give it several).
    std::thread::sleep(Duration::from_millis(2500));
    assert!(
        server_answers(&tmpdir, &socket) && process_exists(pane_pid),
        "the server and its pane must run while the test that owns it does; child log:\n{}",
        child_log()
    );

    // Kill the child's process group as nextest kills a timed-out test.
    // SAFETY: `kill` takes no pointers; a negative PID names the group.
    let killed = unsafe { libc::kill(-child_pid, libc::SIGKILL) };
    assert_eq!(killed, 0, "SIGKILL the child's process group");
    let _ = child.wait();

    let server_gone = eventually(REAP_LIMIT, || !server_answers(&tmpdir, &socket));
    let pane_gone = eventually(Duration::from_secs(3), || !process_exists(pane_pid));
    assert!(
        server_gone && pane_gone,
        "a killed test left its private tmux server running (server answers: {}, pane \
         process {pane_pid} alive: {}) {REAP_LIMIT:?} after the kill; child log:\n{}",
        !server_gone,
        !pane_gone,
        child_log()
    );
}
