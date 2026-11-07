// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The takeover watchdog does not scan the machine's process table.
//!
//! The anti-halt monitor calls `cleanup_expired` on every sampling tick, and
//! with a crash-recovery lease that refreshes the lease's members for every
//! taken-over tree. On macOS each refresh was a capture of the whole process
//! table (one `sysctl` per process on the host), so a wrapper guarding a few
//! background trees spent most of a core on it: a 2026-11-06 `sample` of an
//! idle wrapper on a 16-core host showed 1454 of 1507 samples there, and 39
//! such wrappers held the host at a load average of 119.
//!
//! This binary holds this one test because the scan counter it reads is
//! process-wide.
//!
//! @tag integration

#![cfg(target_os = "macos")]

use std::process::Command;
use std::time::{Duration, Instant};

use ah_background_proc::{BackgroundProcessManager, LeaseJournal, TreeContainment};
use ah_proc_contain::macos::tree::process_table_scans;
use ah_test_process_tree::ProcessTree;

/// A watchdog tick for each of 20 ticks over 3 taken-over trees.
const TICKS: usize = 20;
const TREES: usize = 3;

#[test]
fn test_the_watchdog_tick_does_not_scan_the_process_table() {
    let dir = std::env::temp_dir().join("ah-bgproc-test-logs");
    std::fs::create_dir_all(&dir).expect("create the test log directory");
    let log = dir.join(format!("watchdog_scan_budget-{}.log", std::process::id()));

    let mut tree = ProcessTree::new("bgproc_watchdog_scan_budget");
    let leases = tempfile::tempdir().expect("scratch lease dir");
    let journal = LeaseJournal::in_dir(leases.path(), &format!("ses_scan_{}", std::process::id()))
        .expect("open the journal");
    let mut manager = BackgroundProcessManager::default().with_lease(journal);

    for n in 0..TREES {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 120 & wait"]);
        let root = tree.spawn(&mut command).expect("spawn a tree").id();
        // Wait for the `sleep` grandchild so the tree has more than a root.
        let deadline = Instant::now() + Duration::from_secs(30);
        while TreeContainment::attach(root).expect("attach").members().len() < 2 {
            assert!(Instant::now() < deadline, "tree {n} never grew a child");
            std::thread::sleep(Duration::from_millis(20));
        }
        manager.take_over(root, format!("tree {n}"), None).expect("take over the tree");
    }
    assert_eq!(manager.taken_over_count(), TREES);

    let before = process_table_scans();
    for _ in 0..TICKS {
        assert!(manager.cleanup_expired().is_empty());
    }
    let scans = process_table_scans() - before;
    std::fs::write(
        &log,
        format!("{scans} full process-table scans over {TICKS} ticks of {TREES} trees\n"),
    )
    .expect("write the test log");
    assert_eq!(
        scans,
        0,
        "{TICKS} watchdog ticks over {TREES} taken-over trees captured the whole process \
         table {scans} times (log {})",
        log.display()
    );
    manager.terminate_all();
}
