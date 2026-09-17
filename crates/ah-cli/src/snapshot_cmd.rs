// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST-backed AgentHarborFS snapshot commands.

use ah_rest_api_contract::{CreateSnapshotRequest, ListSnapshotsQuery};
use anyhow::Result;
use clap::{Args, Subcommand};

use crate::config::Config;
use crate::rest_cli::{RestTargetArgs, print_json, write_stdout, write_stdout_line};

#[derive(Debug, Clone, Args)]
pub struct SnapshotArgs {
    #[command(subcommand)]
    pub command: SnapshotCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum SnapshotCommands {
    /// List task-management snapshots.
    List(SnapshotListArgs),
    /// Create a snapshot from a workspace or session.
    Create(SnapshotCreateArgs),
    /// Show snapshot metadata.
    Show(SnapshotShowArgs),
    /// Delete snapshot metadata and stored content.
    Delete(SnapshotDeleteArgs),
    /// Diff two snapshots.
    Diff(SnapshotDiffArgs),
}

#[derive(Debug, Clone, Args)]
pub struct SnapshotListArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "workspace-path")]
    pub workspace_path: Option<String>,
    #[arg(long = "session")]
    pub session_id: Option<String>,
    #[arg(long = "branch")]
    pub branch_id: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct SnapshotCreateArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "workspace-path")]
    pub workspace_path: Option<String>,
    #[arg(long = "session")]
    pub session_id: Option<String>,
    #[arg(long = "branch")]
    pub branch_id: Option<String>,
    #[arg(long)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct SnapshotShowArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub snapshot_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct SnapshotDeleteArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub snapshot_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct SnapshotDiffArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Later snapshot.
    pub snapshot_id: String,
    /// Earlier snapshot used as the `against` side.
    pub against: String,
}

impl SnapshotArgs {
    pub async fn run(self, config: &Config, json: bool) -> Result<()> {
        match self.command {
            SnapshotCommands::List(args) => args.run(config, json).await,
            SnapshotCommands::Create(args) => args.run(config, json).await,
            SnapshotCommands::Show(args) => args.run(config, json).await,
            SnapshotCommands::Delete(args) => args.run(config, json).await,
            SnapshotCommands::Diff(args) => args.run(config, json).await,
        }
    }
}

impl SnapshotListArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target
            .rest_client()
            .list_snapshots(Some(&ListSnapshotsQuery {
                workspace_path: self.workspace_path,
                session_id: self.session_id,
                branch_id: self.branch_id,
            }))
            .await?;
        if json {
            print_json(&response)
        } else {
            for snapshot in response.snapshots {
                write_stdout_line(format!(
                    "{}\t{}\t{}",
                    snapshot.id, snapshot.content_id, snapshot.workspace_path
                ))?;
            }
            Ok(())
        }
    }
}

impl SnapshotCreateArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target
            .rest_client()
            .create_snapshot(&CreateSnapshotRequest {
                workspace_path: self.workspace_path,
                session_id: self.session_id,
                branch_id: self.branch_id,
                name: self.name,
            })
            .await?;
        if json {
            print_json(&response)
        } else {
            write_stdout_line(response.id)
        }
    }
}

impl SnapshotShowArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target.rest_client().get_snapshot(&self.snapshot_id).await?;
        if json {
            print_json(&response)
        } else {
            write_stdout_line(format!("{} {}", response.id, response.content_id))
        }
    }
}

impl SnapshotDeleteArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target.rest_client().delete_snapshot(&self.snapshot_id).await?;
        if json {
            print_json(&response)
        } else {
            write_stdout_line(format!("deleted {}", response.id))
        }
    }
}

impl SnapshotDiffArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response =
            target.rest_client().diff_snapshots(&self.snapshot_id, &self.against).await?;
        if json {
            print_json(&response)
        } else {
            write_stdout(response.diff)
        }
    }
}
