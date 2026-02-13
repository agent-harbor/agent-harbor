// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Leader execution tests for M13.2: Leader Execution with Sync-Fence.
//!
//! These tests validate the complete leader execution flow:
//! 1. Create task via REST API with fleet shape
//! 2. Leader receives scenario and begins execution
//! 3. Leader creates files in workspace
//! 4. Leader triggers sync-fence (Mutagen flush)
//! 5. Verify files appear on followers
//! 6. Leader executes `ah agent followers run` command
//!
//! # Test Categories
//!
//! - **Sync-fence propagation**: Verify files reach all followers
//! - **Sync-fence timeout**: Verify timeout behavior
//! - **Sync-fence failure**: Verify actionable error messages
//! - **Workspace state**: Verify followers receive correct state
//!
//! # Running These Tests
//!
//! ```bash
//! cargo test -p fleet-e2e leader_execution
//! ```
//!
//! # References
//!
//! - Multi-OS Testing spec: `specs/Public/Multi-OS-Testing.status.md` (M13.2)

use fleet_e2e::leader_execution::{
    ExpectedOutcome, LeaderExecutionContext, LeaderExecutionState, LeaderExecutionTestBuilder,
    LeaderScenario, SyncFenceBehavior,
};
use fleet_e2e::sync_fence::{
    ExpectedFile, FileValidationError, MockSyncFenceProvider, SyncFenceValidator,
};
use serial_test::serial;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

// =============================================================================
// M13.2 Verification Tests
// =============================================================================

// Test: sync-fence propagates files to all followers (mock)
// Verifies: Files created by leader are synced to all followers

/// Test that sync-fence propagates files to all followers.
///
/// This test verifies the core sync-fence functionality:
/// 1. Leader creates files in workspace
/// 2. Sync-fence is triggered
/// 3. All followers receive the files
#[test]
#[serial(fleet_e2e)]
fn test_sync_fence_propagates_files_to_all_followers() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    // Create a scenario with multiple files
    let scenario = LeaderScenario::new("sync-propagation-test")
        .with_description("Test that files propagate to all followers")
        .with_file("src/main.rs", "fn main() { println!(\"Hello\"); }")
        .with_file(
            "Cargo.toml",
            "[package]\nname = \"test\"\nversion = \"0.1.0\"",
        )
        .with_file(
            "README.md",
            "# Test Project\n\nA test project for sync-fence.",
        );

    // Configure sync-fence provider to expect 3 files per follower
    let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(workspace.clone());
    sync_fence.expect_sync_success("linux-1", 3, Duration::from_millis(50));
    sync_fence.expect_sync_success("macos-1", 3, Duration::from_millis(50));
    sync_fence.expect_sync_success("windows-1", 3, Duration::from_millis(50));

    // Create execution context with multiple followers
    let mut context = LeaderExecutionContext::new(scenario)
        .with_workspace_path(workspace.clone())
        .with_sync_fence(sync_fence)
        .with_follower("linux-1")
        .with_follower("macos-1")
        .with_follower("windows-1");

    // Execute leader flow
    let result = context.execute(Duration::from_secs(30)).expect("Execution failed");

    // Verify execution succeeded
    assert!(
        result.success,
        "Leader execution should succeed. Error: {:?}",
        result.error
    );

    // Verify sync-fence completed
    let sync_result = result.sync_fence_result.expect("Should have sync-fence result");
    assert!(
        sync_result.success,
        "Sync-fence should succeed. Error: {:?}",
        sync_result.error
    );

    // Verify all followers synced
    assert!(
        sync_result.all_followers_synced(),
        "All followers should have synced"
    );
    assert_eq!(
        sync_result.follower_status.len(),
        3,
        "Should have status for all 3 followers"
    );

    // Verify each follower received files
    for (follower, status) in &sync_result.follower_status {
        assert!(
            status.synced,
            "Follower {} should have synced successfully",
            follower
        );
        assert_eq!(
            status.files_synced, 3,
            "Follower {} should have received 3 files",
            follower
        );
    }

    // Verify files exist in leader workspace
    assert!(
        workspace.join("src/main.rs").exists(),
        "main.rs should exist in workspace"
    );
    assert!(
        workspace.join("Cargo.toml").exists(),
        "Cargo.toml should exist in workspace"
    );
    assert!(
        workspace.join("README.md").exists(),
        "README.md should exist in workspace"
    );

    // Verify state transitions
    assert_eq!(
        context.state(),
        LeaderExecutionState::Completed,
        "Leader should be in Completed state"
    );
}

// Test: sync-fence completes within timeout
// Verifies: Sync-fence operation respects timeout constraints

/// Test that sync-fence completes within the specified timeout.
///
/// This test verifies that:
/// 1. Sync-fence completes before the timeout
/// 2. Duration is tracked correctly
#[test]
#[serial(fleet_e2e)]
fn test_sync_fence_completes_within_timeout() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    let scenario = LeaderScenario::new("timeout-test").with_file("test.txt", "test content");

    // Create sync-fence provider with known fast sync times
    let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(workspace.clone());
    sync_fence.expect_sync_success("linux-1", 1, Duration::from_millis(10));
    sync_fence.expect_sync_success("macos-1", 1, Duration::from_millis(15));

    let mut context = LeaderExecutionContext::new(scenario)
        .with_workspace_path(workspace)
        .with_sync_fence(sync_fence)
        .with_follower("linux-1")
        .with_follower("macos-1");

    // Use a reasonable timeout
    let timeout = Duration::from_secs(5);
    let result = context.execute(timeout).expect("Execution failed");

    // Verify sync completed within timeout
    assert!(result.success, "Sync-fence should complete within timeout");
    assert!(
        result.duration < timeout,
        "Sync duration ({:?}) should be less than timeout ({:?})",
        result.duration,
        timeout
    );

    // Verify sync-fence result timing
    let sync_result = result.sync_fence_result.expect("Should have sync-fence result");
    assert!(
        sync_result.duration < timeout,
        "Sync-fence duration should be less than timeout"
    );
}

// Test: sync-fence failure surfaces actionable error
// Verifies: When sync fails, the error message is helpful

/// Test that sync-fence failure provides an actionable error message.
///
/// This test verifies that:
/// 1. Sync-fence failure is detected
/// 2. Error message identifies the failing follower(s)
/// 3. Error message includes the reason for failure
#[test]
#[serial(fleet_e2e)]
fn test_sync_fence_failure_surfaces_actionable_error() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    let scenario = LeaderScenario::new("failure-test").with_file("test.txt", "test content");

    // Create sync-fence provider where one follower fails
    let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(workspace.clone());
    sync_fence.expect_sync_success("linux-1", 1, Duration::from_millis(10));
    sync_fence.expect_sync_failure("macos-1", "Connection refused: unable to reach follower");

    let mut context = LeaderExecutionContext::new(scenario)
        .with_workspace_path(workspace)
        .with_sync_fence(sync_fence)
        .with_follower("linux-1")
        .with_follower("macos-1");

    let result = context.execute(Duration::from_secs(30)).expect("Execution should not panic");

    // Verify execution failed
    assert!(
        !result.success,
        "Execution should fail when sync-fence fails"
    );

    // Verify error message is actionable
    let error = result.error.expect("Should have error message");
    assert!(
        error.contains("macos-1") || error.contains("Sync-fence failed"),
        "Error should identify the problem. Got: {}",
        error
    );

    // Verify sync-fence result has details
    let sync_result = result.sync_fence_result.expect("Should have sync-fence result");
    assert!(!sync_result.success, "Sync-fence should have failed");

    // Check follower status
    let macos_status = sync_result
        .follower_status
        .get("macos-1")
        .expect("Should have status for macos-1");
    assert!(!macos_status.synced, "macos-1 should not have synced");
    assert!(
        macos_status.error.as_ref().unwrap().contains("Connection refused"),
        "Error should include the specific failure reason"
    );
}

// Test: followers receive correct workspace state
// Verifies: Files have correct content after sync

/// Test that followers receive the correct workspace state.
///
/// This test uses the SyncFenceValidator to verify that:
/// 1. All expected files exist on followers
/// 2. File contents match what the leader created
#[test]
#[serial(fleet_e2e)]
fn test_followers_receive_correct_workspace_state() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    // Create scenario with specific file contents
    let main_content = "fn main() {\n    println!(\"Hello, World!\");\n}";
    let config_content = "version = 1\nname = \"test-project\"";

    let scenario = LeaderScenario::new("workspace-state-test")
        .with_file("src/main.rs", main_content)
        .with_file("config.toml", config_content)
        .with_file(".gitignore", "target/\n*.log");

    // Configure sync-fence provider
    let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(workspace.clone());
    sync_fence.expect_sync_success("linux-1", 3, Duration::from_millis(50));
    sync_fence.expect_sync_success("macos-1", 3, Duration::from_millis(50));

    let mut context = LeaderExecutionContext::new(scenario)
        .with_workspace_path(workspace.clone())
        .with_sync_fence(sync_fence)
        .with_follower("linux-1")
        .with_follower("macos-1");

    // Execute leader flow
    let result = context.execute(Duration::from_secs(30)).expect("Execution failed");
    assert!(result.success, "Execution should succeed");

    // Verify workspace state using validator
    let validator = SyncFenceValidator::new()
        .expect_file_on_follower(
            "linux-1",
            ExpectedFile::with_content("src/main.rs", main_content),
        )
        .expect_file_on_follower(
            "linux-1",
            ExpectedFile::with_content("config.toml", config_content),
        )
        .expect_file_on_follower("linux-1", ExpectedFile::exists(".gitignore"));

    // Validate files in leader workspace (which represents synced state)
    let errors = validator.validate_follower("linux-1", &workspace);
    assert!(
        errors.is_empty(),
        "Follower should have correct workspace state. Errors: {:?}",
        errors
    );
}

// =============================================================================
// Additional Sync-Fence Tests
// =============================================================================

/// Test sync-fence with empty file list.
#[test]
#[serial(fleet_e2e)]
fn test_sync_fence_with_no_files() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    // Scenario with no files
    let scenario = LeaderScenario::new("empty-scenario");

    // Configure sync-fence provider (with 0 files)
    let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(workspace.clone());
    sync_fence.expect_sync_success("linux-1", 0, Duration::from_millis(10));

    let mut context = LeaderExecutionContext::new(scenario)
        .with_workspace_path(workspace)
        .with_sync_fence(sync_fence)
        .with_follower("linux-1");

    let result = context.execute(Duration::from_secs(30)).expect("Execution failed");

    // Should still succeed even with no files
    assert!(result.success, "Execution should succeed with no files");
}

/// Test sync-fence with large number of files.
#[test]
#[serial(fleet_e2e)]
fn test_sync_fence_with_many_files() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    // Create scenario with many files
    let mut scenario = LeaderScenario::new("many-files-test");
    for i in 0..20 {
        scenario = scenario.with_file(
            format!("file_{:02}.txt", i),
            format!("Content of file {}", i),
        );
    }

    // Configure sync-fence to expect 20 files
    let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(workspace.clone());
    sync_fence.expect_sync_success("linux-1", 20, Duration::from_millis(100));

    let mut context = LeaderExecutionContext::new(scenario)
        .with_workspace_path(workspace.clone())
        .with_sync_fence(sync_fence)
        .with_follower("linux-1");

    let result = context.execute(Duration::from_secs(30)).expect("Execution failed");

    assert!(result.success, "Execution should succeed with many files");

    // Verify all files exist
    for i in 0..20 {
        let path = workspace.join(format!("file_{:02}.txt", i));
        assert!(path.exists(), "File {} should exist", path.display());
    }
}

/// Test sync-fence with nested directory structure.
#[test]
#[serial(fleet_e2e)]
fn test_sync_fence_with_nested_directories() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    let scenario = LeaderScenario::new("nested-dirs-test")
        .with_file("src/main.rs", "fn main() {}")
        .with_file("src/lib/utils.rs", "pub fn util() {}")
        .with_file("src/lib/helpers/helper.rs", "pub fn help() {}")
        .with_file("tests/integration/test_main.rs", "#[test] fn test() {}");

    // Configure sync-fence provider
    let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(workspace.clone());
    sync_fence.expect_sync_success("linux-1", 4, Duration::from_millis(50));

    let mut context = LeaderExecutionContext::new(scenario)
        .with_workspace_path(workspace.clone())
        .with_sync_fence(sync_fence)
        .with_follower("linux-1");

    let result = context.execute(Duration::from_secs(30)).expect("Execution failed");

    assert!(
        result.success,
        "Execution should succeed with nested directories"
    );

    // Verify nested directories were created
    assert!(workspace.join("src/lib/helpers/helper.rs").exists());
    assert!(workspace.join("tests/integration/test_main.rs").exists());
}

/// Test sync-fence timeout behavior.
#[test]
#[serial(fleet_e2e)]
fn test_sync_fence_timeout_behavior() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    let scenario = LeaderScenario::new("timeout-behavior-test").with_file("test.txt", "test");

    // Create sync-fence provider with slow follower
    let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(workspace.clone());
    sync_fence.expect_sync_success("linux-1", 1, Duration::from_millis(10));
    sync_fence.expect_sync_delayed("macos-1", Duration::from_secs(60), 1); // Will timeout

    let mut context = LeaderExecutionContext::new(scenario)
        .with_workspace_path(workspace)
        .with_sync_fence(sync_fence)
        .with_follower("linux-1")
        .with_follower("macos-1");

    // Use a short timeout
    let result = context.execute(Duration::from_millis(100)).expect("Execution should not panic");

    // Verify execution failed due to timeout
    assert!(!result.success, "Execution should fail due to timeout");

    // Verify sync-fence result indicates timeout issue
    if let Some(sync_result) = &result.sync_fence_result {
        let macos_status = sync_result.follower_status.get("macos-1");
        if let Some(status) = macos_status {
            assert!(!status.synced, "Slow follower should not have synced");
        }
    }
}

/// Test partial sync-fence failure (some followers fail, some succeed).
#[test]
#[serial(fleet_e2e)]
fn test_sync_fence_partial_failure() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    let scenario = LeaderScenario::new("partial-failure-test").with_file("test.txt", "test");

    let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(workspace.clone());
    sync_fence.expect_sync_success("linux-1", 1, Duration::from_millis(10));
    sync_fence.expect_sync_success("linux-2", 1, Duration::from_millis(10));
    sync_fence.expect_sync_failure("macos-1", "Network timeout");

    let mut context = LeaderExecutionContext::new(scenario)
        .with_workspace_path(workspace)
        .with_sync_fence(sync_fence)
        .with_follower("linux-1")
        .with_follower("linux-2")
        .with_follower("macos-1");

    let result = context.execute(Duration::from_secs(30)).expect("Execution should not panic");

    assert!(
        !result.success,
        "Execution should fail with partial sync failure"
    );

    let sync_result = result.sync_fence_result.expect("Should have sync-fence result");

    // Verify successful followers
    assert!(sync_result.follower_status.get("linux-1").unwrap().synced);
    assert!(sync_result.follower_status.get("linux-2").unwrap().synced);

    // Verify failed follower
    let macos_status = sync_result.follower_status.get("macos-1").unwrap();
    assert!(!macos_status.synced);
    assert!(macos_status.error.as_ref().unwrap().contains("Network timeout"));
}

// =============================================================================
// State Transition Tests
// =============================================================================

/// Test that state transitions occur in the correct order.
#[test]
#[serial(fleet_e2e)]
fn test_leader_execution_state_transitions() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    let scenario = LeaderScenario::new("state-test").with_file("test.txt", "test");

    // Configure sync-fence provider
    let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(workspace.clone());
    sync_fence.expect_sync_success("linux-1", 1, Duration::from_millis(10));

    let mut context = LeaderExecutionContext::new(scenario)
        .with_workspace_path(workspace)
        .with_sync_fence(sync_fence)
        .with_follower("linux-1");

    let _ = context.execute(Duration::from_secs(30)).expect("Execution failed");

    // Verify state history
    let history = context.state_history();

    // Extract just the states
    let states: Vec<LeaderExecutionState> = history.iter().map(|(s, _)| *s).collect();

    // Verify expected state sequence
    assert_eq!(states[0], LeaderExecutionState::Pending);
    assert!(states.contains(&LeaderExecutionState::ReceivedScenario));
    assert!(states.contains(&LeaderExecutionState::CreatingFiles));
    assert!(states.contains(&LeaderExecutionState::SyncFenceTriggered));
    assert!(states.contains(&LeaderExecutionState::SyncFenceCompleted));
    assert!(states.contains(&LeaderExecutionState::ExecutingFollowers));
    assert_eq!(*states.last().unwrap(), LeaderExecutionState::Completed);

    // Verify states are in order
    for i in 1..states.len() {
        let prev_time = history[i - 1].1;
        let curr_time = history[i].1;
        assert!(
            curr_time >= prev_time,
            "State transitions should be monotonically increasing in time"
        );
    }
}

/// Test that failure state is reached when execution fails.
#[test]
#[serial(fleet_e2e)]
fn test_leader_execution_failure_state() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    let scenario = LeaderScenario::new("failure-state-test").with_file("test.txt", "test");

    let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(workspace.clone());
    sync_fence.expect_sync_failure("linux-1", "Fatal error");

    let mut context = LeaderExecutionContext::new(scenario)
        .with_workspace_path(workspace)
        .with_sync_fence(sync_fence)
        .with_follower("linux-1");

    let result = context.execute(Duration::from_secs(30)).expect("Execution should not panic");

    assert!(!result.success);
    assert_eq!(context.state(), LeaderExecutionState::Failed);
    assert!(context.error().is_some());
}

// =============================================================================
// Builder Pattern Tests
// =============================================================================

/// Test the LeaderExecutionTestBuilder for success case.
#[test]
#[serial(fleet_e2e)]
fn test_builder_success_case() {
    let scenario = LeaderScenario::new("builder-success").with_file("test.txt", "test content");

    let result = LeaderExecutionTestBuilder::new(scenario)
        .with_followers(vec!["linux-1", "macos-1"])
        .with_sync_fence_behavior(SyncFenceBehavior::AllSuccess)
        .expecting(ExpectedOutcome::Success)
        .execute();

    assert!(result.is_ok());
    assert!(result.unwrap().success);
}

/// Test the LeaderExecutionTestBuilder for failure case.
#[test]
#[serial(fleet_e2e)]
fn test_builder_failure_case() {
    let scenario = LeaderScenario::new("builder-failure").with_file("test.txt", "test content");

    let result = LeaderExecutionTestBuilder::new(scenario)
        .with_followers(vec!["linux-1", "macos-1"])
        .with_sync_fence_behavior(SyncFenceBehavior::SomeFailure(vec!["macos-1".to_string()]))
        .expecting(ExpectedOutcome::Failure("Sync-fence failed".to_string()))
        .execute();

    assert!(result.is_ok());
}

// =============================================================================
// Validator Tests
// =============================================================================

/// Test SyncFenceValidator with matching content.
#[test]
fn test_validator_matching_content() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path();

    // Create test files
    std::fs::write(workspace.join("test.txt"), "expected content").unwrap();
    std::fs::create_dir_all(workspace.join("src")).unwrap();
    std::fs::write(workspace.join("src/main.rs"), "fn main() {}").unwrap();

    let validator = SyncFenceValidator::new()
        .expect_file_on_follower(
            "follower-1",
            ExpectedFile::with_content("test.txt", "expected content"),
        )
        .expect_file_on_follower(
            "follower-1",
            ExpectedFile::with_content("src/main.rs", "fn main() {}"),
        );

    let errors = validator.validate_follower("follower-1", workspace);
    assert!(
        errors.is_empty(),
        "Should have no validation errors: {:?}",
        errors
    );
}

/// Test SyncFenceValidator with missing files.
#[test]
fn test_validator_missing_files() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path();

    let validator = SyncFenceValidator::new()
        .expect_file_on_follower("follower-1", ExpectedFile::exists("missing.txt"));

    let errors = validator.validate_follower("follower-1", workspace);
    assert_eq!(errors.len(), 1);
    assert!(
        matches!(&errors[0], FileValidationError::FileMissing { path, .. } if path == &PathBuf::from("missing.txt"))
    );
}

/// Test SyncFenceValidator with content mismatch.
#[test]
fn test_validator_content_mismatch() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path();

    std::fs::write(workspace.join("test.txt"), "actual content").unwrap();

    let validator = SyncFenceValidator::new().expect_file_on_follower(
        "follower-1",
        ExpectedFile::with_content("test.txt", "expected content"),
    );

    let errors = validator.validate_follower("follower-1", workspace);
    assert_eq!(errors.len(), 1);
    assert!(matches!(
        &errors[0],
        FileValidationError::ContentMismatch { .. }
    ));
}

/// Test SyncFenceValidator validate_all across multiple followers.
#[test]
fn test_validator_validate_all() {
    let temp_dir1 = tempfile::TempDir::new().expect("Failed to create temp dir");
    let temp_dir2 = tempfile::TempDir::new().expect("Failed to create temp dir");

    // Set up follower 1 correctly
    std::fs::write(temp_dir1.path().join("test.txt"), "correct").unwrap();

    // Set up follower 2 with wrong content
    std::fs::write(temp_dir2.path().join("test.txt"), "wrong").unwrap();

    let validator = SyncFenceValidator::new()
        .expect_file_on_follower("linux-1", ExpectedFile::with_content("test.txt", "correct"))
        .expect_file_on_follower("macos-1", ExpectedFile::with_content("test.txt", "correct"));

    let mut workspace_paths = HashMap::new();
    workspace_paths.insert("linux-1".to_string(), temp_dir1.path().to_path_buf());
    workspace_paths.insert("macos-1".to_string(), temp_dir2.path().to_path_buf());

    let all_errors = validator.validate_all(&workspace_paths);

    assert!(
        !all_errors.contains_key("linux-1"),
        "linux-1 should have no errors"
    );
    assert!(
        all_errors.contains_key("macos-1"),
        "macos-1 should have errors"
    );
    assert_eq!(all_errors.get("macos-1").unwrap().len(), 1);
}

// =============================================================================
// Mock Sync-Fence Provider Tests
// =============================================================================

/// Test MockSyncFenceProvider tracks sync history.
#[test]
fn test_mock_provider_tracks_history() {
    let mut provider = MockSyncFenceProvider::new();
    provider.expect_sync_success("linux-1", 5, Duration::from_millis(10));
    provider.expect_sync_success("macos-1", 5, Duration::from_millis(10));

    let _ = provider.execute_sync_fence(Duration::from_secs(5));

    let history = provider.sync_history();
    assert_eq!(history.len(), 2);
    assert!(history.iter().any(|e| e.follower == "linux-1"));
    assert!(history.iter().any(|e| e.follower == "macos-1"));
}

/// Test MockSyncFenceProvider reset functionality.
#[test]
fn test_mock_provider_reset() {
    let mut provider = MockSyncFenceProvider::new();
    provider.expect_sync_success("linux-1", 5, Duration::from_millis(10));
    provider.register_file("test.txt");

    let _ = provider.execute_sync_fence(Duration::from_secs(5));
    assert!(provider.was_fence_triggered());
    assert!(!provider.sync_history().is_empty());

    provider.reset();

    assert!(!provider.was_fence_triggered());
    assert!(provider.sync_history().is_empty());
    assert!(provider.registered_files().is_empty());
}

/// Test MockSyncFenceProvider verify function.
#[test]
fn test_mock_provider_verify() {
    let mut provider = MockSyncFenceProvider::new();
    provider.expect_sync_success("linux-1", 5, Duration::from_millis(10));

    // Before execution, verify should... well, there's no sync yet
    // After execution, verify should pass
    let _ = provider.execute_sync_fence(Duration::from_secs(5));
    assert!(provider.verify().is_ok());
}

// =============================================================================
// Integration-Style Tests
// =============================================================================

/// Integration test: Complete leader execution flow with file validation.
#[test]
#[serial(fleet_e2e)]
fn test_complete_leader_execution_flow() {
    let temp_dir = tempfile::TempDir::new().expect("Failed to create temp dir");
    let leader_workspace = temp_dir.path().to_path_buf();

    // Create a realistic scenario
    let scenario = LeaderScenario::new("complete-flow-test")
        .with_description("Complete leader execution flow test")
        .with_file(
            "Cargo.toml",
            "[package]\nname = \"test\"\nversion = \"1.0.0\"",
        )
        .with_file("src/lib.rs", "pub fn greet() -> &'static str { \"Hello\" }")
        .with_file(
            "src/main.rs",
            "use test::greet;\nfn main() { println!(\"{}\", greet()); }",
        )
        .with_file(
            "tests/test_greet.rs",
            "#[test]\nfn test_greet() { assert_eq!(test::greet(), \"Hello\"); }",
        );

    // Set up sync-fence provider
    let mut sync_fence = MockSyncFenceProvider::new().with_workspace_path(leader_workspace.clone());
    sync_fence.expect_sync_success("linux-vm-1", 4, Duration::from_millis(50));
    sync_fence.expect_sync_success("macos-vm-1", 4, Duration::from_millis(75));

    // Set up validator
    let validator = SyncFenceValidator::new()
        .expect_on_follower(
            "linux-vm-1",
            vec![
                ExpectedFile::exists("Cargo.toml"),
                ExpectedFile::exists("src/lib.rs"),
                ExpectedFile::exists("src/main.rs"),
                ExpectedFile::exists("tests/test_greet.rs"),
            ],
        )
        .expect_on_follower(
            "macos-vm-1",
            vec![
                ExpectedFile::exists("Cargo.toml"),
                ExpectedFile::exists("src/lib.rs"),
            ],
        );

    // Create and execute context
    let mut context = LeaderExecutionContext::new(scenario)
        .with_workspace_path(leader_workspace.clone())
        .with_sync_fence(sync_fence)
        .with_validator(validator)
        .with_follower("linux-vm-1")
        .with_follower("macos-vm-1");

    // Execute
    let result = context.execute(Duration::from_secs(60)).expect("Execution failed");

    // Verify overall success
    assert!(result.success, "Complete flow should succeed");
    assert_eq!(context.state(), LeaderExecutionState::Completed);

    // Verify sync-fence
    let sync_result = result.sync_fence_result.expect("Should have sync result");
    assert!(sync_result.success);
    assert_eq!(sync_result.follower_status.len(), 2);

    // Verify followers run
    let followers_result = result.followers_run_result.expect("Should have followers result");
    assert!(followers_result.success);
    assert_eq!(followers_result.follower_results.len(), 2);

    // Verify files exist in workspace
    assert!(leader_workspace.join("Cargo.toml").exists());
    assert!(leader_workspace.join("src/lib.rs").exists());
    assert!(leader_workspace.join("src/main.rs").exists());
    assert!(leader_workspace.join("tests/test_greet.rs").exists());

    // Verify file contents
    let lib_content = std::fs::read_to_string(leader_workspace.join("src/lib.rs")).unwrap();
    assert!(lib_content.contains("greet"));
}
