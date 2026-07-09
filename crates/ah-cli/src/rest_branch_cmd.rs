// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST-backed AgentFS branch commands.

use std::io::{self, Write};
use std::time::SystemTime;

use ah_fs_snapshots::cleanup::{BranchActivity, branch_listing, reap_branch_closure};
use ah_fs_snapshots::resource_provider::local_resource_providers;
use ah_local_db::{Database, ResourceIntentStore};
use ah_rest_api_contract::{
    CreateAgentFsBranchRequest, CreateAgentFsShareRequest, ListAgentFsBranchesQuery,
};
use anyhow::{Context, Result, bail};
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
    /// List resource-owning branches with age/last-activity, flagging abandoned
    /// ones (Task-Resource-Management §6). Reads the local resource-intent ledger.
    Resources(BranchResourcesArgs),
    /// Reap a branch's transitive resource closure across every local provider
    /// (children before parents) — the local `ah branch rm` (§6).
    Rm(BranchRmArgs),
}

/// Arguments for `ah branch resources` (the resource-ownership branch listing).
#[derive(Debug, Clone, Args)]
pub struct BranchResourcesArgs {
    /// Flag branches idle longer than this many days as abandoned.
    #[arg(long, default_value_t = 7)]
    pub abandoned_after_days: u32,
}

/// Arguments for `ah branch rm` (reap a branch's local resource closure).
#[derive(Debug, Clone, Args)]
pub struct BranchRmArgs {
    /// The branch (ownership root) id whose resource closure to reap.
    pub branch_id: String,
    /// Skip the confirmation prompt.
    #[arg(short = 'y', long)]
    pub yes: bool,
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
            RestBranchCommands::Resources(args) => args.run(json).await,
            RestBranchCommands::Rm(args) => args.run(json).await,
        }
    }
}

fn parse_rfc3339_to_system_time(ts: &str) -> Option<SystemTime> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Utc).into())
}

impl BranchResourcesArgs {
    /// List resource-owning branches from the local ledger, computing per-branch
    /// age/idle and flagging abandoned ones. Pure classification lives in
    /// `ah_fs_snapshots::cleanup::branch_listing`.
    async fn run(self, json_output: bool) -> Result<()> {
        let db = Database::open_default().await.context("Failed to open local database")?;
        let store = ResourceIntentStore::new(db.pool());
        let branches = store.list_branches().await.context("Failed to list resource branches")?;
        let now = SystemTime::now();
        let threshold =
            std::time::Duration::from_secs(u64::from(self.abandoned_after_days) * 24 * 3600);

        let listings: Vec<_> = branches
            .iter()
            .map(|b| {
                let created = parse_rfc3339_to_system_time(&b.created_at).unwrap_or(now);
                let last_seen = parse_rfc3339_to_system_time(&b.last_seen).unwrap_or(now);
                branch_listing(&b.id, created, last_seen, now, threshold)
            })
            .collect();

        if json_output {
            let rows: Vec<_> = listings
                .iter()
                .map(|l| {
                    json!({
                        "branch_id": l.branch_id,
                        "age_secs": l.age.as_secs(),
                        "idle_secs": l.idle.as_secs(),
                        "abandoned": l.activity == BranchActivity::Abandoned,
                    })
                })
                .collect();
            print_json(&json!({ "branches": rows, "count": rows.len() }))?;
        } else if listings.is_empty() {
            write_stdout_line("No resource-owning branches found.")?;
        } else {
            write_stdout_line("Resource branches:")?;
            for l in &listings {
                let flag = if l.activity == BranchActivity::Abandoned {
                    " [ABANDONED]"
                } else {
                    ""
                };
                write_stdout_line(format!(
                    "  {} — age {}d, idle {}d{flag}",
                    l.branch_id,
                    l.age.as_secs() / 86400,
                    l.idle.as_secs() / 86400,
                ))?;
            }
        }
        Ok(())
    }
}

impl BranchRmArgs {
    /// Reap the branch's transitive resource closure across every local
    /// provider, children before parents (composing a confirm-before-terminal
    /// prompt at the UX layer).
    async fn run(self, json_output: bool) -> Result<()> {
        if !self.yes && !json_output {
            write_stdout(format!(
                "Reap ALL resources owned by branch '{}'? [y/N] ",
                self.branch_id
            ))?;
            io::stdout().flush()?;
            let mut response = String::new();
            io::stdin().read_line(&mut response)?;
            if !response.trim().eq_ignore_ascii_case("y") {
                write_stdout_line("Cancelled.")?;
                return Ok(());
            }
        }

        let deployment_id =
            std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "local".to_string());
        let providers = local_resource_providers();
        let executed = reap_branch_closure(&self.branch_id, &deployment_id, &providers)
            .await
            .with_context(|| format!("Failed to reap resource closure for {}", self.branch_id))?;

        if json_output {
            let rows: Vec<_> = executed
                .iter()
                .map(|e| {
                    json!({
                        "provider": e.provider.as_tag(),
                        "identity": e.identity,
                        "outcome": format!("{:?}", e.outcome),
                    })
                })
                .collect();
            print_json(&json!({
                "branch_id": self.branch_id,
                "reaped": rows,
                "count": executed.len(),
            }))?;
        } else if executed.is_empty() {
            write_stdout_line(format!(
                "No resources found for branch '{}'.",
                self.branch_id
            ))?;
        } else {
            write_stdout_line(format!(
                "Reaped {} resource(s) for branch '{}' (children before parents):",
                executed.len(),
                self.branch_id
            ))?;
            for e in &executed {
                write_stdout_line(format!(
                    "  [{}] {} — {:?}",
                    e.provider.as_tag(),
                    e.identity,
                    e.outcome
                ))?;
            }
        }
        Ok(())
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
