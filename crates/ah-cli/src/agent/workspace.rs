// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace preparation command for isolated agent execution
//!
//! This command prepares an isolated workspace and outputs the path to stdout.
//! It's designed to be called by task managers before launching agents to ensure
//! all processes (agent, lazygit, editors) run in the same isolated workspace.

use crate::tui::FsSnapshotsType;
use ah_fs_snapshots::{FsSnapshotProvider, WorkingCopyMode};
use anyhow::Context;
use clap::{Args, Subcommand};
use std::path::PathBuf;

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
        // Handle in-place mode - just output the current directory
        if self.working_copy == WorkingCopyMode::InPlace {
            let cwd = self
                .cwd
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            tracing::info!("{}", cwd.display());
            return Ok(());
        }

        let repo_path = if let Some(ref cwd) = self.cwd {
            cwd.clone()
        } else {
            std::env::current_dir().context("Failed to get current directory")?
        };

        // Select the snapshot provider based on fs_snapshots setting
        let provider: Box<dyn FsSnapshotProvider> = match self.fs_snapshots {
            FsSnapshotsType::Git => {
                #[cfg(feature = "git")]
                {
                    Box::new(ah_fs_snapshots::GitProvider::new())
                }
                #[cfg(not(feature = "git"))]
                {
                    anyhow::bail!(
                        "Git provider not available. Please enable the git feature or use auto"
                    );
                }
            }
            FsSnapshotsType::Zfs => {
                #[cfg(feature = "zfs")]
                {
                    Box::new(ah_fs_snapshots::ZfsProvider::new())
                }
                #[cfg(not(feature = "zfs"))]
                {
                    anyhow::bail!(
                        "ZFS provider not available. Please enable the zfs feature or use auto"
                    );
                }
            }
            FsSnapshotsType::Btrfs => {
                #[cfg(feature = "btrfs")]
                {
                    Box::new(ah_fs_snapshots::BtrfsProvider::new())
                }
                #[cfg(not(feature = "btrfs"))]
                {
                    anyhow::bail!(
                        "Btrfs provider not available. Please enable the btrfs feature or use auto"
                    );
                }
            }
            FsSnapshotsType::Agentfs => {
                #[cfg(all(target_os = "linux", feature = "agentfs"))]
                {
                    Box::new(ah_fs_snapshots::AgentFsProvider::new())
                }
                #[cfg(not(all(target_os = "linux", feature = "agentfs")))]
                {
                    anyhow::bail!(
                        "AgentFS is only available on Linux with the agentfs feature enabled"
                    );
                }
            }
            FsSnapshotsType::Auto => ah_fs_snapshots::provider_for(&repo_path).context(
                "No filesystem snapshot provider available. Please ensure git is installed",
            )?,
            FsSnapshotsType::Disable => {
                anyhow::bail!("Filesystem snapshots are disabled");
            }
        };

        // Prepare the isolated workspace
        let workspace = provider
            .prepare_writable_workspace(&repo_path, self.working_copy)
            .context("Failed to prepare isolated workspace")?;

        // Output the workspace path to stdout (for task manager to capture)
        tracing::info!("{}", workspace.exec_path.display());

        // Log details to stderr (won't interfere with stdout capture)
        tracing::error!(
            "Prepared isolated workspace (mode: {:?}, provider: {:?})",
            workspace.working_copy,
            workspace.provider
        );

        Ok(())
    }
}
