// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the in-memory AgentFS FsCore provider.
//!
//! These tests exercise the full Layer 2 -> Layer 1 path using real AgentFS
//! in-memory mode. No mocks, no disk I/O -- the `InMemoryAgentFsProvider`
//! wraps a `FsCore` with `BackstoreMode::InMemory` and provides genuine
//! copy-on-write snapshot semantics.
//!
//! # M4 limitations
//!
//! `HostFsStartingPointProvider::create_clean_clone()` in M4 creates a
//! **synthetic** snapshot ID (not a real FsCore snapshot). This means
//! `prepare_workspace` from a clean clone will fail to branch from the
//! synthetic snapshot. The tests below work around this by:
//!
//! - Testing metadata CRUD (create, find, list, delete) which work fine
//!   with synthetic IDs.
//! - Testing the `capture_dirty` -> `prepare_workspace` path, which
//!   creates a real FsCore snapshot via `snapshot_now()` and can be
//!   branched from.
//!
//! Tests are structured to verify:
//! 1. Empty-state queries return sensible results.
//! 2. Create + find round-trips through `HostFsStartingPointProvider`.
//! 3. Dirty capture round-trip: capture dirty workspace -> prepare from
//!    dirty -> verify stats -> delete.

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

/// Create a clean clone starting point, then verify it can be found by
/// repo+commit, repo+commit+kind, and that wrong-kind queries return None.
#[tokio::test]
async fn test_in_memory_provider_create_and_find() {
    let provider = HostFsStartingPointProvider::in_memory();
    let repo = "https://example.com/repo";
    let commit = "abc123";

    // Create a clean clone starting point.
    let sp = provider
        .create_clean_clone(repo, commit)
        .await
        .expect("create_clean_clone should succeed");
    assert_eq!(sp.repo_url, repo);
    assert_eq!(sp.base_commit, commit);
    assert_eq!(sp.kind, StartingPointKind::CleanClone);

    // Find it by repo+commit (no kind filter).
    let found = provider.find(repo, commit, None).await.expect("find should succeed");
    assert!(
        found.is_some(),
        "should find the starting point we just created"
    );
    let found = found.unwrap();
    assert_eq!(found.id, sp.id);

    // Find by repo+commit+kind (CleanClone).
    let found_with_kind = provider
        .find(repo, commit, Some(StartingPointKind::CleanClone))
        .await
        .expect("find with kind should succeed");
    assert!(found_with_kind.is_some());

    // Should NOT find with wrong kind (Dirty).
    let not_found = provider
        .find(repo, commit, Some(StartingPointKind::Dirty))
        .await
        .expect("find with wrong kind should succeed (returning None)");
    assert!(not_found.is_none(), "should not find with wrong kind");

    // List should show 1 entry.
    let list = provider.list(repo).await.expect("list should succeed");
    assert_eq!(list.len(), 1);
}

/// Dirty capture round-trip using the real AgentFS snapshot engine.
///
/// This test exercises the `capture_dirty` -> `prepare_workspace` path which
/// creates real FsCore snapshots (unlike `create_clean_clone` which uses
/// synthetic snapshot IDs in M4).
///
/// Flow:
/// 1. Construct a synthetic `PreparedWorkspace` (similar to what
///    `prepare_writable_workspace` would produce).
/// 2. Call `capture_dirty` which invokes `snapshot_now()` on the FsCore —
///    creating a real snapshot.
/// 3. Call `prepare_workspace` from the dirty starting point — this parses
///    the real snapshot ID and calls `branch_from_snapshot` on FsCore.
/// 4. Verify storage stats and deletion.
#[tokio::test]
async fn test_in_memory_provider_snapshot_round_trip() {
    let provider = HostFsStartingPointProvider::in_memory();
    let repo = "https://example.com/repo";
    let commit = "abc123";

    // Create a clean clone (metadata-only in M4).
    let sp = provider
        .create_clean_clone(repo, commit)
        .await
        .expect("create_clean_clone should succeed");

    // Construct a synthetic workspace for capture_dirty. In a real scenario
    // this would come from prepare_writable_workspace, but in M4 the
    // clean clone's synthetic snapshot ID can't be branched from. Instead
    // we build a workspace manually, matching the shape that capture_dirty
    // expects.
    let workspace = PreparedWorkspace {
        exec_path: PathBuf::from("/tmp/ah-test-dirty-workspace"),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::AgentFs,
        cleanup_token: "test-cleanup".to_string(),
    };

    // Capture dirty state — this creates a REAL FsCore snapshot via snapshot_now().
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
        stats.starting_point_count, 2,
        "should have 2 starting points (clean clone + dirty)"
    );

    // Delete the original clean clone.
    provider.delete(&sp.id).await.expect("delete should succeed");
    let list = provider.list(repo).await.expect("list should succeed after delete");
    assert_eq!(
        list.len(),
        0,
        "clean clone repo should have no entries after delete (dirty has different repo_url)"
    );

    // The dirty starting point should still be retrievable by its ID.
    let dirty_fetched = provider.get(&dirty_sp.id).await.expect("get dirty_sp should succeed");
    assert_eq!(dirty_fetched.id, dirty_sp.id);
}
