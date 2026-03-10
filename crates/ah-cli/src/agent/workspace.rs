// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace preparation command for isolated agent execution
//!
//! This command prepares an isolated workspace and outputs the path to stdout.
//! It's designed to be called by task managers before launching agents to ensure
//! all processes (agent, lazygit, editors) run in the same isolated workspace.
//!
//! When a `--task-id` is provided, a git branch with that name is created and
//! checked out in the prepared workspace. This ensures the agent works on an
//! isolated branch from the start, enabling easier PR creation and task tracking.

use crate::tui::FsSnapshotsType;
use ah_domain_types::WorkspacePrepareOutput;
use ah_fs_snapshots::{FsSnapshotProvider, ProviderCapabilities, WorkingCopyMode};
use anyhow::Context;
use clap::{Args, Subcommand};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Workspace management commands
#[derive(Args, Clone)]
pub struct WorkspaceArgs {
    #[command(subcommand)]
    pub command: WorkspaceCommands,
}

#[derive(Subcommand, Clone)]
pub enum WorkspaceCommands {
    /// Prepare an isolated workspace and output the path
    Prepare(WorkspacePrepareArgs),
}

/// Arguments for workspace prepare command
#[derive(Args, Clone)]
pub struct WorkspacePrepareArgs {
    /// Working copy mode
    #[arg(long, value_enum, default_value = "auto")]
    pub working_copy: WorkingCopyMode,

    /// Filesystem snapshot provider to use
    #[arg(long, value_enum, default_value = "auto")]
    pub fs_snapshots: FsSnapshotsType,

    /// Working directory to prepare workspace from
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Output result as JSON for scripting
    #[arg(long)]
    pub json: bool,

    /// Task ID to use as git branch name.
    ///
    /// When provided, a git branch with this name will be created and checked out
    /// in the prepared workspace. This ensures the agent works on an isolated
    /// branch from the start, enabling easier PR creation and task tracking.
    #[arg(long)]
    pub task_id: Option<String>,

    /// Base branch to create the task branch from.
    ///
    /// When provided along with `--task-id`, the new task branch will be created
    /// from this branch instead of the current HEAD. This ensures the task branch
    /// is based on the user-selected branch from the TUI, not whatever branch
    /// happens to be checked out in the repository.
    #[arg(long)]
    pub base_branch: Option<String>,
}

impl WorkspaceArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        match self.command {
            WorkspaceCommands::Prepare(args) => args.run().await,
        }
    }
}

impl WorkspacePrepareArgs {
    pub async fn run(self) -> anyhow::Result<()> {
        tracing::info!(
            "Starting workspace preparation (mode: {:?}, provider: {:?})",
            self.working_copy,
            self.fs_snapshots
        );

        // Handle in-place mode - just output the current directory
        if self.working_copy == WorkingCopyMode::InPlace {
            let cwd = self
                .cwd
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

            tracing::info!("Using in-place workspace mode at: {}", cwd.display());

            // Create task branch if task_id is provided (with warning for in-place mode)
            let task_branch = if let Some(ref task_id) = self.task_id {
                tracing::warn!(
                    task_id = %task_id,
                    "Creating task branch in in-place mode. Note: This modifies the original repository."
                );
                match ensure_task_branch(&cwd, task_id, self.base_branch.as_deref()) {
                    Ok(()) => {
                        tracing::info!(task_id = %task_id, "Created/checked out task branch");
                        Some(task_id.clone())
                    }
                    Err(e) => {
                        tracing::error!(error = %e, task_id = %task_id, "Failed to create task branch");
                        return Err(e);
                    }
                }
            } else {
                None
            };

            if self.json {
                let result = WorkspacePrepareOutput {
                    exec_path: cwd.clone(),
                    working_copy: "in_place".to_string(),
                    provider: "none".to_string(),
                    cleanup_token: None,
                    task_branch,
                };
                writeln!(io::stdout(), "{}", serde_json::to_string(&result)?)?;
            } else {
                writeln!(io::stdout(), "Prepared workspace at: {}", cwd.display())?;
                writeln!(io::stdout(), "Working copy mode: in_place")?;
                writeln!(io::stdout(), "Provider: none")?;
                writeln!(io::stdout(), "Cleanup token: (none)")?;
                if let Some(ref branch) = self.task_id {
                    writeln!(io::stdout(), "Task branch: {}", branch)?;
                }
            }
            return Ok(());
        }

        let repo_path = if let Some(ref cwd) = self.cwd {
            cwd.clone()
        } else {
            std::env::current_dir().context("Failed to get current directory")?
        };

        tracing::debug!(
            "Preparing workspace from repository path: {}",
            repo_path.display()
        );

        // Select the snapshot provider based on fs_snapshots setting
        let provider: Box<dyn FsSnapshotProvider> = match self.fs_snapshots {
            FsSnapshotsType::Git => {
                #[cfg(feature = "git")]
                {
                    tracing::debug!("Selected Git provider");
                    Box::new(ah_fs_snapshots::GitProvider::new())
                }
                #[cfg(not(feature = "git"))]
                {
                    tracing::error!("Git provider not available - feature not enabled");
                    anyhow::bail!(
                        "Provider 'git' is not available (feature not compiled in). \
                         Try --fs-snapshots=auto"
                    );
                }
            }
            FsSnapshotsType::Zfs => {
                #[cfg(feature = "zfs")]
                {
                    tracing::debug!("Selected ZFS provider");
                    Box::new(ah_fs_snapshots::ZfsProvider::new())
                }
                #[cfg(not(feature = "zfs"))]
                {
                    tracing::error!("ZFS provider not available - feature not enabled");
                    anyhow::bail!(
                        "Provider 'zfs' is not available (feature not compiled in). \
                         Try --fs-snapshots=git or --fs-snapshots=auto"
                    );
                }
            }
            FsSnapshotsType::Btrfs => {
                #[cfg(feature = "btrfs")]
                {
                    tracing::debug!("Selected Btrfs provider");
                    Box::new(ah_fs_snapshots::BtrfsProvider::new())
                }
                #[cfg(not(feature = "btrfs"))]
                {
                    tracing::error!("Btrfs provider not available - feature not enabled");
                    anyhow::bail!(
                        "Provider 'btrfs' is not available (feature not compiled in). \
                         Try --fs-snapshots=git or --fs-snapshots=auto"
                    );
                }
            }
            FsSnapshotsType::Agentfs => {
                #[cfg(all(target_os = "linux", feature = "agentfs"))]
                {
                    tracing::debug!("Selected AgentFS provider");
                    Box::new(ah_fs_snapshots::AgentFsProvider::new())
                }
                #[cfg(not(all(target_os = "linux", feature = "agentfs")))]
                {
                    tracing::error!(
                        "AgentFS provider not available - requires Linux with agentfs feature"
                    );
                    anyhow::bail!(
                        "Provider 'agentfs' is only available on Linux with the agentfs feature. \
                         Try --fs-snapshots=git or --fs-snapshots=auto"
                    );
                }
            }
            FsSnapshotsType::AgentfsFuse => {
                #[cfg(all(target_os = "linux", feature = "agentfs"))]
                {
                    tracing::debug!("Selected AgentFS FUSE provider");
                    Box::new(ah_fs_snapshots::AgentFsProvider::new())
                }
                #[cfg(not(all(target_os = "linux", feature = "agentfs")))]
                {
                    tracing::error!(
                        "AgentFS FUSE provider not available - requires Linux with agentfs feature"
                    );
                    anyhow::bail!(
                        "Provider 'agentfs-fuse' is only available on Linux with the agentfs feature. \
                         Try --fs-snapshots=git or --fs-snapshots=auto"
                    );
                }
            }
            FsSnapshotsType::AgentfsInterpose => {
                #[cfg(target_os = "macos")]
                {
                    tracing::error!("AgentFS Interpose provider not yet implemented for macOS");
                    anyhow::bail!(
                        "Provider 'agentfs-interpose' is not yet implemented. \
                         Try --fs-snapshots=git or --fs-snapshots=auto"
                    );
                }
                #[cfg(not(target_os = "macos"))]
                {
                    tracing::error!("AgentFS Interpose is only available on macOS");
                    anyhow::bail!(
                        "Provider 'agentfs-interpose' is only available on macOS. \
                         Try --fs-snapshots=git or --fs-snapshots=auto"
                    );
                }
            }
            FsSnapshotsType::AgentfsFskit => {
                #[cfg(target_os = "macos")]
                {
                    tracing::error!("AgentFS FSKit provider not yet implemented for macOS");
                    anyhow::bail!(
                        "Provider 'agentfs-fskit' is not yet implemented. \
                         Try --fs-snapshots=git or --fs-snapshots=auto"
                    );
                }
                #[cfg(not(target_os = "macos"))]
                {
                    tracing::error!("AgentFS FSKit is only available on macOS");
                    anyhow::bail!(
                        "Provider 'agentfs-fskit' is only available on macOS. \
                         Try --fs-snapshots=git or --fs-snapshots=auto"
                    );
                }
            }
            FsSnapshotsType::Auto => {
                tracing::debug!("Auto-detecting filesystem snapshot provider");
                match ah_fs_snapshots::provider_for(&repo_path) {
                    Ok(provider) => {
                        tracing::info!("Auto-selected provider: {:?}", provider.kind());
                        provider
                    }
                    Err(e) => {
                        tracing::error!("No filesystem snapshot provider available: {}", e);
                        return Err(e.into());
                    }
                }
            }
            FsSnapshotsType::Disable => {
                tracing::error!("Filesystem snapshots are disabled");
                anyhow::bail!("Filesystem snapshots are disabled");
            }
        };

        let capabilities = provider.detect_capabilities(&repo_path);
        let resolved_working_copy =
            resolve_workspace_prepare_mode(self.working_copy, &capabilities);
        if resolved_working_copy != self.working_copy {
            tracing::info!(
                provider = ?capabilities.kind,
                requested_mode = ?self.working_copy,
                resolved_mode = ?resolved_working_copy,
                "Resolved auto working-copy mode for workspace preparation"
            );
        }

        // Prepare the isolated workspace
        tracing::debug!(
            "Preparing writable workspace with working copy mode: {:?}",
            resolved_working_copy
        );
        let workspace = match provider.prepare_writable_workspace(&repo_path, resolved_working_copy)
        {
            Ok(workspace) => {
                tracing::info!(
                    "Successfully prepared isolated workspace at: {} (mode: {:?}, provider: {:?})",
                    workspace.exec_path.display(),
                    workspace.working_copy,
                    workspace.provider
                );
                workspace
            }
            Err(e) => {
                tracing::error!("Failed to prepare isolated workspace: {}", e);
                return Err(e.into());
            }
        };

        // Create task branch if task_id is provided
        let task_branch = if let Some(ref task_id) = self.task_id {
            tracing::info!(
                task_id = %task_id,
                workspace_path = %workspace.exec_path.display(),
                base_branch = ?self.base_branch,
                "Creating task branch in prepared workspace"
            );
            match ensure_task_branch(&workspace.exec_path, task_id, self.base_branch.as_deref()) {
                Ok(()) => {
                    tracing::info!(
                        task_id = %task_id,
                        "Successfully created/checked out task branch"
                    );
                    Some(task_id.clone())
                }
                Err(e) => {
                    tracing::error!(
                        error = %e,
                        task_id = %task_id,
                        "Failed to create task branch"
                    );
                    return Err(e);
                }
            }
        } else {
            None
        };

        if self.json {
            let result = WorkspacePrepareOutput {
                exec_path: workspace.exec_path.clone(),
                working_copy: workspace.working_copy.as_str().to_string(),
                provider: format!("{:?}", workspace.provider).to_lowercase(),
                cleanup_token: Some(workspace.cleanup_token.clone()),
                task_branch,
            };
            writeln!(io::stdout(), "{}", serde_json::to_string(&result)?)?;
        } else {
            // Output structured information for human consumption
            writeln!(
                io::stdout(),
                "Prepared workspace at: {}",
                workspace.exec_path.display()
            )?;
            writeln!(
                io::stdout(),
                "Working copy mode: {}",
                workspace.working_copy.as_str()
            )?;
            writeln!(
                io::stdout(),
                "Provider: {}",
                format!("{:?}", workspace.provider).to_lowercase()
            )?;
            writeln!(io::stdout(), "Cleanup token: {}", workspace.cleanup_token)?;
            if let Some(ref branch) = self.task_id {
                writeln!(io::stdout(), "Task branch: {}", branch)?;
            }
        }

        // Note: Structured output now goes to stdout, tracing provides additional context

        Ok(())
    }
}

fn resolve_workspace_prepare_mode(
    requested_mode: WorkingCopyMode,
    capabilities: &ProviderCapabilities,
) -> WorkingCopyMode {
    if requested_mode != WorkingCopyMode::Auto {
        return requested_mode;
    }

    if capabilities.supports_cow_overlay {
        WorkingCopyMode::CowOverlay
    } else {
        WorkingCopyMode::Worktree
    }
}

/// Ensure a git branch for the task exists and is checked out.
///
/// This function creates a new branch with the given task_id as name if it doesn't
/// exist, or checks out the existing branch if it does. This ensures the agent
/// works on an isolated branch from the start.
///
/// # Arguments
/// * `working_dir` - The directory containing the git repository
/// * `task_id` - The task ID to use as the branch name
/// * `base_branch` - Optional base branch to create the task branch from. If None,
///   creates from the current HEAD.
///
/// # Returns
/// * `Ok(())` if the branch was successfully created/checked out
/// * `Err` if git operations failed
///
/// # Errors
/// - Returns an error if the directory is not a git repository
/// - Returns an error if git operations fail (checkout, branch creation)
/// - Returns an error if branch names contain invalid characters
/// - Returns an error if the specified base branch does not exist
pub fn ensure_task_branch(
    working_dir: &Path,
    task_id: &str,
    base_branch: Option<&str>,
) -> anyhow::Result<()> {
    tracing::debug!(
        working_dir = %working_dir.display(),
        task_id = %task_id,
        base_branch = ?base_branch,
        "Ensuring task branch exists"
    );

    // First, check if we're in a git repository
    let git_check = Command::new("git")
        .args(["rev-parse", "--git-dir"])
        .current_dir(working_dir)
        .output()
        .context("Failed to run git rev-parse")?;

    if !git_check.status.success() {
        anyhow::bail!("Not a git repository: {}", working_dir.display());
    }

    // If a base branch is specified, verify it exists
    if let Some(base) = base_branch {
        let base_exists = Command::new("git")
            .args(["rev-parse", "--verify", &format!("refs/heads/{}", base)])
            .current_dir(working_dir)
            .output()
            .context("Failed to check if base branch exists")?;

        if !base_exists.status.success() {
            // Also check for remote tracking branch (e.g., origin/main)
            let remote_base_exists = Command::new("git")
                .args([
                    "rev-parse",
                    "--verify",
                    &format!("refs/remotes/origin/{}", base),
                ])
                .current_dir(working_dir)
                .output()
                .context("Failed to check if remote base branch exists")?;

            if !remote_base_exists.status.success() {
                anyhow::bail!(
                    "Base branch '{}' does not exist locally or as origin/{}",
                    base,
                    base
                );
            }
        }
    }

    // Check for uncommitted changes before attempting to switch branches
    // Note: We only check for modified/staged files, not untracked files
    let status_check = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(working_dir)
        .output()
        .context("Failed to check git status")?;

    // Filter out untracked files (lines starting with "??")
    // Only fail if there are actual uncommitted changes (modified, staged, etc.)
    let status_output = String::from_utf8_lossy(&status_check.stdout);
    let uncommitted_changes: Vec<&str> =
        status_output.lines().filter(|line| !line.starts_with("??")).collect();

    if !uncommitted_changes.is_empty() {
        anyhow::bail!(
            "Cannot switch branches: working directory has uncommitted changes.\n\
             Please commit or stash your changes before creating/switching to a task branch.\n\
             Uncommitted files:\n{}",
            uncommitted_changes.join("\n")
        );
    }

    // Check if the branch already exists (locally or remotely)
    let branch_exists = Command::new("git")
        .args(["rev-parse", "--verify", &format!("refs/heads/{}", task_id)])
        .current_dir(working_dir)
        .output()
        .context("Failed to check if branch exists")?;

    if branch_exists.status.success() {
        // Branch exists, check it out
        tracing::debug!(task_id = %task_id, "Branch already exists, checking out");
        let checkout = Command::new("git")
            .args(["checkout", task_id])
            .current_dir(working_dir)
            .output()
            .context("Failed to checkout existing branch")?;

        if !checkout.status.success() {
            let stderr = String::from_utf8_lossy(&checkout.stderr);
            anyhow::bail!("Failed to checkout branch '{}': {}", task_id, stderr);
        }

        tracing::info!(task_id = %task_id, "Checked out existing task branch");
    } else {
        // Branch doesn't exist, create and checkout from base branch (or current HEAD)
        tracing::debug!(
            task_id = %task_id,
            base_branch = ?base_branch,
            "Creating new branch"
        );

        // Build the checkout command: git checkout -b <task_id> [<base_branch>]
        let mut create_args = vec!["checkout", "-b", task_id];
        if let Some(base) = base_branch {
            create_args.push(base);
        }

        let create = Command::new("git")
            .args(&create_args)
            .current_dir(working_dir)
            .output()
            .context("Failed to create new branch")?;

        if !create.status.success() {
            let stderr = String::from_utf8_lossy(&create.stderr);
            anyhow::bail!(
                "Failed to create branch '{}' from '{}': {}",
                task_id,
                base_branch.unwrap_or("HEAD"),
                stderr
            );
        }

        tracing::info!(
            task_id = %task_id,
            base_branch = ?base_branch,
            "Created and checked out new task branch"
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::SnapshotProviderKind;
    use std::collections::HashMap;

    fn caps(kind: SnapshotProviderKind, supports_cow_overlay: bool) -> ProviderCapabilities {
        ProviderCapabilities {
            kind,
            score: 100,
            supports_cow_overlay,
            notes: Vec::new(),
            metadata: HashMap::new(),
        }
    }

    #[test]
    fn resolve_workspace_prepare_mode_prefers_cow_overlay_when_supported() {
        let resolved = resolve_workspace_prepare_mode(
            WorkingCopyMode::Auto,
            &caps(SnapshotProviderKind::Zfs, true),
        );

        assert_eq!(resolved, WorkingCopyMode::CowOverlay);
    }

    #[test]
    fn resolve_workspace_prepare_mode_falls_back_to_worktree_without_cow() {
        let resolved = resolve_workspace_prepare_mode(
            WorkingCopyMode::Auto,
            &caps(SnapshotProviderKind::Git, false),
        );

        assert_eq!(resolved, WorkingCopyMode::Worktree);
    }

    #[test]
    fn resolve_workspace_prepare_mode_preserves_explicit_request() {
        let resolved = resolve_workspace_prepare_mode(
            WorkingCopyMode::InPlace,
            &caps(SnapshotProviderKind::AgentFs, true),
        );

        assert_eq!(resolved, WorkingCopyMode::InPlace);
    }
}
