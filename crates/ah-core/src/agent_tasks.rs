// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent task file management and operations.
//!
//! This module provides functionality for managing agent task files in VCS repositories,
//! including creating initial tasks, appending follow-up tasks, and detecting task branches.
//! This is a direct port of the Ruby AgentTasks class functionality.

use ah_repo::{VcsRepo, VcsResult};
use std::path::Path;

/// Agent branch operations on a VCS repository.
///
/// This used to own the `.agents/tasks/YYYY/MM/` task files as well — recording
/// an initial task, appending follow-ups after a `--- FOLLOW UP TASK ---`
/// delimiter, and reading them back for workflow expansion. That record is now
/// kept by the milestone files and the sessions' AHR records, so the files were
/// a second, weaker copy of the same history and have been retired. What remains
/// is the branch and push handling, which is still how a task gets somewhere to
/// run.
#[derive(Debug)]
pub struct AgentTasks {
    /// The VCS repository this AgentTasks instance operates on.
    repo: VcsRepo,
}

impl AgentTasks {
    /// Create a new AgentTasks instance for the repository at the given path.
    ///
    /// # Arguments
    /// * `path_in_repo` - Path within or to a VCS repository. Defaults to current directory.
    ///
    /// # Errors
    /// Returns an error if the path is not within a VCS repository.
    pub fn new<P: AsRef<Path>>(path_in_repo: P) -> VcsResult<Self> {
        let repo = VcsRepo::new(path_in_repo)?;
        Ok(Self { repo })
    }

    /// Check if the current branch is an agent task branch.
    ///
    /// # Returns
    /// `true` if the current branch is an agent task branch, `false` otherwise.
    pub fn on_task_branch(&self) -> VcsResult<bool> {
        match self.repo.latest_agent_branch_commit() {
            Ok(commit) => Ok(!commit.is_empty()),
            Err(_) => Ok(false),
        }
    }

    /// Check if the system has internet connectivity.
    ///
    /// Uses Google's connectivity check service to determine if internet access is available.
    ///
    /// # Returns
    /// `true` if internet is available, `false` otherwise.
    pub fn online(&self) -> bool {
        // Use Google's connectivity check service - a lightweight endpoint designed for connectivity testing
        // This service is globally distributed and operated by Google, making it highly reliable
        // Reference: https://developers.google.com/speed/public-dns/docs/doh
        let agent = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(3)).build();

        match agent.get("http://connectivitycheck.gstatic.com/generate_204").call() {
            Ok(response) => response.status() == 204,
            Err(_) => false,
        }
    }

    /// Set up autopush for the current task branch.
    ///
    /// Extracts the target remote and branch information from the initial task commit
    /// message and configures autopush.
    ///
    /// # Errors
    /// Returns an error if not on a task branch, or if commit message parsing fails.
    pub fn setup_autopush(&self) -> VcsResult<()> {
        let first_commit_hash = self.repo.latest_agent_branch_commit()?;
        if first_commit_hash.is_empty() {
            return Err(ah_repo::VcsError::Other(
                "Error: Could not find first commit in current branch".into(),
            ));
        }

        let commit_msg = self.repo.commit_message(&first_commit_hash)?;
        let commit_msg = match commit_msg {
            Some(msg) => msg,
            None => {
                return Err(ah_repo::VcsError::Other(
                    "Error: Could not retrieve commit message from first commit".into(),
                ));
            }
        };

        let remote_match = commit_msg
            .lines()
            .find(|line| line.starts_with("Target-Remote:"))
            .and_then(|line| line.strip_prefix("Target-Remote:").map(str::trim));

        let target_remote = match remote_match {
            Some(remote) if !remote.is_empty() => remote,
            _ => {
                return Err(ah_repo::VcsError::Other(
                    "Error: Target-Remote not found in commit message".into(),
                ));
            }
        };

        let branch_match = commit_msg
            .lines()
            .find(|line| line.starts_with("Start-Agent-Branch:"))
            .and_then(|line| line.strip_prefix("Start-Agent-Branch:").map(str::trim));

        let target_branch = match branch_match {
            Some(branch) if !branch.is_empty() => branch,
            _ => {
                return Err(ah_repo::VcsError::Other(
                    "Error: Start-Agent-Branch not found in commit message".into(),
                ));
            }
        };

        self.repo.setup_autopush(target_remote, target_branch)?;

        Ok(())
    }

    /// Get the VCS repository instance.
    pub fn repo(&self) -> &VcsRepo {
        &self.repo
    }

    /// Create a task branch and optionally record the initial task.
    ///
    /// This method creates a new git branch with the given task_id as the name,
    /// checks it out. This ensures the agent works on an isolated branch from
    /// the start, enabling easier PR creation and task tracking.
    ///
    /// # Arguments
    /// * `task_id` - The task ID to use as the branch name
    ///
    /// # Returns
    /// * `Ok(true)` if a new branch was created
    /// * `Ok(false)` if an existing branch was checked out
    /// * `Err` if the operation failed
    ///
    /// # Errors
    /// Returns an error if git operations or file operations fail.
    pub fn create_task_branch(&self, task_id: &str) -> VcsResult<bool> {
        // Check if branch already exists
        let branch_exists = self.repo.branch_exists(task_id)?;

        if branch_exists {
            // Branch exists, check it out
            self.repo.checkout_branch(task_id)?;
            Ok(false)
        } else {
            // Create new branch and check it out
            self.repo.create_local_branch(task_id)?;
            self.repo.checkout_branch(task_id)?;
            Ok(true)
        }
    }
}
