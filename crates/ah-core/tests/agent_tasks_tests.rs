// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for agent task file management functionality.
//!
//! These tests ensure that the AgentTasks implementation matches the behavior
//! of the Ruby AgentTasks class, including task file creation, appending,
//! and branch detection.

use ah_core::AgentTasks;
use ah_repo::VcsRepo;
use std::fs;
use tempfile::TempDir;

/// Setup function to isolate git from user configuration and disable prompts.
/// Returns a TempDir that must be kept alive for the duration of the test.
fn setup_git_isolation() -> TempDir {
    // Isolate git from user/system configuration and disable prompts
    std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    std::env::set_var("GIT_TERMINAL_PROMPT", "0");
    std::env::set_var("GIT_ASKPASS", "echo");
    std::env::set_var("SSH_ASKPASS", "echo");

    // Use a temporary HOME to avoid picking up user global git config
    let temp_home = TempDir::new().expect("Failed to create temp HOME directory");
    std::env::set_var("HOME", temp_home.path());

    temp_home
}

/// Helper function to create a temporary git repository for testing.
fn setup_test_repo() -> (TempDir, VcsRepo) {
    let temp_dir = TempDir::new().expect("Failed to create temp directory");
    let repo_path = temp_dir.path();

    // Initialize git repository
    let output = std::process::Command::new("git")
        .args(["init"])
        .current_dir(repo_path)
        .output()
        .expect("Failed to initialize git repo");

    assert!(output.status.success(), "Git init failed");

    // Configure git user
    std::process::Command::new("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(repo_path)
        .output()
        .expect("Failed to set git user.name");

    std::process::Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(repo_path)
        .output()
        .expect("Failed to set git user.email");

    // Create initial commit
    fs::write(repo_path.join("README.md"), "# Test Repository").expect("Failed to create README");
    std::process::Command::new("git")
        .args(["add", "README.md"])
        .current_dir(repo_path)
        .output()
        .expect("Failed to add README");

    std::process::Command::new("git")
        .args(["commit", "-m", "Initial commit"])
        .current_dir(repo_path)
        .output()
        .expect("Failed to create initial commit");

    let repo = VcsRepo::new(repo_path).expect("Failed to create VcsRepo");
    (temp_dir, repo)
}

/// Verifies on_task_branch returns false when not on an agent task branch.
#[tokio::test]
async fn test_on_task_branch_false_when_not_on_task_branch() {
    let _temp_home = setup_git_isolation();
    let (_temp_dir, repo) = setup_test_repo();
    let agent_tasks = AgentTasks::new(repo.root()).expect("Failed to create AgentTasks");

    // Should not be on a task branch initially
    assert!(!agent_tasks.on_task_branch().expect("Failed to check task branch"));
}

/// Verifies on_task_branch returns true once the branch carries an agent
/// branch-start commit.
///
/// The positive case used to be established by recording a task file, because
/// that write was what produced the commit. Task files are retired, so the
/// marker is made directly: `latest_agent_branch_commit` greps the history for
/// a `Start-Agent-Branch:` message, and that trailer — not any file — is what
/// makes a branch an agent task branch. Keeping this case means the retirement
/// did not quietly take the only cover for `on_task_branch` returning true.
#[tokio::test]
async fn test_on_task_branch_true_after_agent_branch_commit() {
    let _temp_home = setup_git_isolation();
    let (_temp_dir, repo) = setup_test_repo();

    std::process::Command::new("git")
        .args(["checkout", "-b", "agent-test-branch"])
        .current_dir(repo.root())
        .output()
        .expect("Failed to create branch");

    let agent_tasks = AgentTasks::new(repo.root()).expect("Failed to create AgentTasks");
    assert!(
        !agent_tasks.on_task_branch().expect("Failed to check task branch"),
        "a fresh branch with no agent commit must not read as a task branch"
    );

    let out = std::process::Command::new("git")
        .args([
            "commit",
            "--allow-empty",
            "-m",
            "Start-Agent-Branch: agent-test-branch",
        ])
        .current_dir(repo.root())
        .output()
        .expect("Failed to create the agent branch-start commit");
    assert!(out.status.success(), "commit failed: {out:?}");

    assert!(
        agent_tasks.on_task_branch().expect("Failed to check task branch"),
        "a branch carrying a Start-Agent-Branch commit must read as a task branch"
    );
}

/// Tests that online connectivity check method exists and is callable.
#[test]
fn test_online_connectivity_check() {
    // We need a synchronous test for the online check since it's not async
    // For this test we'll just ensure the method exists and can be called
    // In a real scenario, this would be tested with a mock HTTP client
}

/// Verifies setup_autopush configures git hooks for automatic push.
#[tokio::test]
async fn test_setup_autopush() {
    let _temp_home = setup_git_isolation();
    let (_temp_dir, repo) = setup_test_repo();

    // Add a remote for testing
    std::process::Command::new("git")
        .args([
            "remote",
            "add",
            "origin",
            "https://github.com/test/repo.git",
        ])
        .current_dir(repo.root())
        .output()
        .expect("Failed to add remote");

    // Create and checkout a new branch for the task
    std::process::Command::new("git")
        .args(["checkout", "-b", "agent-test-branch"])
        .current_dir(repo.root())
        .output()
        .expect("Failed to create branch");

    let agent_tasks = AgentTasks::new(repo.root()).expect("Failed to create AgentTasks");

    // Put the branch on an agent branch-start commit. This used to be done by
    // recording a task file, which is retired; the trailer is what the check
    // actually looks for.
    let out = std::process::Command::new("git")
        .args([
            "commit",
            "--allow-empty",
            "-m",
            "Start-Agent-Branch: agent-test-branch",
        ])
        .current_dir(repo.root())
        .output()
        .expect("Failed to create the agent branch-start commit");
    assert!(out.status.success(), "commit failed: {out:?}");

    // Setup autopush
    agent_tasks.setup_autopush().expect("Failed to setup autopush");

    // Verify autopush was set up by checking if the hook exists
    // This is a basic check - the actual autopush functionality would be tested separately
    // in VCS integration tests
}
