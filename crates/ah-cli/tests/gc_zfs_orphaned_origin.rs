// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah gc zfs-snapshots --apply` reaps an expired, ephemeral, AH-owned origin
//! snapshot whose clone is gone, and nothing else
//! (issues/2026-10-29-sandbox-git-dir-tests-snapshot-the-real-home-dataset-
//! through-the-system-daemon.org; item 2 of
//! issues/2026-10-18-zfs-branch-snapshots-with-no-branch-workspace-row-are-never-reaped.org).
//! Before, such a snapshot was reported "incomplete or mixed ephemeral
//! closure" on every pass and never reaped; on a home dataset each one pins
//! everything deleted after it was taken.
//!
//! No test doubles: real snapshots and a real clone on the delegated ZFS test
//! dataset, stamped with the same `ah:*` user properties AH's allocation
//! writes, and the real `ah` binary running the real `zfs` commands. Beside
//! the orphaned origin, the fixture holds every snapshot the reaper must keep:
//! one whose lease has not expired, one owned by another deployment, one with
//! AH properties but not AH's origin name, and one that still has a clone.
//!
//! Isolation: every object carries this run's own `AH_DEPLOYMENT_ID` (or a
//! second unique id for the foreign one) and lives on the test dataset, so the
//! sweep can select nothing this test did not create; a guard destroys the
//! fixture whatever happens, and the test ends by checking that no branch
//! snapshot appeared outside the test dataset. It needs the test dataset and
//! fails, never skips, without it.
//!
//! The full trail goes to a unique log under
//! `target/test-logs/gc_zfs_orphaned_origin/`; a failure prints its path.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
#[path = "common/host_zfs_isolation.rs"]
mod host_zfs_isolation;

use std::io::Write as _;
use std::path::PathBuf;
use std::process::Command;

const AH: &str = env!("CARGO_BIN_EXE_ah");

/// Destroys the fixture's objects, clones first, whatever the test found.
struct Fixture {
    clones: Vec<String>,
    snapshots: Vec<String>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for name in self.clones.iter().chain(&self.snapshots) {
            if exists(name) {
                let _ = Command::new("zfs").args(["destroy", name]).reliable_output();
            }
        }
    }
}

fn exists(name: &str) -> bool {
    Command::new("zfs")
        .args(["list", "-H", "-o", "name", "-t", "all", name])
        .reliable_output()
        .is_ok_and(|output| output.status.success())
}

/// `zfs` with `args`, failing the test with its stderr.
fn zfs(args: &[&str], log: &mut std::fs::File) {
    let output = Command::new("zfs").args(args).reliable_output().expect("run zfs");
    let _ = writeln!(log, "zfs {args:?}: {output:?}");
    assert!(
        output.status.success(),
        "zfs {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
}

/// The `-o property=value` arguments of the identity AH stamps on a
/// workspace closure (`ZfsProvider::planned_identity`).
fn identity(owner: &str, branch: &str, lease_expires: u64) -> Vec<String> {
    [
        format!("ah:owner={owner}"),
        format!("ah:branch={branch}"),
        format!("ah:lease-id=zfs-workspace:{branch}"),
        format!("ah:lease-expires={lease_expires}"),
        "ah:lifecycle=ephemeral-workspace".to_string(),
    ]
    .into_iter()
    .flat_map(|property| ["-o".to_string(), property])
    .collect()
}

#[test]
fn gc_reaps_an_orphaned_ephemeral_origin_and_keeps_every_other_snapshot() {
    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/gc_zfs_orphaned_origin");
    std::fs::create_dir_all(&log_dir).expect("log dir");
    let log_path = log_dir.join(format!("orphaned-origin-{}.log", std::process::id()));
    let mut log = std::fs::File::create(&log_path).expect("log");
    let hint = format!("full log: {}", log_path.display());

    let host_snapshots = host_zfs_isolation::HostBranchSnapshots::capture();
    // The dataset must be mounted and delegated. Nothing here needs the
    // snapshot daemon: the user's delegation covers every command.
    host_zfs_isolation::delegated_test_dataset_mount();
    let dataset = host_zfs_isolation::zfs_test_dataset();
    let unique = format!("{}-{}", std::process::id(), uuid::Uuid::new_v4().simple());
    let deployment = format!("ah-gc-orphan-test-{unique}");
    let foreign = format!("ah-gc-orphan-foreign-{unique}");
    let expired = 1;
    let active = 4_102_444_800; // 2100-01-01

    let branch = |role: &str| format!("branch-gc-{role}-{unique}");
    let origin = |role: &str| format!("{dataset}@ah_snapshot_{}", branch(role));
    let orphan = origin("orphan");
    let leased = origin("leased");
    let foreign_owned = origin("foreign");
    let misnamed = format!("{dataset}@manual-copy-{unique}");
    let cloned = origin("cloned");
    // A child of the test dataset: the delegation covers its creation, and
    // `mountpoint=none` (a delegated property) keeps an unprivileged clone
    // from trying to mount.
    let live_clone = format!("{dataset}/gc-live-clone-{unique}");
    let mut fixture = Fixture {
        clones: vec![live_clone.clone()],
        snapshots: vec![
            orphan.clone(),
            leased.clone(),
            foreign_owned.clone(),
            misnamed.clone(),
            cloned.clone(),
        ],
    };

    let snapshot = |name: &str, props: Vec<String>, log: &mut std::fs::File| {
        let mut args: Vec<&str> = vec!["snapshot"];
        args.extend(props.iter().map(String::as_str));
        args.push(name);
        zfs(&args, log);
    };
    snapshot(
        &orphan,
        identity(&deployment, &branch("orphan"), expired),
        &mut log,
    );
    snapshot(
        &leased,
        identity(&deployment, &branch("leased"), active),
        &mut log,
    );
    snapshot(
        &foreign_owned,
        identity(&foreign, &branch("foreign"), expired),
        &mut log,
    );
    // AH's properties for a branch, but not the origin name AH plans for it.
    snapshot(
        &misnamed,
        identity(&deployment, &branch("misnamed"), expired),
        &mut log,
    );
    snapshot(
        &cloned,
        identity(&deployment, &branch("cloned"), expired),
        &mut log,
    );
    zfs(
        &["clone", "-o", "mountpoint=none", &cloned, &live_clone],
        &mut log,
    );

    let home = tempfile::tempdir().expect("home");
    let output = Command::new(AH)
        .args([
            "gc",
            "zfs-snapshots",
            "--apply",
            "--min-age-hours",
            "0",
            "--dataset-prefix",
            &dataset,
            "--json",
        ])
        .env("HOME", home.path())
        .env("AH_HOME", home.path().join("ah"))
        .env("AH_DEPLOYMENT_ID", &deployment)
        .env(
            "AH_FS_SNAPSHOTS_DAEMON_SOCKET",
            host_zfs_isolation::isolated_snapshots_socket(),
        )
        .reliable_output()
        .expect("run ah gc zfs-snapshots");
    let _ = writeln!(
        log,
        "ah gc: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    host_snapshots.assert_none_new(&hint);
    assert!(
        output.status.success(),
        "`ah gc zfs-snapshots` failed; {hint}"
    );
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!("the report is not JSON ({error}); {hint}");
        });
    let names = |key: &str| -> Vec<String> {
        report[key]
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        entry["name"].as_str().or_else(|| entry["resource"]["name"].as_str())
                    })
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let ours = |list: Vec<String>| -> Vec<String> {
        list.into_iter().filter(|name| name.contains(&unique)).collect()
    };
    assert_eq!(
        ours(names("destroyed")),
        vec![orphan.clone()],
        "only the orphaned origin may be destroyed; {hint}"
    );
    let errors: Vec<_> = report["errors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|error| error["resource"].as_str().is_some_and(|name| name.contains(&unique)))
        .collect();
    assert!(
        errors.is_empty(),
        "errors on the fixture: {errors:?}; {hint}"
    );
    let mut protected = ours(names("protected"));
    protected.sort();
    let mut expected = vec![
        leased.clone(),
        foreign_owned.clone(),
        misnamed.clone(),
        cloned.clone(),
        live_clone.clone(),
    ];
    expected.sort();
    assert_eq!(
        protected, expected,
        "every other fixture object is protected; {hint}"
    );

    assert!(
        !exists(&orphan),
        "the orphaned origin is still there; {hint}"
    );
    for name in &expected {
        assert!(exists(name), "{name} was destroyed; {hint}");
    }
    fixture.snapshots.retain(|name| name != &orphan);
    let _ = writeln!(log, "PASSED");
}
