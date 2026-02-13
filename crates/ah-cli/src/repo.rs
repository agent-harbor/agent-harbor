// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI commands for repository management.
//!
//! This module implements the `ah repo` subcommands for managing the repository catalog.
//! It integrates with the RepositoryRegistry from ah-core to provide CLI access to
//! repository discovery, listing, and metadata management.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print to stdout/stderr

use ah_config_types::repositories::{LocalProviderConfig, RepositoriesConfig};
use ah_core::repository::{RepositoryRegistry, RepositoryRegistryConfig};
use ah_core::{RepositoryInfo, RepositoryProvider, RepositoryState};
use ah_local_db::connection::Database;
use ah_repo::{VcsRepo, WorktreeInfo};
use ah_repo_providers::LocalProvider;
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use crossterm::style::Stylize;
use ratatui::style::{Color, Modifier, Style};
use serde_json::json;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

use crate::branch::BranchArgs;
use crate::table_utils::{GridTable, StyledCell};

/// Repository management commands.
#[derive(Debug, Clone, Args)]
pub struct RepoArgs {
    /// Output format for repository information
    #[arg(long, global = true)]
    pub json: bool,

    /// Compact output (less verbose)
    #[arg(long, global = true)]
    pub compact: bool,

    #[command(subcommand)]
    pub command: RepoCommands,
}

/// Available repository subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum RepoCommands {
    /// List all known repositories
    List(ListArgs),

    /// Scan filesystem for repositories
    Scan(ScanArgs),

    /// Show detailed information about a repository
    Show(ShowArgs),

    /// Add a repository to the catalog
    Add(AddArgs),

    /// Forget a repository (remove from catalog without deleting files)
    Forget(ForgetArgs),

    /// Refresh the catalog by removing deleted repositories
    Refresh(RefreshArgs),

    /// Branch management commands
    Branch(BranchArgs),
}

/// Arguments for `ah repo list`
#[derive(Debug, Clone, Args)]
pub struct ListArgs {
    /// Only show local repositories
    #[arg(long)]
    pub local: bool,

    /// Only show repositories from a specific provider
    #[arg(long)]
    pub provider: Option<String>,

    /// Search query to filter repositories
    #[arg(short, long)]
    pub search: Option<String>,

    /// Sort by field (name, path, last-accessed)
    #[arg(long, default_value = "last-accessed")]
    pub sort: String,

    /// Show worktrees grouped under each repository
    #[arg(long)]
    pub show_worktrees: bool,
}

/// Arguments for `ah repo scan`
#[derive(Debug, Clone, Args)]
pub struct ScanArgs {
    /// Path to scan for repositories (defaults to configured scan paths)
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Clear cache before scanning
    #[arg(long)]
    pub refresh: bool,

    /// Directory depth to scan (default: 1)
    #[arg(long, default_value = "1")]
    pub depth: usize,

    /// Exclude patterns (glob syntax)
    #[arg(long)]
    pub exclude: Vec<String>,
}

/// Arguments for `ah repo show`
#[derive(Debug, Clone, Args)]
pub struct ShowArgs {
    /// Repository name to look up
    #[arg(long = "repo-name")]
    pub repo_name: Option<String>,

    /// Repository ID to look up
    #[arg(long = "repo-id")]
    pub repo_id: Option<String>,

    /// Repository path to look up
    #[arg(long = "repo-path")]
    pub repo_path: Option<PathBuf>,

    /// Show all branches
    #[arg(long)]
    pub branches: bool,
}

/// Arguments for `ah repo add`
#[derive(Debug, Clone, Args)]
pub struct AddArgs {
    /// Repository path or URL
    pub path: PathBuf,

    /// Custom name for the repository
    #[arg(long)]
    pub name: Option<String>,
}

/// Arguments for `ah repo refresh`
#[derive(Debug, Clone, Args)]
pub struct RefreshArgs {
    /// Perform a dry run (show what would be removed without removing)
    #[arg(long)]
    pub dry_run: bool,

    /// Skip confirmation prompt
    #[arg(short = 'y', long)]
    pub yes: bool,
}

/// Arguments for `ah repo forget`
#[derive(Debug, Clone, Args)]
pub struct ForgetArgs {
    /// Repository path or ID (not required if --all is used)
    #[arg(required_unless_present = "all")]
    pub repository: Option<String>,

    /// Forget all repositories from the catalog
    #[arg(long, conflicts_with = "repository")]
    pub all: bool,

    /// Skip confirmation prompt
    #[arg(short = 'y', long)]
    pub yes: bool,
}

impl RepoArgs {
    /// Execute the repository command.
    pub async fn run(self, config_path: Option<&str>) -> Result<()> {
        // Load configuration
        let config_result = crate::config::load_config(None, config_path, None)?;
        let repo_config = config_result
            .resolved_json
            .get("repositories")
            .and_then(|v| serde_json::from_value::<RepositoriesConfig>(v.clone()).ok())
            .unwrap_or_default();

        // Initialize database using the default agent-harbor database location
        let db = Database::open_default().await?;

        // Create registry
        let registry = create_registry(&db, &repo_config).await?;

        // Execute subcommand
        match self.command {
            RepoCommands::List(args) => {
                let repos = list_repositories(&registry, &args).await?;
                if self.json {
                    print_repositories_json(&repos, &registry, args.show_worktrees)?;
                } else if args.show_worktrees {
                    print_repositories_with_worktrees(&repos, &registry, self.compact)?;
                } else {
                    print_repositories_table(&repos, &registry, self.compact)?;
                }
            }
            RepoCommands::Scan(args) => {
                scan_repositories(&registry, &repo_config, &args, self.json).await?;
            }
            RepoCommands::Show(args) => {
                show_repository(&registry, &args, self.json).await?;
            }
            RepoCommands::Add(args) => {
                add_repository(&registry, &args, self.json).await?;
            }
            RepoCommands::Forget(args) => {
                forget_repository(&registry, &args, self.json).await?;
            }
            RepoCommands::Refresh(args) => {
                refresh_catalog(&registry, &args, self.json).await?;
            }
            RepoCommands::Branch(mut args) => {
                // Propagate global --json flag to branch subcommand
                if self.json {
                    args.json = true;
                }
                // Pass registry to enable repository name resolution
                args.run(&registry).await?;
            }
        }

        Ok(())
    }
}

/// Create and configure a repository registry.
async fn create_registry(db: &Database, config: &RepositoriesConfig) -> Result<RepositoryRegistry> {
    let registry_config = RepositoryRegistryConfig {
        cache_ttl: config.cache_ttl(),
        max_cached_repos: config.max_cached_repos,
        max_cached_vcs_repos: config.max_cached_vcs_repos,
    };

    let registry = RepositoryRegistry::new(db.clone(), registry_config)?;

    // Register local provider if enabled
    if config.local.enabled {
        let provider = create_local_provider(&config.local);
        registry.register_provider(Arc::new(provider));
    }

    Ok(registry)
}

/// Create a local filesystem provider from configuration.
fn create_local_provider(config: &LocalProviderConfig) -> LocalProvider {
    let scan_paths = if config.scan_paths.is_empty() {
        // Default scan paths
        vec![
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("~")).join("code"),
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("~")).join("projects"),
        ]
    } else {
        config.scan_paths.iter().map(PathBuf::from).collect()
    };

    let mut provider = LocalProvider::new(scan_paths);

    provider = provider.with_max_depth(config.max_depth);
    provider = provider.with_exclude_patterns(config.exclude_patterns.clone());
    provider = provider.with_follow_symlinks(config.follow_symlinks);

    provider
}

/// List repositories based on filter criteria.
async fn list_repositories(
    registry: &RepositoryRegistry,
    args: &ListArgs,
) -> Result<Vec<RepositoryInfo>> {
    let mut repos = if let Some(query) = &args.search {
        registry.search(query).await?
    } else {
        registry.list_all().await?
    };

    // Filter out worktrees - only show main repositories
    // Worktrees will be displayed under their parent repo with --show-worktrees
    repos.retain(|repo| {
        registry
            .get_vcs_repo(&repo.path)
            .ok()
            .map(|vcs| !vcs.is_worktree())
            .unwrap_or(true) // Keep non-Git repos or if detection fails
    });

    // Filter by provider if specified
    if let Some(_provider_name) = &args.provider {
        repos.retain(|_repo| {
            // Check if the repository was discovered by this provider
            // For now, we consider all local repos as "local" provider
            // TODO: Implement provider tracking in RepositoryInfo metadata
            true
        });
    }

    // Filter local-only if requested
    if args.local {
        repos.retain(|repo| repo.remote_url.is_none());
    }

    // Sort repositories
    match args.sort.as_str() {
        "name" => repos.sort_by(|a, b| a.name.cmp(&b.name)),
        "path" => repos.sort_by(|a, b| a.path.cmp(&b.path)),
        "last-accessed" => repos.sort_by(|a, b| b.last_accessed.cmp(&a.last_accessed)),
        _ => {} // Keep default order
    }

    Ok(repos)
}

/// Get worktree count for a repository.
fn get_worktree_count(registry: &RepositoryRegistry, repo: &RepositoryInfo) -> usize {
    registry
        .get_vcs_repo(&repo.path)
        .ok()
        .and_then(|vcs| vcs.list_worktrees().ok())
        .map(|wts| wts.len())
        .unwrap_or(0)
}

/// Get worktrees for a repository.
fn get_worktrees(registry: &RepositoryRegistry, repo: &RepositoryInfo) -> Vec<WorktreeInfo> {
    registry
        .get_vcs_repo(&repo.path)
        .ok()
        .and_then(|vcs| vcs.list_worktrees().ok())
        .unwrap_or_default()
}

/// Print repositories in JSON format.
fn print_repositories_json(
    repos: &[RepositoryInfo],
    registry: &RepositoryRegistry,
    include_worktrees: bool,
) -> Result<()> {
    let repos_with_worktrees: Vec<_> = repos
        .iter()
        .map(|repo| {
            let worktrees = get_worktrees(registry, repo);
            let ah_managed = worktrees.iter().filter(|w| w.is_ah_managed).count();
            let unmanaged = worktrees.iter().filter(|w| !w.is_ah_managed).count();

            let mut repo_json = json!({
                "id": repo.id,
                "name": repo.name,
                "path": repo.path,
                "remote_url": repo.remote_url,
                "current_branch": repo.current_branch,
                "vcs_type": format!("{:?}", repo.vcs_type),
                "state": format!("{}", repo.state),
                "worktree_count": worktrees.len(),
                "worktrees_ah_managed": ah_managed,
                "worktrees_unmanaged": unmanaged,
            });

            if include_worktrees {
                repo_json["worktrees"] = json!(
                    worktrees
                        .iter()
                        .map(|w| json!({
                            "path": w.path,
                            "branch": w.branch,
                            "is_ah_managed": w.is_ah_managed,
                        }))
                        .collect::<Vec<_>>()
                );
            }

            repo_json
        })
        .collect();

    let json = json!({
        "repositories": repos_with_worktrees,
        "count": repos.len()
    });
    println!("{}", serde_json::to_string_pretty(&json)?);
    Ok(())
}

/// Print repositories in a formatted table using ratatui.
///
/// This function uses ratatui's Table widget to render a properly formatted table
/// that adapts to the current terminal width, ensuring columns are never truncated
/// in the middle of content. The table uses percentage-based column widths to
/// distribute space appropriately.
fn print_repositories_table(
    repos: &[RepositoryInfo],
    registry: &RepositoryRegistry,
    compact: bool,
) -> Result<()> {
    if repos.is_empty() {
        println!("No repositories found.");
        return Ok(());
    }

    // Build the grid table with headers
    let mut table = if compact {
        GridTable::new().compact(true).headers(vec!["Name", "Path", "Branch", "WT"])
    } else {
        GridTable::new().title("Repositories").headers(vec![
            "Name",
            "Path",
            "Branch",
            "State",
            "VCS",
            "Worktrees",
        ])
    };

    // Build data rows
    for repo in repos {
        let icon = get_repo_icon(repo);
        let branch = repo.current_branch.as_deref().unwrap_or("-");
        let path_str = abbreviate_home_dir(&repo.path);
        let worktree_count = get_worktree_count(registry, repo);
        let wt_str = worktree_count.to_string();

        if compact {
            table = table.row(vec![
                StyledCell::new(&repo.name),
                StyledCell::new(&path_str),
                StyledCell::new(branch),
                StyledCell::new(&wt_str),
            ]);
        } else {
            let state_style = get_state_style(&repo.state);
            let state_str = format_state_plain(&repo.state);
            // Combine icon with state
            let state_with_icon = format!("{} {}", icon, state_str);

            table = table.row(vec![
                StyledCell::new(&repo.name),
                StyledCell::new(&path_str),
                StyledCell::new(branch),
                StyledCell::styled(state_with_icon, state_style),
                StyledCell::new(format!("{:?}", repo.vcs_type)),
                StyledCell::new(&wt_str),
            ]);
        }
    }

    print!("{}", table.render());
    println!("Total: {} repositories", repos.len());

    Ok(())
}

/// Print repositories with their worktrees grouped together.
///
/// Each repository is displayed in its own table section with its worktrees
/// listed underneath, allowing users to see the relationship between
/// main repositories and their associated worktrees.
fn print_repositories_with_worktrees(
    repos: &[RepositoryInfo],
    registry: &RepositoryRegistry,
    compact: bool,
) -> Result<()> {
    if repos.is_empty() {
        println!("No repositories found.");
        return Ok(());
    }

    let mut total_worktrees = 0;

    for repo in repos {
        let worktrees = get_worktrees(registry, repo);
        total_worktrees += worktrees.len();

        // Print repository header
        let icon = get_repo_icon(repo);
        println!(
            "\n{} {} ({})",
            icon,
            repo.name.clone().bold(),
            abbreviate_home_dir(&repo.path)
        );

        if worktrees.is_empty() {
            println!("  No worktrees");
            continue;
        }

        // Build worktree table
        let mut table = if compact {
            GridTable::new().compact(true).headers(vec!["Path", "Branch", "Type"])
        } else {
            GridTable::new().headers(vec!["Path", "Branch", "Type"])
        };

        for wt in &worktrees {
            let wt_path = abbreviate_home_dir(&wt.path);
            let branch = if wt.branch.is_empty() {
                "(no branch)".to_string()
            } else {
                wt.branch.clone()
            };
            let wt_type = if wt.is_ah_managed {
                "AH-managed"
            } else {
                "Manual"
            };

            // Highlight main worktree (same path as repo)
            let is_main = wt.path == repo.path;
            if is_main {
                table = table.row(vec![
                    StyledCell::styled(&wt_path, Style::default().add_modifier(Modifier::BOLD)),
                    StyledCell::styled(&branch, Style::default().add_modifier(Modifier::BOLD)),
                    StyledCell::styled("Main", Style::default().fg(Color::Cyan)),
                ]);
            } else {
                let type_style = if wt.is_ah_managed {
                    Style::default().fg(Color::Green)
                } else {
                    Style::default().fg(Color::Yellow)
                };
                table = table.row(vec![
                    StyledCell::new(&wt_path),
                    StyledCell::new(&branch),
                    StyledCell::styled(wt_type, type_style),
                ]);
            }
        }

        print!("{}", table.render());
    }

    println!(
        "\nTotal: {} repositories, {} worktrees",
        repos.len(),
        total_worktrees
    );

    Ok(())
}

/// Get an icon representing the repository type/state.
fn get_repo_icon(repo: &RepositoryInfo) -> &'static str {
    match repo.state {
        RepositoryState::Healthy => "✔",
        RepositoryState::Inaccessible => "!",
        RepositoryState::Dirty => "\u{F448}", // Nerd Font sync icon `nf-oct-pencil`
        RepositoryState::Unknown => "?",
    }
}

/// Get ratatui Style for a repository state.
fn get_state_style(state: &RepositoryState) -> Style {
    match state {
        RepositoryState::Healthy => Style::default().fg(Color::Green),
        RepositoryState::Inaccessible => Style::default().fg(Color::Red),
        RepositoryState::Dirty => Style::default().fg(Color::Yellow),
        RepositoryState::Unknown => Style::default().add_modifier(Modifier::DIM),
    }
}

/// Format repository state as plain text (without ANSI codes).
fn format_state_plain(state: &RepositoryState) -> &'static str {
    match state {
        RepositoryState::Healthy => "clean",
        RepositoryState::Inaccessible => "inaccessible",
        RepositoryState::Dirty => "dirty",
        RepositoryState::Unknown => "unknown",
    }
}

/// Format repository state with color (for non-table output).
fn format_state(state: &RepositoryState) -> String {
    match state {
        RepositoryState::Healthy => "clean".green().to_string(),
        RepositoryState::Inaccessible => "inaccessible".red().to_string(),
        RepositoryState::Dirty => "dirty".yellow().to_string(),
        RepositoryState::Unknown => "unknown".dim().to_string(),
    }
}

/// Abbreviate the home directory in a path with `~`.
///
/// This makes paths more readable in terminal output by replacing
/// the user's home directory prefix with the conventional `~` shorthand.
fn abbreviate_home_dir(path: &std::path::Path) -> String {
    if let Some(home) = dirs::home_dir() {
        if let Ok(suffix) = path.strip_prefix(&home) {
            return format!("~/{}", suffix.display());
        }
    }
    path.to_string_lossy().into_owned()
}

/// Scan filesystem for repositories and add them to the catalog.
async fn scan_repositories(
    registry: &RepositoryRegistry,
    config: &RepositoriesConfig,
    args: &ScanArgs,
    json_output: bool,
) -> Result<()> {
    // Create a temporary local provider for scanning
    let local_config = &config.local;

    let scan_paths = if let Some(path) = &args.path {
        vec![path.clone()]
    } else if !local_config.scan_paths.is_empty() {
        local_config.scan_paths.iter().map(PathBuf::from).collect()
    } else {
        vec![
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("~")).join("code"),
            dirs::home_dir().unwrap_or_else(|| PathBuf::from("~")).join("projects"),
        ]
    };

    let mut provider = LocalProvider::new(scan_paths.clone());

    provider = provider.with_max_depth(args.depth);

    let mut exclude_patterns = local_config.exclude_patterns.clone();
    exclude_patterns.extend(args.exclude.clone());
    provider = provider.with_exclude_patterns(exclude_patterns);

    // Clear cache if requested
    if args.refresh {
        provider.clear_cache().await;
    }

    if !json_output {
        println!(
            "Scanning directories: {}",
            scan_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    // Discover repositories
    let discovered_repos = provider.list_repositories().await?;

    if !json_output {
        println!("Found {} repositories", discovered_repos.len());
    }

    // Add to registry
    let mut added_count = 0;
    let mut skipped_count = 0;
    let mut error_count = 0;
    let total_found = discovered_repos.len();

    for repo in discovered_repos {
        match registry.get_by_id(&repo.id).await? {
            Some(_) => {
                skipped_count += 1;
            }
            None => match registry.add(repo.clone()).await {
                Ok(()) => {
                    added_count += 1;
                    if !json_output {
                        println!("  ✓ Added: {}", repo.name);
                    }
                }
                Err(e) => {
                    error_count += 1;
                    if !json_output {
                        eprintln!("  ✗ Failed to add {}: {}", repo.name, e);
                    }
                }
            },
        }
    }

    if json_output {
        let result = json!({
            "total_found": total_found,
            "added": added_count,
            "skipped": skipped_count,
            "errors": error_count
        });
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        println!("\nScan complete:");
        println!("  Added: {}", added_count);
        println!("  Already in catalog: {}", skipped_count);
        if error_count > 0 {
            println!("  Errors: {}", error_count);
        }
    }

    Ok(())
}

/// Show detailed information about a repository.
async fn show_repository(
    registry: &RepositoryRegistry,
    args: &ShowArgs,
    json_output: bool,
) -> Result<()> {
    // Require at least one identifier
    if args.repo_id.is_none() && args.repo_name.is_none() && args.repo_path.is_none() {
        anyhow::bail!(
            "At least one of --repo-id, --repo-name, or --repo-path must be specified.\n\
             Use 'ah repo list' to see available repositories."
        );
    }

    // Try to find repository by the provided identifier(s)
    let repo = if let Some(id) = &args.repo_id {
        registry
            .get_by_id(id)
            .await?
            .context("Repository not found with the specified ID")?
    } else if let Some(path) = &args.repo_path {
        registry
            .get_by_path(path)
            .await?
            .context("Repository not found at the specified path")?
    } else if let Some(name) = &args.repo_name {
        // Search by name
        let results = registry.search(name).await?;
        results
            .into_iter()
            .find(|r| r.name.eq_ignore_ascii_case(name))
            .context("Repository not found with the specified name")?
    } else {
        unreachable!("Already checked that at least one identifier is provided")
    };

    // Get VCS repo for additional info
    let vcs_repo = registry.get_vcs_repo(&repo.path).ok();

    // Get branch count
    let branch_count = vcs_repo
        .as_ref()
        .and_then(|vcs| vcs.branches().ok())
        .map(|b| b.len())
        .unwrap_or(0);

    // Get worktree info
    let worktrees = vcs_repo.as_ref().and_then(|vcs| vcs.list_worktrees().ok()).unwrap_or_default();

    let ah_managed_worktrees: Vec<_> = worktrees.iter().filter(|w| w.is_ah_managed).collect();
    let unmanaged_worktrees: Vec<_> = worktrees.iter().filter(|w| !w.is_ah_managed).collect();

    if json_output {
        let mut data = json!({
            "id": repo.id,
            "name": repo.name,
            "path": repo.path,
            "remote_url": repo.remote_url,
            "current_branch": repo.current_branch,
            "vcs_type": format!("{:?}", repo.vcs_type),
            "state": format!("{}", repo.state),
            "metadata": repo.metadata,
            "branch_count": branch_count,
            "worktrees": {
                "total": worktrees.len(),
                "ah_managed": ah_managed_worktrees.len(),
                "unmanaged": unmanaged_worktrees.len(),
                "list": worktrees.iter().map(|w| json!({
                    "path": w.path,
                    "branch": w.branch,
                    "is_ah_managed": w.is_ah_managed,
                })).collect::<Vec<_>>(),
            },
        });

        // Add branches if requested
        if args.branches {
            if let Some(vcs) = &vcs_repo {
                if let Ok(branches) = vcs.branches() {
                    data["branches"] = json!(branches);
                }
            }
        }

        println!("{}", serde_json::to_string_pretty(&data)?);
    } else {
        println!("{} {}", get_repo_icon(&repo), repo.name.bold());
        println!();
        println!("  ID:           {}", repo.id);
        println!("  Path:         {}", repo.path.display());
        println!("  VCS Type:     {:?}", repo.vcs_type);
        println!("  State:        {}", format_state(&repo.state));

        if let Some(remote) = &repo.remote_url {
            println!("  Remote URL:   {}", remote);
        }

        if let Some(branch) = &repo.current_branch {
            println!("  Branch:       {}", branch);
        }

        // Show branch and worktree counts
        println!("  Branches:     {}", branch_count);
        println!(
            "  Worktrees:    {} total ({} AH-managed, {} unmanaged)",
            worktrees.len(),
            ah_managed_worktrees.len(),
            unmanaged_worktrees.len()
        );

        // Show metadata if any
        if !repo.metadata.is_empty() {
            println!("\n  Metadata:");
            for (key, value) in &repo.metadata {
                println!("    {}: {}", key, value);
            }
        }

        // Show branches if requested
        if args.branches {
            if let Some(vcs) = &vcs_repo {
                if let Ok(branches) = vcs.branches() {
                    println!("\n  Branches:");
                    for branch in branches {
                        println!("    {}", branch);
                    }
                }
            }
        }

        // Show worktree details if there are any non-main worktrees
        if worktrees.len() > 1 {
            println!("\n  Worktree details:");
            for wt in &worktrees {
                let managed_indicator = if wt.is_ah_managed { " (AH)" } else { "" };
                println!(
                    "    {} [{}]{}",
                    wt.path.display(),
                    if wt.branch.is_empty() {
                        "(no branch)"
                    } else {
                        &wt.branch
                    },
                    managed_indicator
                );
            }
        }
    }

    Ok(())
}

/// Add a repository to the catalog.
async fn add_repository(
    registry: &RepositoryRegistry,
    args: &AddArgs,
    json_output: bool,
) -> Result<()> {
    // Validate path exists
    if !args.path.exists() {
        anyhow::bail!("Path does not exist: {}", args.path.display());
    }

    // Try to create a VcsRepo to validate it's a repository
    let vcs_repo = VcsRepo::new(&args.path)
        .with_context(|| format!("Not a valid repository: {}", args.path.display()))?;

    // Create RepositoryInfo
    let canonical_path = args.path.canonicalize()?;
    let name = args.name.clone().unwrap_or_else(|| {
        canonical_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string()
    });

    let remote_url = vcs_repo.default_remote_http_url().ok().flatten();
    let current_branch = vcs_repo.current_branch().ok();

    // Generate ID from canonical path
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    canonical_path.hash(&mut hasher);
    let id = format!("{:x}", hasher.finish());

    let mut repo = ah_core::RepositoryInfo::new(
        id,
        name.clone(),
        canonical_path.clone(),
        vcs_repo.vcs_type(),
    );
    repo.remote_url = remote_url;
    repo.current_branch = current_branch;
    repo.state = RepositoryState::Healthy;

    // Add to registry
    registry.add(repo.clone()).await?;

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "added": true,
                "repository": repo
            }))?
        );
    } else {
        println!("✓ Added repository: {}", name);
        println!("  ID:   {}", repo.id);
        println!("  Path: {}", repo.path.display());
    }

    Ok(())
}

/// Forget a repository (remove from catalog without deleting files).
async fn forget_repository(
    registry: &RepositoryRegistry,
    args: &ForgetArgs,
    json_output: bool,
) -> Result<()> {
    if args.all {
        // Forget all repositories
        let repos = registry.list_all().await?;

        if repos.is_empty() {
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "removed": 0,
                        "message": "No repositories to remove"
                    }))?
                );
            } else {
                println!("No repositories to remove.");
            }
            return Ok(());
        }

        // Confirm deletion unless --yes flag is set
        if !args.yes && !json_output {
            println!("Found {} repositories:", repos.len());
            for repo in &repos {
                println!("  - {} ({})", repo.name, repo.path.display());
            }
            print!("\nRemove all {} repositories? [y/N] ", repos.len());
            io::stdout().flush()?;

            let mut response = String::new();
            io::stdin().read_line(&mut response)?;

            if !response.trim().eq_ignore_ascii_case("y") {
                println!("Cancelled.");
                return Ok(());
            }
        }

        // Remove all repositories
        let mut removed_count = 0;
        let mut errors = Vec::new();

        for repo in &repos {
            match registry.remove(&repo.id).await {
                Ok(()) => {
                    removed_count += 1;
                    if !json_output {
                        println!("  ✓ Removed: {}", repo.name);
                    }
                }
                Err(e) => {
                    errors.push((repo.name.clone(), e.to_string()));
                    if !json_output {
                        eprintln!("  ✗ Failed to remove {}: {}", repo.name, e);
                    }
                }
            }
        }

        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "removed": removed_count,
                    "total": repos.len(),
                    "errors": errors
                }))?
            );
        } else {
            println!("\n✓ Removed {} repositories", removed_count);
            if !errors.is_empty() {
                println!("  Errors: {}", errors.len());
            }
        }
    } else {
        // Remove single repository
        let repository = args.repository.as_ref().unwrap();

        // Try to find repository by ID or path
        let repo = match registry.get_by_id(repository).await? {
            Some(r) => r,
            None => {
                let path = PathBuf::from(repository);
                registry.get_by_path(&path).await?.context("Repository not found")?
            }
        };

        // Confirm deletion unless --yes flag is set
        if !args.yes && !json_output {
            print!("Remove repository '{}' ({})? [y/N] ", repo.name, repo.id);
            io::stdout().flush()?;

            let mut response = String::new();
            io::stdin().read_line(&mut response)?;

            if !response.trim().eq_ignore_ascii_case("y") {
                println!("Cancelled.");
                return Ok(());
            }
        }

        // Remove from registry
        registry.remove(&repo.id).await?;

        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "removed": true,
                    "repository_id": repo.id
                }))?
            );
        } else {
            println!("✓ Removed repository: {}", repo.name);
        }
    }

    Ok(())
}

/// Refresh the repository catalog by removing entries for deleted repositories.
///
/// This function checks all repositories in the catalog and removes those
/// whose filesystem paths no longer exist.
async fn refresh_catalog(
    registry: &RepositoryRegistry,
    args: &RefreshArgs,
    json_output: bool,
) -> Result<()> {
    let repos = registry.list_all().await?;

    // Find repositories that no longer exist on the filesystem
    let mut missing_repos = Vec::new();
    for repo in &repos {
        if !repo.path.exists() {
            missing_repos.push(repo.clone());
        }
    }

    if missing_repos.is_empty() {
        if json_output {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "removed": 0,
                    "checked": repos.len(),
                    "message": "All repositories are accessible"
                }))?
            );
        } else {
            println!(
                "✔ All {} repositories are accessible. Nothing to remove.",
                repos.len()
            );
        }
        return Ok(());
    }

    // Show what will be removed
    if !json_output {
        println!(
            "Found {} repositories that no longer exist:",
            missing_repos.len()
        );
        for repo in &missing_repos {
            println!("  {} {}", "✗".red(), repo.path.display());
        }
        println!();
    }

    // Dry run - just show what would be removed
    if args.dry_run {
        if json_output {
            let paths: Vec<_> = missing_repos
                .iter()
                .map(|r| {
                    json!({
                        "id": r.id,
                        "name": r.name,
                        "path": r.path.display().to_string()
                    })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "dry_run": true,
                    "would_remove": paths.len(),
                    "checked": repos.len(),
                    "repositories": paths
                }))?
            );
        } else {
            println!(
                "Dry run: would remove {} repositories. Use without --dry-run to apply.",
                missing_repos.len()
            );
        }
        return Ok(());
    }

    // Confirm deletion unless --yes flag is set
    if !args.yes && !json_output {
        print!(
            "Remove {} missing repositories from catalog? [y/N] ",
            missing_repos.len()
        );
        io::stdout().flush()?;

        let mut response = String::new();
        io::stdin().read_line(&mut response)?;

        if !response.trim().eq_ignore_ascii_case("y") {
            println!("Cancelled.");
            return Ok(());
        }
    }

    // Remove missing repositories
    let mut removed_count = 0;
    let mut errors = Vec::new();

    for repo in &missing_repos {
        match registry.remove(&repo.id).await {
            Ok(()) => {
                removed_count += 1;
                if !json_output {
                    println!("  ✓ Removed: {} ({})", repo.name, repo.path.display());
                }
            }
            Err(e) => {
                errors.push((repo.name.clone(), e.to_string()));
                if !json_output {
                    eprintln!("  ✗ Failed to remove {}: {}", repo.name, e);
                }
            }
        }
    }

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "removed": removed_count,
                "checked": repos.len(),
                "errors": errors
            }))?
        );
    } else {
        println!(
            "\n✓ Removed {} missing repositories from catalog",
            removed_count
        );
        if !errors.is_empty() {
            println!("  Errors: {}", errors.len());
        }
    }

    Ok(())
}

/// Resolve a repository specification to a filesystem path.
///
/// This function provides a unified repository resolution strategy:
/// 1. If `repo_spec` is None, returns current directory
/// 2. Try to resolve via registry (by ID, name, or path)
/// 3. Fall back to filesystem resolution (treat as direct path)
///
/// This maintains backward compatibility while adding registry support.
pub async fn resolve_repository_path(
    registry: Option<&RepositoryRegistry>,
    repo_spec: Option<&str>,
) -> Result<PathBuf> {
    // If no spec provided, use current directory
    let Some(spec) = repo_spec else {
        return std::env::current_dir().context("Failed to get current directory");
    };

    // Try registry lookup first (if registry is available)
    if let Some(reg) = registry {
        // Try by ID first
        if let Ok(Some(repo)) = reg.get_by_id(spec).await {
            return Ok(repo.path);
        }

        // Try by path
        let spec_path = PathBuf::from(spec);
        if let Ok(Some(repo)) = reg.get_by_path(&spec_path).await {
            return Ok(repo.path);
        }

        // Try by search (name match)
        if let Ok(results) = reg.search(spec).await {
            if let Some(repo) = results.first() {
                return Ok(repo.path.clone());
            }
        }
    }

    // Fall back to filesystem resolution - treat spec as a path
    let path = PathBuf::from(spec);
    if path.exists() {
        Ok(path.canonicalize().context("Failed to canonicalize path")?)
    } else {
        // Return as-is if it doesn't exist yet (might be used for creation)
        Ok(path)
    }
}
