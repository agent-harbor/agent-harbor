// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `HostFsStartingPointProvider` with a stub backend.
//!
//! These tests verify the metadata-level CRUD operations of the
//! `StartingPointProvider` trait when backed by a `StubFsSnapshotProvider`.
//! They exercise the Layer 2 -> Layer 1 bridge for operations that do NOT
//! require real VCS operations (empty-state queries, `capture_dirty`,
//! `storage_stats`, `delete`).
//!
//! For tests that exercise real git-backed `create_clean_clone` and
//! `create_clean_build`, see the `host_fs_git` integration test which
//! uses `GitProvider` with real temp git repos.

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::StartingPointKind;
use ah_fs_snapshots_traits::PreparedWorkspace;
use ah_starting_point::{
    HostFsStartingPointProvider, StartingPointProvider, StubFsSnapshotProvider,
};
use std::path::PathBuf;

const TEST_REPO: &str = "https://github.com/example/test-repo";

// ---------------------------------------------------------------------------
// Construction & empty state
// ---------------------------------------------------------------------------

/// Construct a `HostFsStartingPointProvider` with a `StubFsSnapshotProvider`
/// and verify that listing on an empty provider returns an empty vec.
#[tokio::test]
async fn test_host_fs_provider_constructs() {
    let stub = StubFsSnapshotProvider::new();
    let provider = HostFsStartingPointProvider::new(Box::new(stub));

    // An empty provider should return no starting points for any repo.
    let list = provider.list(TEST_REPO).await.expect("list on empty provider should succeed");
    assert!(
        list.is_empty(),
        "empty provider should have no starting points"
    );

    // storage_stats should reflect the empty state.
    let stats = provider
        .storage_stats()
        .await
        .expect("storage_stats on empty provider should succeed");
    assert_eq!(stats.starting_point_count, 0);
    assert_eq!(stats.total_size_bytes, 0);
    assert!(stats.oldest_age.is_none());
    assert!(stats.per_repo.is_empty());

    // find() should return None.
    let found = provider
        .find(TEST_REPO, "abc123def456", None)
        .await
        .expect("find on empty provider should succeed");
    assert!(found.is_none());

    // get() with a non-existent ID should error.
    let result = provider
        .get(&ah_domain_types::starting_point::StartingPointId::new(
            "non-existent",
        ))
        .await;
    assert!(result.is_err(), "get for non-existent ID should fail");
}

// ---------------------------------------------------------------------------
// Dirty capture and metadata operations
// ---------------------------------------------------------------------------

/// Capture a dirty starting point via `capture_dirty` (which uses
/// `snapshot_now` and works with the stub) and verify metadata CRUD
/// operations work correctly.
#[tokio::test]
async fn test_host_fs_provider_capture_dirty_crud() {
    let stub = StubFsSnapshotProvider::new();
    let provider = HostFsStartingPointProvider::new(Box::new(stub));

    // Capture a dirty workspace.
    let workspace = PreparedWorkspace {
        exec_path: PathBuf::from("/tmp/test-dirty-workspace"),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::Git,
        cleanup_token: "test-cleanup".to_string(),
    };
    let dirty_sp = provider.capture_dirty(&workspace).await.expect("capture_dirty should succeed");
    assert_eq!(dirty_sp.kind, StartingPointKind::Dirty);

    // Should be retrievable by ID.
    let fetched = provider
        .get(&dirty_sp.id)
        .await
        .expect("get should find the dirty starting point");
    assert_eq!(fetched.id, dirty_sp.id);

    // Should appear in list.
    let repo_url = workspace.exec_path.display().to_string();
    let listed = provider.list(&repo_url).await.expect("list should succeed");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, dirty_sp.id);

    // Verify storage backend is FsSnapshot with the stub's provider kind.
    match &dirty_sp.storage {
        ah_domain_types::starting_point::StorageBackend::FsSnapshot {
            snapshot_id,
            provider_kind,
            ..
        } => {
            assert!(!snapshot_id.is_empty(), "snapshot_id should be non-empty");
            assert_eq!(
                *provider_kind,
                SnapshotProviderKind::Git,
                "provider_kind should match the stub's kind"
            );
        }
    }
}

/// Create multiple dirty starting points and verify `find()` with kind
/// filtering and newest-first ordering.
#[tokio::test]
async fn test_host_fs_provider_dirty_find_and_order() {
    let stub = StubFsSnapshotProvider::new();
    let provider = HostFsStartingPointProvider::new(Box::new(stub));

    let workspace = PreparedWorkspace {
        exec_path: PathBuf::from("/tmp/test-dirty-workspace"),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::Git,
        cleanup_token: "test-cleanup".to_string(),
    };

    let repo_url = workspace.exec_path.display().to_string();

    // Capture two dirty starting points.
    let sp1 = provider
        .capture_dirty(&workspace)
        .await
        .expect("capture_dirty 1 should succeed");
    let sp2 = provider
        .capture_dirty(&workspace)
        .await
        .expect("capture_dirty 2 should succeed");

    // IDs should be distinct.
    assert_ne!(sp1.id, sp2.id);

    // list() should show 2 entries, newest first.
    let listed = provider.list(&repo_url).await.expect("list should succeed");
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id, sp2.id, "newest should be first");
    assert_eq!(listed[1].id, sp1.id, "oldest should be second");

    // find() with Dirty kind should return the newest.
    let found = provider
        .find(&repo_url, "dirty-capture", Some(StartingPointKind::Dirty))
        .await
        .expect("find should succeed");
    assert!(found.is_some());
    assert_eq!(found.unwrap().id, sp2.id);

    // find() with CleanClone kind should return None (no clean clones exist).
    let not_found = provider
        .find(
            &repo_url,
            "dirty-capture",
            Some(StartingPointKind::CleanClone),
        )
        .await
        .expect("find should succeed");
    assert!(not_found.is_none());
}

/// Delete a starting point and verify it is removed from all queries.
#[tokio::test]
async fn test_host_fs_provider_delete() {
    let stub = StubFsSnapshotProvider::new();
    let provider = HostFsStartingPointProvider::new(Box::new(stub));

    let workspace = PreparedWorkspace {
        exec_path: PathBuf::from("/tmp/test-dirty-workspace"),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::Git,
        cleanup_token: "test-cleanup".to_string(),
    };

    let sp = provider.capture_dirty(&workspace).await.expect("capture_dirty should succeed");

    // Verify it exists.
    assert!(provider.get(&sp.id).await.is_ok());

    // Delete it.
    provider.delete(&sp.id).await.expect("delete should succeed");

    // Verify it is gone from all queries.
    let repo_url = workspace.exec_path.display().to_string();
    let listed = provider.list(&repo_url).await.expect("list should succeed");
    assert!(listed.is_empty());

    assert!(provider.get(&sp.id).await.is_err());

    // Deleting again should fail.
    assert!(provider.delete(&sp.id).await.is_err());
}

/// Verify `storage_stats` reflect the actual state after creating
/// multiple starting points via `capture_dirty`.
#[tokio::test]
async fn test_host_fs_provider_storage_stats() {
    let stub = StubFsSnapshotProvider::new();
    let provider = HostFsStartingPointProvider::new(Box::new(stub));

    // Create two dirty starting points for the same "repo".
    let workspace1 = PreparedWorkspace {
        exec_path: PathBuf::from("/tmp/test-repo-1"),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::Git,
        cleanup_token: "test-cleanup-1".to_string(),
    };
    provider.capture_dirty(&workspace1).await.expect("capture should succeed");
    provider.capture_dirty(&workspace1).await.expect("capture should succeed");

    // Create one for a different "repo".
    let workspace2 = PreparedWorkspace {
        exec_path: PathBuf::from("/tmp/test-repo-2"),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::Git,
        cleanup_token: "test-cleanup-2".to_string(),
    };
    provider.capture_dirty(&workspace2).await.expect("capture should succeed");

    let stats = provider.storage_stats().await.expect("storage_stats should succeed");
    assert_eq!(stats.starting_point_count, 3);
    assert_eq!(stats.per_repo.len(), 2);
    assert!(stats.oldest_age.is_some());
}

/// Verify that `prepare_workspace` from a `capture_dirty` starting point
/// delegates to the stub's `branch_from_snapshot()`.
#[tokio::test]
async fn test_host_fs_provider_prepare_workspace_from_dirty() {
    let stub = StubFsSnapshotProvider::new();
    let provider = HostFsStartingPointProvider::new(Box::new(stub));

    let workspace = PreparedWorkspace {
        exec_path: PathBuf::from("/tmp/test-dirty-workspace"),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::Git,
        cleanup_token: "test-cleanup".to_string(),
    };
    let sp = provider.capture_dirty(&workspace).await.expect("capture_dirty should succeed");

    let prepared = provider
        .prepare_workspace(&sp, WorkingCopyMode::Worktree)
        .await
        .expect("prepare_workspace should succeed");

    // Verify the workspace has the requested working copy mode.
    assert_eq!(prepared.working_copy, WorkingCopyMode::Worktree);

    // Verify the provider kind matches the stub.
    assert_eq!(prepared.provider, SnapshotProviderKind::Git);

    // Verify the exec_path is non-empty.
    assert!(
        !prepared.exec_path.as_os_str().is_empty(),
        "exec_path should be non-empty"
    );

    // Verify the cleanup token is set.
    assert!(
        !prepared.cleanup_token.is_empty(),
        "cleanup_token should be non-empty"
    );
}

/// Verify that the provider correctly uses a custom provider kind
/// from the stub (e.g. Btrfs).
#[tokio::test]
async fn test_host_fs_provider_with_custom_provider_kind() {
    let stub = StubFsSnapshotProvider::with_kind(SnapshotProviderKind::Btrfs);
    let provider = HostFsStartingPointProvider::new(Box::new(stub));

    let workspace = PreparedWorkspace {
        exec_path: PathBuf::from("/tmp/test-btrfs-workspace"),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::Btrfs,
        cleanup_token: "test-cleanup".to_string(),
    };
    let sp = provider.capture_dirty(&workspace).await.expect("capture_dirty should succeed");

    // The storage backend should reflect the stub's provider kind.
    match &sp.storage {
        ah_domain_types::starting_point::StorageBackend::FsSnapshot { provider_kind, .. } => {
            assert_eq!(
                *provider_kind,
                SnapshotProviderKind::Btrfs,
                "provider_kind should match the custom stub kind"
            );
        }
    }
}
