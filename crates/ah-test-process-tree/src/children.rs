// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which processes are still children of the test process: the instrument a
//! test uses to prove that code which spawns helpers also reaps them
//! (`specs/Auto-Daemonization.md` § "Reaping what a long-lived process
//! spawns").
//!
//! A child that has exited but was never waited for stays a zombie of its
//! parent, and is listed as its child, until the parent exits. A long-lived
//! process that drops a `std::process::Child` therefore keeps it there forever.
//! "It is no longer a child of this process" holds only once the child has
//! exited *and* been reaped, which is what these helpers check.
//!
//! The answer is read from `/proc/self/task/<tid>/children`: the kernel lists
//! a child under the thread that forked it, and the code under test may fork
//! from any thread (a Tokio worker, a reaper), so every thread's list is read.
//! Nothing here calls `waitpid`, so a check never reaps the child it inspects
//! and never races the code whose reaping it is meant to observe.
//!
//! Tests in one binary can share a process, so assert about the pids a test
//! spawned (or the difference between two [`children_of_this_process`]
//! snapshots in a binary that holds one test), never about every child.
//!
//! Linux only: other targets have no `/proc/<pid>/task/<tid>/children`.

#![cfg(target_os = "linux")]

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use ah_proc_contain::walk;

/// How long an exited child may stay unreaped before a check fails. Reaping
/// follows the exit at once; the budget only absorbs scheduling on a loaded
/// host. A child that is never reaped stays a zombie forever, so it fails at
/// this bound however wide it is.
pub const REAP_BUDGET: Duration = Duration::from_secs(10);

/// The pause between two looks.
const POLL: Duration = Duration::from_millis(20);

/// Every pid that is, right now, a child of this process — running, or exited
/// and waiting to be reaped.
pub fn children_of_this_process() -> BTreeSet<u32> {
    let mut children = BTreeSet::new();
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return children;
    };
    for task in tasks.flatten() {
        // A thread can exit between the listing and the read; it then has no
        // children to report.
        let Ok(list) = std::fs::read_to_string(task.path().join("children")) else {
            continue;
        };
        children.extend(list.split_whitespace().filter_map(|pid| pid.parse::<u32>().ok()));
    }
    children
}

/// Whether `pid` is a zombie (exited, not reaped). `false` for a pid that no
/// longer exists.
pub fn is_zombie(pid: u32) -> bool {
    i32::try_from(pid)
        .ok()
        .and_then(walk::read_stat)
        .is_some_and(|stat| stat.zombie)
}

/// The pids among `pids` that are still children of this process, each
/// paired with whether it is a zombie.
pub fn unreaped_children_among(pids: &[u32]) -> Vec<(u32, bool)> {
    let children = children_of_this_process();
    pids.iter()
        .copied()
        .filter(|pid| children.contains(pid))
        .map(|pid| (pid, is_zombie(pid)))
        .collect()
}

/// Wait until every one of `pids` — children that exit, or have exited, of
/// their own accord or because the code under test stopped them — has stopped
/// being a child of this process, or panic naming the ones that are still
/// children after [`REAP_BUDGET`]. Checking for zombies alone would pass on a
/// child that has not exited yet; this needs the exit *and* the reap.
#[track_caller]
pub fn assert_reaped_within_budget(pids: &[u32], what: &str) {
    let deadline = Instant::now() + REAP_BUDGET;
    loop {
        let unreaped = unreaped_children_among(pids);
        if unreaped.is_empty() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: {} of {} spawned pid(s) {pids:?} are still children of this process \
             after {REAP_BUDGET:?} (pid, is_zombie): {unreaped:?}",
            unreaped.len(),
            pids.len()
        );
        std::thread::sleep(POLL);
    }
}

/// Whether `pid` is a live (not zombie) child of this process.
pub fn is_live_child(pid: u32) -> bool {
    let stat = i32::try_from(pid).ok().and_then(walk::read_stat);
    let me = i32::try_from(std::process::id()).ok();
    stat.is_some_and(|stat| !stat.zombie && Some(stat.ppid) == me)
}
