// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `InMemoryStartingPointProvider`.
//!
//! These tests verify the CRUD semantics of the `StartingPointProvider` trait
//! using the in-memory test double. They do NOT exercise real VCS or filesystem
//! operations — see the M2 integration tests for that.

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::{BuildConfig, StartingPointKind};
use ah_fs_snapshots_traits::PreparedWorkspace;
use ah_starting_point::{InMemoryStartingPointProvider, StartingPointProvider};
use std::path::PathBuf;

const TEST_REPO: &str = "https://github.com/example/test-repo";
const TEST_COMMIT: &str = "abc123def456";

/// Create a clean clone, verify it has kind=CleanClone, repo_url and commit
/// match, and it appears in list().
#[tokio::test]
async fn test_in_memory_provider_create_clean_clone() {
    let provider = InMemoryStartingPointProvider::new();

    let sp = provider
        .create_clean_clone(TEST_REPO, TEST_COMMIT)
        .await
        .expect("create_clean_clone should succeed");

    // Verify the returned starting point has the expected properties.
    assert_eq!(sp.kind, StartingPointKind::CleanClone);
    assert_eq!(sp.repo_url, TEST_REPO);
    assert_eq!(sp.base_commit, TEST_COMMIT);

    // Verify it appears in list().
    let listed = provider.list(TEST_REPO).await.expect("list should succeed");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, sp.id);
    assert_eq!(listed[0].kind, StartingPointKind::CleanClone);

    // Verify it can be retrieved by ID.
    let fetched = provider.get(&sp.id).await.expect("get should succeed");
    assert_eq!(fetched.id, sp.id);
    assert_eq!(fetched.kind, StartingPointKind::CleanClone);

    // Verify it can be found by repo+commit+kind.
    let found = provider
        .find(TEST_REPO, TEST_COMMIT, Some(StartingPointKind::CleanClone))
        .await
        .expect("find should succeed");
    assert!(found.is_some());
    assert_eq!(found.unwrap().id, sp.id);
}

/// Create a clean build with a BuildConfig, verify kind=CleanBuild, repo_url
/// and commit match.
#[tokio::test]
async fn test_in_memory_provider_create_clean_build() {
    let provider = InMemoryStartingPointProvider::new();

    let build_config = BuildConfig {
        build_command: "make -j4".to_string(),
        env: [("CC".to_string(), "gcc".to_string())].into_iter().collect(),
        timeout: Some(std::time::Duration::from_secs(300)),
    };

    let sp = provider
        .create_clean_build(TEST_REPO, TEST_COMMIT, &build_config)
        .await
        .expect("create_clean_build should succeed");

    // Verify the returned starting point has the expected properties.
    assert_eq!(sp.kind, StartingPointKind::CleanBuild);
    assert_eq!(sp.repo_url, TEST_REPO);
    assert_eq!(sp.base_commit, TEST_COMMIT);

    // Verify it appears in list().
    let listed = provider.list(TEST_REPO).await.expect("list should succeed");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, sp.id);

    // Verify find() can locate it by kind.
    let found = provider
        .find(TEST_REPO, TEST_COMMIT, Some(StartingPointKind::CleanBuild))
        .await
        .expect("find should succeed");
    assert!(found.is_some());

    // Verify find() does NOT return it for a different kind.
    let not_found = provider
        .find(TEST_REPO, TEST_COMMIT, Some(StartingPointKind::CleanClone))
        .await
        .expect("find should succeed");
    assert!(not_found.is_none());
}

/// Create a PreparedWorkspace manually, capture it as dirty, verify kind=Dirty.
#[tokio::test]
async fn test_in_memory_provider_capture_dirty() {
    let provider = InMemoryStartingPointProvider::new();

    // Construct a synthetic PreparedWorkspace to capture.
    let workspace = PreparedWorkspace {
        exec_path: PathBuf::from("/tmp/test-workspace"),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::Git,
        cleanup_token: "test-cleanup-token".to_string(),
    };

    let sp = provider.capture_dirty(&workspace).await.expect("capture_dirty should succeed");

    // Verify the returned starting point has the expected properties.
    assert_eq!(sp.kind, StartingPointKind::Dirty);
    // The in-memory provider uses the exec_path as repo_url for dirty captures.
    assert_eq!(sp.repo_url, workspace.exec_path.display().to_string());

    // Verify it appears in list() under the derived repo_url.
    let listed = provider
        .list(&workspace.exec_path.display().to_string())
        .await
        .expect("list should succeed");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].kind, StartingPointKind::Dirty);
}

/// Create a starting point, delete it, verify list() is empty and get()
/// returns an error.
#[tokio::test]
async fn test_in_memory_provider_delete() {
    let provider = InMemoryStartingPointProvider::new();

    // Create a starting point.
    let sp = provider
        .create_clean_clone(TEST_REPO, TEST_COMMIT)
        .await
        .expect("create_clean_clone should succeed");

    // Verify it exists.
    assert!(provider.get(&sp.id).await.is_ok());

    // Delete it.
    provider.delete(&sp.id).await.expect("delete should succeed");

    // Verify list() is now empty.
    let listed = provider.list(TEST_REPO).await.expect("list should succeed");
    assert!(listed.is_empty(), "list should be empty after delete");

    // Verify get() returns an error.
    let result = provider.get(&sp.id).await;
    assert!(
        result.is_err(),
        "get should fail for a deleted starting point"
    );

    // Verify deleting again returns an error (idempotency check: not found).
    let result = provider.delete(&sp.id).await;
    assert!(
        result.is_err(),
        "delete should fail for an already-deleted starting point"
    );
}

/// Create a starting point, prepare a workspace from it, verify the returned
/// PreparedWorkspace has valid fields.
#[tokio::test]
async fn test_in_memory_provider_prepare_workspace() {
    let provider = InMemoryStartingPointProvider::new();

    // Create a starting point to prepare a workspace from.
    let sp = provider
        .create_clean_clone(TEST_REPO, TEST_COMMIT)
        .await
        .expect("create_clean_clone should succeed");

    // Prepare a workspace.
    let workspace = provider
        .prepare_workspace(&sp, WorkingCopyMode::CowOverlay)
        .await
        .expect("prepare_workspace should succeed");

    // Verify the workspace has the requested working copy mode.
    assert_eq!(workspace.working_copy, WorkingCopyMode::CowOverlay);

    // Verify the exec_path is non-empty and contains the starting point ID.
    let exec_path_str = workspace.exec_path.display().to_string();
    assert!(!exec_path_str.is_empty(), "exec_path should be non-empty");
    assert!(
        exec_path_str.contains(sp.id.as_str()),
        "exec_path should reference the starting point ID"
    );

    // Verify the cleanup token is set and references the starting point.
    assert!(
        !workspace.cleanup_token.is_empty(),
        "cleanup_token should be non-empty"
    );
    assert!(
        workspace.cleanup_token.contains(sp.id.as_str()),
        "cleanup_token should reference the starting point ID"
    );

    // Verify the provider kind is set.
    assert_eq!(workspace.provider, SnapshotProviderKind::Git);
}
