// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The takeover watchdog does not scan the machine's process table.
//!
//! The anti-halt monitor calls `cleanup_expired` on every sampling tick, and
//! with a crash-recovery lease that refreshes the lease's members for every
//! taken-over tree. Each refresh used to observe the tree with a capture of
//! the whole process table, so its cost grew with the machine rather than the
//! tree:
//!
//! * on macOS one `sysctl` per process on the host: a 2026-11-06 `sample` of
//!   an idle wrapper on a 16-core host showed 1454 of 1507 samples there, and
//!   39 such wrappers held the host at a load average of 119;
//! * on Linux one `/proc/<pid>/stat` read per process on the host
//!   (`ah_proc_contain::walk::Walker::list`): a 2026-11 `perf` profile of an
//!   idle 0.6.17 wrapper put ~45% of its CPU there, and fleet hosts with
//!   dozens of wrappers burned whole cores on it.
//!
//! `specs/Agent-Anti-Halting.md` § "Membership refresh cost" makes it a
//! requirement: a watchdog tick costs the size of the guarded trees, never of
//! the process table. This test holds several "idle wrappers" — managers that
//! each guard taken-over trees and do nothing but tick at the production
//! sampling interval — on a host with a few hundred extra processes, and
//! asserts that no tick lists the process table (a deterministic counter) and
//! that the ticks stay under a CPU budget (the symptom the counter stands
//! for).
//!
//! No mocks: the trees are real processes, the leases real files, and the
//! counter is the one the platform's listing primitive increments.
//!
//! This binary holds this one test because the scan counter it reads is
//! process-wide.
//!
//! @tag integration

#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::process::Command;
use std::time::{Duration, Instant};

use ah_background_proc::{BackgroundProcessManager, LeaseJournal, TreeContainment};
use ah_test_process_tree::ProcessTree;

/// Idle wrappers (one manager and one lease each) guarding `TREES` trees.
const WRAPPERS: usize = 4;
const TREES: usize = 2;
/// The production sampling interval of the anti-halt monitor
/// (`ah-command-trace-server` `AntiHaltingConfig::default`).
const SAMPLING_INTERVAL: Duration = Duration::from_millis(500);
/// How long the wrappers idle.
const IDLE: Duration = Duration::from_secs(5);
/// Unrelated processes added to the host for the test, so that a tick whose
/// cost grows with the process table is measurably expensive even on a quiet
/// CI runner.
const FILLER: usize = 300;
/// The CPU one wrapper's tick may cost on average. A tick that observes only
/// its trees costs tens of syscalls per tree (0.5 ms for two trees measured on
/// a 32-core Linux host); one that reads every process on the host costs
/// milliseconds per tree (33.5 ms for two trees among ~1,340 processes on the
/// same host; the filler alone puts a few hundred processes behind each).
const CPU_PER_TICK: Duration = Duration::from_millis(2);

/// Full process-table captures this process has made so far, as counted by
/// the platform's listing primitive.
fn table_scans() -> u64 {
    #[cfg(target_os = "macos")]
    {
        ah_proc_contain::macos::tree::process_table_scans()
    }
    #[cfg(target_os = "linux")]
    {
        ah_proc_contain::walk::process_table_listings()
    }
}

/// User plus system CPU time of the calling thread so far: what the ticks
/// themselves cost, without the test harness's other threads.
fn thread_cpu() -> Duration {
    // SAFETY: `rusage` is plain data and zeroed is a valid value of it;
    // `getrusage` only writes the struct it is given.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        #[cfg(target_os = "linux")]
        libc::getrusage(libc::RUSAGE_THREAD, &mut usage);
        #[cfg(target_os = "macos")]
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };
    let micros = |time: libc::timeval| {
        Duration::from_secs(u64::try_from(time.tv_sec).unwrap_or(0))
            + Duration::from_micros(u64::try_from(time.tv_usec).unwrap_or(0))
    };
    micros(usage.ru_utime) + micros(usage.ru_stime)
}

#[test]
fn test_the_watchdog_tick_does_not_scan_the_process_table() {
    let dir = std::env::temp_dir().join("ah-bgproc-test-logs");
    std::fs::create_dir_all(&dir).expect("create the test log directory");
    let log = dir.join(format!("watchdog_scan_budget-{}.log", std::process::id()));

    let mut tree = ProcessTree::new("bgproc_watchdog_scan_budget");
    // The filler: one shell that starts FILLER sleepers and waits for them,
    // all torn down with the tree.
    let mut filler = Command::new("/bin/sh");
    filler.args([
        "-c",
        &format!("i=0; while [ $i -lt {FILLER} ]; do sleep 300 & i=$((i+1)); done; wait"),
    ]);
    let filler_root = tree.spawn(&mut filler).expect("spawn the filler").id();
    let deadline = Instant::now() + Duration::from_secs(60);
    while TreeContainment::attach(filler_root).expect("attach").members().len() < FILLER {
        assert!(
            Instant::now() < deadline,
            "the filler never started its sleepers"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let leases = tempfile::tempdir().expect("scratch lease dir");
    let mut wrappers = Vec::new();
    for wrapper in 0..WRAPPERS {
        let session = format!("ses_scan_{}_{wrapper}", std::process::id());
        let journal = LeaseJournal::in_dir(leases.path(), &session).expect("open the journal");
        let mut manager = BackgroundProcessManager::default().with_lease(journal);
        for n in 0..TREES {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "sleep 120 & wait"]);
            let root = tree.spawn(&mut command).expect("spawn a tree").id();
            // Wait for the `sleep` grandchild so the tree has more than a root.
            let deadline = Instant::now() + Duration::from_secs(30);
            while TreeContainment::attach(root).expect("attach").members().len() < 2 {
                assert!(
                    Instant::now() < deadline,
                    "tree {wrapper}/{n} never grew a child"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            manager
                .take_over(root, format!("tree {wrapper}/{n}"), None)
                .expect("take over the tree");
        }
        assert_eq!(manager.taken_over_count(), TREES);
        wrappers.push(manager);
    }

    let scans_before = table_scans();
    let mut cpu = Duration::ZERO;
    let mut ticks = 0u32;
    let start = Instant::now();
    while start.elapsed() < IDLE {
        for manager in &mut wrappers {
            let before = thread_cpu();
            let expired = manager.cleanup_expired();
            cpu += thread_cpu().saturating_sub(before);
            assert!(expired.is_empty());
            ticks += 1;
        }
        std::thread::sleep(SAMPLING_INTERVAL);
    }
    let scans = table_scans() - scans_before;
    let per_tick = cpu / ticks.max(1);

    // Every tree is still fully in its lease: the root and its `sleep`.
    for manager in &wrappers {
        let tracked = manager.lease().expect("lease").lease().tracked_members.len();
        assert!(
            tracked >= TREES * 2,
            "a lease tracks {tracked} members of {TREES} two-process trees"
        );
    }

    std::fs::write(
        &log,
        format!(
            "{WRAPPERS} wrappers x {TREES} trees, {ticks} ticks over {:?} with {FILLER} filler \
             processes: {scans} full process-table scans, {cpu:?} CPU ({per_tick:?} per tick)\n",
            start.elapsed()
        ),
    )
    .expect("write the test log");
    for manager in &mut wrappers {
        manager.terminate_all();
    }
    assert_eq!(
        scans,
        0,
        "{ticks} watchdog ticks over {WRAPPERS}x{TREES} taken-over trees captured the whole \
         process table {scans} times (log {})",
        log.display()
    );
    assert!(
        per_tick <= CPU_PER_TICK,
        "an idle wrapper's watchdog tick cost {per_tick:?} of CPU on average (budget \
         {CPU_PER_TICK:?}; log {})",
        log.display()
    );
}
