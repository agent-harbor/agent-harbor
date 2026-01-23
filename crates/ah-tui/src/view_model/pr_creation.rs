// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! PR Creation Module - Handles GitHub Pull Request creation for kept tasks
//!
//! This module provides async functionality to create GitHub Pull Requests
//! when a user clicks the "Keep" button on a task card. It handles:
//! - Creating a branch named after the task ID
//! - Pushing the branch to the remote
//! - Creating a PR using the `gh` CLI in non-interactive mode
//!
//! ## Prerequisites
//!
//! - `gh` CLI must be installed and authenticated (`gh auth login`)
//! - Repository must have a configured remote
//! - User must have push permissions to the repository

use std::path::Path;
use thiserror::Error;
use tokio::process::Command;
use tracing::{debug, error, info, warn};

/// Errors that can occur during PR creation
#[derive(Debug, Error, Clone, PartialEq)]
pub enum PrCreationError {
    /// The `gh` CLI tool is not installed or not in PATH
    #[error(
        "GitHub CLI not installed. Install it from https://cli.github.com/ and run `gh auth login`"
    )]
    GhNotInstalled,

    /// The user is not authenticated with GitHub
    #[error("Not authenticated with GitHub. Run `gh auth login` to authenticate")]
    NotAuthenticated,

    /// Failed to create the branch
    #[error("Failed to create branch '{branch}': {message}")]
    BranchCreationFailed { branch: String, message: String },

    /// The branch already exists
    #[error("Branch '{0}' already exists. A PR may have already been created for this task")]
    BranchAlreadyExists(String),

    /// Failed to push the branch to the remote
    #[error("Failed to push branch to remote: {0}")]
    PushFailed(String),

    /// Failed to create the pull request
    #[error("Failed to create pull request: {0}")]
    PrCreationFailed(String),

    /// Failed to parse the PR URL from gh output
    #[error("Failed to parse PR URL from output: {0}")]
    InvalidPrUrl(String),

    /// The working directory is not a git repository
    #[error("Not a git repository: {0}")]
    NotAGitRepository(String),

    /// IO error during command execution
    #[error("Command execution failed: {0}")]
    IoError(String),

    /// No remote configured for the repository
    #[error("No remote configured. Please add a remote with `git remote add origin <url>`")]
    NoRemoteConfigured,

    /// Failed to stage files
    #[error("Failed to stage files: {0}")]
    StageFailed(String),

    /// Failed to commit changes
    #[error("Failed to commit changes: {0}")]
    CommitFailed(String),
}

/// Result of a successful PR creation
#[derive(Debug, Clone, PartialEq)]
pub struct PrCreationResult {
    /// The PR number (e.g., 123)
    pub pr_number: u32,
    /// The full PR URL (e.g., https://github.com/owner/repo/pull/123)
    pub pr_url: String,
    /// The branch name that was created
    pub branch_name: String,
}

/// Status updates during PR creation process
#[derive(Debug, Clone, PartialEq)]
pub enum PrCreationStatus {
    /// Starting the PR creation process
    Starting,
    /// Creating a new branch
    CreatingBranch,
    /// Staging and committing changes
    CommittingChanges,
    /// Pushing the branch to the remote
    PushingBranch,
    /// Creating the pull request via `gh pr create`
    CreatingPr,
    /// PR creation completed successfully
    Completed(PrCreationResult),
    /// PR creation failed with an error
    Failed(PrCreationError),
}

/// Check if the `gh` CLI is installed and authenticated
///
/// Returns Ok(()) if `gh` is available and authenticated, otherwise returns an error.
pub async fn check_gh_prerequisites(working_dir: &Path) -> Result<(), PrCreationError> {
    debug!(working_dir = %working_dir.display(), "Checking gh CLI prerequisites");

    // Check if gh is installed
    debug!("Running: gh --version");
    let gh_version = Command::new("gh")
        .arg("--version")
        .current_dir(working_dir)
        .output()
        .await
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                error!("gh CLI not found in PATH");
                PrCreationError::GhNotInstalled
            } else {
                error!(error = %e, "Failed to run gh --version");
                PrCreationError::IoError(e.to_string())
            }
        })?;

    if !gh_version.status.success() {
        error!("gh --version failed with non-zero exit code");
        return Err(PrCreationError::GhNotInstalled);
    }

    let version_output = String::from_utf8_lossy(&gh_version.stdout);
    debug!(version = %version_output.trim(), "gh CLI version detected");

    // Check if authenticated
    debug!("Running: gh auth status");
    let auth_status = Command::new("gh")
        .args(["auth", "status"])
        .current_dir(working_dir)
        .output()
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to run gh auth status");
            PrCreationError::IoError(e.to_string())
        })?;

    if !auth_status.status.success() {
        let stderr = String::from_utf8_lossy(&auth_status.stderr);
        warn!(stderr = %stderr, "gh auth status returned non-zero");
        if stderr.contains("not logged") || stderr.contains("authentication") {
            error!("User is not authenticated with GitHub CLI");
            return Err(PrCreationError::NotAuthenticated);
        }
    }

    info!("gh CLI prerequisites verified successfully");
    Ok(())
}

/// Check if a git remote is configured
async fn check_remote_exists(working_dir: &Path) -> Result<String, PrCreationError> {
    debug!(working_dir = %working_dir.display(), "Checking for git remote 'origin'");
    debug!("Running: git remote get-url origin");

    let output = Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(working_dir)
        .output()
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to run git remote get-url");
            PrCreationError::IoError(e.to_string())
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        error!(stderr = %stderr, "No remote 'origin' configured");
        return Err(PrCreationError::NoRemoteConfigured);
    }

    let remote_url = String::from_utf8_lossy(&output.stdout).trim().to_string();
    info!(remote_url = %remote_url, "Git remote 'origin' found");
    Ok(remote_url)
}

/// Create a new branch with the given name
///
/// # Arguments
/// * `working_dir` - The git repository directory
/// * `branch_name` - The name for the new branch (typically the task ID)
async fn create_branch(working_dir: &Path, branch_name: &str) -> Result<(), PrCreationError> {
    info!(branch = %branch_name, working_dir = %working_dir.display(), "Creating new git branch");
    debug!("Running: git checkout -b {}", branch_name);

    let output = Command::new("git")
        .args(["checkout", "-b", branch_name])
        .current_dir(working_dir)
        .output()
        .await
        .map_err(|e| {
            error!(error = %e, branch = %branch_name, "Failed to run git checkout -b");
            PrCreationError::IoError(e.to_string())
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        debug!(stderr = %stderr, stdout = %stdout, "git checkout -b failed");

        // Check for "already exists" error
        if stderr.contains("already exists") {
            warn!(branch = %branch_name, "Branch already exists");
            return Err(PrCreationError::BranchAlreadyExists(
                branch_name.to_string(),
            ));
        }

        error!(branch = %branch_name, stderr = %stderr, "Failed to create branch");
        return Err(PrCreationError::BranchCreationFailed {
            branch: branch_name.to_string(),
            message: stderr.to_string(),
        });
    }

    info!(branch = %branch_name, "Successfully created and checked out branch");
    Ok(())
}

/// Stage all files and create a commit
///
/// # Arguments
/// * `working_dir` - The git repository directory
/// * `commit_message` - The commit message to use
async fn stage_and_commit(working_dir: &Path, commit_message: &str) -> Result<(), PrCreationError> {
    info!(working_dir = %working_dir.display(), "Staging all files");
    debug!("Running: git add .");

    // Stage all files
    let add_output = Command::new("git")
        .args(["add", "."])
        .current_dir(working_dir)
        .output()
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to run git add");
            PrCreationError::IoError(e.to_string())
        })?;

    if !add_output.status.success() {
        let stderr = String::from_utf8_lossy(&add_output.stderr);
        error!(stderr = %stderr, "Failed to stage files");
        return Err(PrCreationError::StageFailed(stderr.to_string()));
    }

    info!("Files staged successfully");

    // Create commit
    info!(commit_message = %commit_message, "Creating commit");
    debug!("Running: git commit --no-verify -m '{}'", commit_message);

    let commit_output = Command::new("git")
        .args(["commit", "--no-verify", "-m", commit_message])
        .current_dir(working_dir)
        .output()
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to run git commit");
            PrCreationError::IoError(e.to_string())
        })?;

    if !commit_output.status.success() {
        let stderr = String::from_utf8_lossy(&commit_output.stderr);
        let stdout = String::from_utf8_lossy(&commit_output.stdout);
        debug!(stderr = %stderr, stdout = %stdout, "git commit output");

        // Check if there's nothing to commit (not an error in our case)
        if stderr.contains("nothing to commit") || stdout.contains("nothing to commit") {
            info!("No changes to commit, continuing with push");
            return Ok(());
        }

        error!(stderr = %stderr, "Failed to create commit");
        return Err(PrCreationError::CommitFailed(stderr.to_string()));
    }

    let stdout = String::from_utf8_lossy(&commit_output.stdout);
    info!(output = %stdout.trim(), "Commit created successfully");
    Ok(())
}

/// Push the current branch to the remote with upstream tracking
///
/// # Arguments
/// * `working_dir` - The git repository directory
/// * `branch_name` - The branch name to push
async fn push_branch(working_dir: &Path, branch_name: &str) -> Result<(), PrCreationError> {
    info!(branch = %branch_name, "Pushing branch to remote origin");
    debug!("Running: git push --set-upstream origin {}", branch_name);

    let output = Command::new("git")
        .args(["push", "--set-upstream", "origin", branch_name])
        .current_dir(working_dir)
        .env("PRE_COMMIT_ALLOW_NO_CONFIG", "1")
        .output()
        .await
        .map_err(|e| {
            error!(error = %e, branch = %branch_name, "Failed to run git push");
            PrCreationError::IoError(e.to_string())
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        debug!(stderr = %stderr, stdout = %stdout, "git push failed");
        error!(branch = %branch_name, stderr = %stderr, "Failed to push branch to remote");
        return Err(PrCreationError::PushFailed(stderr.to_string()));
    }

    info!("Pushed branch to remote: {}", branch_name);
    Ok(())
}

/// Create a pull request using the `gh` CLI
///
/// # Arguments
/// * `working_dir` - The git repository directory
/// * `title` - The PR title
/// * `body` - The PR body/description
/// * `head_branch` - The branch containing the changes (task ID branch)
/// * `base_branch` - The branch to merge into
async fn create_pr_with_gh(
    working_dir: &Path,
    title: &str,
    body: &str,
    head_branch: &str,
    base_branch: &str,
) -> Result<(u32, String), PrCreationError> {
    info!(
        head_branch = %head_branch,
        base_branch = %base_branch,
        title = %title,
        "Creating pull request via gh CLI"
    );
    debug!(
        "Running: gh pr create --title '{}' --body '...' --head {} --base {}",
        title, head_branch, base_branch
    );
    debug!(pr_body = %body, "Full PR body content");

    let output = Command::new("gh")
        .args([
            "pr",
            "create",
            "--title",
            title,
            "--body",
            body,
            "--head",
            head_branch,
            "--base",
            base_branch,
        ])
        .current_dir(working_dir)
        .output()
        .await
        .map_err(|e| {
            error!(error = %e, "Failed to run gh pr create");
            PrCreationError::IoError(e.to_string())
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        debug!(stderr = %stderr, stdout = %stdout, "gh pr create failed");
        error!(stderr = %stderr, "Failed to create pull request");
        return Err(PrCreationError::PrCreationFailed(stderr.to_string()));
    }

    // Parse the PR URL from stdout
    // Expected format: https://github.com/owner/repo/pull/123
    let pr_url = String::from_utf8_lossy(&output.stdout).trim().to_string();
    debug!(pr_url = %pr_url, "Received PR URL from gh");

    let pr_number = parse_pr_number_from_url(&pr_url)?;

    info!(pr_number = %pr_number, pr_url = %pr_url, "Successfully created pull request");
    Ok((pr_number, pr_url))
}

/// Parse the PR number from a GitHub PR URL
///
/// # Arguments
/// * `url` - The PR URL (e.g., https://github.com/owner/repo/pull/123)
///
/// # Returns
/// The PR number as u32
fn parse_pr_number_from_url(url: &str) -> Result<u32, PrCreationError> {
    // URL format: https://github.com/owner/repo/pull/123
    url.rsplit('/')
        .next()
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| PrCreationError::InvalidPrUrl(url.to_string()))
}

/// Format a PR title from the task description
///
/// Takes the first line of the description, truncated to 72 characters.
pub fn format_pr_title(description: &str) -> String {
    let first_line = description.lines().next().unwrap_or(description).trim();

    if first_line.len() > 72 {
        format!("{}...", &first_line[..69])
    } else {
        first_line.to_string()
    }
}

/// Format a PR body from the task description
///
/// Creates a markdown-formatted PR body with the full description.
pub fn format_pr_body(description: &str) -> String {
    format!(
        "## Summary\n\n{}\n\n---\n🤖 Created by Agent Harbor",
        description.trim()
    )
}

/// Create a pull request for a task
///
/// This is the main entry point for PR creation. It:
/// 1. Validates prerequisites (gh installed, authenticated, remote exists)
/// 2. Creates a branch named after the task ID
/// 3. Pushes the branch to the remote
/// 4. Creates a PR using the gh CLI
///
/// # Arguments
/// * `working_dir` - The git repository working directory
/// * `task_id` - The task ID (used as the branch name)
/// * `base_branch` - The original branch to merge into
/// * `description` - The task description (used for PR title and body)
/// * `status_callback` - Optional callback for status updates
///
/// # Returns
/// `Ok(PrCreationResult)` on success, `Err(PrCreationError)` on failure
pub async fn create_pr_for_task<F>(
    working_dir: &Path,
    task_id: &str,
    base_branch: &str,
    description: &str,
    mut status_callback: F,
) -> Result<PrCreationResult, PrCreationError>
where
    F: FnMut(PrCreationStatus),
{
    info!(
        task_id = %task_id,
        base_branch = %base_branch,
        working_dir = %working_dir.display(),
        "Starting PR creation workflow for task"
    );
    debug!(description = %description, "Task description for PR");

    status_callback(PrCreationStatus::Starting);

    // Check prerequisites
    info!("Step 1/5: Checking prerequisites (gh CLI and remote)");
    check_gh_prerequisites(working_dir).await?;
    check_remote_exists(working_dir).await?;
    info!("Prerequisites check passed");

    // Create branch
    info!("Step 2/5: Creating branch");
    status_callback(PrCreationStatus::CreatingBranch);
    create_branch(working_dir, task_id).await?;

    // Stage and commit changes
    info!("Step 3/5: Staging and committing changes");
    status_callback(PrCreationStatus::CommittingChanges);
    let commit_message = "Commit created from the TUI";
    stage_and_commit(working_dir, commit_message).await?;

    // Push branch
    info!("Step 4/5: Pushing branch to remote");
    status_callback(PrCreationStatus::PushingBranch);
    push_branch(working_dir, task_id).await?;

    // Create PR
    info!("Step 5/5: Creating pull request");
    status_callback(PrCreationStatus::CreatingPr);
    let title = format_pr_title(description);
    let body = format_pr_body(description);
    debug!(pr_title = %title, "Formatted PR title");
    let (pr_number, pr_url) =
        create_pr_with_gh(working_dir, &title, &body, task_id, base_branch).await?;

    let result = PrCreationResult {
        pr_number,
        pr_url: pr_url.clone(),
        branch_name: task_id.to_string(),
    };

    status_callback(PrCreationStatus::Completed(result.clone()));

    info!(
        task_id = %task_id,
        pr_number = %pr_number,
        pr_url = %pr_url,
        branch = %task_id,
        "PR creation workflow completed successfully"
    );

    // let result = PrCreationResult {
    //     pr_number: 5,
    //     pr_url: "a".to_string(),
    //     branch_name: "a".to_string(),
    // };
    Ok(result)
}

/// Simplified version of create_pr_for_task without status callback
///
/// Use this when you don't need status updates during the process.
pub async fn create_pr_for_task_simple(
    working_dir: &Path,
    task_id: &str,
    base_branch: &str,
    description: &str,
) -> Result<PrCreationResult, PrCreationError> {
    create_pr_for_task(working_dir, task_id, base_branch, description, |_| {}).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_pr_number_from_url() {
        assert_eq!(
            parse_pr_number_from_url("https://github.com/owner/repo/pull/123").unwrap(),
            123
        );
        assert_eq!(
            parse_pr_number_from_url("https://github.com/org/project/pull/1").unwrap(),
            1
        );
        assert_eq!(
            parse_pr_number_from_url("https://github.com/user/repo/pull/99999").unwrap(),
            99999
        );
    }

    #[test]
    fn test_parse_pr_number_from_invalid_url() {
        assert!(parse_pr_number_from_url("not a url").is_err());
        assert!(parse_pr_number_from_url("https://github.com/owner/repo").is_err());
        assert!(parse_pr_number_from_url("https://github.com/owner/repo/pull/").is_err());
    }

    #[test]
    fn test_format_pr_title_short() {
        let description = "Fix the bug in login form";
        assert_eq!(format_pr_title(description), "Fix the bug in login form");
    }

    #[test]
    fn test_format_pr_title_multiline() {
        let description = "Fix the bug\n\nThis is a longer description\nwith multiple lines";
        assert_eq!(format_pr_title(description), "Fix the bug");
    }

    #[test]
    fn test_format_pr_title_truncation() {
        let description = "This is a very long title that exceeds the maximum length of seventy-two characters and should be truncated";
        let title = format_pr_title(description);
        assert!(title.len() <= 72);
        assert!(title.ends_with("..."));
    }

    #[test]
    fn test_format_pr_body() {
        let description = "Fix the bug in login form";
        let body = format_pr_body(description);
        assert!(body.contains("## Summary"));
        assert!(body.contains("Fix the bug in login form"));
        assert!(body.contains("🤖 Created by Agent Harbor"));
    }
}
