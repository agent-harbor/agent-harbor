// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A process that starts the local daemon leaves no zombie behind it.
//!
//! `spawn_detached` gives the daemon a new session (`setsid`), but the daemon
//! is still the launcher's child: when it exits, the kernel keeps it as a
//! zombie until the launcher `wait`s for it. The launcher used to drop the
//! `Child` handle straight after the spawn, so every daemon it started — a
//! start-up attempt that failed, or a healthy daemon that exited hours later —
//! stayed a zombie for the launcher's whole life. With a daemon that keeps
//! failing (a shared database migrated by a newer build) the recorder retries
//! discovery every 250 ms and `ensure_daemon_running` makes up to five spawn
//! attempts per round, so long-running `ah claude` launchers accumulated tens
//! of thousands of zombies each
//! (`issues/2026-11-03-an-ah-launcher-never-reaps-the-daemons-it-spawns.org`).
//!
//! The rule, from `specs/Auto-Daemonization.md` § "Reaping the spawned
//! daemon": dropping the handle of a detached child neither kills it nor leaves
//! it unreaped once it exits.
//!
//! Tests in one binary can share a process, so each assertion is about the
//! pids this test spawned, never about every child of the test process.
//!
//! @tag daemon
//! @spec specs/Auto-Daemonization.md

#![cfg(target_os = "linux")]

use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};

use ah_server::client::{EnsureDaemonOptions, ensure_daemon_running};
use ah_server::spawn::spawn_detached;
use ah_test_process_tree::children::{assert_reaped_within_budget, is_live_child};

/// The pids the spawn-recording script below appended to `file`.
fn recorded_pids(file: &Path) -> Vec<u32> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

/// A daemon that can never start: every attempt `ensure_daemon_running` makes
/// exits 1 during initialisation, as `ah daemon serve` does against a database
/// a newer build migrated. The discovery fails — that is correct — but none of
/// the attempts may be left behind as a zombie of the launcher.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_daemon_start_attempts_leave_no_zombies() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pids_file = dir.path().join("spawned-pids");
    // `$$` in `sh -c` is the shell itself, which is the process the launcher
    // forked: no `exec` stands between them.
    let script = format!("echo $$ >> '{}'; exit 1", pids_file.display());
    let mut opts = EnsureDaemonOptions::new(
        dir.path().join("server.pid"),
        dir.path().join("control.sock"),
    );
    opts.spawn_args = vec!["/bin/sh".into(), "-c".into(), script.into()];
    opts.overall_timeout = Duration::from_secs(30);

    let res = ensure_daemon_running(opts).await;
    assert!(
        res.is_err(),
        "a daemon that always exits 1 must fail discovery"
    );

    let pids = recorded_pids(&pids_file);
    assert!(
        pids.len() > 1,
        "expected the launcher to retry the failing start-up, recorded spawns: {pids:?}"
    );
    assert_reaped_within_budget(&pids, "failed daemon start-up attempts");
}

/// The primitive: a detached child whose handle was dropped is reaped once it
/// exits.
#[test]
fn a_dropped_detached_child_is_reaped_when_it_exits() {
    let args: Vec<OsString> = vec!["/bin/sh".into(), "-c".into(), "exit 0".into()];
    let child = spawn_detached(args, Vec::new()).expect("spawn detached child");
    let pid = child.id();
    drop(child);

    assert_reaped_within_budget(&[pid], "a short-lived detached child");
}

/// Reaping must not shorten the daemon's life: a dropped handle neither kills
/// the child nor waits for it on the caller's thread, and a child that exits
/// long after the drop — a healthy daemon stopped later — is reaped then.
#[test]
fn dropping_a_detached_child_neither_kills_it_nor_leaves_it_unreaped() {
    let args: Vec<OsString> = vec!["/bin/sh".into(), "-c".into(), "exec sleep 60".into()];
    let child = spawn_detached(args, Vec::new()).expect("spawn detached child");
    let pid = child.id();

    let dropped_at = Instant::now();
    drop(child);
    assert!(
        dropped_at.elapsed() < Duration::from_secs(1),
        "dropping the handle must not wait for the child, took {:?}",
        dropped_at.elapsed()
    );

    std::thread::sleep(Duration::from_millis(300));
    assert!(
        is_live_child(pid),
        "dropping the handle must leave the detached child {pid} running"
    );

    // SAFETY: plain signal delivery to the child this test spawned and that is
    // still running (it was just observed as a live child of this process).
    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    assert_eq!(rc, 0, "kill the detached child {pid}");

    assert_reaped_within_budget(
        &[pid],
        "a detached child stopped after its handle was dropped",
    );
}
