// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Keeps a real-ZFS test off the host's own datasets
//! (`specs/Test-Filesystem.md`).
//!
//! A test that runs `ah sandbox --fs-snapshots zfs` or `ah branch create
//! --fs-snapshots zfs` snapshots the dataset that holds its fixture, through
//! whichever snapshot daemon its socket names. A fixture in
//! `CARGO_TARGET_TMPDIR` lives on the developer's home dataset, and the
//! machine-wide daemon (`/run/agentharborfsd`) is allowed to snapshot it:
//! together they once pinned 1 TB of `/home` with one leaked snapshot+clone
//! pair (issues/2026-10-29-sandbox-git-dir-tests-snapshot-the-real-home-
//! dataset-through-the-system-daemon.org). So such a test:
//!
//! - talks only to this checkout's own snapshot daemon
//!   ([`isolated_snapshots_socket`]), which serves the test dataset alone;
//! - puts its ZFS fixtures on the delegated test dataset
//!   ([`zfs_fixture_root`]);
//! - ends by checking that no `ah_snapshot_branch` snapshot appeared outside
//!   the test dataset ([`HostBranchSnapshots`]).
//!
//! Each helper fails the test, never skips it: a ZFS test that cannot run
//! isolated must not run at all, and must not pass either.

#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// The snapshot daemon socket the tests may use: the one this checkout's dev
/// environment names (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`, or the worktree's own
/// socket in dev mode). The machine-wide socket is refused: its daemon would
/// snapshot the host's datasets, `/home` among them.
pub fn isolated_snapshots_socket() -> String {
    let socket = std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            ah_domain_types::get_default_socket_path().to_string_lossy().into_owned()
        });
    assert!(
        !ah_domain_types::workspace::is_system_wide_snapshots_socket(std::path::Path::new(&socket)),
        "refusing to run: the snapshot daemon socket {socket} is the machine-wide one; run the \
         test through a test entry point (`just test-*`, `cargo nextest run`), which selects \
         this checkout's test daemon (AH_DEV_MODE=1), or set AH_FS_SNAPSHOTS_DAEMON_SOCKET to it"
    );
    socket
}

/// The delegated ZFS test dataset's name (`zfs_root/AH_test_zfs/test_dataset`
/// or wherever `just create-test-filesystems` put it).
pub fn zfs_test_dataset() -> String {
    ah_cli::test_config::zfs::dataset_path()
}

/// Where a real-ZFS test puts its fixtures: the mount point of the delegated
/// test dataset, which this checkout's snapshot daemon is allowed to snapshot
/// and the host's own data is not on.
///
/// Fails the test when the dataset is not mounted, its delegation is
/// incomplete, or this checkout's snapshot daemon does not answer — each names
/// its remedy. The mount point is never under `/tmp`, which a sandbox replaces
/// with a private tmpfs (a fixture there would make an outside-write probe
/// vacuous).
pub fn zfs_fixture_root() -> PathBuf {
    let mount = delegated_test_dataset_mount();
    let socket = isolated_snapshots_socket();
    if let Err(error) =
        ah_fs_snapshots_daemon::client::DaemonClient::with_socket_path(&socket).ping()
    {
        panic!(
            "this checkout's snapshot daemon at {socket} does not answer ({error}); run \
             `just start-ah-fs-snapshots-daemon`"
        );
    }
    mount
}

/// The mount point of the delegated ZFS test dataset, for a test that issues
/// its `zfs` commands itself under the user's delegation and needs no
/// snapshot daemon. Fails the test when the dataset is not mounted or its
/// delegation is incomplete.
pub fn delegated_test_dataset_mount() -> PathBuf {
    let dataset = zfs_test_dataset();
    let mount = ah_cli::test_config::get_zfs_test_mount_point().unwrap_or_else(|error| {
        panic!(
            "the ZFS test dataset {dataset} is not available ({error:#}); run \
             `just create-test-filesystems`"
        )
    });
    if let Err(error) = ah_cli::test_config::require_zfs_test_delegation(&dataset) {
        panic!("{error:#}\nrun `just create-test-filesystems` to reapply the delegation");
    }
    assert!(
        !mount.starts_with("/tmp"),
        "the ZFS test dataset is mounted under the private /tmp: {}",
        mount.display()
    );
    mount
}

/// The `ah_snapshot_branch` snapshots outside the test dataset when a test
/// started. [`HostBranchSnapshots::assert_none_new`] fails the test if any
/// appeared since.
///
/// The test dataset's own snapshots, and those of its descendants and its
/// branch clones (`<test dataset>-ah_branch_…`), are left out: tests running
/// concurrently legitimately create and destroy branch snapshots there, and
/// the defect this guards against is a snapshot of any *other* dataset.
pub struct HostBranchSnapshots {
    before: Vec<String>,
}

impl HostBranchSnapshots {
    /// Record the host's branch snapshots. Fails the test when `zfs` cannot
    /// list them: a guard that sees nothing would pass vacuously.
    pub fn capture() -> Self {
        Self {
            before: host_branch_snapshots(),
        }
    }

    /// Fail with `hint` (usually the test's log path) if a branch snapshot
    /// appeared outside the test dataset since [`Self::capture`].
    pub fn assert_none_new(&self, hint: &str) {
        let new: Vec<String> = host_branch_snapshots()
            .into_iter()
            .filter(|s| !self.before.contains(s))
            .collect();
        assert!(
            new.is_empty(),
            "the test created branch snapshots outside the ZFS test dataset: {new:?}; {hint}"
        );
    }
}

fn host_branch_snapshots() -> Vec<String> {
    let test_dataset = zfs_test_dataset();
    let output = Command::new("zfs")
        .args(["list", "-H", "-t", "snapshot", "-o", "name"])
        .stderr(Stdio::piped())
        .reliable_output()
        .unwrap_or_else(|error| panic!("cannot run `zfs list` to guard the host: {error}"));
    assert!(
        output.status.success(),
        "`zfs list` failed, so the host guard cannot see snapshots: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|name| name.contains("@ah_snapshot_branch"))
        .filter(|name| {
            let dataset = name.split_once('@').map_or(*name, |(dataset, _)| dataset);
            !dataset.strip_prefix(test_dataset.as_str()).is_some_and(|rest| {
                rest.is_empty() || rest.starts_with('/') || rest.starts_with("-ah_")
            })
        })
        .map(str::to_string)
        .collect()
}
