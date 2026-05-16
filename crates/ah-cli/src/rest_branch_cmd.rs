// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST-backed AgentFS branch commands.

use ah_rest_api_contract::{
    CreateAgentFsBranchRequest, CreateAgentFsShareRequest, ListAgentFsBranchesQuery,
};
use anyhow::{Result, bail};
use clap::{Args, Subcommand};
use serde_json::json;

use crate::config::Config;
use crate::rest_cli::{
    RestTargetArgs, encode_path_segment_path, print_json, write_stdout, write_stdout_line,
};

#[derive(Debug, Clone, Args)]
pub struct RestBranchArgs {
    #[command(subcommand)]
    pub command: RestBranchCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum RestBranchCommands {
    /// List task-management AgentFS branches.
    List(RestBranchListArgs),
    /// Create a task-management AgentFS branch from a snapshot.
    Create(RestBranchCreateArgs),
    /// Show branch metadata.
    Show(RestBranchShowArgs),
    /// Delete a branch.
    Delete(RestBranchDeleteArgs),
    /// Diff a branch from its base snapshot to its head snapshot.
    Diff(RestBranchDiffArgs),
    /// Preview a file from the branch head snapshot.
    File(RestBranchFileArgs),
    /// Issue a short-lived public share URL for a branch.
    Share(RestBranchShareArgs),
}

#[derive(Debug, Clone, Args)]
pub struct RestBranchListArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "workspace-path")]
    pub workspace_path: Option<String>,
    #[arg(long = "session")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct RestBranchCreateArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    #[arg(long = "from-snapshot")]
    pub from_snapshot: String,
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long = "session")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct RestBranchShowArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub branch_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct RestBranchDeleteArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub branch_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct RestBranchDiffArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub branch_id: String,
}

#[derive(Debug, Clone, Args)]
pub struct RestBranchFileArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub branch_id: String,
    pub path: String,
}

#[derive(Debug, Clone, Args)]
pub struct RestBranchShareArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    pub branch_id: String,
    /// Token lifetime, e.g. 30s, 15m, 2h, or 1d.
    #[arg(long = "expires")]
    pub expires: Option<String>,
    /// Include the bearer token in the share URL. Accepted for compatibility; branch shares are tokenized by default.
    #[arg(long = "token")]
    pub token: bool,
}

impl RestBranchArgs {
    pub async fn run(self, config: &Config, json: bool) -> Result<()> {
        match self.command {
            RestBranchCommands::List(args) => args.run(config, json).await,
            RestBranchCommands::Create(args) => args.run(config, json).await,
            RestBranchCommands::Show(args) => args.run(config, json).await,
            RestBranchCommands::Delete(args) => args.run(config, json).await,
            RestBranchCommands::Diff(args) => args.run(config, json).await,
            RestBranchCommands::File(args) => args.run(config, json).await,
            RestBranchCommands::Share(args) => args.run(config, json).await,
        }
    }
}

impl RestBranchListArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target
            .rest_client()
            .list_agentfs_branches(Some(&ListAgentFsBranchesQuery {
                workspace_path: self.workspace_path,
                session_id: self.session_id,
            }))
            .await?;
        if json {
            print_json(&response)
        } else {
            for branch in response.branches {
                write_stdout_line(format!("{}\t{}", branch.id, branch.workspace_path))?;
            }
            Ok(())
        }
    }
}

impl RestBranchCreateArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target
            .rest_client()
            .create_agentfs_branch(&CreateAgentFsBranchRequest {
                from_snapshot: self.from_snapshot,
                name: self.name,
                session_id: self.session_id,
            })
            .await?;
        if json {
            print_json(&response)
        } else {
            write_stdout_line(response.id)
        }
    }
}

impl RestBranchShowArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target.rest_client().get_agentfs_branch(&self.branch_id).await?;
        if json {
            print_json(&response)
        } else {
            write_stdout_line(format!("{} {}", response.id, response.workspace_path))
        }
    }
}

impl RestBranchDeleteArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target.rest_client().delete_agentfs_branch(&self.branch_id).await?;
        if json {
            print_json(&response)
        } else {
            write_stdout_line(format!("deleted {}", response.id))
        }
    }
}

impl RestBranchDiffArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let response = target.rest_client().diff_agentfs_branch(&self.branch_id).await?;
        if json {
            print_json(&response)
        } else {
            write_stdout(response.diff)
        }
    }
}

impl RestBranchFileArgs {
    async fn run(self, config: &Config, json_output: bool) -> Result<()> {
        let target = self.rest.client(config)?;
        let raw = target
            .get_raw(&format!(
                "/api/v1/branches/{}/files/{}",
                self.branch_id,
                encode_path_segment_path(&self.path)
            ))
            .await?;
        if json_output {
            let text = String::from_utf8(raw.bytes.clone()).ok();
            print_json(&json!({
                "branchId": self.branch_id,
                "path": self.path,
                "status": raw.status.as_u16(),
                "contentType": raw.content_type,
                "sizeBytes": raw.bytes.len(),
                "text": text,
            }))
        } else {
            write_stdout(String::from_utf8_lossy(&raw.bytes))
        }
    }
}

impl RestBranchShareArgs {
    async fn run(self, config: &Config, json: bool) -> Result<()> {
        let expires = self.expires.unwrap_or_else(|| "24h".to_string());
        validate_duration_hint(&expires)?;
        let target = self.rest.client(config)?;
        let response = target
            .rest_client()
            .create_agentfs_share(&CreateAgentFsShareRequest {
                identifier: self.branch_id,
                scope: "branch".to_string(),
                ttl: expires,
            })
            .await?;
        if json {
            print_json(&response)
        } else {
            let _ = self.token;
            write_stdout_line(response.url)
        }
    }
}

fn validate_duration_hint(value: &str) -> Result<()> {
    let value = value.trim();
    let split_at = value.find(|ch: char| !ch.is_ascii_digit()).unwrap_or(value.len());
    let (amount, unit) = value.split_at(split_at);
    if amount.is_empty() || amount.parse::<u64>().ok().filter(|amount| *amount > 0).is_none() {
        bail!("--expires must be a positive duration such as 30s, 15m, 2h, or 1d");
    }
    if !matches!(
        unit,
        "" | "s"
            | "sec"
            | "secs"
            | "m"
            | "min"
            | "mins"
            | "h"
            | "hr"
            | "hrs"
            | "d"
            | "day"
            | "days"
    ) {
        bail!("--expires uses an unsupported unit; use s, m, h, or d");
    }
    Ok(())
}
