// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI commands for branch management within repositories.
//!
//! This module implements the `ah repo branch` subcommands for managing branches
//! in version-controlled repositories. It provides commands for listing, creating,
//! deleting, switching, renaming, and cleaning up branches.
//!
//! # Commands
//!
//! - `ah repo branch list` - List branches with filtering and formatting options
//! - `ah repo branch show` - Show detailed information about a branch
//! - `ah repo branch create` - Create a new branch
//! - `ah repo branch delete` - Delete a branch
//! - `ah repo branch switch` - Switch to a branch
//! - `ah repo branch rename` - Rename a branch
//! - `ah repo branch cleanup` - Clean up merged or stale branches

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use ah_core::RepositoryRegistry;
use ah_repo::{VcsBranchInfo, VcsBranchState, VcsRepo};
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use crossterm::style::Stylize;
use ratatui::style::{Color, Modifier, Style};
use serde_json::json;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::table_utils::{GridTable, StyledCell};

/// Branch management commands.
///
/// These commands operate on branches within a repository. If no repository
/// is specified, the current directory is used. The directory argument can be
/// either a filesystem path or a repository name from the catalog (as shown by
/// `ah repo list`).
#[derive(Debug, Clone, Args)]
pub struct BranchArgs {
    /// Path or name of the repository (defaults to current directory).
    ///
    /// Can be either a filesystem path or a repository name from the catalog
    /// as shown by `ah repo list`.
    #[arg(long, short = 'C', global = true)]
    pub directory: Option<String>,

    /// Output format for branch information
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: BranchCommands,
}

/// Available branch subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum BranchCommands {
    /// List branches in the repository
    List(ListArgs),

    /// Show detailed information about a branch
    Show(ShowArgs),

    /// Create a new branch
    Create(CreateArgs),

    /// Delete a branch
    Delete(DeleteArgs),

    /// Switch to a branch
    Switch(SwitchArgs),

    /// Rename a branch
    Rename(RenameArgs),

    /// Clean up merged or stale branches
    Cleanup(CleanupArgs),
}

/// Arguments for `ah repo branch list`
#[derive(Debug, Clone, Args)]
pub struct ListArgs {
    /// Show all branches (local and remote)
    #[arg(long, short = 'a')]
    pub all: bool,

    /// Show only remote-tracking branches
    #[arg(long, short = 'r')]
    pub remote: bool,

    /// Show only merged branches
    #[arg(long)]
    pub merged: bool,

    /// Show only stale branches (not updated in N days, default 30)
    #[arg(long)]
    pub stale: Option<Option<u32>>,

    /// Sort by field (name, date, state)
    #[arg(long, default_value = "name")]
    pub sort: String,

    /// Compact output (no borders, minimal columns)
    #[arg(long)]
    pub compact: bool,
}

/// Arguments for `ah repo branch show`
#[derive(Debug, Clone, Args)]
pub struct ShowArgs {
    /// Branch name to show (defaults to current branch)
    pub branch: Option<String>,
}

/// Arguments for `ah repo branch create`
#[derive(Debug, Clone, Args)]
pub struct CreateArgs {
    /// Name of the new branch
    pub name: String,

    /// Base branch or commit to create from (defaults to current branch)
    #[arg(long)]
    pub from: Option<String>,

    /// Checkout the new branch after creation
    #[arg(long, short = 'c')]
    pub checkout: bool,
}

/// Arguments for `ah repo branch delete`
#[derive(Debug, Clone, Args)]
pub struct DeleteArgs {
    /// Branch name(s) to delete
    #[arg(required = true)]
    pub branches: Vec<String>,

    /// Force deletion even if the branch has unmerged changes
    #[arg(long, short = 'f')]
    pub force: bool,

    /// Also delete the remote branch (requires push access)
    #[arg(long)]
    pub remote: bool,

    /// Skip confirmation prompt
    #[arg(short = 'y', long)]
    pub yes: bool,
}

/// Arguments for `ah repo branch switch`
#[derive(Debug, Clone, Args)]
pub struct SwitchArgs {
    /// Branch name to switch to
    pub branch: String,

    /// Create the branch if it doesn't exist
    #[arg(long, short = 'c')]
    pub create: bool,
}

/// Arguments for `ah repo branch rename`
#[derive(Debug, Clone, Args)]
pub struct RenameArgs {
    /// Current branch name (or new name if only one argument)
    pub old_name: String,

    /// New branch name (optional if renaming current branch)
    pub new_name: Option<String>,
}

/// Arguments for `ah repo branch cleanup`
#[derive(Debug, Clone, Args)]
pub struct CleanupArgs {
    /// Delete branches that have been merged
    #[arg(long)]
    pub merged: bool,

    /// Delete branches not updated in N days
    #[arg(long, value_name = "DAYS")]
    pub stale_days: Option<u32>,

    /// Only show what would be deleted, don't actually delete
    #[arg(long)]
    pub dry_run: bool,

    /// Skip confirmation prompt
    #[arg(short = 'y', long)]
    pub yes: bool,
}

impl BranchArgs {
    /// Execute the branch command.
    ///
    /// The registry is used to resolve repository names from the catalog. If
    /// the `directory` argument is not a valid filesystem path, it will be
    /// looked up as a repository name in the registry.
    pub async fn run(self, registry: &RepositoryRegistry) -> Result<()> {
        // Resolve repository path - try as path first, then as name from registry
        let canonical_path = self.resolve_repo_path(registry).await?;

        // Create VcsRepo instance
        let vcs_repo = VcsRepo::new(&canonical_path)
            .with_context(|| format!("Not a valid repository: {}", canonical_path.display()))?;

        // Execute subcommand
        match self.command {
            BranchCommands::List(args) => list_branches(&vcs_repo, &args, self.json).await,
            BranchCommands::Show(args) => show_branch(&vcs_repo, &args, self.json).await,
            BranchCommands::Create(args) => create_branch(&vcs_repo, &args, self.json).await,
            BranchCommands::Delete(args) => delete_branches(&vcs_repo, &args, self.json).await,
            BranchCommands::Switch(args) => switch_branch(&vcs_repo, &args, self.json).await,
            BranchCommands::Rename(args) => rename_branch(&vcs_repo, &args, self.json).await,
            BranchCommands::Cleanup(args) => cleanup_branches(&vcs_repo, &args, self.json).await,
        }
    }

    /// Resolve the repository path from the `directory` argument.
    ///
    /// Resolution order:
    /// 1. If no directory specified, use current directory
    /// 2. If the directory is a valid filesystem path, canonicalize and use it
    /// 3. Otherwise, try to look up by name in the registry (exact match)
    /// 4. If not found, try to look up by ID in the registry
    ///
    /// This allows users to specify repositories by path, name, or ID.
    async fn resolve_repo_path(&self, registry: &RepositoryRegistry) -> Result<PathBuf> {
        let directory = match &self.directory {
            Some(dir) => dir.clone(),
            None => ".".to_string(),
        };

        // First, try as a filesystem path
        let path = PathBuf::from(&directory);
        if path.exists() {
            return path.canonicalize().with_context(|| {
                format!("Failed to canonicalize repository path: {}", path.display())
            });
        }

        // Try to look up by name in the registry
        if let Some(repo) = registry.get_by_name(&directory).await? {
            return repo.path.canonicalize().with_context(|| {
                format!(
                    "Repository '{}' found in catalog but path is invalid: {}",
                    directory,
                    repo.path.display()
                )
            });
        }

        // Try to look up by ID in the registry
        if let Some(repo) = registry.get_by_id(&directory).await? {
            return repo.path.canonicalize().with_context(|| {
                format!(
                    "Repository '{}' found in catalog but path is invalid: {}",
                    directory,
                    repo.path.display()
                )
            });
        }

        // Nothing found - provide a helpful error message
        anyhow::bail!(
            "Repository not found: '{}'\n\
             \n\
             The argument can be:\n\
             - A filesystem path to a git repository\n\
             - A repository name from the catalog (run 'ah repo list' to see registered repos)\n\
             - A repository ID from the catalog",
            directory
        )
    }
}

// =============================================================================
// Command Implementations
// =============================================================================

/// List branches in the repository.
async fn list_branches(vcs_repo: &VcsRepo, args: &ListArgs, json_output: bool) -> Result<()> {
    // Get all branches with metadata
    let mut branches = vcs_repo.list_branches_with_info().context("Failed to list branches")?;

    // Filter based on arguments
    if args.remote {
        branches.retain(|b| b.is_remote);
    } else if !args.all {
        branches.retain(|b| !b.is_remote);
    }

    if args.merged {
        let merged = vcs_repo.get_merged_branches().context("Failed to get merged branches")?;
        branches.retain(|b| merged.contains(&b.name));
    }

    if let Some(stale_days_opt) = &args.stale {
        let days = stale_days_opt.unwrap_or(30);
        branches.retain(|b| vcs_repo.is_branch_stale(&b.name, days).unwrap_or(false));
    }

    // Sort branches
    match args.sort.as_str() {
        "date" => {
            branches.sort_by(|a, b| {
                b.tip_commit_time
                    .unwrap_or(UNIX_EPOCH)
                    .cmp(&a.tip_commit_time.unwrap_or(UNIX_EPOCH))
            });
        }
        "state" => {
            branches.sort_by(|a, b| format!("{:?}", a.state).cmp(&format!("{:?}", b.state)));
        }
        _ => {
            // Default: sort by name, with current branch first
            branches.sort_by(|a, b| {
                if a.is_current {
                    std::cmp::Ordering::Less
                } else if b.is_current {
                    std::cmp::Ordering::Greater
                } else {
                    a.name.cmp(&b.name)
                }
            });
        }
    }

    if json_output {
        print_branches_json(&branches)?;
    } else {
        print_branches_table(&branches, args.compact)?;
    }

    Ok(())
}

/// Print branches in JSON format.
fn print_branches_json(branches: &[VcsBranchInfo]) -> Result<()> {
    let json_branches: Vec<_> = branches
        .iter()
        .map(|b| {
            json!({
                "name": b.name,
                "is_current": b.is_current,
                "is_default": b.is_default,
                "is_protected": b.is_protected,
                "is_remote": b.is_remote,
                "tip_commit": b.tip_commit,
                "tip_commit_message": b.tip_commit_message,
                "tip_commit_time": b.tip_commit_time.map(|t| t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()),
                "ahead_count": b.ahead_count,
                "behind_count": b.behind_count,
                "upstream": b.upstream,
                "remote": b.remote,
                "state": b.state.to_string(),
            })
        })
        .collect();

    let result = json!({
        "branches": json_branches,
        "count": branches.len()
    });

    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

/// Print branches in a formatted table with full grid borders.
///
/// This function uses GridTable to render a properly formatted table with row
/// and column separators that adapts to the current terminal width, ensuring
/// columns are never truncated in the middle of content.
fn print_branches_table(branches: &[VcsBranchInfo], compact: bool) -> Result<()> {
    if branches.is_empty() {
        println!("No branches found.");
        return Ok(());
    }

    // Build the grid table with headers
    let mut table = if compact {
        GridTable::new().compact(true).headers(vec!["Branch", "State"])
    } else {
        GridTable::new().title("Branches").headers(vec![
            "Branch",
            "State",
            "Ahead/Behind",
            "Last Commit",
        ])
    };

    // Build data rows
    for branch in branches {
        let icon = get_branch_icon(branch);
        let name = format_branch_name_plain(branch);
        let state_str = format_branch_state_plain(&branch.state);
        let state_style = get_branch_state_style(&branch.state);

        // Combine icon with state
        let state_with_icon = format!("{} {}", icon, state_str);

        // Apply current branch styling
        let name_style = if branch.is_current {
            Style::default().fg(Color::Green)
        } else {
            Style::default()
        };

        if compact {
            table = table.row(vec![
                StyledCell::styled(name, name_style),
                StyledCell::styled(state_with_icon, state_style),
            ]);
        } else {
            let ahead_behind = branch.ahead_behind_display().unwrap_or_else(|| "-".to_string());
            let last_commit = format_relative_time(branch.tip_commit_time);

            table = table.row(vec![
                StyledCell::styled(name, name_style),
                StyledCell::styled(state_with_icon, state_style),
                StyledCell::new(ahead_behind),
                StyledCell::new(last_commit),
            ]);
        }
    }

    print!("{}", table.render());
    println!("Total: {} branches", branches.len());

    Ok(())
}

/// Get an icon representing the branch type/state.
/// Returns a simple symbol that will be colored based on state.
fn get_branch_icon(branch: &VcsBranchInfo) -> &'static str {
    if branch.is_current {
        "*" // Current branch
    } else if branch.is_default {
        "○" // Default/main branch
    } else {
        match branch.state {
            VcsBranchState::Merged => "✓", // Merged branch
            VcsBranchState::Stale => "!",  // Stale branch
            VcsBranchState::Active => "○", // Active branch
            VcsBranchState::Unknown => "?",
        }
    }
}

/// Format branch name as plain text (without ANSI codes) for ratatui rendering.
fn format_branch_name_plain(branch: &VcsBranchInfo) -> String {
    let mut name = branch.name.clone();

    if branch.is_protected {
        name = format!("{} [protected]", name);
    }

    if branch.is_remote {
        if let Some(remote) = &branch.remote {
            name = format!("{}/{}", remote, name);
        }
    }

    name
}

/// Get ratatui Style for a branch state.
fn get_branch_state_style(state: &VcsBranchState) -> Style {
    match state {
        VcsBranchState::Active => Style::default().fg(Color::Green),
        VcsBranchState::Merged => Style::default().fg(Color::Cyan),
        VcsBranchState::Stale => Style::default().fg(Color::Yellow),
        VcsBranchState::Unknown => Style::default().add_modifier(Modifier::DIM),
    }
}

/// Format branch state as plain text (without ANSI codes) for ratatui rendering.
fn format_branch_state_plain(state: &VcsBranchState) -> &'static str {
    match state {
        VcsBranchState::Active => "active",
        VcsBranchState::Merged => "merged",
        VcsBranchState::Stale => "stale",
        VcsBranchState::Unknown => "unknown",
    }
}

/// Format branch state with color (for non-table output).
fn format_branch_state(state: &VcsBranchState) -> String {
    match state {
        VcsBranchState::Active => "active".green().to_string(),
        VcsBranchState::Merged => "merged".cyan().to_string(),
        VcsBranchState::Stale => "stale".yellow().to_string(),
        VcsBranchState::Unknown => "unknown".dim().to_string(),
    }
}

/// Format a SystemTime as a relative time string.
fn format_relative_time(time: Option<SystemTime>) -> String {
    let Some(t) = time else {
        return "-".to_string();
    };

    let now = SystemTime::now();
    let duration = now.duration_since(t).unwrap_or(Duration::ZERO);

    let secs = duration.as_secs();
    if secs < 60 {
        "just now".to_string()
    } else if secs < 3600 {
        let mins = secs / 60;
        format!("{} min{} ago", mins, if mins == 1 { "" } else { "s" })
    } else if secs < 86400 {
        let hours = secs / 3600;
        format!("{} hour{} ago", hours, if hours == 1 { "" } else { "s" })
    } else if secs < 604800 {
        let days = secs / 86400;
        format!("{} day{} ago", days, if days == 1 { "" } else { "s" })
    } else if secs < 2629746 {
        let weeks = secs / 604800;
        format!("{} week{} ago", weeks, if weeks == 1 { "" } else { "s" })
    } else {
        let months = secs / 2629746;
        format!("{} month{} ago", months, if months == 1 { "" } else { "s" })
    }
}

/// Show detailed information about a branch.
async fn show_branch(vcs_repo: &VcsRepo, args: &ShowArgs, json_output: bool) -> Result<()> {
    let branch_name = match &args.branch {
        Some(name) => name.clone(),
        None => vcs_repo.current_branch().context("Failed to get current branch")?,
    };

    let branch = vcs_repo
        .get_branch_info(&branch_name)
        .with_context(|| format!("Branch '{}' not found", branch_name))?;

    if json_output {
        let data = json!({
            "name": branch.name,
            "is_current": branch.is_current,
            "is_default": branch.is_default,
            "is_protected": branch.is_protected,
            "is_remote": branch.is_remote,
            "tip_commit": branch.tip_commit,
            "tip_commit_message": branch.tip_commit_message,
            "tip_commit_time": branch.tip_commit_time.map(|t| t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()),
            "ahead_count": branch.ahead_count,
            "behind_count": branch.behind_count,
            "upstream": branch.upstream,
            "remote": branch.remote,
            "state": branch.state.to_string(),
        });
        println!("{}", serde_json::to_string_pretty(&data)?);
    } else {
        println!(
            "{} {}",
            get_branch_icon(&branch),
            branch.name.clone().bold()
        );
        println!();
        println!("  State:        {}", format_branch_state(&branch.state));

        if branch.is_current {
            println!("  Current:      ✓");
        }
        if branch.is_default {
            println!("  Default:      ✓");
        }
        if branch.is_protected {
            println!("  Protected:    ✓");
        }

        if let Some(commit) = &branch.tip_commit {
            println!("  Tip Commit:   {}", &commit[..commit.len().min(8)]);
        }
        if let Some(msg) = &branch.tip_commit_message {
            // Truncate message to first line
            let first_line = msg.lines().next().unwrap_or(msg);
            let truncated = if first_line.len() > 60 {
                format!("{}...", &first_line[..57])
            } else {
                first_line.to_string()
            };
            println!("  Commit Msg:   {}", truncated);
        }
        println!(
            "  Last Updated: {}",
            format_relative_time(branch.tip_commit_time)
        );

        if let Some(ahead_behind) = branch.ahead_behind_display() {
            println!("  Ahead/Behind: {}", ahead_behind);
        }

        if let Some(upstream) = &branch.upstream {
            println!("  Upstream:     {}", upstream);
        }
    }

    Ok(())
}

/// Create a new branch.
async fn create_branch(vcs_repo: &VcsRepo, args: &CreateArgs, json_output: bool) -> Result<()> {
    // Validate branch name
    if !VcsRepo::valid_branch_name(&args.name) {
        anyhow::bail!("Invalid branch name: {}", args.name);
    }

    // Check if branch already exists
    if vcs_repo.branch_exists(&args.name)? {
        anyhow::bail!("Branch '{}' already exists", args.name);
    }

    // Create branch
    if let Some(from_ref) = &args.from {
        vcs_repo.create_branch_from(&args.name, from_ref).with_context(|| {
            format!(
                "Failed to create branch '{}' from '{}'",
                args.name, from_ref
            )
        })?;
    } else {
        vcs_repo
            .create_local_branch(&args.name)
            .with_context(|| format!("Failed to create branch '{}'", args.name))?;
    }

    // Checkout if requested
    if args.checkout {
        vcs_repo
            .checkout_branch(&args.name)
            .with_context(|| format!("Failed to checkout branch '{}'", args.name))?;
    }

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "created": true,
                "branch": args.name,
                "from": args.from,
                "checked_out": args.checkout
            }))?
        );
    } else {
        let from_msg = args.from.as_ref().map(|f| format!(" from '{}'", f)).unwrap_or_default();
        println!(
            "✓ Created branch '{}'{}",
            args.name.clone().green(),
            from_msg
        );

        if args.checkout {
            println!("  Switched to branch '{}'", args.name);
        }
    }

    Ok(())
}

/// Delete one or more branches.
async fn delete_branches(vcs_repo: &VcsRepo, args: &DeleteArgs, json_output: bool) -> Result<()> {
    // Check for protected branches
    for branch in &args.branches {
        if vcs_repo.is_protected_branch(branch) && !args.force {
            anyhow::bail!(
                "Branch '{}' is protected. Use --force to delete it.",
                branch
            );
        }
    }

    // Confirm deletion unless --yes flag is set
    if !args.yes && !json_output {
        println!("Branches to delete:");
        for branch in &args.branches {
            println!("  - {}", branch);
        }
        print!("\nDelete {} branch(es)? [y/N] ", args.branches.len());
        io::stdout().flush()?;

        let mut response = String::new();
        io::stdin().read_line(&mut response)?;

        if !response.trim().eq_ignore_ascii_case("y") {
            println!("Cancelled.");
            return Ok(());
        }
    }

    let mut deleted = Vec::new();
    let mut errors = Vec::new();

    for branch in &args.branches {
        match vcs_repo.delete_branch(branch, args.force) {
            Ok(()) => {
                deleted.push(branch.clone());
                if !json_output {
                    println!("  ✓ Deleted: {}", branch);
                }
            }
            Err(e) => {
                errors.push((branch.clone(), e.to_string()));
                if !json_output {
                    eprintln!("  ✗ Failed to delete {}: {}", branch, e);
                }
            }
        }
    }

    // TODO: Handle remote branch deletion if args.remote is true
    if args.remote && !deleted.is_empty() && !json_output {
        println!("\nNote: Remote branch deletion not yet implemented");
    }

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "deleted": deleted,
                "errors": errors,
            }))?
        );
    } else if errors.is_empty() {
        println!("\n✓ Deleted {} branch(es)", deleted.len());
    } else {
        println!(
            "\nDeleted {} branch(es), {} error(s)",
            deleted.len(),
            errors.len()
        );
    }

    Ok(())
}

/// Switch to a branch.
async fn switch_branch(vcs_repo: &VcsRepo, args: &SwitchArgs, json_output: bool) -> Result<()> {
    let branch_exists = vcs_repo.branch_exists(&args.branch)?;

    // If branch doesn't exist and --create is set, create it
    if !branch_exists {
        if args.create {
            vcs_repo
                .create_local_branch(&args.branch)
                .with_context(|| format!("Failed to create branch '{}'", args.branch))?;
        } else {
            anyhow::bail!(
                "Branch '{}' does not exist. Use --create to create it.",
                args.branch
            );
        }
    }

    // Check for uncommitted changes
    if vcs_repo.has_uncommitted_changes()? {
        if json_output {
            eprintln!("Warning: You have uncommitted changes");
        } else {
            println!(
                "{} You have uncommitted changes that may be affected by switching branches.",
                "Warning:".yellow()
            );
        }
    }

    // Switch to the branch
    vcs_repo
        .checkout_branch(&args.branch)
        .with_context(|| format!("Failed to switch to branch '{}'", args.branch))?;

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "switched": true,
                "branch": args.branch,
                "created": !branch_exists && args.create
            }))?
        );
    } else {
        let created_msg = if !branch_exists && args.create {
            " (newly created)"
        } else {
            ""
        };
        println!(
            "✓ Switched to branch '{}'{}",
            args.branch.clone().green(),
            created_msg
        );
    }

    Ok(())
}

/// Rename a branch.
async fn rename_branch(vcs_repo: &VcsRepo, args: &RenameArgs, json_output: bool) -> Result<()> {
    // Determine old and new names
    let (old_name, new_name) = if let Some(new) = &args.new_name {
        (args.old_name.clone(), new.clone())
    } else {
        // If only one name provided, rename current branch to that name
        let current = vcs_repo.current_branch().context("Failed to get current branch")?;
        (current, args.old_name.clone())
    };

    // Validate new name
    if !VcsRepo::valid_branch_name(&new_name) {
        anyhow::bail!("Invalid branch name: {}", new_name);
    }

    // Perform rename
    vcs_repo
        .rename_branch(&old_name, &new_name)
        .with_context(|| format!("Failed to rename branch '{}' to '{}'", old_name, new_name))?;

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "renamed": true,
                "old_name": old_name,
                "new_name": new_name
            }))?
        );
    } else {
        println!("✓ Renamed branch '{}' to '{}'", old_name, new_name.green());
    }

    Ok(())
}

/// Clean up merged or stale branches.
async fn cleanup_branches(vcs_repo: &VcsRepo, args: &CleanupArgs, json_output: bool) -> Result<()> {
    if !args.merged && args.stale_days.is_none() {
        anyhow::bail!("Specify at least one of --merged or --stale-days");
    }

    let mut branches_to_delete = Vec::new();

    // Find merged branches
    if args.merged {
        let merged = vcs_repo.get_merged_branches().context("Failed to get merged branches")?;
        for name in merged {
            // Don't delete current or protected branches
            if !vcs_repo.is_protected_branch(&name) {
                if let Ok(current) = vcs_repo.current_branch() {
                    if name != current {
                        branches_to_delete.push((name, "merged"));
                    }
                }
            }
        }
    }

    // Find stale branches
    if let Some(days) = args.stale_days {
        let branches = vcs_repo.list_branches_with_info().context("Failed to list branches")?;
        for branch in branches {
            if !branch.is_current
                && !branch.is_protected
                && !branch.is_remote
                && vcs_repo.is_branch_stale(&branch.name, days).unwrap_or(false)
            {
                // Check if already in list
                if !branches_to_delete.iter().any(|(n, _)| n == &branch.name) {
                    branches_to_delete.push((branch.name, "stale"));
                }
            }
        }
    }

    if branches_to_delete.is_empty() {
        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "branches_found": 0,
                    "deleted": []
                }))?
            );
        } else {
            println!("No branches to clean up.");
        }
        return Ok(());
    }

    // Show what would be deleted
    if !json_output {
        println!("Branches to delete:");
        for (name, reason) in &branches_to_delete {
            println!("  - {} ({})", name, reason);
        }
    }

    // Dry run - just show and exit
    if args.dry_run {
        if json_output {
            let branches: Vec<_> = branches_to_delete
                .iter()
                .map(|(name, reason)| json!({"name": name, "reason": reason}))
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "dry_run": true,
                    "branches_found": branches.len(),
                    "branches": branches
                }))?
            );
        } else {
            println!("\n(Dry run - no branches deleted)");
        }
        return Ok(());
    }

    // Confirm deletion unless --yes flag is set
    if !args.yes && !json_output {
        print!("\nDelete {} branch(es)? [y/N] ", branches_to_delete.len());
        io::stdout().flush()?;

        let mut response = String::new();
        io::stdin().read_line(&mut response)?;

        if !response.trim().eq_ignore_ascii_case("y") {
            println!("Cancelled.");
            return Ok(());
        }
    }

    // Delete branches
    let mut deleted = Vec::new();
    let mut errors = Vec::new();

    for (name, reason) in &branches_to_delete {
        match vcs_repo.delete_branch(name, false) {
            Ok(()) => {
                deleted.push((name.clone(), reason.to_string()));
                if !json_output {
                    println!("  ✓ Deleted: {} ({})", name, reason);
                }
            }
            Err(e) => {
                errors.push((name.clone(), e.to_string()));
                if !json_output {
                    eprintln!("  ✗ Failed to delete {}: {}", name, e);
                }
            }
        }
    }

    if json_output {
        let deleted_json: Vec<_> = deleted
            .iter()
            .map(|(name, reason)| json!({"name": name, "reason": reason}))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "deleted": deleted_json,
                "errors": errors,
            }))?
        );
    } else {
        println!("\n✓ Deleted {} branch(es)", deleted.len());
        if !errors.is_empty() {
            println!("  Errors: {}", errors.len());
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_relative_time_just_now() {
        let now = SystemTime::now();
        assert_eq!(format_relative_time(Some(now)), "just now");
    }

    #[test]
    fn test_format_relative_time_minutes() {
        let time = SystemTime::now() - Duration::from_secs(120);
        assert_eq!(format_relative_time(Some(time)), "2 mins ago");
    }

    #[test]
    fn test_format_relative_time_hours() {
        let time = SystemTime::now() - Duration::from_secs(3600 * 3);
        assert_eq!(format_relative_time(Some(time)), "3 hours ago");
    }

    #[test]
    fn test_format_relative_time_days() {
        let time = SystemTime::now() - Duration::from_secs(86400 * 2);
        assert_eq!(format_relative_time(Some(time)), "2 days ago");
    }

    #[test]
    fn test_format_relative_time_none() {
        assert_eq!(format_relative_time(None), "-");
    }

    #[test]
    fn test_get_branch_icon_current() {
        let branch = VcsBranchInfo::new_current("main".to_string());
        assert_eq!(get_branch_icon(&branch), "*");
    }

    #[test]
    fn test_get_branch_icon_merged() {
        let branch = VcsBranchInfo::new("feature".to_string()).with_state(VcsBranchState::Merged);
        assert_eq!(get_branch_icon(&branch), "✓");
    }

    #[test]
    fn test_get_branch_icon_stale() {
        let branch = VcsBranchInfo::new("old".to_string()).with_state(VcsBranchState::Stale);
        assert_eq!(get_branch_icon(&branch), "!");
    }
}
