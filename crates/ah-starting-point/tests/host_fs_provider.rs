// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `HostFsStartingPointProvider`.
//!
//! These tests verify that the host-filesystem-backed provider correctly
//! manages starting point metadata through the `StartingPointProvider` trait
//! when backed by a `StubFsSnapshotProvider`. They exercise the Layer 2
//! -> Layer 1 bridge without requiring a real filesystem.

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::{BuildConfig, StartingPointKind, StorageBackend};
use ah_fs_snapshots_traits::PreparedWorkspace;
use ah_starting_point::{
    HostFsStartingPointProvider, StartingPointProvider, StubFsSnapshotProvider,
};
use std::path::PathBuf;

const TEST_REPO: &str = "https://github.com/example/test-repo";
const TEST_COMMIT: &str = "abc123def456";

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
        .find(TEST_REPO, TEST_COMMIT, None)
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
// Type mapping round-trip
// ---------------------------------------------------------------------------

/// Use the `StubFsSnapshotProvider` to create a `SnapshotRef`, then verify
/// that creating a starting point through the provider preserves the Layer 1
/// snapshot information in the Layer 2 `StorageBackend`.
#[tokio::test]
async fn test_host_fs_provider_type_mapping() {
    let stub = StubFsSnapshotProvider::new();
    let provider = HostFsStartingPointProvider::new(Box::new(stub));

    // Create a clean clone starting point.
    let sp = provider
        .create_clean_clone(TEST_REPO, TEST_COMMIT)
        .await
        .expect("create_clean_clone should succeed");

    // Verify Layer 2 fields.
    assert_eq!(sp.kind, StartingPointKind::CleanClone);
    assert_eq!(sp.repo_url, TEST_REPO);
    assert_eq!(sp.base_commit, TEST_COMMIT);
    assert!(sp.working_copy_patch.is_none());

    // Verify the storage backend is FsSnapshot and contains the expected
    // provider kind (Git, since StubFsSnapshotProvider defaults to Git).
    match &sp.storage {
        StorageBackend::FsSnapshot {
            snapshot_id,
            provider_kind,
        } => {
            assert!(!snapshot_id.is_empty(), "snapshot_id should be non-empty");
            assert_eq!(
                *provider_kind,
                SnapshotProviderKind::Git,
                "provider_kind should match the stub's kind"
            );
        }
    }

    // Verify the starting point can be retrieved by ID.
    let fetched = provider.get(&sp.id).await.expect("get should find the created starting point");
    assert_eq!(fetched.id, sp.id);
    assert_eq!(fetched.kind, sp.kind);

    // Verify the starting point appears in list().
    let listed = provider.list(TEST_REPO).await.expect("list should succeed");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, sp.id);
}

// ---------------------------------------------------------------------------
// CRUD operations
// ---------------------------------------------------------------------------

/// Create starting points of all three kinds and verify they are stored
/// and retrievable independently.
#[tokio::test]
async fn test_host_fs_provider_create_all_kinds() {
    let stub = StubFsSnapshotProvider::new();
    let provider = HostFsStartingPointProvider::new(Box::new(stub));

    // Create one of each kind.
    let clone_sp = provider
        .create_clean_clone(TEST_REPO, TEST_COMMIT)
        .await
        .expect("create_clean_clone should succeed");
    assert_eq!(clone_sp.kind, StartingPointKind::CleanClone);

    let build_config = BuildConfig::default();
    let build_sp = provider
        .create_clean_build(TEST_REPO, TEST_COMMIT, &build_config)
        .await
        .expect("create_clean_build should succeed");
    assert_eq!(build_sp.kind, StartingPointKind::CleanBuild);

    // For capture_dirty, we need a PreparedWorkspace.
    let workspace = PreparedWorkspace {
        exec_path: PathBuf::from("/tmp/test-dirty-workspace"),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::Git,
        cleanup_token: "test-cleanup".to_string(),
    };
    let dirty_sp = provider.capture_dirty(&workspace).await.expect("capture_dirty should succeed");
    assert_eq!(dirty_sp.kind, StartingPointKind::Dirty);

    // All three IDs should be distinct.
    assert_ne!(clone_sp.id, build_sp.id);
    assert_ne!(build_sp.id, dirty_sp.id);
    assert_ne!(clone_sp.id, dirty_sp.id);

    // list() for TEST_REPO should contain the clean clone and clean build.
    let listed = provider.list(TEST_REPO).await.expect("list should succeed");
    assert_eq!(
        listed.len(),
        2,
        "list for TEST_REPO should contain clone and build (not dirty, which has a different repo_url)"
    );

    // find() with kind filter should work.
    let found_clone = provider
        .find(TEST_REPO, TEST_COMMIT, Some(StartingPointKind::CleanClone))
        .await
        .expect("find should succeed");
    assert!(found_clone.is_some());
    assert_eq!(found_clone.unwrap().id, clone_sp.id);

    let found_build = provider
        .find(TEST_REPO, TEST_COMMIT, Some(StartingPointKind::CleanBuild))
        .await
        .expect("find should succeed");
    assert!(found_build.is_some());
    assert_eq!(found_build.unwrap().id, build_sp.id);

    // find() without kind filter should return the newest.
    let found_any = provider.find(TEST_REPO, TEST_COMMIT, None).await.expect("find should succeed");
    assert!(found_any.is_some());
    // The build was created after the clone, so it should be newest.
    assert_eq!(found_any.unwrap().id, build_sp.id);
}

/// Delete a starting point and verify it is removed from all queries.
#[tokio::test]
async fn test_host_fs_provider_delete() {
    let stub = StubFsSnapshotProvider::new();
    let provider = HostFsStartingPointProvider::new(Box::new(stub));

    let sp = provider
        .create_clean_clone(TEST_REPO, TEST_COMMIT)
        .await
        .expect("create should succeed");

    // Verify it exists.
    assert!(provider.get(&sp.id).await.is_ok());

    // Delete it.
    provider.delete(&sp.id).await.expect("delete should succeed");

    // Verify it is gone from all queries.
    let listed = provider.list(TEST_REPO).await.expect("list should succeed");
    assert!(listed.is_empty());

    assert!(provider.get(&sp.id).await.is_err());

    // Deleting again should fail.
    assert!(provider.delete(&sp.id).await.is_err());
}

/// Prepare a workspace from a starting point and verify the Layer 1
/// provider's `branch_from_snapshot()` is invoked correctly.
#[tokio::test]
async fn test_host_fs_provider_prepare_workspace() {
    let stub = StubFsSnapshotProvider::new();
    let provider = HostFsStartingPointProvider::new(Box::new(stub));

    let sp = provider
        .create_clean_clone(TEST_REPO, TEST_COMMIT)
        .await
        .expect("create should succeed");

    let workspace = provider
        .prepare_workspace(&sp, WorkingCopyMode::Worktree)
        .await
        .expect("prepare_workspace should succeed");

    // Verify the workspace has the requested working copy mode.
    assert_eq!(workspace.working_copy, WorkingCopyMode::Worktree);

    // Verify the provider kind matches the stub.
    assert_eq!(workspace.provider, SnapshotProviderKind::Git);

    // Verify the exec_path is non-empty.
    assert!(
        !workspace.exec_path.as_os_str().is_empty(),
        "exec_path should be non-empty"
    );

    // Verify the cleanup token is set.
    assert!(
        !workspace.cleanup_token.is_empty(),
        "cleanup_token should be non-empty"
    );
}

/// Verify storage_stats reflect the actual state after creating
/// multiple starting points.
#[tokio::test]
async fn test_host_fs_provider_storage_stats() {
    let stub = StubFsSnapshotProvider::new();
    let provider = HostFsStartingPointProvider::new(Box::new(stub));

    // Create two starting points for the same repo.
    provider
        .create_clean_clone(TEST_REPO, TEST_COMMIT)
        .await
        .expect("create should succeed");
    provider
        .create_clean_clone(TEST_REPO, "other-commit")
        .await
        .expect("create should succeed");

    // Create one for a different repo.
    provider
        .create_clean_clone("https://github.com/other/repo", "commit-1")
        .await
        .expect("create should succeed");

    let stats = provider.storage_stats().await.expect("storage_stats should succeed");
    assert_eq!(stats.starting_point_count, 3);
    assert_eq!(stats.per_repo.len(), 2);
    assert!(stats.oldest_age.is_some());
}

/// Verify that the provider correctly uses a custom provider kind
/// from the stub.
#[tokio::test]
async fn test_host_fs_provider_with_custom_provider_kind() {
    let stub = StubFsSnapshotProvider::with_kind(SnapshotProviderKind::Btrfs);
    let provider = HostFsStartingPointProvider::new(Box::new(stub));

    let sp = provider
        .create_clean_clone(TEST_REPO, TEST_COMMIT)
        .await
        .expect("create should succeed");

    // The storage backend should reflect the stub's provider kind.
    match &sp.storage {
        StorageBackend::FsSnapshot { provider_kind, .. } => {
            assert_eq!(
                *provider_kind,
                SnapshotProviderKind::Btrfs,
                "provider_kind should match the custom stub kind"
            );
        }
    }
}
