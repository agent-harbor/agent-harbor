// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! User-facing `ah agent branch` command family.
//!
//! Provides interactive porcelain for creating, entering, listing, and deleting
//! AgentFS branches. This is a higher-level interface on top of the low-level
//! `ah agent fs branch` plumbing commands.

use super::agentfs_helpers::{self, BranchInfo};
use super::fuzzy_select::{FuzzySelectItem, fuzzy_select};
use crate::tui::FsSnapshotsType;
use anyhow::Result;
use clap::{Args, Subcommand};
use std::path::PathBuf;

/// Interactive AgentFS branch management.
///
/// Create, enter, list, and delete AgentFS filesystem branches.
/// When invoked without a subcommand, opens an interactive fuzzy selector
/// to choose and enter an existing branch.
///
/// Branches provide isolated filesystem views (copy-on-write overlays) for
/// agent coding sessions. They are stackable with `ah agent sandbox` — enter
/// a branch first, then launch a sandbox inside the branch shell for full
/// process + filesystem isolation.
#[derive(Args, Clone)]
pub struct BranchArgs {
    #[command(subcommand)]
    pub command: Option<BranchSubcommands>,

    /// AgentFS mount point (default: $XDG_RUNTIME_DIR/agentfs)
    #[arg(long, global = true)]
    pub mount: Option<PathBuf>,
}

#[derive(Subcommand, Clone)]
pub enum BranchSubcommands {
    /// Create a new branch and optionally enter it
    Create(BranchCreateArgs),
    /// Enter an existing branch (interactive fuzzy select if no ID given)
    Enter(BranchEnterArgs),
    /// List active branches
    List(BranchListArgs),
    /// Delete a branch and reclaim its storage
    Delete(BranchDeleteArgs),
}

#[derive(Args, Clone)]
pub struct BranchCreateArgs {
    /// Snapshot ID to create branch from (if omitted, uses the latest snapshot)
    #[arg(value_name = "SNAPSHOT_ID")]
    pub snapshot_id: Option<String>,

    /// Human-readable name for the branch
    #[arg(short, long)]
    pub name: Option<String>,

    /// Filesystem snapshot provider (for --dry-run detection)
    #[arg(long, value_enum)]
    pub fs_snapshots: Option<FsSnapshotsType>,

    /// Report what kind of snapshot would be created without actually creating anything
    #[arg(long)]
    pub dry_run: bool,

    /// Don't enter the branch after creating it
    #[arg(long)]
    pub no_enter: bool,

    /// Command to run inside the branch (default: $SHELL)
    #[arg(long = "command", num_args = 1..)]
    pub shell_command: Option<Vec<String>>,
}

#[derive(Args, Clone)]
pub struct BranchEnterArgs {
    /// Branch ID or name (opens interactive fuzzy selector if omitted)
    #[arg(value_name = "BRANCH")]
    pub branch: Option<String>,

    /// Command to run inside the branch (default: $SHELL)
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

#[derive(Args, Clone)]
pub struct BranchListArgs {
    /// Emit machine-readable JSON output
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Clone)]
pub struct BranchDeleteArgs {
    /// Branch ID or name (opens interactive fuzzy selector if omitted)
    #[arg(value_name = "BRANCH")]
    pub branch: Option<String>,

    /// Force deletion even if branch has bound processes
    #[arg(short = 'f', long)]
    pub force: bool,

    /// Skip confirmation prompt
    #[arg(short = 'y', long)]
    pub yes: bool,
}

impl BranchArgs {
    pub async fn run(self, _fs_snapshots: Option<FsSnapshotsType>) -> Result<()> {
        match self.command {
            None => {
                // Default: fuzzy-select and enter
                enter_branch(self.mount, None, vec![]).await
            }
            Some(BranchSubcommands::Create(args)) => create_branch(self.mount, args).await,
            Some(BranchSubcommands::Enter(args)) => {
                enter_branch(self.mount, args.branch, args.command).await
            }
            Some(BranchSubcommands::List(args)) => list_branches(self.mount, args).await,
            Some(BranchSubcommands::Delete(args)) => delete_branch(self.mount, args).await,
        }
    }
}

/// Get the user's preferred shell.
fn default_shell() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string())
}

/// Build the command to execute when entering a branch.
fn resolve_command(command: &[String]) -> Vec<String> {
    if command.is_empty() {
        vec![default_shell()]
    } else {
        command.to_vec()
    }
}

/// Convert branch list to fuzzy select items.
fn branches_to_items(branches: &[BranchInfo]) -> Vec<FuzzySelectItem> {
    branches
        .iter()
        .map(|b| FuzzySelectItem {
            id: b.id.clone(),
            label: b.name.clone().unwrap_or_else(|| b.id.clone()),
            detail: if b.name.is_some() {
                Some(format!("id: {}", b.id))
            } else {
                None
            },
        })
        .collect()
}

/// Interactively select a branch using fuzzy matching.
async fn select_branch(mount: Option<PathBuf>) -> Result<Option<BranchInfo>> {
    let branches = agentfs_helpers::fetch_branch_list(mount).await?;
    if branches.is_empty() {
        tracing::info!(target: "ah-cli", "No branches found");
        return Ok(None);
    }

    let items = branches_to_items(&branches);
    let selected = fuzzy_select("Select branch", items)?;

    match selected {
        Some(item) => {
            // Find the matching branch info
            Ok(branches.into_iter().find(|b| b.id == item.id))
        }
        None => Ok(None),
    }
}

/// Resolve a branch argument: if provided, look it up; otherwise fuzzy-select.
async fn resolve_branch(
    mount: Option<PathBuf>,
    branch_arg: Option<String>,
) -> Result<Option<BranchInfo>> {
    match branch_arg {
        Some(ref arg) => {
            // User provided a branch ID or name — look it up
            let branches = agentfs_helpers::fetch_branch_list(mount).await?;
            let found =
                branches.into_iter().find(|b| b.id == *arg || b.name.as_deref() == Some(arg));
            if found.is_none() {
                return Err(anyhow::anyhow!("Branch '{}' not found", arg));
            }
            Ok(found)
        }
        None => select_branch(mount).await,
    }
}

async fn create_branch(mount: Option<PathBuf>, args: BranchCreateArgs) -> Result<()> {
    // --dry-run: report provider info without creating anything
    if args.dry_run {
        let cwd = std::env::current_dir()?;
        let provider = ah_fs_snapshots::provider_for(&cwd)?;
        let caps = provider.detect_capabilities(&cwd);

        #[allow(clippy::disallowed_methods)]
        {
            println!("Dry-run: snapshot provider detection for {}", cwd.display());
            println!("  Provider: {:?}", caps.kind);
            println!("  Capability score: {}", caps.score);
            println!(
                "  Supports CoW overlay: {}",
                if caps.supports_cow_overlay {
                    "yes"
                } else {
                    "no"
                }
            );
            for note in &caps.notes {
                println!("  Note: {}", note);
            }
        }
        return Ok(());
    }

    // Resolve snapshot ID
    let snapshot_id = match args.snapshot_id {
        Some(id) => id,
        None => {
            // List snapshots and use the most recent one
            let snapshots = fetch_snapshot_list(mount.clone()).await?;
            if snapshots.is_empty() {
                return Err(anyhow::anyhow!(
                    "No snapshots found. Create a snapshot first with `ah agent fs snapshot`"
                ));
            }
            let latest = &snapshots[snapshots.len() - 1];
            tracing::info!(target: "ah-cli",
                "Using latest snapshot: {} {}",
                latest.0,
                latest.1.as_deref().unwrap_or("")
            );
            latest.0.clone()
        }
    };

    // Create the branch
    let (branch_id, branch_name) =
        create_branch_via_transport(mount.clone(), &snapshot_id, args.name).await?;

    let display_name = branch_name.as_deref().unwrap_or(&branch_id);
    tracing::info!(target: "ah-cli", "Created branch: {}", display_name);
    if branch_name.is_some() {
        tracing::info!(target: "ah-cli", "  Branch ID: {}", branch_id);
    }

    if args.no_enter {
        return Ok(());
    }

    // Enter the branch
    let command = args.shell_command.unwrap_or_else(|| vec![default_shell()]);
    spawn_in_branch(mount, &branch_id, &command)
}

async fn enter_branch(
    mount: Option<PathBuf>,
    branch_arg: Option<String>,
    command: Vec<String>,
) -> Result<()> {
    let branch = resolve_branch(mount.clone(), branch_arg).await?;
    let branch = match branch {
        Some(b) => b,
        None => return Ok(()), // User cancelled
    };

    let command = resolve_command(&command);
    spawn_in_branch(mount, &branch.id, &command)
}

fn spawn_in_branch(mount: Option<PathBuf>, branch_id: &str, command: &[String]) -> Result<()> {
    let mount_point = agentfs_helpers::get_mount_point(mount);
    let branch_path = agentfs_helpers::resolve_branch_path(&mount_point, branch_id)?;

    let program = &command[0];
    let args = if command.len() > 1 {
        &command[1..]
    } else {
        &[]
    };

    tracing::info!(target: "ah-cli",
        "Entering branch {} at {}",
        branch_id,
        branch_path.display()
    );

    let status = std::process::Command::new(program)
        .args(args)
        .current_dir(&branch_path)
        .env("AH_BRANCH_ID", branch_id)
        .status()
        .map_err(|e| anyhow::anyhow!("failed to execute '{}': {}", program, e))?;

    if status.success() {
        Ok(())
    } else {
        let code = status.code().unwrap_or(1);
        std::process::exit(code);
    }
}

async fn list_branches(mount: Option<PathBuf>, args: BranchListArgs) -> Result<()> {
    let branches = agentfs_helpers::fetch_branch_list(mount).await?;

    if args.json {
        let json: Vec<serde_json::Value> = branches
            .iter()
            .map(|b| {
                serde_json::json!({
                    "id": b.id,
                    "name": b.name,
                })
            })
            .collect();
        #[allow(clippy::disallowed_methods)]
        {
            println!("{}", serde_json::to_string_pretty(&json)?);
        }
    } else if branches.is_empty() {
        tracing::info!(target: "ah-cli", "No branches found");
    } else {
        tracing::info!(target: "ah-cli", "Branches:");
        for branch in &branches {
            let name = branch.name.as_deref().unwrap_or("-");
            tracing::info!(target: "ah-cli", "  {}\t{}", branch.id, name);
        }
    }

    Ok(())
}

async fn delete_branch(mount: Option<PathBuf>, args: BranchDeleteArgs) -> Result<()> {
    let branch = resolve_branch(mount.clone(), args.branch).await?;
    let branch = match branch {
        Some(b) => b,
        None => return Ok(()), // User cancelled
    };

    // Confirmation prompt
    if !args.yes {
        let display_name = branch.name.as_deref().unwrap_or(&branch.id);
        #[allow(clippy::disallowed_methods)]
        {
            eprint!(
                "Delete branch '{}'? This cannot be undone. [y/N] ",
                display_name
            );
            std::io::Write::flush(&mut std::io::stderr())?;
        }

        let mut response = String::new();
        std::io::stdin().read_line(&mut response)?;
        let response = response.trim().to_lowercase();
        if !response.starts_with('y') {
            tracing::info!(target: "ah-cli", "Cancelled");
            return Ok(());
        }
    }

    let bytes_reclaimed = delete_branch_via_transport(mount, &branch.id, args.force).await?;

    let display_name = branch.name.as_deref().unwrap_or(&branch.id);
    tracing::info!(target: "ah-cli", "Deleted branch: {}", display_name);
    if bytes_reclaimed > 0 {
        let reclaimed = format_bytes(bytes_reclaimed);
        tracing::info!(target: "ah-cli", "  Reclaimed: {}", reclaimed);
    }

    Ok(())
}

fn format_bytes(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;

    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} bytes", bytes)
    }
}

// --- Transport helpers (delegate to low-level control protocol) ---

/// Fetch list of snapshots via control transport.
#[cfg(feature = "agentfs")]
async fn fetch_snapshot_list(mount: Option<PathBuf>) -> Result<Vec<(String, Option<String>)>> {
    use crate::transport::{ControlTransport, build_snapshot_list_request, send_control_request};

    let mount_point = agentfs_helpers::get_mount_point(mount);
    agentfs_helpers::ensure_control_path(&mount_point)?;

    let transport = ControlTransport::new(mount_point)?;
    let request = build_snapshot_list_request();

    match send_control_request(transport, request).await {
        Ok(agentfs_proto::Response::SnapshotList(list)) => {
            let snapshots = list
                .snapshots
                .into_iter()
                .map(|s| {
                    let id = String::from_utf8_lossy(&s.id).into_owned();
                    let name = s.name.map(|n| String::from_utf8_lossy(&n).into_owned());
                    (id, name)
                })
                .collect();
            Ok(snapshots)
        }
        Ok(agentfs_proto::Response::Error(err)) => Err(anyhow::anyhow!(
            "snapshot_list failed: {} (errno={})",
            String::from_utf8_lossy(&err.error),
            err.code.unwrap_or_default()
        )),
        Ok(other) => Err(anyhow::anyhow!("unexpected response: {:?}", other)),
        Err(e) => Err(anyhow::anyhow!("control request failed: {}", e)),
    }
}

#[cfg(not(feature = "agentfs"))]
async fn fetch_snapshot_list(_mount: Option<PathBuf>) -> Result<Vec<(String, Option<String>)>> {
    Err(anyhow::anyhow!(
        "AgentFS support not compiled in; enable the 'agentfs' feature"
    ))
}

/// Create a branch via control transport. Returns (branch_id, branch_name).
#[cfg(feature = "agentfs")]
async fn create_branch_via_transport(
    mount: Option<PathBuf>,
    snapshot_id: &str,
    name: Option<String>,
) -> Result<(String, Option<String>)> {
    use crate::transport::{ControlTransport, build_branch_create_request, send_control_request};

    let mount_point = agentfs_helpers::get_mount_point(mount);
    agentfs_helpers::ensure_control_path(&mount_point)?;

    let transport = ControlTransport::new(mount_point)?;
    let request = build_branch_create_request(snapshot_id.to_string(), name);

    match send_control_request(transport, request).await {
        Ok(agentfs_proto::Response::BranchCreate(resp)) => {
            let branch_id = String::from_utf8_lossy(&resp.branch.id).into_owned();
            let branch_name = resp.branch.name.map(|n| String::from_utf8_lossy(&n).into_owned());
            Ok((branch_id, branch_name))
        }
        Ok(agentfs_proto::Response::Error(err)) => Err(anyhow::anyhow!(
            "branch_create failed: {} (errno={})",
            String::from_utf8_lossy(&err.error),
            err.code.unwrap_or_default()
        )),
        Ok(other) => Err(anyhow::anyhow!("unexpected response: {:?}", other)),
        Err(e) => Err(anyhow::anyhow!("control request failed: {}", e)),
    }
}

#[cfg(not(feature = "agentfs"))]
async fn create_branch_via_transport(
    _mount: Option<PathBuf>,
    _snapshot_id: &str,
    _name: Option<String>,
) -> Result<(String, Option<String>)> {
    Err(anyhow::anyhow!(
        "AgentFS support not compiled in; enable the 'agentfs' feature"
    ))
}

/// Delete a branch via control transport. Returns bytes reclaimed.
#[cfg(feature = "agentfs")]
async fn delete_branch_via_transport(
    mount: Option<PathBuf>,
    branch_id: &str,
    force: bool,
) -> Result<u64> {
    use crate::transport::{ControlTransport, build_branch_delete_request, send_control_request};

    let mount_point = agentfs_helpers::get_mount_point(mount);
    agentfs_helpers::ensure_control_path(&mount_point)?;

    let transport = ControlTransport::new(mount_point)?;
    let request = build_branch_delete_request(branch_id.to_string(), force);

    match send_control_request(transport, request).await {
        Ok(agentfs_proto::Response::BranchDelete(resp)) => Ok(resp.bytes_reclaimed),
        Ok(agentfs_proto::Response::Error(err)) => Err(anyhow::anyhow!(
            "branch_delete failed: {} (errno={})",
            String::from_utf8_lossy(&err.error),
            err.code.unwrap_or_default()
        )),
        Ok(other) => Err(anyhow::anyhow!("unexpected response: {:?}", other)),
        Err(e) => Err(anyhow::anyhow!("control request failed: {}", e)),
    }
}

#[cfg(not(feature = "agentfs"))]
async fn delete_branch_via_transport(
    _mount: Option<PathBuf>,
    _branch_id: &str,
    _force: bool,
) -> Result<u64> {
    Err(anyhow::anyhow!(
        "AgentFS support not compiled in; enable the 'agentfs' feature"
    ))
}
