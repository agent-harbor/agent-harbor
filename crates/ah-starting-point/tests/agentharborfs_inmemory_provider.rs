// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the in-memory AgentHarborFS FsCore provider.
//!
//! These tests exercise the full Layer 2 -> Layer 1 path using real AgentHarborFS
//! in-memory mode. No mocks, no disk I/O -- the `InMemoryAgentHarborFsProvider`
//! wraps a `FsCore` with `BackstoreMode::InMemory` and provides genuine
//! copy-on-write snapshot semantics.
//!
//! # Scope
//!
//! After M5, `create_clean_clone()` and `create_clean_build()` require a
//! real git repository (they invoke `git checkout` and `git clean`). The
//! in-memory AgentHarborFS provider's `prepare_writable_workspace` returns
//! synthetic paths that do not correspond to real git repos, so those
//! operations cannot be tested here.
//!
//! These tests focus on:
//! 1. Empty-state queries return sensible results.
//! 2. The `capture_dirty` -> `prepare_workspace` round-trip, which creates
//!    real FsCore snapshots via `snapshot_now()` and can be branched from.
//! 3. Metadata operations (find, list, get, delete, storage_stats).
//!
//! For `create_clean_clone` and `create_clean_build` testing, see the
//! `host_fs_git` integration test which uses `GitProvider` with real
//! temp git repos.

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::{StartingPointKind, StorageBackend};
use ah_fs_snapshots_traits::{FsSnapshotProvider, PreparedWorkspace};
use ah_starting_point::{
    HostFsStartingPointProvider, InMemoryAgentHarborFsProvider, StartingPointProvider,
};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static LOG_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-starting-point-agentharborfs-inmemory");
        std::fs::create_dir_all(&directory).expect("create AgentHarborFS test log directory");
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let sequence = LOG_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(
            "{name}-{}-{nanos}-{sequence}.log",
            std::process::id()
        ));
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create unique AgentHarborFS test log");
        let mut log = Self { path, file };
        log.record(format!("test={name}"));
        log
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write AgentHarborFS test log");
        self.file.flush().expect("flush AgentHarborFS test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// A freshly created in-memory provider should have no starting points.
#[tokio::test]
async fn test_in_memory_provider_list_empty() {
    let provider = HostFsStartingPointProvider::in_memory();
    let list = provider
        .list("https://example.com/repo")
        .await
        .expect("list on fresh provider should succeed");
    assert!(
        list.is_empty(),
        "fresh provider should have no starting points"
    );
}

/// Capture dirty starting points and verify they can be found by
/// repo+commit, repo+commit+kind, and that wrong-kind queries return None.
#[tokio::test]
async fn test_in_memory_provider_dirty_create_and_find() {
    let provider = HostFsStartingPointProvider::in_memory();

    // Construct a synthetic workspace for capture_dirty.
    let workspace = PreparedWorkspace {
        exec_path: PathBuf::from("/tmp/ah-test-dirty-workspace"),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::AgentHarborFs,
        cleanup_token: "test-cleanup".to_string(),
    };

    let repo_url = workspace.exec_path.display().to_string();

    // Capture a dirty starting point. capture_dirty uses the exec_path as
    // repo_url and "dirty-capture" as the commit.
    let sp = provider.capture_dirty(&workspace).await.expect("capture_dirty should succeed");
    assert_eq!(sp.repo_url, repo_url);
    assert_eq!(sp.base_commit, "dirty-capture");
    assert_eq!(sp.kind, StartingPointKind::Dirty);

    // Find it by repo+commit (no kind filter).
    let found = provider
        .find(&repo_url, "dirty-capture", None)
        .await
        .expect("find should succeed");
    assert!(
        found.is_some(),
        "should find the starting point we just created"
    );
    let found = found.unwrap();
    assert_eq!(found.id, sp.id);

    // Find by repo+commit+kind (Dirty).
    let found_with_kind = provider
        .find(&repo_url, "dirty-capture", Some(StartingPointKind::Dirty))
        .await
        .expect("find with kind should succeed");
    assert!(found_with_kind.is_some());

    // Should NOT find with wrong kind (CleanClone).
    let not_found = provider
        .find(
            &repo_url,
            "dirty-capture",
            Some(StartingPointKind::CleanClone),
        )
        .await
        .expect("find with wrong kind should succeed (returning None)");
    assert!(not_found.is_none(), "should not find with wrong kind");

    // List should show 1 entry.
    let list = provider.list(&repo_url).await.expect("list should succeed");
    assert_eq!(list.len(), 1);
}

/// Dirty capture round-trip using the real AgentHarborFS snapshot engine.
///
/// This test exercises the `capture_dirty` -> `prepare_workspace` path which
/// creates real FsCore snapshots via `snapshot_now()` and branches from them
/// via `branch_from_snapshot()`.
///
/// Flow:
/// 1. Construct a synthetic `PreparedWorkspace`.
/// 2. Call `capture_dirty` which invokes `snapshot_now()` on the FsCore --
///    creating a real snapshot.
/// 3. Call `prepare_workspace` from the dirty starting point -- this parses
///    the real snapshot ID and calls `branch_from_snapshot` on FsCore.
/// 4. Verify storage stats and deletion.
#[tokio::test]
async fn test_in_memory_provider_snapshot_round_trip() {
    let mut log = TestLog::new("in-memory-provider-snapshot-round-trip");
    let provider = HostFsStartingPointProvider::in_memory();

    let workspace = PreparedWorkspace {
        exec_path: PathBuf::from("/tmp/ah-test-dirty-workspace"),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::AgentHarborFs,
        cleanup_token: "test-cleanup".to_string(),
    };

    let repo_url = workspace.exec_path.display().to_string();

    // Capture dirty state -- this creates a REAL FsCore snapshot via snapshot_now().
    let dirty_sp = provider.capture_dirty(&workspace).await.expect("capture_dirty should succeed");
    assert_eq!(dirty_sp.kind, StartingPointKind::Dirty);
    let StorageBackend::FsSnapshot { snapshot_id, .. } = &dirty_sp.storage;
    log.record(format!("snapshot_id={snapshot_id}"));
    assert_eq!(
        snapshot_id.len(),
        agentharborfs_core::SnapshotId::ENCODED_HEX_LEN,
        "starting-point storage must carry a canonical SnapshotId"
    );
    assert_eq!(
        snapshot_id.parse::<agentharborfs_core::SnapshotId>().map(|id| id.to_string()),
        Ok(snapshot_id.clone()),
        "stored SnapshotId must round-trip canonically"
    );

    // Prepare a workspace from the dirty starting point. This exercises
    // the real branch_from_snapshot path because capture_dirty stored a
    // real FsCore SnapshotId (32-char hex) in the StorageBackend.
    let workspace2 = provider
        .prepare_workspace(&dirty_sp, WorkingCopyMode::Worktree)
        .await
        .expect("prepare_workspace from dirty should succeed");
    assert!(
        !workspace2.cleanup_token.is_empty(),
        "dirty workspace should have a cleanup token"
    );
    log.record(format!(
        "workspace_cleanup_token={}",
        workspace2.cleanup_token
    ));
    assert_eq!(
        workspace2.cleanup_token.len(),
        agentharborfs_core::BranchId::ENCODED_HEX_LEN,
        "workspace cleanup must carry a canonical BranchId"
    );
    assert_eq!(
        workspace2
            .cleanup_token
            .parse::<agentharborfs_core::BranchId>()
            .map(|id| id.to_string()),
        Ok(workspace2.cleanup_token.clone()),
        "workspace BranchId must round-trip canonically"
    );

    // Storage stats should reflect our entries.
    let stats = provider.storage_stats().await.expect("storage_stats should succeed");
    assert_eq!(
        stats.starting_point_count, 1,
        "should have 1 starting point (dirty)"
    );

    // A derived branch keeps its source snapshot busy. Reclaim the branch via
    // its BranchId token before deleting the retained snapshot via SnapshotId.
    provider
        .cleanup_workspace(&workspace2)
        .await
        .expect("cleanup prepared workspace should succeed");
    log.record("workspace_cleanup=success");

    // Delete the dirty starting point and its backing snapshot.
    provider.delete(&dirty_sp.id).await.expect("delete should succeed");
    log.record("snapshot_delete=success");
    let list = provider.list(&repo_url).await.expect("list should succeed after delete");
    assert_eq!(list.len(), 0, "repo should have no entries after delete");
}

/// Snapshot deletion must consume the 32-character SnapshotId contract, while
/// workspace cleanup must continue to reject it as a BranchId token.
#[test]
fn test_in_memory_agentharborfs_snapshot_delete_does_not_use_branch_cleanup() {
    let mut log = TestLog::new("in-memory-agentharborfs-snapshot-delete-not-branch-cleanup");
    let provider = InMemoryAgentHarborFsProvider::new();
    let default_branch_token = agentharborfs_core::BranchId::DEFAULT.to_string();
    let default_cleanup_error = provider
        .cleanup(&default_branch_token)
        .expect_err("the default branch must not be accepted as workspace cleanup authority");
    log.record(format!(
        "default_branch_cleanup_rejection={default_cleanup_error}"
    ));
    assert!(
        default_cleanup_error
            .to_string()
            .contains("default AgentHarborFS branch is not valid workspace cleanup authority"),
        "cleanup must reject a canonical but unsafe default branch token"
    );
    assert!(
        provider.core().branch_exists(agentharborfs_core::BranchId::DEFAULT),
        "rejected cleanup must preserve the default branch"
    );
    let workspace = PreparedWorkspace {
        exec_path: PathBuf::from("/tmp/ah-test-snapshot-delete"),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::AgentHarborFs,
        cleanup_token: "unused-workspace-token".to_string(),
    };
    let snapshot = provider
        .snapshot_now(&workspace, Some("delete-contract"))
        .expect("create AgentHarborFS snapshot");
    log.record(format!("snapshot={snapshot:?}"));

    assert_eq!(
        snapshot.id.len(),
        agentharborfs_core::SnapshotId::ENCODED_HEX_LEN
    );
    let cleanup_error = provider
        .cleanup(&snapshot.id)
        .expect_err("a SnapshotId must not be accepted as BranchId cleanup authority");
    log.record(format!("branch_cleanup_rejection={cleanup_error}"));
    assert!(
        cleanup_error.to_string().contains("expected 16 lowercase hex characters"),
        "snapshot/branch width confusion must be rejected explicitly"
    );
    assert_eq!(
        provider.core().snapshot_list().len(),
        1,
        "rejected branch cleanup must not delete the snapshot"
    );

    provider
        .delete_retained_snapshot(&snapshot)
        .expect("delete snapshot through retained-snapshot contract");
    log.record("snapshot_delete=success");
    assert!(
        provider.core().snapshot_list().is_empty(),
        "snapshot deletion must reclaim the exact snapshot"
    );
}
