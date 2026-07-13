// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Bring in the external `agentfs` crate under an unambiguous name.
// The `ah-fs-snapshots` crate has an internal private module also named `agentfs`,
// which can cause name resolution issues in integration tests.
#[cfg(target_os = "macos")]
extern crate agentfs as agentfs_crate;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use ah_fs_snapshots::AgentFsMode;
use ah_fs_snapshots::AgentFsProvider;
use ah_fs_snapshots_traits::{FsSnapshotProvider, SnapshotProviderKind, WorkingCopyMode};
use anyhow::Result;
#[cfg(target_os = "macos")]
use tempfile::TempDir;

// FuseHarness is now available on both Linux and macOS
#[cfg(any(target_os = "linux", target_os = "macos"))]
use fs_snapshots_test_harness::agentfs;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tracing::info;

/// Tests the full AgentFS snapshot/branch/cleanup lifecycle on macOS.
#[cfg(target_os = "macos")]
#[serial_test::file_serial(agentfs)]
#[test]
fn agentfs_prepare_snapshot_and_cleanup_cycle() -> Result<()> {
    let temp_repo = TempDir::new()?;
    std::fs::write(
        temp_repo.path().join("README.md"),
        "AgentFS provider smoke test",
    )?;
    std::fs::write(temp_repo.path().join("config.toml"), "key = \"value\"")?;

    let provider = AgentFsProvider::with_mode(AgentFsMode::Interpose);

    let workspace =
        match provider.prepare_writable_workspace(temp_repo.path(), WorkingCopyMode::Isolated) {
            Ok(ws) => ws,
            Err(err) => {
                // Skip test if daemon is not available (graceful degradation on macOS)
                tracing::info!("Skipping AgentFS provider test: {}", err);
                return Ok(());
            }
        };
    assert_eq!(workspace.provider, SnapshotProviderKind::AgentFs);
    // Interpose mode returns the HostFs backstore upper-layer root as `exec_path`
    // (see AgentFsProvider::prepare_agentfs_workspace and the "stabilize interpose
    // workspace isolation" change). This must be a DISTINCT path from the source
    // repo: writes land in the overlay/backstore and never leak to the source tree.
    // AgentFS.md §"Interpose Mode Critical Requirements" — "the backstore path is
    // never visible to applications" and all writes go to the overlay, not the
    // host source. Mirrors the Linux FUSE sibling test below.
    assert_ne!(
        workspace.exec_path,
        temp_repo.path(),
        "interpose workspace should use a distinct backstore path, not the source repo root \
         (equal paths would mean writes passthrough to the source tree — CoW isolation broken)"
    );
    assert!(
        workspace.exec_path.exists(),
        "AgentFS workspace path should exist"
    );

    let snapshot = provider.snapshot_now(&workspace, Some("initial-checkpoint"))?;
    assert_eq!(snapshot.provider, SnapshotProviderKind::AgentFs);
    assert_eq!(snapshot.label.as_deref(), Some("initial-checkpoint"));

    let branch_workspace = provider.branch_from_snapshot(&snapshot, WorkingCopyMode::Isolated)?;
    assert_eq!(branch_workspace.provider, SnapshotProviderKind::AgentFs);
    // Same interpose contract as the workspace above: the branch's exec_path is a
    // distinct backstore path, isolated from the source repo tree.
    assert_ne!(
        branch_workspace.exec_path,
        temp_repo.path(),
        "interpose branch workspace should use a distinct backstore path, not the source repo root"
    );
    assert!(
        branch_workspace.exec_path.exists(),
        "AgentFS branch workspace path should exist"
    );

    let snapshots = provider.list_snapshots(temp_repo.path())?;
    assert!(!snapshots.is_empty());

    provider.cleanup(&workspace.cleanup_token)?;
    provider.cleanup(&branch_workspace.cleanup_token)?;

    Ok(())
}

/// Test AgentFS provider with explicit FUSE mode on Linux.
/// This test uses FuseHarness to prepare a workspace within the FUSE mount point
/// and verifies the full snapshot/branch/cleanup lifecycle.
#[cfg(target_os = "linux")]
#[serial_test::file_serial(agentfs)]
#[test]
fn agentfs_prepare_snapshot_and_cleanup_cycle_fuse() -> Result<()> {
    let harness = match agentfs::FuseHarness::new() {
        Ok(harness) => harness,
        Err(err) => {
            info!("Skipping AgentFS FUSE provider test: {err}");
            return Ok(());
        }
    };

    if !harness.socket_path().exists() {
        info!(
            "Skipping AgentFS FUSE provider test: daemon socket missing at {}",
            harness.socket_path().display()
        );
        return Ok(());
    }

    if let Err(err) = harness.ensure_mounted(&agentfs::BackstoreSpec::InMemory) {
        info!("Skipping AgentFS FUSE provider test: failed to mount AgentFS FUSE ({err})");
        return Ok(());
    }

    let repo = match harness.prepare_repo("agentfs-provider-smoke-fuse") {
        Ok(repo) => repo,
        Err(err) => {
            info!(
                "Skipping AgentFS FUSE provider test: failed to prepare repo ({}). Ensure FUSE mount is writable.",
                err
            );
            return Ok(());
        }
    };
    std::fs::write(
        repo.path().join("README.md"),
        "AgentFS FUSE provider smoke test",
    )?;
    std::fs::write(repo.path().join("config.toml"), "key = \"value\"")?;

    // Use explicit FUSE mode
    let provider = AgentFsProvider::with_mode(AgentFsMode::Fuse);

    let workspace = provider.prepare_writable_workspace(repo.path(), WorkingCopyMode::Isolated)?;
    assert_eq!(workspace.provider, SnapshotProviderKind::AgentFs);
    // In FUSE mode, the workspace lives in a branch subtree (/branches/<id>/...)
    // rather than at the repo root path. Verify the path exists and is a branch path.
    assert!(
        workspace.exec_path.exists(),
        "workspace exec_path should exist"
    );
    assert_ne!(
        workspace.exec_path,
        repo.path(),
        "FUSE workspace should be a branch path, not the repo root"
    );

    let snapshot = provider.snapshot_now(&workspace, Some("initial-checkpoint"))?;
    assert_eq!(snapshot.provider, SnapshotProviderKind::AgentFs);
    assert_eq!(snapshot.label.as_deref(), Some("initial-checkpoint"));

    let branch_workspace = provider.branch_from_snapshot(&snapshot, WorkingCopyMode::Isolated)?;
    assert_eq!(branch_workspace.provider, SnapshotProviderKind::AgentFs);
    // Branch workspace should also be a branch path, different from the original workspace.
    assert!(
        branch_workspace.exec_path.exists(),
        "branch workspace exec_path should exist"
    );
    assert_ne!(
        branch_workspace.exec_path, workspace.exec_path,
        "branch workspace should be a different branch from the original workspace"
    );

    let snapshots = provider.list_snapshots(repo.path())?;
    assert!(!snapshots.is_empty());

    provider.cleanup(&workspace.cleanup_token)?;
    provider.cleanup(&branch_workspace.cleanup_token)?;

    Ok(())
}

/// Test AgentFS provider with explicit FUSE mode on macOS.
/// This test uses FuseHarness to prepare a workspace within the macFUSE mount point
/// (default: /tmp/agentfs-fuse) and verifies the full snapshot/branch/cleanup lifecycle.
/// Requires macFUSE to be installed and the ah-fs-snapshots-daemon to be running with FUSE enabled.
#[cfg(target_os = "macos")]
#[serial_test::file_serial(agentfs_fuse)]
#[test]
fn agentfs_prepare_snapshot_and_cleanup_cycle_fuse() -> Result<()> {
    let harness = match agentfs::FuseHarness::new() {
        Ok(harness) => harness,
        Err(err) => {
            info!("Skipping AgentFS FUSE provider test on macOS: {err}");
            return Ok(());
        }
    };

    if !harness.socket_path().exists() {
        info!(
            "Skipping AgentFS FUSE provider test on macOS: daemon socket missing at {}. \
             Start daemon with: just start-ah-fs-snapshots-daemon",
            harness.socket_path().display()
        );
        return Ok(());
    }

    // Check if FUSE mount is available by trying to prepare a repo
    let repo = match harness.prepare_repo("agentfs-provider-smoke-fuse-macos") {
        Ok(repo) => repo,
        Err(err) => {
            info!(
                "Skipping AgentFS FUSE provider test on macOS: failed to prepare repo ({}). \
                 Ensure macFUSE is installed and FUSE mount is active at {}.",
                err,
                harness.mount_point().display()
            );
            return Ok(());
        }
    };
    std::fs::write(
        repo.path().join("README.md"),
        "AgentFS FUSE provider smoke test (macOS)",
    )?;
    std::fs::write(repo.path().join("config.toml"), "key = \"value\"")?;

    // Use explicit FUSE mode on macOS
    let provider = AgentFsProvider::with_mode(AgentFsMode::Fuse);

    let workspace = match provider
        .prepare_writable_workspace(repo.path(), WorkingCopyMode::Isolated)
    {
        Ok(ws) => ws,
        Err(err) => {
            info!(
                "Skipping AgentFS FUSE provider test on macOS: prepare_writable_workspace failed: {}. \
                 This may indicate macFUSE is not properly configured.",
                err
            );
            return Ok(());
        }
    };
    assert_eq!(workspace.provider, SnapshotProviderKind::AgentFs);
    assert_eq!(workspace.exec_path, repo.path());
    assert!(
        workspace.exec_path.exists(),
        "AgentFS FUSE workspace path should exist"
    );

    let snapshot = provider.snapshot_now(&workspace, Some("initial-checkpoint"))?;
    assert_eq!(snapshot.provider, SnapshotProviderKind::AgentFs);
    assert_eq!(snapshot.label.as_deref(), Some("initial-checkpoint"));

    let branch_workspace = provider.branch_from_snapshot(&snapshot, WorkingCopyMode::Isolated)?;
    assert_eq!(branch_workspace.provider, SnapshotProviderKind::AgentFs);
    assert_eq!(branch_workspace.exec_path, repo.path());
    assert!(
        branch_workspace.exec_path.exists(),
        "AgentFS FUSE branch workspace path should exist"
    );

    let snapshots = provider.list_snapshots(repo.path())?;
    assert!(!snapshots.is_empty());

    provider.cleanup(&workspace.cleanup_token)?;
    provider.cleanup(&branch_workspace.cleanup_token)?;

    Ok(())
}

/// Test AgentFS provider with explicit FSKit mode on macOS.
///
/// This test verifies that the FSKit mode can be selected and creates a workspace.
/// Requires the AgentFS FSKit extension to be activated (macOS 15.4+).
///
/// Only tests workspace preparation and cleanup - snapshot/branch operations
/// are not yet supported in FSKit mode and will be added in a future milestone.
#[cfg(target_os = "macos")]
#[serial_test::file_serial(agentfs_fskit)]
#[test]
fn agentfs_prepare_snapshot_and_cleanup_cycle_fskit() -> Result<()> {
    // FSKit extension availability check - skip gracefully if not active.
    if !agentfs_crate::modes::is_fskit_extension_active() {
        tracing::info!("Skipping FSKit provider test: FSKit extension not activated");
        return Ok(());
    }

    let temp_repo = TempDir::new()?;
    std::fs::write(
        temp_repo.path().join("README.md"),
        "AgentFS FSKit provider smoke test",
    )?;

    let provider = AgentFsProvider::with_mode(AgentFsMode::FSKit);

    let workspace =
        match provider.prepare_writable_workspace(temp_repo.path(), WorkingCopyMode::Isolated) {
            Ok(ws) => ws,
            Err(err) => {
                // Skip if FSKit setup fails (e.g., extension not properly configured,
                // macOS version too old, or developer mode not enabled).
                tracing::info!("Skipping FSKit provider test: {}", err);
                return Ok(());
            }
        };

    assert_eq!(workspace.provider, SnapshotProviderKind::AgentFs);
    assert!(
        workspace.exec_path.exists(),
        "FSKit workspace path should exist: {}",
        workspace.exec_path.display()
    );

    // Cleanup should succeed and tear down the FSKit mount.
    provider.cleanup(&workspace.cleanup_token)?;

    Ok(())
}

/// Tests the full AgentFS lifecycle on Windows using an explicit WinFSP control path.
#[cfg(target_os = "windows")]
#[test]
fn agentfs_prepare_snapshot_and_cleanup_cycle_winfsp() -> Result<()> {
    use std::path::PathBuf;

    let cwd = std::env::current_dir()?;
    let control_path = std::env::var("AGENTFS_CONTROL_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| cwd.join(".agentfs").join("control"));

    if !control_path.exists() {
        tracing::info!(
            "Skipping AgentFS WinFSP provider test: control file missing at {}",
            control_path.display()
        );
        return Ok(());
    }

    let temp_repo = tempfile::TempDir::new()?;
    std::fs::write(
        temp_repo.path().join("README.md"),
        "AgentFS WinFSP provider smoke test",
    )?;
    std::fs::write(temp_repo.path().join("config.toml"), "key = \"value\"")?;

    let provider = AgentFsProvider::new();
    let workspace = provider.prepare_writable_workspace_with_socket(
        temp_repo.path(),
        WorkingCopyMode::CowOverlay,
        &control_path,
    )?;
    assert_eq!(workspace.provider, SnapshotProviderKind::AgentFs);
    assert!(workspace.exec_path.exists());
    assert!(
        workspace.exec_path.starts_with(
            control_path
                .parent()
                .and_then(|p| p.parent())
                .unwrap_or_else(|| std::path::Path::new("")),
        ),
        "expected workspace to resolve inside WinFSP mount, got {}",
        workspace.exec_path.display()
    );

    // CoW-isolation canary — required because the earlier provider matrix
    // tests on Windows asserted only that the mount lifecycle worked
    // (mount → snapshot → branch → cleanup), never that writes through
    // `workspace.exec_path` stayed inside the overlay. The WinFSP host's
    // `CowOverlay` was passthrough in practice; writes landed at the host
    // source path. Write a unique sentinel through the WinFSP workspace
    // and require it does NOT appear at the same relative path inside the
    // host source repo at `temp_repo.path()`.
    let canary_rel = format!(
        "winfsp_isolation_canary_{}.txt",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let canary_in_workspace = workspace.exec_path.join(&canary_rel);
    std::fs::write(&canary_in_workspace, "wrote-from-inside-WinFSP-overlay")?;
    assert!(
        canary_in_workspace.exists(),
        "isolation canary missing from inside WinFSP workspace at {}",
        canary_in_workspace.display()
    );
    let canary_at_host = temp_repo.path().join(&canary_rel);
    assert!(
        !canary_at_host.exists(),
        "WinFSP AgentFS overlay leaked write to host source repo: \
         canary written through {} appeared at host path {}. \
         The advertised `CowOverlay` mode is currently passthrough.",
        canary_in_workspace.display(),
        canary_at_host.display()
    );

    let snapshot = provider.snapshot_now(&workspace, Some("initial-checkpoint"))?;
    assert_eq!(snapshot.provider, SnapshotProviderKind::AgentFs);
    assert_eq!(snapshot.label.as_deref(), Some("initial-checkpoint"));

    let branch_workspace = provider.branch_from_snapshot(&snapshot, WorkingCopyMode::CowOverlay)?;
    assert_eq!(branch_workspace.provider, SnapshotProviderKind::AgentFs);
    assert!(branch_workspace.exec_path.exists());

    let snapshots = provider.list_snapshots(temp_repo.path())?;
    assert!(!snapshots.is_empty());

    provider.cleanup(&branch_workspace.cleanup_token)?;
    provider.cleanup(&workspace.cleanup_token)?;

    Ok(())
}

/// Verifies that AgentFS provider rejects invalid repository paths.
#[serial_test::file_serial(agentfs)]
#[test]
fn agentfs_invalid_repo_path_rejected() -> Result<()> {
    let provider = AgentFsProvider::new();
    let invalid_repo = std::path::Path::new("/nonexistent/provider-matrix-invalid-repo");
    let result = provider.prepare_writable_workspace(invalid_repo, WorkingCopyMode::Isolated);
    assert!(
        result.is_err(),
        "AgentFS provider should reject invalid repository paths"
    );

    Ok(())
}
