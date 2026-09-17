// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E tests for Claude Code session fork filesystem state.
//!
//! This test module verifies that when forking a Claude Code session:
//! 1. The filesystem state is correctly restored to the snapshot point
//! 2. Files created after the fork point do NOT exist in the forked workspace
//! 3. Files modified after the fork point have their pre-fork content
//! 4. The mock snapshot provider correctly simulates snapshot/branch behavior
//!
//! # Test Scenario
//!
//! **Phase 1: Simulate file operations in timeline**
//! - Write test.txt with "version 1"
//! - Edit test.txt to "version 1 - modified" (FORK POINT)
//! - Write another.txt (AFTER FORK)
//!
//! **Phase 2: Create snapshot at fork point**
//! - Capture filesystem state with test.txt = "version 1 - modified"
//! - No another.txt exists at this point
//!
//! **Phase 3: Fork and verify**
//! - Branch from snapshot
//! - Verify test.txt content is at fork-point state
//! - Verify another.txt does NOT exist

use ah_core::AgentType;
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use claude_code_fork::{
    MockSnapshotProvider, TestContext, create_fork_test_timeline, init_logging,
};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

/// Test that forked workspace has correct filesystem state from snapshot.
///
/// This is the primary test for M12: e2e_claude_code_fork_filesystem_state
///
/// # Verification Requirements
///
/// 1. Files at fork point exist in the forked workspace
/// 2. Files created after fork point do NOT exist
/// 3. File contents match the state at fork point
#[tokio::test]
async fn e2e_claude_code_fork_filesystem_state() {
    init_logging();

    let ctx = TestContext::new().expect("Should create test context");
    let (timeline, fork_event_index) = create_fork_test_timeline(ctx.workspace_path());

    // Phase 1: Simulate the filesystem state that would exist at fork point
    // In a real scenario, these files would be created by tool executions
    // For this test, we simulate the state in the mock provider

    // Create a workspace for the initial state
    let initial_workspace = ctx
        .provider
        .prepare_writable_workspace(Path::new("/repo"), WorkingCopyMode::CowOverlay)
        .expect("Should prepare workspace");

    // Simulate the file writes that happen BEFORE the fork point
    // Event 1: Write test.txt with "version 1"
    ctx.provider.simulate_file_write(
        &initial_workspace.cleanup_token,
        Path::new("test.txt"),
        "version 1",
    );

    // Event 3: Edit test.txt to "version 1 - modified"
    // This is the state at the fork point
    ctx.provider.simulate_file_write(
        &initial_workspace.cleanup_token,
        Path::new("test.txt"),
        "version 1 - modified",
    );

    // Take a snapshot at the fork point
    let snapshot = ctx
        .provider
        .snapshot_now(&initial_workspace, Some("Fork point"))
        .expect("Should create snapshot");

    // Verify the snapshot captured the correct state
    let snapshot_state = ctx.provider.get_snapshot_state(&snapshot.id);
    assert_eq!(
        snapshot_state.get(Path::new("test.txt")),
        Some(&"version 1 - modified".to_string()),
        "Snapshot should contain test.txt with modified content"
    );
    assert!(
        !snapshot_state.contains_key(Path::new("another.txt")),
        "Snapshot should NOT contain another.txt"
    );

    // Phase 2: Simulate changes AFTER the fork point (these should NOT be in forked workspace)
    // Event 5: Write another.txt
    ctx.provider.simulate_file_write(
        &initial_workspace.cleanup_token,
        Path::new("another.txt"),
        "another content",
    );

    // Also simulate modifying test.txt after the fork point
    ctx.provider.simulate_file_write(
        &initial_workspace.cleanup_token,
        Path::new("test.txt"),
        "version 2 - after fork",
    );

    // Verify the original workspace now has both changes
    let current_files = ctx.provider.get_workspace_files(&initial_workspace.cleanup_token);
    assert_eq!(
        current_files.get(Path::new("test.txt")),
        Some(&"version 2 - after fork".to_string()),
        "Original workspace should have post-fork test.txt"
    );
    assert!(
        current_files.contains_key(Path::new("another.txt")),
        "Original workspace should have another.txt"
    );

    // Phase 3: Fork from the snapshot and verify filesystem state
    let forked = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            fork_event_index,
            "Verify filesystem state",
            AgentType::ClaudeCode,
        )
        .await
        .expect("Should fork session");

    // Verify the forked workspace has the snapshot's state, NOT the modified state
    let forked_files = ctx.provider.get_workspace_files(&forked.workspace.cleanup_token);

    // Verify test.txt has the fork-point content
    assert_eq!(
        forked_files.get(Path::new("test.txt")),
        Some(&"version 1 - modified".to_string()),
        "Forked workspace should have test.txt at fork-point state"
    );

    // Verify another.txt does NOT exist (was created after fork point)
    assert!(
        !forked_files.contains_key(Path::new("another.txt")),
        "Forked workspace should NOT have another.txt (created after fork)"
    );

    // Verify branch was called with the correct snapshot
    let branch_calls = ctx.provider.get_branch_calls();
    assert!(
        branch_calls.iter().any(|(id, _)| id == &snapshot.id),
        "Should have branched from the correct snapshot"
    );
}

/// Test that workspace path is correctly set in forked session.
#[tokio::test]
async fn e2e_claude_code_fork_workspace_path() {
    init_logging();

    let ctx = TestContext::new().expect("Should create test context");
    let (timeline, fork_event_index) = create_fork_test_timeline(ctx.workspace_path());

    let snapshot = SnapshotRef {
        id: "test-workspace-path-snapshot".to_string(),
        label: Some("Workspace path test".to_string()),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    };

    ctx.provider
        .snapshot_states
        .lock()
        .unwrap()
        .insert(snapshot.id.clone(), HashMap::new());

    let forked = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            fork_event_index,
            "Workspace path test",
            AgentType::ClaudeCode,
        )
        .await
        .expect("Should fork session");

    // Verify the workspace path matches the temp directory
    assert_eq!(
        forked.workspace.exec_path,
        ctx.workspace_path(),
        "Workspace path should match temp directory"
    );

    // Verify launch config workspace path matches
    assert_eq!(
        forked.launch_config.workspace_path, forked.workspace.exec_path,
        "Launch config workspace should match workspace exec_path"
    );

    // Verify session file path is under the workspace
    assert!(
        forked.session_file_path.starts_with(&forked.workspace.exec_path),
        "Session file should be under the workspace: {:?} not under {:?}",
        forked.session_file_path,
        forked.workspace.exec_path
    );
}

/// Test multiple files at fork point.
#[tokio::test]
async fn e2e_claude_code_fork_multiple_files() {
    init_logging();

    let temp_dir = tempfile::TempDir::new().expect("Should create temp dir");
    let provider = Arc::new(MockSnapshotProvider::new(temp_dir.path().to_path_buf()));

    // Create a workspace and add multiple files
    let workspace = provider
        .prepare_writable_workspace(Path::new("/repo"), WorkingCopyMode::CowOverlay)
        .expect("Should prepare workspace");

    // Add several files
    provider.simulate_file_write(
        &workspace.cleanup_token,
        Path::new("src/main.rs"),
        "fn main() {}",
    );
    provider.simulate_file_write(
        &workspace.cleanup_token,
        Path::new("src/lib.rs"),
        "pub mod utils;",
    );
    provider.simulate_file_write(
        &workspace.cleanup_token,
        Path::new("Cargo.toml"),
        "[package]\nname = \"test\"",
    );
    provider.simulate_file_write(
        &workspace.cleanup_token,
        Path::new("README.md"),
        "# Test Project",
    );

    // Take snapshot
    let snapshot = provider
        .snapshot_now(&workspace, Some("Multiple files"))
        .expect("Should create snapshot");

    // Verify all files are captured
    let snapshot_state = provider.get_snapshot_state(&snapshot.id);
    assert_eq!(snapshot_state.len(), 4, "Snapshot should have 4 files");

    // Add more files after snapshot (should not be in branch)
    provider.simulate_file_write(
        &workspace.cleanup_token,
        Path::new("src/utils.rs"),
        "// Added after snapshot",
    );
    provider.simulate_file_write(&workspace.cleanup_token, Path::new(".gitignore"), "target/");

    // Branch from snapshot
    let branched = provider
        .branch_from_snapshot(&snapshot, WorkingCopyMode::CowOverlay)
        .expect("Should branch");

    // Verify branched workspace has only the original 4 files
    let branched_files = provider.get_workspace_files(&branched.cleanup_token);
    assert_eq!(
        branched_files.len(),
        4,
        "Branched workspace should have 4 files"
    );

    assert!(
        branched_files.contains_key(Path::new("src/main.rs")),
        "Should have src/main.rs"
    );
    assert!(
        branched_files.contains_key(Path::new("src/lib.rs")),
        "Should have src/lib.rs"
    );
    assert!(
        branched_files.contains_key(Path::new("Cargo.toml")),
        "Should have Cargo.toml"
    );
    assert!(
        branched_files.contains_key(Path::new("README.md")),
        "Should have README.md"
    );

    // Files added after snapshot should NOT be present
    assert!(
        !branched_files.contains_key(Path::new("src/utils.rs")),
        "Should NOT have src/utils.rs"
    );
    assert!(
        !branched_files.contains_key(Path::new(".gitignore")),
        "Should NOT have .gitignore"
    );
}

/// Test file content modifications are correctly captured.
#[tokio::test]
async fn e2e_claude_code_fork_file_modifications() {
    init_logging();

    let temp_dir = tempfile::TempDir::new().expect("Should create temp dir");
    let provider = Arc::new(MockSnapshotProvider::new(temp_dir.path().to_path_buf()));

    let workspace = provider
        .prepare_writable_workspace(Path::new("/repo"), WorkingCopyMode::CowOverlay)
        .expect("Should prepare workspace");

    // Write initial version
    provider.simulate_file_write(&workspace.cleanup_token, Path::new("config.json"), "{}");

    // First snapshot
    let snapshot1 = provider
        .snapshot_now(&workspace, Some("Initial"))
        .expect("Should create snapshot");

    // Modify the file
    provider.simulate_file_write(
        &workspace.cleanup_token,
        Path::new("config.json"),
        "{\"version\": 1}",
    );

    // Second snapshot
    let snapshot2 = provider
        .snapshot_now(&workspace, Some("After modification"))
        .expect("Should create snapshot");

    // Modify again
    provider.simulate_file_write(
        &workspace.cleanup_token,
        Path::new("config.json"),
        "{\"version\": 2}",
    );

    // Branch from first snapshot - should have empty object
    let branched1 = provider
        .branch_from_snapshot(&snapshot1, WorkingCopyMode::CowOverlay)
        .expect("Should branch from snapshot 1");

    let files1 = provider.get_workspace_files(&branched1.cleanup_token);
    assert_eq!(
        files1.get(Path::new("config.json")),
        Some(&"{}".to_string()),
        "Branch from snapshot 1 should have initial content"
    );

    // Branch from second snapshot - should have version 1
    let branched2 = provider
        .branch_from_snapshot(&snapshot2, WorkingCopyMode::CowOverlay)
        .expect("Should branch from snapshot 2");

    let files2 = provider.get_workspace_files(&branched2.cleanup_token);
    assert_eq!(
        files2.get(Path::new("config.json")),
        Some(&"{\"version\": 1}".to_string()),
        "Branch from snapshot 2 should have version 1 content"
    );

    // Original workspace should have latest version
    let current_files = provider.get_workspace_files(&workspace.cleanup_token);
    assert_eq!(
        current_files.get(Path::new("config.json")),
        Some(&"{\"version\": 2}".to_string()),
        "Original workspace should have version 2 content"
    );
}

/// Test that file deletions are tracked correctly.
#[tokio::test]
async fn e2e_claude_code_fork_file_deletions() {
    init_logging();

    let temp_dir = tempfile::TempDir::new().expect("Should create temp dir");
    let provider = Arc::new(MockSnapshotProvider::new(temp_dir.path().to_path_buf()));

    let workspace = provider
        .prepare_writable_workspace(Path::new("/repo"), WorkingCopyMode::CowOverlay)
        .expect("Should prepare workspace");

    // Write files
    provider.simulate_file_write(&workspace.cleanup_token, Path::new("keep.txt"), "keep me");
    provider.simulate_file_write(
        &workspace.cleanup_token,
        Path::new("delete.txt"),
        "delete me",
    );

    // Take snapshot with both files
    let snapshot = provider
        .snapshot_now(&workspace, Some("Before deletion"))
        .expect("Should create snapshot");

    // Delete a file by removing it from the state
    // Note: In the mock provider, we can simulate deletion by removing the key
    provider
        .filesystem_states
        .lock()
        .unwrap()
        .get_mut(&workspace.cleanup_token)
        .unwrap()
        .remove(Path::new("delete.txt"));

    // Verify file is deleted in current workspace
    let current_files = provider.get_workspace_files(&workspace.cleanup_token);
    assert!(!current_files.contains_key(Path::new("delete.txt")));
    assert!(current_files.contains_key(Path::new("keep.txt")));

    // Branch from snapshot - both files should exist
    let branched = provider
        .branch_from_snapshot(&snapshot, WorkingCopyMode::CowOverlay)
        .expect("Should branch");

    let branched_files = provider.get_workspace_files(&branched.cleanup_token);
    assert!(
        branched_files.contains_key(Path::new("delete.txt")),
        "Branched workspace should have deleted file restored"
    );
    assert!(
        branched_files.contains_key(Path::new("keep.txt")),
        "Branched workspace should have keep.txt"
    );
}

/// Test cleanup token handling.
#[tokio::test]
async fn e2e_claude_code_fork_cleanup_token() {
    init_logging();

    let ctx = TestContext::new().expect("Should create test context");
    let (timeline, fork_event_index) = create_fork_test_timeline(ctx.workspace_path());

    let snapshot = SnapshotRef {
        id: "test-cleanup-snapshot".to_string(),
        label: Some("Cleanup test".to_string()),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    };

    ctx.provider
        .snapshot_states
        .lock()
        .unwrap()
        .insert(snapshot.id.clone(), HashMap::new());

    let forked = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            fork_event_index,
            "Cleanup test",
            AgentType::ClaudeCode,
        )
        .await
        .expect("Should fork session");

    // Verify cleanup token is set
    let cleanup_token = forked.cleanup_token();
    assert!(
        !cleanup_token.is_empty(),
        "Cleanup token should not be empty"
    );

    // Verify cleanup token matches workspace
    assert_eq!(
        cleanup_token, forked.workspace.cleanup_token,
        "Cleanup token should match workspace cleanup token"
    );

    // Test cleanup
    ctx.provider.cleanup(cleanup_token).expect("Should cleanup");

    // Verify cleanup was recorded
    let cleanup_calls = ctx.provider.get_cleanup_calls();
    assert!(
        cleanup_calls.contains(&cleanup_token.to_string()),
        "Cleanup should be recorded"
    );
}

/// Test that snapshot listing works correctly.
#[tokio::test]
async fn e2e_claude_code_fork_list_snapshots() {
    init_logging();

    let temp_dir = tempfile::TempDir::new().expect("Should create temp dir");
    let provider = Arc::new(MockSnapshotProvider::new(temp_dir.path().to_path_buf()));

    // Create multiple snapshots
    let workspace = provider
        .prepare_writable_workspace(Path::new("/repo"), WorkingCopyMode::CowOverlay)
        .expect("Should prepare workspace");

    provider.simulate_file_write(&workspace.cleanup_token, Path::new("file.txt"), "v1");
    let _snap1 = provider.snapshot_now(&workspace, Some("Snapshot 1")).unwrap();

    provider.simulate_file_write(&workspace.cleanup_token, Path::new("file.txt"), "v2");
    let _snap2 = provider.snapshot_now(&workspace, Some("Snapshot 2")).unwrap();

    provider.simulate_file_write(&workspace.cleanup_token, Path::new("file.txt"), "v3");
    let _snap3 = provider.snapshot_now(&workspace, Some("Snapshot 3")).unwrap();

    // List snapshots
    let snapshots = provider.list_snapshots(Path::new("/repo")).expect("Should list snapshots");

    assert_eq!(snapshots.len(), 3, "Should have 3 snapshots");

    // Verify each snapshot is unique
    let ids: std::collections::HashSet<String> =
        snapshots.iter().map(|s| s.snapshot.id.clone()).collect();
    assert_eq!(ids.len(), 3, "All snapshot IDs should be unique");
}

/// Test working copy mode is correctly propagated.
#[tokio::test]
async fn e2e_claude_code_fork_working_copy_mode() {
    init_logging();

    let temp_dir = tempfile::TempDir::new().expect("Should create temp dir");
    let provider = Arc::new(MockSnapshotProvider::new(temp_dir.path().to_path_buf()));

    // Create a snapshot
    let workspace = provider
        .prepare_writable_workspace(Path::new("/repo"), WorkingCopyMode::CowOverlay)
        .expect("Should prepare workspace");

    let snapshot = provider
        .snapshot_now(&workspace, Some("Mode test"))
        .expect("Should create snapshot");

    // Branch with CowOverlay mode
    let branched = provider
        .branch_from_snapshot(&snapshot, WorkingCopyMode::CowOverlay)
        .expect("Should branch");

    assert_eq!(
        branched.working_copy,
        WorkingCopyMode::CowOverlay,
        "Working copy mode should be CowOverlay"
    );

    // Verify branch call recorded the mode
    let branch_calls = provider.get_branch_calls();
    let last_call = branch_calls.last().expect("Should have branch call");
    assert_eq!(
        last_call.1,
        WorkingCopyMode::CowOverlay,
        "Branch should use CowOverlay mode"
    );
}

/// Test that the provider kind is correctly set.
#[tokio::test]
async fn e2e_claude_code_fork_provider_kind() {
    init_logging();

    let temp_dir = tempfile::TempDir::new().expect("Should create temp dir");
    let provider = Arc::new(MockSnapshotProvider::new(temp_dir.path().to_path_buf()));

    assert_eq!(
        provider.kind(),
        SnapshotProviderKind::AgentHarborFs,
        "Provider kind should be AgentHarborFs"
    );

    let workspace = provider
        .prepare_writable_workspace(Path::new("/repo"), WorkingCopyMode::CowOverlay)
        .expect("Should prepare workspace");

    assert_eq!(
        workspace.provider,
        SnapshotProviderKind::AgentHarborFs,
        "Workspace provider should be AgentHarborFs"
    );

    let snapshot = provider
        .snapshot_now(&workspace, Some("Kind test"))
        .expect("Should create snapshot");

    assert_eq!(
        snapshot.provider,
        SnapshotProviderKind::AgentHarborFs,
        "Snapshot provider should be AgentHarborFs"
    );

    let branched = provider
        .branch_from_snapshot(&snapshot, WorkingCopyMode::CowOverlay)
        .expect("Should branch");

    assert_eq!(
        branched.provider,
        SnapshotProviderKind::AgentHarborFs,
        "Branched workspace provider should be AgentHarborFs"
    );
}

/// Test detect_capabilities returns correct values.
#[tokio::test]
async fn e2e_claude_code_fork_detect_capabilities() {
    init_logging();

    let temp_dir = tempfile::TempDir::new().expect("Should create temp dir");
    let provider = MockSnapshotProvider::new(temp_dir.path().to_path_buf());

    let capabilities = provider.detect_capabilities(Path::new("/repo"));

    assert_eq!(capabilities.kind, SnapshotProviderKind::AgentHarborFs);
    assert_eq!(capabilities.score, 100);
    assert!(capabilities.supports_cow_overlay);
    assert!(!capabilities.notes.is_empty());
}
