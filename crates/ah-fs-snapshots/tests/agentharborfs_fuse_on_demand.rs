// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression coverage for the AgentHarborFS-on-Linux on-demand FUSE gap.
//!
//! Issue: `issues/2026-11-06-ah-branch-create-agentharborfs-on-linux-requires-\
//! the-workspace-inside-an-agentharborfs-mount.org`. `ah branch create
//! --fs-snapshots agentharborfs --working-copy cow-overlay` over an arbitrary
//! existing path used to bail with "AgentHarborFS control file not found …
//! Ensure the path resides inside the mounted filesystem." instead of
//! launching the user-mode FUSE host on demand and overlaying that path as the
//! lower layer (`specs/AgentHarborFS/AgentHarborFS.md:23`,
//! `specs/Auto-Daemonization.md`).
//!
//! Mocking justification (repo policy — "mocks must be justified"): these tests
//! use **no** mocks or stubs. `agentharborfs_fuse_on_demand_branch_create_over_\
//! arbitrary_path` drives the real `AgentHarborFsProvider` against a real
//! `ah-fs-snapshots-daemon` + `agentharborfs-fuse-host` (spawned via the shared
//! `FuseHarness::new_isolated`), a real libfuse mount on `/dev/fuse`, and a real
//! on-disk source directory created *outside* any mount — the exact scenario
//! the issue describes. It skips (returns Ok) when the daemon/FUSE-host build
//! artifacts or `/dev/fuse` are unavailable, so it is a no-op on hosts that
//! cannot mount FUSE rather than a false failure.
//! `agentharborfs_fuse_on_demand_reports_daemon_not_the_mount_probe` needs no
//! daemon at all: it points the provider at a non-existent daemon socket and
//! asserts the error now names the daemon lifecycle, not the retired
//! "resides inside the mounted filesystem" dead-end.

#![cfg(target_os = "linux")]

use ah_fs_snapshots::{AgentHarborFsMode, AgentHarborFsProvider};
use ah_fs_snapshots_traits::{FsSnapshotProvider, SnapshotProviderKind, WorkingCopyMode};
use anyhow::Result;
use fs_snapshots_test_harness::agentharborfs;
use std::env;
use tracing::info;

/// Restores an env var to its prior value (or unsets it) on drop, so a test
/// that points the provider at an isolated daemon cannot leak that override
/// into sibling tests in the same process.
struct EnvGuard {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &std::path::Path) -> Self {
        let prev = env::var_os(key);
        env::set_var(key, value);
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => env::set_var(self.key, v),
            None => env::remove_var(self.key),
        }
    }
}

/// End-to-end: an on-demand FUSE host overlays an arbitrary existing path.
#[serial_test::file_serial(agentharborfs)]
#[test]
fn agentharborfs_fuse_on_demand_branch_create_over_arbitrary_path() -> Result<()> {
    if !std::path::Path::new("/dev/fuse").exists() {
        info!("Skipping on-demand AgentHarborFS FUSE test: /dev/fuse is absent");
        return Ok(());
    }

    let harness = match agentharborfs::FuseHarness::new_isolated() {
        Ok(harness) => harness,
        Err(err) => {
            info!("Skipping on-demand AgentHarborFS FUSE test: harness unavailable ({err})");
            return Ok(());
        }
    };

    // Spawn a user-owned, isolated daemon + agentharborfs-fuse-host. Skips when
    // the build artifacts are missing (the daemon/host are separate crates not
    // built by `cargo test -p ah-fs-snapshots`).
    let _daemon = match harness.ensure_daemon_running() {
        Ok(guard) => guard,
        Err(err) => {
            info!("Skipping on-demand AgentHarborFS FUSE test: daemon/host unavailable ({err})");
            return Ok(());
        }
    };

    // Point the provider's default daemon-socket and mount-point resolution at
    // this isolated daemon. Serialized with the other agentharborfs file so the
    // process-wide env override cannot race a sibling test; restored on drop.
    let _socket_env = EnvGuard::set("AH_FS_SNAPSHOTS_DAEMON_SOCKET", harness.socket_path());
    let _mount_env = EnvGuard::set("AGENTHARBORFS_FUSE_MOUNT_POINT", harness.mount_point());

    // A fresh source directory OUTSIDE any AgentHarborFS mount — the case the
    // old control-file probe rejected.
    let source = tempfile::Builder::new().prefix("agentharborfs-on-demand-src-").tempdir()?;
    std::fs::write(
        source.path().join("README.md"),
        "on-demand overlay lower-layer source",
    )?;
    std::fs::create_dir_all(source.path().join("src"))?;
    std::fs::write(source.path().join("src").join("main.rs"), "fn main() {}\n")?;

    let provider = AgentHarborFsProvider::with_mode(AgentHarborFsMode::Fuse);
    let workspace = match provider
        .prepare_writable_workspace(source.path(), WorkingCopyMode::CowOverlay)
    {
        Ok(ws) => ws,
        Err(err) => {
            // A real FUSE mount can still be impossible in some sandboxes even
            // with /dev/fuse present (e.g. no fusermount SUID helper). Treat a
            // genuine mount failure as a skip, but NEVER the retired probe
            // message — that would mean the on-demand path was not taken.
            let msg = err.to_string();
            assert!(
                !msg.contains("resides inside the mounted filesystem"),
                "provider still bailed on the pre-existing-mount probe instead of launching the \
                 FUSE host on demand: {msg}"
            );
            info!("Skipping on-demand AgentHarborFS FUSE test: mount unavailable ({msg})");
            return Ok(());
        }
    };

    assert_eq!(workspace.provider, SnapshotProviderKind::AgentHarborFs);
    // The branch is presented under the mount's `/branches/<id>/` subtree, not
    // the bare source path.
    let branches_root = harness.mount_point().join("branches");
    assert!(
        workspace.exec_path.starts_with(&branches_root),
        "exec_path {} should live under the on-demand mount's branches dir {}",
        workspace.exec_path.display(),
        branches_root.display()
    );
    assert_ne!(workspace.exec_path, source.path());
    assert!(
        workspace.exec_path.exists(),
        "branch exec_path {} should exist",
        workspace.exec_path.display()
    );
    // Lower-layer read-through: the seeded files are visible in the branch
    // overlay (copy-on-write, so reads fall through to the overlaid source).
    assert!(
        workspace.exec_path.join("README.md").is_file(),
        "overlaid lower-layer file README.md should be readable at {}",
        workspace.exec_path.display()
    );
    assert!(
        workspace.exec_path.join("src").join("main.rs").is_file(),
        "overlaid lower-layer file src/main.rs should be readable at {}",
        workspace.exec_path.display()
    );

    provider.cleanup(&workspace.cleanup_token)?;
    Ok(())
}

/// Without a daemon, the provider reports the daemon lifecycle, not the retired
/// "resides inside the mounted filesystem" dead-end. Deterministic; no FUSE.
#[serial_test::file_serial(agentharborfs)]
#[test]
fn agentharborfs_fuse_on_demand_reports_daemon_not_the_mount_probe() -> Result<()> {
    // Point the daemon-socket override at a path that cannot exist, so the
    // on-demand helper's "is the daemon running?" check fails deterministically.
    let missing = tempfile::Builder::new().prefix("agentharborfs-absent-daemon-").tempdir()?;
    let socket = missing.path().join("definitely-not-a-socket");
    let _socket_env = EnvGuard::set("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &socket);

    let source = tempfile::Builder::new().prefix("agentharborfs-on-demand-src-").tempdir()?;

    let provider = AgentHarborFsProvider::with_mode(AgentHarborFsMode::Fuse);
    let err = provider
        .prepare_writable_workspace(source.path(), WorkingCopyMode::CowOverlay)
        .expect_err("branch-create must fail when no daemon can serve the on-demand mount");
    let msg = err.to_string();

    assert!(
        !msg.contains("resides inside the mounted filesystem"),
        "error must not be the retired pre-existing-mount probe message: {msg}"
    );
    assert!(
        msg.contains("ah-fs-snapshots daemon is not running")
            || msg.contains("daemon is not running"),
        "error should name the daemon lifecycle as the remedy: {msg}"
    );
    Ok(())
}

/// Two *different* workspaces branched concurrently each get their own
/// on-demand host at their own per-workspace mount point, instead of the second
/// colliding on a single default mount with "FUSE host already mounted
/// elsewhere" (issue 2026-11-12-ah-claude-agentharborfs-on-linux-uses-one-\
/// global-mount-point-...). On the pre-fix code the second branch-create fails
/// `AlreadyMounted`; the per-workspace mount point plus the daemon's multi-mount
/// map let both coexist.
#[serial_test::file_serial(agentharborfs)]
#[test]
fn agentharborfs_fuse_on_demand_distinct_workspaces_do_not_collide() -> Result<()> {
    if !std::path::Path::new("/dev/fuse").exists() {
        info!("Skipping distinct-workspaces test: /dev/fuse is absent");
        return Ok(());
    }
    let harness = match agentharborfs::FuseHarness::new_isolated() {
        Ok(harness) => harness,
        Err(err) => {
            info!("Skipping distinct-workspaces test: harness unavailable ({err})");
            return Ok(());
        }
    };
    let _daemon = match harness.ensure_daemon_running() {
        Ok(guard) => guard,
        Err(err) => {
            info!("Skipping distinct-workspaces test: daemon/host unavailable ({err})");
            return Ok(());
        }
    };
    let _socket_env = EnvGuard::set("AH_FS_SNAPSHOTS_DAEMON_SOCKET", harness.socket_path());
    // Deliberately clear the mount-point override (empty = unset) so the
    // provider derives a per-workspace mount point — the behaviour under test.
    // An explicit override would pin one mount point for both workspaces.
    let _clear_mount_env =
        EnvGuard::set("AGENTHARBORFS_FUSE_MOUNT_POINT", std::path::Path::new(""));

    let ws1 = tempfile::Builder::new().prefix("agentharborfs-ws1-").tempdir()?;
    std::fs::write(ws1.path().join("README.md"), "workspace one")?;
    let ws2 = tempfile::Builder::new().prefix("agentharborfs-ws2-").tempdir()?;
    std::fs::write(ws2.path().join("README.md"), "workspace two")?;

    let provider = AgentHarborFsProvider::with_mode(AgentHarborFsMode::Fuse);

    let a = match provider.prepare_writable_workspace(ws1.path(), WorkingCopyMode::CowOverlay) {
        Ok(ws) => ws,
        Err(err) => {
            let msg = err.to_string();
            assert!(
                !msg.contains("already mounted elsewhere"),
                "first workspace should mount, not collide: {msg}"
            );
            info!("Skipping distinct-workspaces test: first mount unavailable ({msg})");
            return Ok(());
        }
    };

    // The second, DIFFERENT workspace must also mount — not collide.
    let b = match provider.prepare_writable_workspace(ws2.path(), WorkingCopyMode::CowOverlay) {
        Ok(ws) => ws,
        Err(err) => {
            let msg = err.to_string();
            assert!(
                !msg.contains("already mounted elsewhere"),
                "second distinct workspace collided on a single mount point (regression): {msg}"
            );
            info!("Skipping distinct-workspaces test: second mount unavailable ({msg})");
            provider.cleanup(&a.cleanup_token).ok();
            return Ok(());
        }
    };

    assert_eq!(a.provider, SnapshotProviderKind::AgentHarborFs);
    assert_eq!(b.provider, SnapshotProviderKind::AgentHarborFs);

    // Distinct mount roots: the branch exec_path is `<mount>/branches/<id>`.
    let root_a = a.exec_path.parent().and_then(|p| p.parent());
    let root_b = b.exec_path.parent().and_then(|p| p.parent());
    assert!(
        root_a.is_some() && root_b.is_some(),
        "exec paths under a branches dir"
    );
    assert_ne!(
        root_a, root_b,
        "the two workspaces must mount at different points, got {root_a:?} and {root_b:?}"
    );

    // Each overlay reads through its own workspace's lower layer.
    assert_eq!(
        std::fs::read_to_string(a.exec_path.join("README.md"))?.trim(),
        "workspace one"
    );
    assert_eq!(
        std::fs::read_to_string(b.exec_path.join("README.md"))?.trim(),
        "workspace two"
    );

    provider.cleanup(&a.cleanup_token)?;
    provider.cleanup(&b.cleanup_token)?;
    Ok(())
}
