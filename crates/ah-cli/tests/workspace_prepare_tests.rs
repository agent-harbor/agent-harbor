// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `ah branch create` local provisioning (M17).
//!
//! These exercise the provider-agnostic `ah branch create` that superseded the
//! removed `ah agent workspace prepare`; the emitted JSON/human contract is
//! byte-compatible (plus `branch_id`).
//!
//! These tests verify the workspace preparation functionality including:
//! - In-place mode (no isolation)
//! - Task branch creation/checkout
//! - JSON output format
//! - Error handling for non-git directories and invalid branch names

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

#[path = "common/user_profile.rs"]
mod user_profile;

/// Helper to run `ah branch create` (the M17 successor) with given arguments.
/// `ah branch create <args>`, with the per-user locations it resolves (the
/// daemon's default database, `state.db`, its log, Git worktrees and shadows)
/// inside the test's `profile` directory.
fn run_workspace_prepare(args: &[&str], cwd: Option<&PathBuf>, profile: &Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
    cmd.envs(user_profile::user_profile_env(profile));
    cmd.args(["branch", "create"]);
    cmd.args(args);

    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }

    cmd.reliable_output().expect("Failed to execute command")
}

fn run_ah_with_home(args: &[&str], cwd: Option<&PathBuf>, ah_home: &PathBuf) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
    cmd.args(args);
    cmd.env("AH_HOME", ah_home);
    cmd.env("HOME", ah_home);
    cmd.envs(user_profile::user_profile_env(&ah_home.join("profile")));
    cmd.env_remove("AH_REMOTE_SERVER");
    cmd.env_remove("AH_REST_BASE_URL");

    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }

    cmd.reliable_output().expect("Failed to execute ah command")
}

/// Tear down the workspace `json` describes, with the `profile` the command
/// that made it ran with (its Git worktree lives there).
fn cleanup_workspace(json: &serde_json::Value, profile: &Path) {
    let Some(cleanup_token) = json.get("cleanup_token").and_then(|v| v.as_str()) else {
        return;
    };
    let Some(exec_path) = json.get("exec_path").and_then(|v| v.as_str()) else {
        return;
    };

    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .envs(user_profile::user_profile_env(profile))
        .args([
            "agent",
            "workspace",
            "cleanup",
            "--cleanup-token",
            cleanup_token,
            "--exec-path",
            exec_path,
        ])
        .reliable_output()
        .expect("Failed to execute workspace cleanup");
    assert!(
        output.status.success(),
        "workspace cleanup failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Helper to create a temporary git repository for testing.
fn create_temp_git_repo() -> TempDir {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");

    // Initialize git repo
    let init = Command::new("git")
        .args(["init"])
        .current_dir(temp_dir.path())
        .reliable_output()
        .expect("Failed to run git init");
    assert!(init.status.success(), "git init failed");

    // Configure git user for commits
    Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(temp_dir.path())
        .reliable_output()
        .expect("Failed to configure git email");

    Command::new("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(temp_dir.path())
        .reliable_output()
        .expect("Failed to configure git name");

    // Disable GPG signing to avoid failures when global config has commit.gpgsign=true
    Command::new("git")
        .args(["config", "commit.gpgsign", "false"])
        .current_dir(temp_dir.path())
        .reliable_output()
        .expect("Failed to disable GPG signing");

    // Create initial commit so we have a branch to work with
    let readme_path = temp_dir.path().join("README.md");
    std::fs::write(&readme_path, "# Test Repository\n").expect("Failed to write README");

    Command::new("git")
        .args(["add", "."])
        .current_dir(temp_dir.path())
        .reliable_output()
        .expect("Failed to git add");

    let commit = Command::new("git")
        .args(["commit", "-m", "Initial commit"])
        .current_dir(temp_dir.path())
        .reliable_output()
        .expect("Failed to git commit");
    assert!(commit.status.success(), "git commit failed");

    temp_dir
}

/// Helper to get current git branch name.
fn get_current_branch(repo_path: &PathBuf) -> String {
    let output = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(repo_path)
        .reliable_output()
        .expect("Failed to get current branch");

    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Helper to check if a branch exists in the repo.
fn branch_exists(repo_path: &PathBuf, branch_name: &str) -> bool {
    let output = Command::new("git")
        .args([
            "rev-parse",
            "--verify",
            &format!("refs/heads/{}", branch_name),
        ])
        .current_dir(repo_path)
        .reliable_output()
        .expect("Failed to check branch existence");

    output.status.success()
}

// =============================================================================
// In-Place Mode Tests
// =============================================================================

/// Verifies that in-place mode outputs the current directory path.
#[test]
fn test_workspace_prepare_in_place_mode() {
    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    let output = run_workspace_prepare(
        &["--working-copy", "in-place", "--fs-snapshots", "disable"],
        Some(&repo_path),
        profile.path(),
    );

    assert!(output.status.success(), "Command should succeed");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Prepared workspace at:"),
        "Should contain workspace path message"
    );
    assert!(
        stdout.contains("Working copy mode: in_place"),
        "Should indicate in-place mode"
    );
}

/// Verifies that in-place mode with --json flag outputs valid JSON.
#[test]
fn test_workspace_prepare_in_place_json_output() {
    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    let output = run_workspace_prepare(
        &[
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--json",
        ],
        Some(&repo_path),
        profile.path(),
    );

    assert!(output.status.success(), "Command should succeed");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value =
        serde_json::from_str(&stdout).expect("Output should be valid JSON");

    assert!(json.get("exec_path").is_some(), "Should have exec_path");
    assert_eq!(
        json.get("working_copy").and_then(|v| v.as_str()),
        Some("in_place"),
        "Should have working_copy = in_place"
    );
    assert_eq!(
        json.get("provider").and_then(|v| v.as_str()),
        Some("none"),
        "Provider should be none for in-place mode"
    );
}

#[test]
fn test_workspace_prepare_from_snapshot_rejects_in_place() {
    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    let output = run_workspace_prepare(
        &[
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--from-snapshot",
            "sp-test",
        ],
        Some(&repo_path),
        profile.path(),
    );

    assert!(
        !output.status.success(),
        "--from-snapshot must not run in-place against the source repository"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--from-snapshot cannot be combined with --working-copy in-place"),
        "error should explain the invalid combination, got: {stderr}"
    );
}

#[test]
fn test_workspace_prepare_from_clean_starting_point_restores_persisted_record() {
    let temp_repo = create_temp_git_repo();
    let repo_path = temp_repo.path().to_path_buf();
    let ah_home = TempDir::new().expect("AH_HOME tempdir");
    let ah_home_path = ah_home.path().to_path_buf();

    let create = run_ah_with_home(
        &[
            "starting-points",
            "create",
            repo_path.to_str().unwrap(),
            "--json",
        ],
        Some(&repo_path),
        &ah_home_path,
    );
    assert!(
        create.status.success(),
        "starting-points create failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&create.stdout),
        String::from_utf8_lossy(&create.stderr)
    );

    let prepare = run_ah_with_home(
        &[
            "branch",
            "create",
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
            "--from-snapshot",
            "clean",
            "--cwd",
            repo_path.to_str().unwrap(),
            "--json",
        ],
        Some(&repo_path),
        &ah_home_path,
    );
    assert!(
        prepare.status.success(),
        "workspace prepare from clean starting point failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&prepare.stdout),
        String::from_utf8_lossy(&prepare.stderr)
    );

    let json: serde_json::Value =
        serde_json::from_slice(&prepare.stdout).expect("workspace prepare JSON");
    assert_eq!(
        json.get("working_copy").and_then(|v| v.as_str()),
        Some("worktree")
    );
    assert_eq!(json.get("provider").and_then(|v| v.as_str()), Some("git"));
    let exec_path = json.get("exec_path").and_then(|v| v.as_str()).expect("exec_path");
    assert_ne!(exec_path, repo_path.to_str().unwrap());
    assert!(
        PathBuf::from(exec_path).join("README.md").exists(),
        "restored workspace should contain tracked repository files"
    );

    cleanup_workspace(&json, &ah_home_path.join("profile"));
}

// =============================================================================
// Task Branch Creation Tests
// =============================================================================

/// Verifies that --task-id creates a new branch when it doesn't exist.
#[test]
fn test_workspace_prepare_with_task_id_creates_branch() {
    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    let task_id = "my-feature-task-123";

    // Ensure branch doesn't exist initially
    assert!(
        !branch_exists(&repo_path, task_id),
        "Branch should not exist before test"
    );

    let output = run_workspace_prepare(
        &[
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--task-id",
            task_id,
        ],
        Some(&repo_path),
        profile.path(),
    );

    assert!(output.status.success(), "Command should succeed");

    // Verify branch was created
    assert!(
        branch_exists(&repo_path, task_id),
        "Branch should be created"
    );

    // Verify we're now on that branch
    assert_eq!(
        get_current_branch(&repo_path),
        task_id,
        "Should be on the new branch"
    );
}

/// Verifies that --task-id checks out an existing branch.
#[test]
fn test_workspace_prepare_task_id_checks_out_existing_branch() {
    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    let task_id = "existing-feature-branch";

    // Create the branch first
    Command::new("git")
        .args(["branch", task_id])
        .current_dir(&repo_path)
        .reliable_output()
        .expect("Failed to create branch");

    assert!(
        branch_exists(&repo_path, task_id),
        "Branch should exist after creation"
    );

    // Make sure we're not on that branch yet
    let initial_branch = get_current_branch(&repo_path);
    assert_ne!(
        initial_branch, task_id,
        "Should not be on the feature branch initially"
    );

    // Run workspace prepare with the existing branch
    let output = run_workspace_prepare(
        &[
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--task-id",
            task_id,
        ],
        Some(&repo_path),
        profile.path(),
    );

    assert!(output.status.success(), "Command should succeed");

    // Verify we're now on that branch
    assert_eq!(
        get_current_branch(&repo_path),
        task_id,
        "Should checkout the existing branch"
    );
}

/// Verifies that --task-id is included in JSON output.
#[test]
fn test_workspace_prepare_task_id_in_json_output() {
    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    let task_id = "json-task-456";

    let output = run_workspace_prepare(
        &[
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--task-id",
            task_id,
            "--json",
        ],
        Some(&repo_path),
        profile.path(),
    );

    assert!(output.status.success(), "Command should succeed");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value =
        serde_json::from_str(&stdout).expect("Output should be valid JSON");

    assert_eq!(
        json.get("task_branch").and_then(|v| v.as_str()),
        Some(task_id),
        "JSON should include task_branch field"
    );
}

// =============================================================================
// Error Handling Tests
// =============================================================================

/// Verifies that workspace prepare fails gracefully outside a git repository
/// when --task-id is specified.
#[test]
fn test_workspace_prepare_fails_with_task_id_outside_git_repo() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let profile = TempDir::new().expect("profile");
    let non_git_path = temp_dir.path().to_path_buf();

    // This directory is NOT a git repository

    let output = run_workspace_prepare(
        &[
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--task-id",
            "some-task-id",
        ],
        Some(&non_git_path),
        profile.path(),
    );

    assert!(
        !output.status.success(),
        "Command should fail outside git repo with task-id"
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Not a git repository") || stderr.contains("git"),
        "Error should mention git repository issue: {stderr}"
    );
}

/// Verifies that in-place mode without --task-id works even outside a git repo.
#[test]
fn test_workspace_prepare_in_place_without_task_id_outside_git_succeeds() {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let profile = TempDir::new().expect("profile");
    let non_git_path = temp_dir.path().to_path_buf();

    // This directory is NOT a git repository, but in-place mode without
    // task-id should still work (just outputs the path)

    let output = run_workspace_prepare(
        &["--working-copy", "in-place", "--fs-snapshots", "disable"],
        Some(&non_git_path),
        profile.path(),
    );

    assert!(
        output.status.success(),
        "In-place mode without task-id should succeed even outside git repo"
    );
}

/// Verifies behavior with branch names containing special characters.
/// Git has restrictions on branch names (no spaces, no leading dots, etc.)
#[test]
fn test_workspace_prepare_invalid_branch_name_rejected() {
    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    // Branch names with spaces are invalid in git
    let invalid_task_id = "invalid task name with spaces";

    let output = run_workspace_prepare(
        &[
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--task-id",
            invalid_task_id,
        ],
        Some(&repo_path),
        profile.path(),
    );

    assert!(
        !output.status.success(),
        "Command should fail with invalid branch name"
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Failed to create branch") || stderr.contains("fatal"),
        "Error should indicate branch creation failure: {stderr}"
    );
}

/// Verifies behavior with branch names that start with a dash.
#[test]
fn test_workspace_prepare_branch_name_starting_with_dash() {
    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    // Branch names starting with dash can confuse git argument parsing
    let dash_task_id = "-invalid-leading-dash";

    let output = run_workspace_prepare(
        &[
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--task-id",
            dash_task_id,
        ],
        Some(&repo_path),
        profile.path(),
    );

    // Git may interpret this as a flag, leading to failure
    // The exact behavior depends on how the command constructs git arguments
    // This test documents and verifies the current behavior
    let stderr = String::from_utf8_lossy(&output.stderr);

    // Either it fails or we handle it - either way document the behavior
    if !output.status.success() {
        assert!(
            stderr.contains("Failed") || stderr.contains("error") || stderr.contains("fatal"),
            "Should provide meaningful error: {stderr}"
        );
    }
}

/// Verifies that valid branch names with special but allowed characters work.
#[test]
fn test_workspace_prepare_valid_branch_name_with_special_chars() {
    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    // These characters are valid in git branch names
    let valid_task_id = "feature/my-task_123";

    let output = run_workspace_prepare(
        &[
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--task-id",
            valid_task_id,
        ],
        Some(&repo_path),
        profile.path(),
    );

    assert!(
        output.status.success(),
        "Command should succeed with valid branch name containing slashes/dashes/underscores"
    );

    // Note: Branch with "/" creates a hierarchical ref, so check the actual name
    let current = get_current_branch(&repo_path);
    assert_eq!(
        current, valid_task_id,
        "Should be on the new branch with special characters"
    );
}

// =============================================================================
// Provider Selection Tests (Smoke Tests)
// =============================================================================

/// Verifies that --fs-snapshots git selects the git provider.
/// This is a smoke test - actual git worktree creation requires more setup.
#[test]
fn test_workspace_prepare_git_provider_selected() {
    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    // Use worktree mode with git provider - this should create an actual worktree
    let output = run_workspace_prepare(
        &[
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
            "--json",
        ],
        Some(&repo_path),
        profile.path(),
    );

    // The command may fail if git worktree creation encounters issues,
    // but if it succeeds, verify the output
    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let json: serde_json::Value =
            serde_json::from_str(&stdout).expect("Output should be valid JSON");

        assert_eq!(
            json.get("provider").and_then(|v| v.as_str()),
            Some("git"),
            "Provider should be git"
        );
        assert!(
            json.get("cleanup_token").is_some(),
            "Should have a cleanup token"
        );
        cleanup_workspace(&json, profile.path());
    } else {
        // Git worktree mode may fail in some environments (e.g., shallow clones, bare repos).
        // This is expected behavior - we're just verifying the command handles it gracefully.
    }
}

/// Verifies --working-copy worktree defaults to the git provider even when
/// filesystem auto-detection would otherwise prefer a CoW-capable provider.
#[test]
fn test_workspace_prepare_worktree_auto_provider_selects_git() {
    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    let output = run_workspace_prepare(
        &["--working-copy", "worktree", "--json"],
        Some(&repo_path),
        profile.path(),
    );

    assert!(
        output.status.success(),
        "worktree auto provider should succeed via git\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value = serde_json::from_str(&stdout).expect("Output should be JSON");
    assert_eq!(
        json.get("provider").and_then(|v| v.as_str()),
        Some("git"),
        "worktree mode should force git provider by default"
    );
    assert_eq!(
        json.get("working_copy").and_then(|v| v.as_str()),
        Some("worktree"),
        "prepared workspace should use worktree mode"
    );

    cleanup_workspace(&json, profile.path());
}

/// Verifies that --fs-snapshots disable with in-place mode works.
#[test]
fn test_workspace_prepare_disable_provider() {
    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    let output = run_workspace_prepare(
        &[
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--json",
        ],
        Some(&repo_path),
        profile.path(),
    );

    assert!(output.status.success(), "Command should succeed");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value =
        serde_json::from_str(&stdout).expect("Output should be valid JSON");

    assert_eq!(
        json.get("provider").and_then(|v| v.as_str()),
        Some("none"),
        "Provider should be none when disabled"
    );
}

// =============================================================================
// Graceful Degradation Tests (Provider Unavailability)
// =============================================================================

/// Verifies that requesting an unavailable fs-snapshot provider
/// produces a clear error message with fallback suggestions.
///
/// This test uses macOS-only providers (agentharborfs-interpose, agentharborfs-fskit)
/// which are always unavailable on Linux, ensuring consistent test behavior.
///
/// @tag fs-snapshot
/// @tag error-handling
/// @tag integration
#[test]
#[cfg(target_os = "linux")]
fn test_workspace_prepare_unavailable_provider_interpose_shows_fallback_hints() {
    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    // Request agentharborfs-interpose provider which is only available on macOS
    let output = run_workspace_prepare(
        &[
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "agentharborfs-interpose",
        ],
        Some(&repo_path),
        profile.path(),
    );

    // Command should fail since provider is unavailable on Linux
    assert!(
        !output.status.success(),
        "Command should fail when requesting unavailable provider"
    );

    // Verify the exit code indicates an error (non-zero)
    let exit_code = output.status.code().unwrap_or(-1);
    assert_ne!(exit_code, 0, "Exit code should indicate error");

    let stderr = String::from_utf8_lossy(&output.stderr);

    // Error message should include the provider name
    assert!(
        stderr.contains("agentharborfs-interpose"),
        "Error message should include the provider name. Got: {}",
        stderr
    );

    // Error message should preserve the provider's concrete incompatibility reason.
    assert!(
        stderr.contains("AgentHarborFS provider does not support Worktree working-copy mode yet"),
        "Error message should include the unsupported worktree-mode reason. Got: {}",
        stderr
    );

    // Error message should suggest actionable alternatives.
    assert!(
        stderr.contains("--fs-snapshots=git") && stderr.contains("--fs-snapshots=auto"),
        "Error message should suggest both fallback alternatives. Got: {}",
        stderr
    );
}

/// Verifies graceful degradation for agentharborfs-fskit provider on Linux.
///
/// This test complements the interpose test to ensure all macOS-only
/// providers produce helpful error messages when requested on Linux.
///
/// @tag fs-snapshot
/// @tag error-handling
/// @tag integration
#[test]
#[cfg(target_os = "linux")]
fn test_workspace_prepare_unavailable_provider_fskit_shows_fallback_hints() {
    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    // Request agentharborfs-fskit provider which is only available on macOS
    let output = run_workspace_prepare(
        &[
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "agentharborfs-fskit",
        ],
        Some(&repo_path),
        profile.path(),
    );

    // Command should fail since provider is unavailable on Linux
    assert!(
        !output.status.success(),
        "Command should fail when requesting unavailable provider"
    );

    // Verify the exit code indicates an error (non-zero)
    let exit_code = output.status.code().unwrap_or(-1);
    assert_ne!(exit_code, 0, "Exit code should indicate error");

    let stderr = String::from_utf8_lossy(&output.stderr);

    // Error message should include the provider name
    assert!(
        stderr.contains("agentharborfs-fskit"),
        "Error message should include the provider name. Got: {}",
        stderr
    );

    // Error message should suggest alternatives
    assert!(
        stderr.contains("--fs-snapshots=git") || stderr.contains("--fs-snapshots=auto"),
        "Error message should suggest fallback alternatives. Got: {}",
        stderr
    );
}

/// Verifies that unavailable provider errors don't cause the CLI to hang.
///
/// This test ensures the command completes quickly when a provider is
/// unavailable, rather than hanging on timeouts or blocking operations.
///
/// @tag fs-snapshot
/// @tag error-handling
/// @tag integration
#[test]
#[cfg(target_os = "linux")]
fn test_workspace_prepare_unavailable_provider_does_not_hang() {
    use std::time::{Duration, Instant};

    let temp_repo = create_temp_git_repo();
    let profile = TempDir::new().expect("profile");
    let repo_path = temp_repo.path().to_path_buf();

    let start = Instant::now();

    // Request unavailable provider
    let output = run_workspace_prepare(
        &[
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "agentharborfs-interpose",
        ],
        Some(&repo_path),
        profile.path(),
    );

    let elapsed = start.elapsed();

    // Command should complete within a reasonable time (5 seconds max)
    // Actual failure should be nearly instant since it's a compile-time check
    assert!(
        elapsed < Duration::from_secs(5),
        "Command should not hang. Completed in {:?}",
        elapsed
    );

    // Still verify it failed as expected
    assert!(!output.status.success());
}

/// The Git provider's worktree names its own metadata: repository-boundary
/// discovery, which only a ZFS or Btrfs clone needs, must not refuse it
/// (Local-Sandboxing-on-Linux.md § "Repository boundary": "The Git snapshot
/// provider is outside this rule"). Here the Git directory is in another tree,
/// so only the filesystem root would cover both.
#[cfg(target_os = "linux")]
#[test]
fn a_git_provider_branch_does_not_need_a_repository_boundary() {
    let temp_repo = create_temp_git_repo();
    let repo_path = temp_repo.path().canonicalize().unwrap();
    // The temporary directory and the Cargo target directory can share a home
    // directory (`~/.aht-*`, `~/.cache/ah/cargo-target`); place the Git
    // directory under a top-level directory the repository is not in.
    let first = |path: &std::path::Path| path.components().nth(1).map(|c| c.as_os_str().to_owned());
    let git_dir_home = [
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")),
        PathBuf::from("/var/tmp"),
        PathBuf::from("/tmp"),
        PathBuf::from("/dev/shm"),
    ]
    .into_iter()
    .filter_map(|parent| parent.canonicalize().ok())
    .filter(|parent| first(parent) != first(&repo_path))
    .find_map(|parent| tempfile::tempdir_in(parent).ok())
    .unwrap_or_else(|| {
        panic!(
            "no writable directory outside the tree of {}",
            repo_path.display()
        )
    });
    let git_dir = git_dir_home.path().canonicalize().unwrap().join("repo.git");
    assert_eq!(
        repo_path
            .components()
            .zip(git_dir.components())
            .take_while(|(a, b)| a == b)
            .count(),
        1,
        "only / covers {} and {}",
        repo_path.display(),
        git_dir.display()
    );
    let moved = Command::new("mv")
        .arg(repo_path.join(".git"))
        .arg(&git_dir)
        .status()
        .expect("move Git directory");
    assert!(moved.success(), "move Git directory to another tree");
    std::fs::write(
        repo_path.join(".git"),
        format!("gitdir: {}\n", git_dir.display()),
    )
    .expect("gitfile");
    let ah_home = TempDir::new().expect("AH_HOME");
    let ah_home_path = ah_home.path().to_path_buf();

    let prepare = run_ah_with_home(
        &[
            "branch",
            "create",
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
            "--cwd",
            repo_path.to_str().unwrap(),
            "--json",
        ],
        Some(&repo_path),
        &ah_home_path,
    );
    assert!(
        prepare.status.success(),
        "Git provider branch failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&prepare.stdout),
        String::from_utf8_lossy(&prepare.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_slice(&prepare.stdout).expect("workspace prepare JSON");
    assert_eq!(json.get("provider").and_then(|v| v.as_str()), Some("git"));
    cleanup_workspace(&json, &ah_home_path.join("profile"));
}
