// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The command supervisor's stop channel end to end, on Linux and macOS: the
//! real supervisor re-exec (`ah-plugin-host-fixture`, whose `main` runs it),
//! a real FIFO and real signals; nothing is mocked. `sh` and `sleep` stand in
//! for the agent, because only their process lifetimes matter here.
//!
//! The supervisor runs in a process group of its own, so the signals its
//! tree sends its group never reach the test.
#![cfg(unix)]

use ah_proc_contain::command_supervisor::{ARGUMENT, GRACE, STOP_CHANNEL_ENV, StopChannel};
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Start the supervisor for `script` (`sh -c`, with `$1` a scratch file),
/// handing it `channel`.
fn supervise(channel: &StopChannel, script: &str, scratch: &Path) -> Child {
    let (key, path) = channel.env();
    Command::new(env!("CARGO_BIN_EXE_ah-plugin-host-fixture"))
        .args([ARGUMENT, "/bin/sh", "-c", script, "sh"])
        .arg(scratch)
        .env(key, path)
        .process_group(0)
        .stdin(Stdio::piped())
        .spawn()
        .expect("start the command supervisor")
}

/// Wait until `path` holds a complete line, and return it.
fn line_of(path: &Path, supervisor: &mut Child) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if let Some(line) = text.strip_suffix('\n') {
            return line.to_owned();
        }
        assert!(
            supervisor.try_wait().expect("poll supervisor").is_none(),
            "the supervisor exited before its command wrote {}",
            path.display()
        );
        assert!(
            Instant::now() < deadline,
            "{} never written",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The supervisor's exit code, waiting at most `limit` (then kill it: this
/// test's own child, so nothing is left behind, and fail).
fn exit_code_within(supervisor: &mut Child, limit: Duration) -> i32 {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = supervisor.try_wait().expect("poll supervisor") {
            return status.code().expect("the supervisor exits with a code");
        }
        if Instant::now() >= deadline {
            let _ = supervisor.kill();
            let _ = supervisor.wait();
            panic!("the supervisor did not exit within {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Send `signal` to `target` from a process that is not the supervisor's
/// parent: the sender Darwin can report for the parent's own signal when it
/// waited while the supervisor's signals were blocked.
fn signal_from_another_process(target: u32, signal: libc::c_int) {
    // SAFETY: fork(2); the child only calls kill(2) and _exit(2).
    let sender = unsafe { libc::fork() };
    assert_ne!(sender, -1, "fork: {}", std::io::Error::last_os_error());
    if sender == 0 {
        // SAFETY: as above.
        unsafe { libc::_exit(i32::from(libc::kill(target as libc::pid_t, signal) != 0)) }
    }
    let mut status = 0;
    // SAFETY: waits for the sender forked above.
    unsafe { libc::waitpid(sender, &mut status, 0) };
    assert!(
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0,
        "the sender could not signal {target}"
    );
}

/// The recorder's stop reaches the tree through the channel even when the
/// signal that wakes the supervisor reads as another process's; the command
/// is not handed the channel, and the supervisor has removed the channel's
/// directory by the time its command runs.
#[test]
fn a_requested_stop_retires_the_tree_whoever_rang() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let seen = scratch.path().join("seen");
    let channel = StopChannel::new().expect("stop channel");
    let script =
        format!("printf '%s\\n' \"${{{STOP_CHANNEL_ENV}-unset}}\" > \"$1\"; exec sleep 60");
    let mut supervisor = supervise(&channel, &script, &seen);
    assert_eq!(
        line_of(&seen, &mut supervisor),
        "unset",
        "the command was handed the stop channel"
    );
    let directory = channel.env().1.parent().expect("the FIFO has a directory").to_path_buf();
    assert!(
        !directory.exists(),
        "the supervisor left the channel's directory {}",
        directory.display()
    );
    channel.request(libc::SIGTERM).expect("request a stop");
    signal_from_another_process(supervisor.id(), libc::SIGTERM);
    // `sleep` dies by the supervisor's SIGTERM: 128 + 15.
    assert_eq!(
        exit_code_within(&mut supervisor, GRACE + Duration::from_secs(10)),
        128 + libc::SIGTERM
    );
}

/// With a channel, the stop signals a process of the tree sends its own
/// process group (which the supervisor shares) retire nothing: the command
/// ends by itself, with its own code. `SIGHUP` is not sent here: on macOS a
/// stray `SIGHUP` delivered with another signal can read as the terminal's
/// hangup
/// (`issues/2026-11-19-on-macos-the-command-supervisor-can-take-a-stray-sighup-for-a-terminal-hangup.org`).
#[test]
fn the_trees_own_group_signals_do_not_stop_the_supervisor() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let sent = scratch.path().join("sent");
    let channel = StopChannel::new().expect("stop channel");
    // The shell ignores its own copies of the signals, then takes the
    // default actions again: a retirement begun by a stray signal would kill
    // it (143, or 137 when hurried) instead of letting it exit 23.
    let script = "trap '' TERM USR1; kill -TERM 0; kill -USR1 0; trap - TERM USR1; \
                  echo sent > \"$1\"; read line; exit 23";
    let mut supervisor = supervise(&channel, script, &sent);
    assert_eq!(line_of(&sent, &mut supervisor), "sent");
    // Longer than the macOS supervisor's 250 ms wake, so a stray signal
    // taken for a request would have begun the retirement.
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        supervisor.try_wait().expect("poll supervisor").is_none(),
        "a stray group signal stopped the supervisor"
    );
    supervisor
        .stdin
        .as_mut()
        .expect("supervisor stdin")
        .write_all(b"go\n")
        .expect("let the command finish");
    assert_eq!(
        exit_code_within(&mut supervisor, Duration::from_secs(20)),
        23
    );
}
