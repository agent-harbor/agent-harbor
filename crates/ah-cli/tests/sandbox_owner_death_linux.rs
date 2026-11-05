// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An `ah sandbox` run leaves **no process behind** however it ends: killed
//! with `SIGKILL` mid-run, stopped with `SIGTERM`, or failing on its own.
//!
//! Spec: `specs/Task-Resource-Management.md` § "Owner death and the leak GC"
//! (the process guarantee). Issues:
//! `issues/2026-10-24-leaked-safety-harness-sandboxes-spin-for-hours-and-pin-zfs-branch-snapshots.org`
//! (setup helpers reparented to init with a workload spinning a core for 8–15
//! hours and mount namespaces keeping ZFS clones busy) and
//! `issues/2026-10-25-a-killed-sandbox-job-leaves-its-branch-closure-running-for-days.org`.
//!
//! Each workload leaves a child that has **escaped** into its own session
//! (`setsid`), the shape that survives a process-group kill. All of them read
//! standard input, a pipe only this test writes: whatever survives a broken
//! guarantee still ends when this test does, never spinning on the host.
//!
//! This test process makes itself a child subreaper, so everything the run
//! started stays its descendant even after the `ah` it killed is gone:
//! survivors are found by walking its own process tree, and only its own
//! descendants are ever signalled (in the failure path, to clean up).
//!
//! No test doubles: the real `ah` binary, real namespaces, a real delegated
//! cgroup scope. Each test writes its trail to a unique log under
//! `target/test-logs/sandbox_owner_death_linux/`; the path is printed on
//! failure.

#![cfg(target_os = "linux")]

mod owner_death_support;

use owner_death_support::*;
use std::collections::HashSet;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// `ah sandbox --fs-snapshots disable -- sh -c <script>` in the workspace,
/// with a private `$HOME`, its standard input a pipe this test holds.
fn spawn(h: &mut Harness, script: &str) -> Child {
    let log = h.log.try_clone().expect("log handle");
    let log_err = h.log.try_clone().expect("log handle");
    let mut command = Command::new(AH);
    command
        .current_dir(h.ws())
        .env("HOME", h.scratch.path().join("home"))
        .env("RUST_LOG", "warn")
        .env("AH_CMDTRACE_LOG", "0")
        .env("STACKABLE_HOOKS_LOG", "0")
        // This test's subject is the sandbox lifecycle; keep the
        // sandbox-start orphan sweep (which ends *other* orphans of this
        // user) out of it.
        .env("AH_LEAK_GC_ENABLED", "0")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("CARGO_HOME")
        .env_remove("AH_SANDBOX_VIA_DAEMON")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_CMDTRACE_SOCKET")
        .env_remove("AH_CMDTRACE_SESSION_SOCKET")
        .env_remove("AH_CMDTRACE_PARENT_SOCKET")
        .env_remove("AH_RECORDER_IPC_SOCKET")
        .env_remove("AH_NOTIFICATION_SOCKET")
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "sh",
            "-c",
            script,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    command.spawn().expect("spawn ah sandbox")
}

#[test]
fn a_sigkilled_ah_sandbox_leaves_no_process_behind() {
    let mut h = Harness::new("a_sigkilled_ah_sandbox_leaves_no_process_behind");
    let mut child = spawn(&mut h, RUNNING_WORKLOAD);
    h.await_markers(&mut child, &["started", "escaped"]);
    let tree = descendants();
    h.note(format!(
        "running tree: {:?}",
        tree.iter()
            .map(|(pid, _)| format!("{pid}: {}", cmdline(*pid)))
            .collect::<Vec<_>>()
    ));
    // The outer and the relaunched `ah`, the setup helper, the namespace
    // init and the escaped child.
    if tree.len() < 5 {
        h.fail(format!(
            "expected the sandbox's processes in the tree, got {tree:?}"
        ));
    }
    // SIGKILL: no handler runs, nothing is forwarded. Keep the stdin pipe
    // open: the workload must not be ended by its EOF, only by the guarantee.
    let stdin = child.stdin.take();
    child.kill().expect("SIGKILL ah");
    let status = child.wait().expect("reap ah");
    h.note(format!(
        "ah ended: {status}; markers: {}",
        workspace_markers(&h.ws())
    ));
    require_tree_gone(&mut h, &tree, "after SIGKILL of ah sandbox");
    drop(stdin);
}

#[test]
fn a_sigtermed_ah_sandbox_leaves_no_process_behind() {
    let mut h = Harness::new("a_sigtermed_ah_sandbox_leaves_no_process_behind");
    let mut child = spawn(&mut h, RUNNING_WORKLOAD);
    h.await_markers(&mut child, &["started", "escaped"]);
    let tree = descendants();
    let stdin = child.stdin.take();
    // SAFETY: the `ah` this test spawned and has not reaped.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let deadline = Instant::now() + GONE_BOUND;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait ah") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            h.fail("ah sandbox did not end within the bound after SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    h.note(format!("ah ended: {status}"));
    require_tree_gone(&mut h, &tree, "after SIGTERM of ah sandbox");
    drop(stdin);
}

#[test]
fn a_failing_sandboxed_command_leaves_no_process_behind() {
    let mut h = Harness::new("a_failing_sandboxed_command_leaves_no_process_behind");
    // The escaped child is still waiting on standard input when the workload
    // fails.
    let mut child = spawn(
        &mut h,
        "exec 3<&0; touch started; \
         (setsid sh -c 'touch escaped; read _ <&3' &); \
         while [ ! -e escaped ]; do :; done; \
         exit 3",
    );
    let stdin = child.stdin.take();
    let deadline = Instant::now() + START_BOUND;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait ah") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            h.fail("ah sandbox did not end after its command failed");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    h.note(format!(
        "ah ended: {status}; markers: {}",
        workspace_markers(&h.ws())
    ));
    if status.success() {
        h.fail("ah sandbox reported success for a command that exited 3");
    }
    if !h.ws().join("escaped").exists() {
        h.fail("the workload's escaped child never ran; the test proves nothing");
    }
    require_tree_gone(
        &mut h,
        &HashSet::new(),
        "after the sandboxed command failed",
    );
    drop(stdin);
}
