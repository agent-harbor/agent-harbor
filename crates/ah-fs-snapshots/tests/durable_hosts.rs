// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "linux")]

//! Durable snapshots survive the process that serves them
//! (`specs/AgentHarborFS/AgentHarborFS-Snapshots-and-Branching.md`
//! § "Durable Snapshots", `AgentHarborFS-Backing-Storage-Lifecycle.md` § 4).
//!
//! Real `agentharborfs-fuse-host` processes on real, unprivileged FUSE
//! mounts; no mocks. A supervisor in a child process freezes nothing and
//! knows nothing in advance: it is handed a durable snapshot, serves a
//! branch of it, writes into the branch, and is SIGKILLed (a crashed
//! daemon). A new supervisor must then stop the orphaned host, unmount and
//! sweep what it left, and serve the same durable snapshot again — with the
//! killed branch's writes gone, the snapshot itself untouched, and nothing
//! left behind once its branches are released and its host is idle.
//!
//! Needs `/dev/fuse`, `fusermount3` and the `agentharborfs-fuse-host`
//! binary (`just build-fuse-test-binaries`).

use agentharborfs_cas::durable::{DeleteOutcome, DurableSnapshotStore};
use ah_fs_snapshots::durable_hosts::{DurableHostConfig, DurableHostSupervisor};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CHILD_MODE_ENV: &str = "AH_DURABLE_HOSTS_TEST_CHILD";
const CHILD_ROOT_ENV: &str = "AH_DURABLE_HOSTS_TEST_ROOT";
const CHILD_SNAPSHOT_ENV: &str = "AH_DURABLE_HOSTS_TEST_SNAPSHOT";

fn fuse_available() -> bool {
    Path::new("/dev/fuse").exists()
        && [
            "/run/wrappers/bin/fusermount3",
            "/usr/bin/fusermount3",
            "/bin/fusermount3",
        ]
        .iter()
        .any(|p| Path::new(p).exists())
}

fn host_binary() -> PathBuf {
    if let Some(path) = std::env::var_os("AGENTHARBORFS_FUSE_HOST_BIN") {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().expect("current_exe");
    let mut candidates = Vec::new();
    if let Some(dir) = exe.parent() {
        candidates.push(dir.join("agentharborfs-fuse-host"));
        if let Some(profile) = dir.parent() {
            candidates.push(profile.join("agentharborfs-fuse-host"));
        }
    }
    candidates.into_iter().find(|c| c.exists()).unwrap_or_else(|| {
        panic!(
            "agentharborfs-fuse-host not found next to {}; run `just build-fuse-test-binaries` \
             or set AGENTHARBORFS_FUSE_HOST_BIN",
            exe.display()
        )
    })
}

fn config(root: &Path) -> DurableHostConfig {
    DurableHostConfig {
        store_root: root.join("store"),
        state_dir: root.join("state"),
        host_binary: host_binary(),
        idle_timeout: Duration::ZERO,
    }
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    names.sort();
    names
}

fn mounted_under(dir: &Path) -> Vec<String> {
    let prefix = dir.to_string_lossy().to_string();
    fs::read_to_string("/proc/self/mounts")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1).map(str::to_string))
        .filter(|target| target.starts_with(&prefix))
        .collect()
}

/// The body of the "crashed daemon" child. Inert unless the parent set
/// [`CHILD_MODE_ENV`].
#[test]
fn durable_hosts_child_entry_point() {
    if std::env::var_os(CHILD_MODE_ENV).is_none() {
        return;
    }
    let root = PathBuf::from(std::env::var_os(CHILD_ROOT_ENV).expect("root"));
    let snapshot = std::env::var(CHILD_SNAPSHOT_ENV).expect("snapshot");
    let (supervisor, _) = DurableHostSupervisor::start(config(&root)).expect("child: start");
    let branch = supervisor.branch(&snapshot).expect("child: branch");
    fs::write(
        branch.path.join("src/lib.rs"),
        b"written by the crashed daemon",
    )
    .expect("child: write");
    fs::write(branch.path.join("new-file"), b"also lost").expect("child: create");
    fs::write(
        root.join("child.branch"),
        branch.path.to_string_lossy().as_bytes(),
    )
    .unwrap();
    fs::write(root.join("child.ready"), b"ready").unwrap();
    // Wait to be SIGKILLed; bounded so an orphan cannot outlive the run.
    std::thread::sleep(Duration::from_secs(300));
}

#[test]
fn a_durable_snapshot_is_served_again_after_the_supervisor_is_killed() {
    if !fuse_available() {
        ci_skip_tracker::record_skipped_test(
            "durable_hosts::a_durable_snapshot_is_served_again_after_the_supervisor_is_killed",
            "/dev/fuse or fusermount3 is unavailable",
        );
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();

    // A durable snapshot: what a starting point freezes after its build.
    let store = DurableSnapshotStore::open(root.join("store")).unwrap();
    let staging = store.staging_dir().unwrap();
    fs::create_dir_all(staging.path().join("src")).unwrap();
    fs::write(
        staging.path().join("src/lib.rs"),
        b"pub fn answer() -> u8 { 42 }",
    )
    .unwrap();
    let snapshot = store.freeze(staging, BTreeMap::new()).unwrap();
    let id = snapshot.id.as_str().to_string();

    // The first supervisor serves a branch, writes into it, and is killed.
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "durable_hosts_child_entry_point",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_MODE_ENV, "1")
        .env(CHILD_ROOT_ENV, &root)
        .env(CHILD_SNAPSHOT_ENV, &id)
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    while !root.join("child.ready").exists() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("the first supervisor exited early: {status}");
        }
        assert!(
            Instant::now() < deadline,
            "the first supervisor never served a branch"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let killed_branch = PathBuf::from(fs::read_to_string(root.join("child.branch")).unwrap());
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(
        mounted_under(&root).len(),
        1,
        "precondition: the killed supervisor's host keeps its mount"
    );
    // The host holds the snapshot's lease, so it cannot be deleted under it.
    assert_eq!(store.delete(&id).unwrap(), DeleteOutcome::InUse);

    // A new supervisor cleans up after the killed one before serving.
    let (supervisor, report) = DurableHostSupervisor::start(config(&root)).unwrap();
    assert_eq!(report.stopped_hosts, 1, "{report:?}");
    assert!(
        mounted_under(&root).is_empty(),
        "left mounted: {:?}",
        mounted_under(&root)
    );
    assert!(!killed_branch.exists());
    assert_eq!(
        entries(&root.join("state/backstores")),
        Vec::<String>::new(),
        "{report:?}"
    );
    assert_eq!(
        entries(&root.join("state/mounts")),
        Vec::<String>::new(),
        "{report:?}"
    );

    // The same durable snapshot, served again: the killed branch's writes
    // are gone and the snapshot directory is untouched.
    let first = supervisor.branch(&id).unwrap();
    let second = supervisor.branch(&id).unwrap();
    assert_eq!(
        supervisor.running_hosts(),
        vec![id.clone()],
        "one host per snapshot"
    );
    assert_eq!(
        fs::read(first.path.join("src/lib.rs")).unwrap(),
        b"pub fn answer() -> u8 { 42 }"
    );
    assert!(!first.path.join("new-file").exists());

    // Branches are copy-on-write and isolated from each other and the lower.
    fs::write(first.path.join("src/lib.rs"), b"changed in first").unwrap();
    assert_eq!(
        fs::read(second.path.join("src/lib.rs")).unwrap(),
        b"pub fn answer() -> u8 { 42 }"
    );
    assert_eq!(
        fs::read(snapshot.path.join("src/lib.rs")).unwrap(),
        b"pub fn answer() -> u8 { 42 }"
    );
    assert!(
        store.verify(&id).unwrap(),
        "a branch write reached the durable snapshot"
    );

    // Released branches and an idle host leave nothing behind.
    supervisor.release(&first).unwrap();
    supervisor.release(&second).unwrap();
    assert_eq!(supervisor.reap_idle(), vec![id.clone()]);
    assert!(supervisor.running_hosts().is_empty());
    assert!(
        mounted_under(&root).is_empty(),
        "left mounted: {:?}",
        mounted_under(&root)
    );
    assert_eq!(entries(&root.join("state/mounts")), Vec::<String>::new());
    assert_eq!(
        entries(&root.join("state/backstores")),
        Vec::<String>::new()
    );

    // With no host holding it, the snapshot can be deleted.
    drop(supervisor);
    assert_eq!(store.delete(&id).unwrap(), DeleteOutcome::Deleted);
    assert_eq!(entries(&root.join("store")), vec!["staging".to_string()]);
}
