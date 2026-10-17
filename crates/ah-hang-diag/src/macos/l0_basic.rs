// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS L0: classify from one [`ProcessSnapshot`] (≤ 200 ms).
//!
//! Without `task_for_pid` macOS shows neither the blocking system call nor a
//! wait channel, so L0 reasons from what one libproc read does show: whether
//! threads are running or blocked, how busy the scheduler says they are, and
//! what the process holds that it could be blocked on — a terminal on stdin,
//! a TCP socket mid-connect, a connected socket with nothing to read, an
//! empty pipe. Confidences are deliberately modest: a single snapshot cannot
//! tell "blocked reading the terminal" from "blocked on a timer with a
//! terminal on stdin", and the evidence says so. L1 and L2 raise them when
//! the activity delta and the stacks agree. The calibration is documented in
//! `specs/Agent-Anti-Halting.md` § "macOS: confidence by level".

use crate::category::BlockedCategory;
use crate::classification::{BlockedInfo, Classification};

use super::snapshot::ProcessSnapshot;

/// A thread whose scheduler usage is at least this (per mille of one CPU) is
/// "hot" in a single snapshot.
pub const HOT_THREAD_PERMILLE: u32 = 500;

/// Per-thread entries for a classification: run state and CPU share, with
/// the per-thread category the snapshot supports.
pub(crate) fn thread_entries(
    snapshot: &ProcessSnapshot,
    blocked_as: BlockedCategory,
) -> Vec<BlockedInfo> {
    snapshot
        .threads
        .iter()
        .map(|thread| {
            let category = if thread.run_state.is_blocked() {
                blocked_as
            } else if thread.cpu_usage_permille >= HOT_THREAD_PERMILLE {
                BlockedCategory::BusyLoop
            } else {
                BlockedCategory::Unknown
            };
            let mut details = format!(
                "{} at {:.1}% CPU",
                thread.run_state.label(),
                f64::from(thread.cpu_usage_permille) / 10.0
            );
            if let Some(name) = &thread.name {
                details.push_str(&format!(", thread name {name:?}"));
            }
            BlockedInfo::new(
                u32::try_from(thread.thread_id).unwrap_or(thread.thread_id as u32),
                category,
            )
            .with_details(details)
        })
        .collect()
}

/// What the descriptor inventory of a fully blocked process points at, most
/// specific first, with the L0 confidence of each reading.
pub(crate) fn blocked_reading(snapshot: &ProcessSnapshot) -> (BlockedCategory, f32, Vec<String>) {
    let threads = snapshot.threads.len();
    let mut evidence = vec![format!(
        "all {threads} thread(s) blocked (Mach run state waiting); the blocking call itself is \
         not visible without task_for_pid"
    )];

    let uninterruptible = snapshot.uninterruptible_threads();
    if !uninterruptible.is_empty() {
        evidence.push(format!(
            "{} thread(s) in an uninterruptible wait (file system or device I/O)",
            uninterruptible.len()
        ));
        return (BlockedCategory::FileIO, 0.5, evidence);
    }

    let connecting = snapshot.connecting_sockets();
    if let Some(socket) = connecting.first() {
        evidence.push(format!(
            "TCP socket {} → {} is in SYN_SENT: a connect the peer has not answered",
            socket.local.as_deref().unwrap_or("?"),
            socket.remote.as_deref().unwrap_or("?")
        ));
        return (BlockedCategory::Network, 0.85, evidence);
    }

    if snapshot.stdin_is_tty()
        && snapshot.terminal_foreground()
        && snapshot.inet_socket_count() == 0
    {
        evidence.push(format!(
            "stdin is the terminal {} and the process is in its foreground",
            snapshot.stdin_path().unwrap_or("?")
        ));
        return (BlockedCategory::Interactive, 0.6, evidence);
    }

    let established = snapshot.established_sockets();
    let idle_established: Vec<_> =
        established.iter().filter(|socket| socket.recv_queue_bytes == 0).collect();
    if !idle_established.is_empty() {
        evidence.push(format!(
            "{} established TCP connection(s) with nothing queued to read (e.g. {} → {})",
            idle_established.len(),
            idle_established[0].local.as_deref().unwrap_or("?"),
            idle_established[0].remote.as_deref().unwrap_or("?")
        ));
        return (BlockedCategory::Network, 0.55, evidence);
    }

    let pipes = snapshot.readable_pipes();
    if !pipes.is_empty() {
        evidence.push(format!(
            "holds {} pipe(s) it could be reading from (fds {})",
            pipes.len(),
            pipes.iter().map(|entry| entry.fd.to_string()).collect::<Vec<_>>().join(", ")
        ));
        return (BlockedCategory::WaitingForEvent, 0.5, evidence);
    }

    if threads >= 2 {
        evidence.push(
            "several threads blocked and no terminal, socket or pipe to wait on: they wait on \
             each other (locks, joins, condition variables)"
                .to_string(),
        );
        return (BlockedCategory::DeadlockOrContention, 0.45, evidence);
    }

    evidence.push(
        "a single blocked thread and no descriptor that explains the wait (a timer, a signal, or \
         IPC)"
            .to_string(),
    );
    (BlockedCategory::Unknown, 0.3, evidence)
}

/// Classify one snapshot.
pub fn classify_snapshot(snapshot: &ProcessSnapshot) -> Classification {
    use ah_proc_inspect::macos::libproc::BsdStatus;

    if snapshot.task.status == BsdStatus::Stopped {
        let mut classification = Classification::new(BlockedCategory::Unknown, 0.5)
            .with_evidence("the process is stopped by a signal (job control or a debugger)");
        if snapshot.stdin_is_tty() && !snapshot.terminal_foreground() {
            classification = Classification::new(BlockedCategory::Interactive, 0.6).with_evidence(
                "the process is stopped while in the background of its terminal — the \
                     SIGTTIN a background read from the terminal raises",
            );
        }
        return classification.with_threads(thread_entries(snapshot, BlockedCategory::Unknown));
    }

    if let Some(hot) = snapshot
        .runnable_threads()
        .into_iter()
        .filter(|thread| thread.cpu_usage_permille >= HOT_THREAD_PERMILLE)
        .max_by_key(|thread| thread.cpu_usage_permille)
    {
        return Classification::new(BlockedCategory::BusyLoop, 0.5)
            .with_evidence(format!(
                "thread {} is running at {:.0}% CPU; one snapshot cannot tell a spin from \
                 legitimate computation",
                hot.thread_id,
                f64::from(hot.cpu_usage_permille) / 10.0
            ))
            .with_threads(thread_entries(snapshot, BlockedCategory::Unknown));
    }

    if snapshot.all_threads_blocked() {
        let (category, confidence, evidence) = blocked_reading(snapshot);
        return Classification::new(category, confidence)
            .with_evidence_list(evidence)
            .with_threads(thread_entries(snapshot, category));
    }

    Classification::new(BlockedCategory::Unknown, 0.3)
        .with_evidence(format!(
            "{} of {} thread(s) runnable at low CPU: neither blocked nor spinning",
            snapshot.runnable_threads().len(),
            snapshot.threads.len()
        ))
        .with_threads(thread_entries(snapshot, BlockedCategory::Unknown))
}
