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
use ah_domain_types::SnapshotProviderKind;
use ah_domain_types::WorkspacePrepareOutput;
use ah_fs_snapshots::{FsSnapshotProvider, PreparedWorkspace, WorkingCopyMode};
use anyhow::{Context, anyhow};
use clap::{Args, Subcommand};
use std::fs;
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
                match ensure_task_branch(&cwd, task_id, self.base_branch.as_deref(), false) {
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

        let workspace = if self.fs_snapshots == FsSnapshotsType::Auto {
            prepare_workspace_with_auto_provider_fallback(&repo_path, self.working_copy)?
        } else {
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
                    unreachable!("auto mode handled above")
                }
                FsSnapshotsType::Disable => {
                    tracing::error!("Filesystem snapshots are disabled");
                    anyhow::bail!("Filesystem snapshots are disabled");
                }
            };

            prepare_workspace_with_provider(provider.as_ref(), &repo_path, self.working_copy)?
        };

        // Create task branch if task_id is provided
        let task_branch = if let Some(ref task_id) = self.task_id {
            tracing::info!(
                task_id = %task_id,
                workspace_path = %workspace.exec_path.display(),
                base_branch = ?self.base_branch,
                "Creating task branch in prepared workspace"
            );
            match ensure_task_branch(
                &workspace.exec_path,
                task_id,
                self.base_branch.as_deref(),
                true,
            ) {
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

struct AutoProviderAttempt<'a> {
    kind: SnapshotProviderKind,
    capability_score: u8,
    prepare: Box<dyn Fn(WorkingCopyMode) -> anyhow::Result<PreparedWorkspace> + 'a>,
}

fn prepare_workspace_with_provider(
    provider: &dyn FsSnapshotProvider,
    repo_path: &Path,
    requested_working_copy: WorkingCopyMode,
) -> anyhow::Result<PreparedWorkspace> {
    let resolved_working_copy =
        resolve_working_copy_mode_for_provider(requested_working_copy, provider.kind());

    tracing::debug!(
        requested_working_copy = ?requested_working_copy,
        resolved_working_copy = ?resolved_working_copy,
        provider = ?provider.kind(),
        "Preparing writable workspace"
    );

    let workspace = provider
        .prepare_writable_workspace(repo_path, resolved_working_copy)
        .map_err(|err| anyhow!(err))?;

    tracing::info!(
        "Successfully prepared isolated workspace at: {} (mode: {:?}, provider: {:?})",
        workspace.exec_path.display(),
        workspace.working_copy,
        workspace.provider
    );

    Ok(workspace)
}

fn prepare_workspace_with_auto_provider_fallback(
    repo_path: &Path,
    requested_working_copy: WorkingCopyMode,
) -> anyhow::Result<PreparedWorkspace> {
    let mut attempts: Vec<AutoProviderAttempt<'static>> = Vec::new();

    #[cfg(feature = "agentfs")]
    {
        let repo_path = repo_path.to_path_buf();
        let provider = ah_fs_snapshots::AgentFsProvider::new();
        let capability_score = provider.detect_capabilities(&repo_path).score;
        attempts.push(AutoProviderAttempt {
            kind: SnapshotProviderKind::AgentFs,
            capability_score,
            prepare: Box::new(move |resolved_working_copy| {
                prepare_workspace_with_provider(&provider, &repo_path, resolved_working_copy)
            }),
        });
    }

    #[cfg(feature = "zfs")]
    {
        let repo_path = repo_path.to_path_buf();
        let provider = ah_fs_snapshots::ZfsProvider::new();
        let capability_score = provider.detect_capabilities(&repo_path).score;
        attempts.push(AutoProviderAttempt {
            kind: SnapshotProviderKind::Zfs,
            capability_score,
            prepare: Box::new(move |resolved_working_copy| {
                prepare_workspace_with_provider(&provider, &repo_path, resolved_working_copy)
            }),
        });
    }

    #[cfg(feature = "btrfs")]
    {
        let repo_path = repo_path.to_path_buf();
        let provider = ah_fs_snapshots::BtrfsProvider::new();
        let capability_score = provider.detect_capabilities(&repo_path).score;
        attempts.push(AutoProviderAttempt {
            kind: SnapshotProviderKind::Btrfs,
            capability_score,
            prepare: Box::new(move |resolved_working_copy| {
                prepare_workspace_with_provider(&provider, &repo_path, resolved_working_copy)
            }),
        });
    }

    #[cfg(feature = "git")]
    {
        let repo_path = repo_path.to_path_buf();
        let provider = ah_fs_snapshots::GitProvider::new();
        let capability_score = provider.detect_capabilities(&repo_path).score;
        attempts.push(AutoProviderAttempt {
            kind: SnapshotProviderKind::Git,
            capability_score,
            prepare: Box::new(move |resolved_working_copy| {
                prepare_workspace_with_provider(&provider, &repo_path, resolved_working_copy)
            }),
        });
    }

    prepare_workspace_with_auto_provider_attempts(repo_path, requested_working_copy, attempts)
}

fn prepare_workspace_with_auto_provider_attempts(
    repo_path: &Path,
    requested_working_copy: WorkingCopyMode,
    attempts: Vec<AutoProviderAttempt<'_>>,
) -> anyhow::Result<PreparedWorkspace> {
    let mut failures = Vec::new();

    for attempt in attempts {
        if attempt.capability_score == 0 {
            continue;
        }

        let resolved_working_copy =
            resolve_working_copy_mode_for_provider(requested_working_copy, attempt.kind.clone());
        tracing::info!(
            provider = ?attempt.kind,
            resolved_working_copy = ?resolved_working_copy,
            capability_score = attempt.capability_score,
            "Trying auto-selected workspace provider"
        );

        match (attempt.prepare)(resolved_working_copy) {
            Ok(workspace) => return Ok(workspace),
            Err(err) => {
                tracing::warn!(
                    provider = ?attempt.kind,
                    resolved_working_copy = ?resolved_working_copy,
                    error = %err,
                    "Auto-selected workspace provider failed; trying next candidate"
                );
                failures.push(format!(
                    "{:?} ({:?}): {}",
                    attempt.kind, resolved_working_copy, err
                ));
            }
        }
    }

    if failures.is_empty() {
        anyhow::bail!(
            "No filesystem snapshot providers are available for {}",
            repo_path.display()
        );
    }

    anyhow::bail!(
        "Auto workspace provider fallback exhausted for {}. Attempts: {}",
        repo_path.display(),
        failures.join(" | ")
    );
}

fn resolve_working_copy_mode_for_provider(
    requested: WorkingCopyMode,
    provider: SnapshotProviderKind,
) -> WorkingCopyMode {
    match requested {
        WorkingCopyMode::Auto => match provider {
            SnapshotProviderKind::Zfs
            | SnapshotProviderKind::Btrfs
            | SnapshotProviderKind::AgentFs => WorkingCopyMode::CowOverlay,
            SnapshotProviderKind::Git => WorkingCopyMode::Worktree,
            SnapshotProviderKind::Auto | SnapshotProviderKind::Disable => WorkingCopyMode::Worktree,
        },
        explicit => explicit,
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
/// * `allow_dirty_worktree` - When true, skip the pre-check that blocks branch
///   creation on tracked-but-uncommitted files. This is intended for prepared
///   isolated workspaces that intentionally carry over dirty development state.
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
    allow_dirty_worktree: bool,
) -> anyhow::Result<()> {
    tracing::debug!(
        working_dir = %working_dir.display(),
        task_id = %task_id,
        base_branch = ?base_branch,
        allow_dirty_worktree,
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

    if allow_dirty_worktree {
        clear_inherited_git_index_lock(working_dir, task_id)?;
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

    let uncommitted_changes = tracked_uncommitted_changes(working_dir)?;
    if !uncommitted_changes.is_empty() {
        if allow_dirty_worktree {
            tracing::warn!(
                working_dir = %working_dir.display(),
                task_id = %task_id,
                change_count = uncommitted_changes.len(),
                "Prepared workspace contains tracked modifications; attempting branch creation anyway"
            );
        } else {
            anyhow::bail!(
                "Cannot switch branches: working directory has uncommitted changes.\n\
                 Please commit or stash your changes before creating/switching to a task branch.\n\
                 Uncommitted files:\n{}",
                uncommitted_changes.join("\n")
            );
        }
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

fn clear_inherited_git_index_lock(working_dir: &Path, task_id: &str) -> anyhow::Result<()> {
    let git_dir = resolve_git_dir(working_dir)?;
    let lock_path = git_dir.join("index.lock");

    if !lock_path.exists() {
        return Ok(());
    }

    tracing::warn!(
        working_dir = %working_dir.display(),
        git_dir = %git_dir.display(),
        task_id = %task_id,
        lock_path = %lock_path.display(),
        "Prepared workspace inherited a git index lock; removing stale lock before branch creation"
    );

    fs::remove_file(&lock_path).with_context(|| {
        format!(
            "Failed to remove inherited git index lock at {}",
            lock_path.display()
        )
    })?;

    Ok(())
}

fn resolve_git_dir(working_dir: &Path) -> anyhow::Result<PathBuf> {
    let git_dir_output = Command::new("git")
        .args(["rev-parse", "--git-dir"])
        .current_dir(working_dir)
        .output()
        .context("Failed to resolve git directory")?;

    if !git_dir_output.status.success() {
        let stderr = String::from_utf8_lossy(&git_dir_output.stderr);
        anyhow::bail!(
            "Failed to resolve git directory for {}: {}",
            working_dir.display(),
            stderr.trim()
        );
    }

    let git_dir_text = String::from_utf8_lossy(&git_dir_output.stdout);
    let git_dir = PathBuf::from(git_dir_text.trim());
    if git_dir.is_absolute() {
        Ok(git_dir)
    } else {
        Ok(working_dir.join(git_dir))
    }
}

fn tracked_uncommitted_changes(working_dir: &Path) -> anyhow::Result<Vec<String>> {
    let status_check = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(working_dir)
        .output()
        .context("Failed to check git status")?;

    Ok(String::from_utf8_lossy(&status_check.stdout)
        .lines()
        .filter(|line| !line.starts_with("??"))
        .map(|line| line.to_owned())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{
        AutoProviderAttempt, ensure_task_branch, prepare_workspace_with_auto_provider_attempts,
        resolve_working_copy_mode_for_provider,
    };
    use ah_domain_types::SnapshotProviderKind;
    use ah_fs_snapshots::{PreparedWorkspace, WorkingCopyMode};
    use anyhow::anyhow;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::{Arc, Mutex};
    use std::time::SystemTime;

    struct TestLog {
        file: std::fs::File,
        path: PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let mut dir = std::env::temp_dir();
            dir.push("ah_cli_workspace_logs");
            std::fs::create_dir_all(&dir).expect("create log directory");

            let timestamp =
                SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
            let file_name = format!(
                "{}_{}_{}.log",
                test_name,
                std::process::id(),
                timestamp.as_nanos()
            );
            dir.push(file_name);
            let file = std::fs::File::create(&dir).expect("create log file");

            Self { file, path: dir }
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    fn run_git(repo: &Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("run git command")
    }

    fn create_temp_git_repo() -> tempfile::TempDir {
        let temp_dir = tempfile::TempDir::new().expect("create temp directory");
        let repo = temp_dir.path();

        let init = run_git(repo, &["init"]);
        assert!(init.status.success(), "git init failed");

        let email = run_git(repo, &["config", "user.email", "test@example.com"]);
        assert!(email.status.success(), "git config user.email failed");

        let name = run_git(repo, &["config", "user.name", "Test User"]);
        assert!(name.status.success(), "git config user.name failed");

        let gpg = run_git(repo, &["config", "commit.gpgsign", "false"]);
        assert!(gpg.status.success(), "git config commit.gpgsign failed");

        std::fs::write(repo.join("README.md"), "# Test Repository\n").expect("write README");

        let add = run_git(repo, &["add", "README.md"]);
        assert!(add.status.success(), "git add failed");

        let commit = run_git(repo, &["commit", "-m", "Initial commit"]);
        assert!(commit.status.success(), "git commit failed");

        temp_dir
    }

    fn current_branch(repo: &Path) -> String {
        let output = run_git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
        assert!(output.status.success(), "git rev-parse failed");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn ensure_task_branch_rejects_dirty_worktree_when_not_allowed() {
        let mut log = TestLog::new("ensure_task_branch_rejects_dirty_worktree_when_not_allowed");
        let repo = create_temp_git_repo();
        let repo_path = repo.path();
        let initial_branch = current_branch(repo_path);

        std::fs::write(repo_path.join("README.md"), "# Dirty change\n").expect("modify README");

        let err = ensure_task_branch(repo_path, "dirty-blocked", None, false)
            .expect_err("dirty in-place worktree should be rejected");

        let status = run_git(repo_path, &["status", "--porcelain"]);
        let _ = writeln!(log.file, "error: {err:#}");
        let _ = writeln!(
            log.file,
            "status: {}",
            String::from_utf8_lossy(&status.stdout).trim()
        );

        assert!(
            err.to_string().contains("uncommitted changes"),
            "expected dirty-worktree error, got: {err:#}"
        );
        assert_eq!(
            current_branch(repo_path),
            initial_branch,
            "branch should remain unchanged when dirty in-place checkout is blocked"
        );
    }

    #[test]
    fn ensure_task_branch_allows_dirty_prepared_workspace_when_requested() {
        let mut log =
            TestLog::new("ensure_task_branch_allows_dirty_prepared_workspace_when_requested");
        let repo = create_temp_git_repo();
        let repo_path = repo.path();

        std::fs::write(repo_path.join("README.md"), "# Dirty change\n").expect("modify README");

        ensure_task_branch(repo_path, "dirty-allowed", None, true)
            .expect("dirty prepared workspace should still branch");

        let status = run_git(repo_path, &["status", "--porcelain"]);
        let status_text = String::from_utf8_lossy(&status.stdout).trim().to_string();
        let _ = writeln!(log.file, "status: {status_text}");
        let _ = writeln!(log.file, "branch: {}", current_branch(repo_path));

        assert_eq!(
            current_branch(repo_path),
            "dirty-allowed",
            "prepared workspace branch should be created and checked out"
        );
        assert!(
            status_text.contains("README.md"),
            "dirty tracked change should remain present after branch creation"
        );
    }

    #[test]
    fn ensure_task_branch_removes_inherited_index_lock_in_prepared_workspace() {
        let mut log =
            TestLog::new("ensure_task_branch_removes_inherited_index_lock_in_prepared_workspace");
        let repo = create_temp_git_repo();
        let repo_path = repo.path();

        std::fs::write(repo_path.join("README.md"), "# Dirty change\n").expect("modify README");
        let lock_path = repo_path.join(".git").join("index.lock");
        std::fs::write(&lock_path, "stale").expect("create inherited index lock");

        ensure_task_branch(repo_path, "lock-cleared", None, true)
            .expect("prepared workspace should ignore inherited index lock");

        let status = run_git(repo_path, &["status", "--porcelain"]);
        let status_text = String::from_utf8_lossy(&status.stdout).trim().to_string();
        let _ = writeln!(log.file, "status: {status_text}");
        let _ = writeln!(log.file, "branch: {}", current_branch(repo_path));
        let _ = writeln!(log.file, "lock_path: {}", lock_path.display());

        assert_eq!(
            current_branch(repo_path),
            "lock-cleared",
            "prepared workspace branch should be created after stale lock cleanup"
        );
        assert!(
            !lock_path.exists(),
            "stale inherited git index lock should be removed before branch creation"
        );
    }

    #[test]
    fn resolve_working_copy_auto_uses_cow_overlay_for_overlay_providers() {
        let mut log =
            TestLog::new("resolve_working_copy_auto_uses_cow_overlay_for_overlay_providers");

        for provider in [
            SnapshotProviderKind::Zfs,
            SnapshotProviderKind::Btrfs,
            SnapshotProviderKind::AgentFs,
        ] {
            let resolved =
                resolve_working_copy_mode_for_provider(WorkingCopyMode::Auto, provider.clone());
            let _ = writeln!(log.file, "{provider:?} -> {resolved:?}");
            assert_eq!(
                resolved,
                WorkingCopyMode::CowOverlay,
                "auto working-copy mode should resolve to CowOverlay for {provider:?}"
            );
        }
    }

    #[test]
    fn resolve_working_copy_auto_uses_worktree_for_git_provider() {
        let mut log = TestLog::new("resolve_working_copy_auto_uses_worktree_for_git_provider");

        let resolved = resolve_working_copy_mode_for_provider(
            WorkingCopyMode::Auto,
            SnapshotProviderKind::Git,
        );
        let _ = writeln!(log.file, "Git -> {resolved:?}");

        assert_eq!(
            resolved,
            WorkingCopyMode::Worktree,
            "auto working-copy mode should resolve to Worktree for the Git provider"
        );
    }

    #[test]
    fn auto_provider_fallback_uses_next_available_provider_after_failure() {
        let mut log =
            TestLog::new("auto_provider_fallback_uses_next_available_provider_after_failure");
        let repo_path = PathBuf::from("/tmp/auto-provider-fallback");
        let call_order = Arc::new(Mutex::new(Vec::new()));

        let zfs_order = Arc::clone(&call_order);
        let git_order = Arc::clone(&call_order);
        let attempts = vec![
            AutoProviderAttempt {
                kind: SnapshotProviderKind::Zfs,
                capability_score: 100,
                prepare: Box::new(move |mode| {
                    zfs_order.lock().expect("zfs order lock").push(format!("zfs:{mode:?}"));
                    Err(anyhow!("zfs provider is out of space"))
                }),
            },
            AutoProviderAttempt {
                kind: SnapshotProviderKind::Git,
                capability_score: 50,
                prepare: Box::new(move |mode| {
                    git_order.lock().expect("git order lock").push(format!("git:{mode:?}"));
                    Ok(PreparedWorkspace {
                        exec_path: PathBuf::from("/tmp/git-worktree"),
                        working_copy: mode,
                        provider: SnapshotProviderKind::Git,
                        cleanup_token: "git-cleanup-token".to_string(),
                    })
                }),
            },
        ];

        let workspace = prepare_workspace_with_auto_provider_attempts(
            &repo_path,
            WorkingCopyMode::Auto,
            attempts,
        )
        .expect("fallback should continue to Git after ZFS fails");

        let order = call_order.lock().expect("read call order").clone();
        let _ = writeln!(log.file, "order: {order:?}");
        let _ = writeln!(
            log.file,
            "workspace: provider={:?} mode={:?} path={}",
            workspace.provider,
            workspace.working_copy,
            workspace.exec_path.display()
        );

        assert_eq!(
            workspace.provider,
            SnapshotProviderKind::Git,
            "fallback should return the first provider that prepares successfully"
        );
        assert_eq!(
            workspace.working_copy,
            WorkingCopyMode::Worktree,
            "Git fallback should preserve the CLI auto->worktree mapping"
        );
        assert_eq!(
            order,
            vec!["zfs:CowOverlay".to_string(), "git:Worktree".to_string()],
            "fallback should attempt providers in order with provider-appropriate working-copy modes"
        );
    }

    #[test]
    fn auto_provider_fallback_reports_all_attempt_failures() {
        let mut log = TestLog::new("auto_provider_fallback_reports_all_attempt_failures");
        let repo_path = PathBuf::from("/tmp/auto-provider-failure");
        let attempts = vec![
            AutoProviderAttempt {
                kind: SnapshotProviderKind::Zfs,
                capability_score: 100,
                prepare: Box::new(|mode| {
                    Err(anyhow!("zfs failed while preparing {mode:?} workspace"))
                }),
            },
            AutoProviderAttempt {
                kind: SnapshotProviderKind::Git,
                capability_score: 50,
                prepare: Box::new(|mode| {
                    Err(anyhow!("git failed while preparing {mode:?} workspace"))
                }),
            },
        ];

        let err = prepare_workspace_with_auto_provider_attempts(
            &repo_path,
            WorkingCopyMode::Auto,
            attempts,
        )
        .expect_err("all provider failures should bubble up with context");
        let message = err.to_string();
        let _ = writeln!(log.file, "error: {message}");

        assert!(
            message.contains("Auto workspace provider fallback exhausted"),
            "error should explain that auto fallback ran out of providers: {message}"
        );
        assert!(
            message.contains("Zfs (CowOverlay): zfs failed"),
            "error should include the failed ZFS attempt: {message}"
        );
        assert!(
            message.contains("Git (Worktree): git failed"),
            "error should include the failed Git attempt: {message}"
        );
    }
}
