// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the in-memory AgentFS FsCore provider.
//!
//! These tests exercise the full Layer 2 -> Layer 1 path using real AgentFS
//! in-memory mode. No mocks, no disk I/O -- the `InMemoryAgentFsProvider`
//! wraps a `FsCore` with `BackstoreMode::InMemory` and provides genuine
//! copy-on-write snapshot semantics.
//!
//! # Scope
//!
//! After M5, `create_clean_clone()` and `create_clean_build()` require a
//! real git repository (they invoke `git checkout` and `git clean`). The
//! in-memory AgentFS provider's `prepare_writable_workspace` returns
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
use ah_domain_types::starting_point::StartingPointKind;
use ah_fs_snapshots_traits::PreparedWorkspace;
use ah_starting_point::{HostFsStartingPointProvider, StartingPointProvider};
use std::path::PathBuf;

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
        provider: SnapshotProviderKind::AgentFs,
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

/// Dirty capture round-trip using the real AgentFS snapshot engine.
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
    let provider = HostFsStartingPointProvider::in_memory();

    let workspace = PreparedWorkspace {
        exec_path: PathBuf::from("/tmp/ah-test-dirty-workspace"),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::AgentFs,
        cleanup_token: "test-cleanup".to_string(),
    };

    let repo_url = workspace.exec_path.display().to_string();

    // Capture dirty state -- this creates a REAL FsCore snapshot via snapshot_now().
    let dirty_sp = provider.capture_dirty(&workspace).await.expect("capture_dirty should succeed");
    assert_eq!(dirty_sp.kind, StartingPointKind::Dirty);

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

    // Storage stats should reflect our entries.
    let stats = provider.storage_stats().await.expect("storage_stats should succeed");
    assert_eq!(
        stats.starting_point_count, 1,
        "should have 1 starting point (dirty)"
    );

    // Delete the dirty starting point.
    provider.delete(&dirty_sp.id).await.expect("delete should succeed");
    let list = provider.list(&repo_url).await.expect("list should succeed after delete");
    assert_eq!(list.len(), 0, "repo should have no entries after delete");
}
