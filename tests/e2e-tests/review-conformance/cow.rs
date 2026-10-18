// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Finding a copy-on-write provider this host can give a reviewer.
//!
//! ## Why the suite needs one, and why `worktree` is not enough
//!
//! The defect this milestone is about
//! (issue `2026-09-28-ah-review-never-collects-reviewer-branches-from-isolated-workspaces`, closed in `cbbdd10930`)
//! is invisible in `worktree` mode: a `git worktree` shares the caller's object
//! store and refs, so a reviewer's branch is already in the caller's
//! repository the moment the reviewer commits, whether or not anything
//! collects it. A cow-overlay workspace presents the same interface over a
//! *separate* object store — a clone of the filesystem, `.git` included — and
//! there the reviewer's commits reach the caller only if the run fetches them
//! out before teardown. Only that arm can tell a working collection step from a
//! missing one.
//!
//! ## Which provider
//!
//! ZFS, on the test dataset `just create-test-filesystems` creates, through a
//! privileged `ah-fs-snapshots-daemon` that authorizes that dataset
//! (`just start-ah-fs-snapshots-daemon`). It is the provider the original data
//! loss was observed on. Btrfs is not offered: its provider snapshots the
//! subvolume the repository *is*, so a fixture repository would have to be a
//! subvolume of its own, which an unprivileged test cannot create.
//!
//! The daemon socket is passed to `ah` explicitly. In dev mode `ah` derives the
//! socket from the git checkout it runs in, and the fixture repository is not
//! the agent-harbor checkout whose daemon is running — the exact mismatch
//! recorded in `issues/2026-09-28-a-second-checkout-cannot-reach-a-running-snapshots-daemon.org`.

use std::path::{Path, PathBuf};

use acp_client_runs_scenario::test_filesystem_detection::TestFilesystemCapabilities;

/// Set to `1` to make a host without a copy-on-write provider a test FAILURE
/// rather than a recorded skip of the cow-overlay arm — for the hosts that are
/// supposed to have one, where its absence is a broken setup, not a property
/// of the machine.
pub const REQUIRE_COW_ENV: &str = "AH_REVIEW_CONFORMANCE_REQUIRE_COW";

/// A copy-on-write provider the suite can hand to `ah review`.
#[derive(Clone, Debug)]
pub struct CowHost {
    /// The `--fs-snapshots` value that selects it.
    pub provider: &'static str,
    /// A directory on that provider's filesystem where a fixture repository
    /// can be created, so that its workspaces are clones of it.
    pub root: PathBuf,
    /// The privileged daemon socket that authorizes `root`'s dataset, passed
    /// to `ah` as `AH_FS_SNAPSHOTS_DAEMON_SOCKET`.
    pub daemon_socket: PathBuf,
}

/// The copy-on-write provider this host offers, or why it offers none.
pub fn detect_cow_host() -> Result<CowHost, String> {
    if !command_succeeds("zfs", &["version"]) {
        return Err("the `zfs` command is not available".to_string());
    }
    let dataset = ah_cli::test_config::zfs::dataset_path();
    let root = ah_cli::test_config::get_zfs_test_mount_point().map_err(|error| {
        format!(
            "the ZFS test dataset {dataset} is not mounted ({error}); run \
             `just create-test-filesystems`"
        )
    })?;
    ensure_writable(&root)?;
    let daemon_socket = TestFilesystemCapabilities::privileged_zfs_daemon_socket_path(&dataset)
        .ok_or_else(|| {
            format!(
                "no privileged ah-fs-snapshots-daemon authorizes {dataset}; run \
                 `just start-ah-fs-snapshots-daemon`"
            )
        })?;
    Ok(CowHost {
        provider: "zfs",
        root,
        daemon_socket: PathBuf::from(daemon_socket),
    })
}

/// Whether a host without a copy-on-write provider must fail rather than skip.
pub fn cow_is_required() -> bool {
    std::env::var(REQUIRE_COW_ENV)
        .map(|value| matches!(value.trim(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

fn command_succeeds(program: &str, args: &[&str]) -> bool {
    std::process::Command::new(program)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// A mounted dataset this user cannot write into is no fixture location.
fn ensure_writable(root: &Path) -> Result<(), String> {
    tempfile::Builder::new()
        .prefix(".review-conformance-probe-")
        .tempdir_in(root)
        .map(drop)
        .map_err(|error| format!("{} is not writable: {error}", root.display()))
}
