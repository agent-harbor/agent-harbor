// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// CLI commands intentionally print to stdout.
#![allow(clippy::disallowed_methods)]

//! CLI commands for managing session starting points.
//!
//! Starting points are pre-built, snapshot-backed workspace states from which
//! agent sessions can be launched almost instantly. These commands expose the
//! starting-point cache managed by the local database.
//!
//! ## Example Usage
//!
//! ```sh
//! # List all cached starting points
//! ah starting-points list
//!
//! # List starting points for a specific repository
//! ah starting-points list --repo https://github.com/org/repo.git
//!
//! # Output as JSON for scripting
//! ah starting-points list --json
//! ```

use ah_process_output::ReliableOutput;
use std::path::Path;

use ah_config_types::starting_point::TrackedRefConfig;
use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::{
    BuildConfig, StartingPoint, StartingPointKind, StorageStats,
};
use ah_fs_snapshots_traits::PreparedWorkspace;
use ah_local_db::{
    Database, PersistedStartingPointBacking, StartingPointRecord, StartingPointStore, TenantContext,
};
use ah_starting_point::{
    StartingPointProvider,
    branch_maintenance::{BranchMaintenanceRefresh, BranchMaintenanceStatus, RefreshTrigger},
};
use anyhow::{Context, Result};
use chrono::Utc;
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::rest_cli::{RestTargetArgs, print_json};
use ah_rest_api_contract::{
    NamedStartingPoint, NamedStartingPointList, NamedStartingPointResolution,
};

/// Resolve a local repository path into the canonical `repo_url` key used to
/// store and look up starting points, and to identify the repository in
/// user-facing output.
///
/// **Use this instead of `std::fs::canonicalize` for anything that becomes a
/// `repo_url`.** On Windows `std::fs::canonicalize` returns the *verbatim*
/// (extended-length) spelling `\\?\C:\…`. That prefix is a Win32 API escape
/// hatch, not part of the path, and it leaks in two damaging ways:
///
/// 1. **It is a database key.** `repo_url` is compared with `=` by
///    [`ah_local_db::StartingPointStore::list_by_repo`], so two spellings of
///    the same directory are two different repositories. That was a live
///    defect: `ah starting-points capture` with no `--repo` derives the key
///    from [`std::env::current_dir`], which Windows reports *without* the
///    prefix, while `--repo <path>` and `ah agent start --from-snapshot`
///    canonicalized *with* it — so a capture made one way could never be found
///    the other way.
/// 2. **It is printed.** `Repository: \\?\C:\Users\…` is noise no user should
///    see.
///
/// [`dunce::canonicalize`] performs the identical resolution (it calls
/// `std::fs::canonicalize` internally) and then strips the `\\?\` prefix
/// whenever the result is still a valid ordinary Win32 path — true for every
/// path Agent Harbor manages. On non-Windows targets it is a re-export of
/// `std::fs::canonicalize`, so behaviour there is byte-for-byte unchanged.
///
/// This matches the repository-identity spelling used by `ah-core`'s
/// repository catalog and `agent_paths`, and by `ah-fs-snapshots`' Git
/// helpers, so those surfaces agree with this one.
pub fn canonical_repo_key(path: &Path) -> Result<String> {
    let canonical = dunce::canonicalize(path)
        .with_context(|| format!("Failed to resolve repository path: {}", path.display()))?;
    canonical
        .to_str()
        .map(str::to_string)
        .context("Repository path is not valid UTF-8")
}

/// Parse cost weights from a "time:space:predictability" string.
///
/// The format is three colon-separated floating-point numbers representing
/// the relative importance of time (launch speed), space (storage footprint),
/// and predictability (workspace cleanliness) respectively.
///
/// # Errors
///
/// Returns an error if the string does not contain exactly three colon-separated
/// values, or if any value cannot be parsed as an `f64`.
///
/// # Examples
///
/// ```
/// # use ah_cli::starting_points::parse_cost_weights;
/// let (t, s, p) = parse_cost_weights("1.0:0.5:2.0").unwrap();
/// assert_eq!(t, 1.0);
/// assert_eq!(s, 0.5);
/// assert_eq!(p, 2.0);
/// ```
pub fn parse_cost_weights(s: &str) -> Result<(f64, f64, f64)> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 3 {
        anyhow::bail!(
            "Invalid cost-weights format '{}'. Expected 'time:space:predictability' \
             (e.g. '1.0:0.5:2.0')",
            s
        );
    }
    let time: f64 = parts[0]
        .trim()
        .parse()
        .context("Invalid time weight: must be a floating-point number")?;
    let space: f64 = parts[1]
        .trim()
        .parse()
        .context("Invalid space weight: must be a floating-point number")?;
    let predictability: f64 = parts[2]
        .trim()
        .parse()
        .context("Invalid predictability weight: must be a floating-point number")?;
    Ok((time, space, predictability))
}

/// Starting-point management commands.
#[derive(Debug, Clone, Args)]
pub struct StartingPointsArgs {
    /// Override cost weights for automatic starting point selection.
    ///
    /// Format: "time:space:predictability" (e.g. "1.0:0.5:2.0").
    /// These weights control the relative importance of launch speed,
    /// storage footprint, and workspace predictability when mode is "auto".
    #[arg(long)]
    pub cost_weights: Option<String>,

    #[command(subcommand)]
    pub command: StartingPointsCommands,
}

/// Available starting-point subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum StartingPointsCommands {
    /// List cached starting points, or with `--workspace` the named
    /// starting-point definitions of an enrolled workspace
    List(ListArgs),
    /// Show detailed information about a specific starting point, or with
    /// `--workspace` a named starting-point definition
    Show(ShowArgs),
    /// Resolve a named starting-point definition to its workspace
    /// starting-point descriptor and cache key
    Resolve(ResolveArgs),
    /// Create a new starting point from a local git repository
    Create(CreateArgs),
    /// Delete a starting point and reclaim disk space
    Delete(DeleteArgs),
    /// Capture the current workspace state as a dirty starting point
    Capture(CaptureArgs),
    /// Show cache status and statistics
    Status(StatusArgs),
    /// Inspect or trigger tracked-ref branch maintenance
    BranchMaintenance(BranchMaintenanceArgs),
}

/// Arguments for `ah starting-points list`.
#[derive(Debug, Clone, Args)]
pub struct ListArgs {
    /// Filter by repository URL (exact match)
    #[arg(long, conflicts_with = "workspace")]
    pub repo: Option<String>,

    /// List the named starting-point definitions of this enrolled workspace
    /// (`ws_<ULID>`) through the REST server, instead of cached starting
    /// points
    #[arg(long, value_name = "WS")]
    pub workspace: Option<String>,

    #[command(flatten)]
    pub rest: RestTargetArgs,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah starting-points show`.
#[derive(Debug, Clone, Args)]
pub struct ShowArgs {
    /// Starting point ID to display (with `--workspace`: the definition's
    /// name)
    pub id: String,

    /// Show the named starting-point definition `ID` of this enrolled
    /// workspace (`ws_<ULID>`) through the REST server
    #[arg(long, value_name = "WS")]
    pub workspace: Option<String>,

    #[command(flatten)]
    pub rest: RestTargetArgs,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah starting-points resolve`.
///
/// Resolves a named starting-point definition of an enrolled workspace to
/// its workspace starting-point descriptor and cache key, through the REST
/// server (`specs/Named-Starting-Points.md` § "Definition" → "Command line and
/// REST"). The server plans from the snapshot it recorded for the enrolled
/// commit and never fetches.
#[derive(Debug, Clone, Args)]
pub struct ResolveArgs {
    /// The definition's name
    pub name: String,

    /// The workspace (`ws_<ULID>`) whose definition it is
    #[arg(long, value_name = "WS")]
    pub workspace: String,

    #[command(flatten)]
    pub rest: RestTargetArgs,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

/// The REST path of a workspace's named starting points.
fn named_starting_points_path(workspace: &str) -> Result<String> {
    // The identity is checked here so that it cannot add path segments.
    if !ah_named_starting_points::definition::valid_workspace_id(workspace) {
        anyhow::bail!("{workspace:?} is not a workspace identity (ws_<ULID>)");
    }
    Ok(format!("/api/v1/workspaces/{workspace}/starting-points"))
}

/// The REST path of one named starting point.
fn named_starting_point_path(workspace: &str, name: &str) -> Result<String> {
    if !ah_named_starting_points::definition::valid_id(name) {
        anyhow::bail!("{name:?} is not a starting-point name");
    }
    Ok(format!("{}/{name}", named_starting_points_path(workspace)?))
}

fn print_named_starting_point_text(entry: &NamedStartingPoint) {
    let state = if entry.valid { "valid" } else { "refused" };
    println!("{} ({state}; from {})", entry.name, entry.origin_scope);
    if let Some(source) = &entry.origin_source {
        println!("  source: {source}");
    }
    for refusal in &entry.refusals {
        println!(
            "  refused: {}: {} ({})",
            refusal.field, refusal.message, refusal.reason
        );
    }
}

async fn list_named(
    workspace: &str,
    rest: &RestTargetArgs,
    json: bool,
    config: &Config,
) -> Result<()> {
    let target = rest.client_or_observe_local_daemon(config).await?;
    let list: NamedStartingPointList =
        target.get_json(&named_starting_points_path(workspace)?).await?;
    if json {
        print_json(&list)?;
    } else {
        println!(
            "Named starting points of {} ({}):",
            list.workspace_id,
            list.starting_points.len()
        );
        for entry in &list.starting_points {
            print_named_starting_point_text(entry);
        }
        for diagnostic in &list.diagnostics {
            println!("  note: {diagnostic}");
        }
    }
    Ok(())
}

async fn show_named(
    workspace: &str,
    name: &str,
    rest: &RestTargetArgs,
    json: bool,
    config: &Config,
) -> Result<()> {
    let target = rest.client_or_observe_local_daemon(config).await?;
    let entry: NamedStartingPoint =
        target.get_json(&named_starting_point_path(workspace, name)?).await?;
    if json {
        print_json(&entry)?;
    } else {
        print_named_starting_point_text(&entry);
        println!(
            "{}",
            serde_json::to_string_pretty(&entry.definition).context("render the definition")?
        );
    }
    Ok(())
}

impl ResolveArgs {
    /// Resolve the definition through the REST server.
    pub async fn run(self, config: &Config) -> Result<()> {
        let target = self.rest.client_or_observe_local_daemon(config).await?;
        let path = format!(
            "{}/resolution",
            named_starting_point_path(&self.workspace, &self.name)?
        );
        let resolution: NamedStartingPointResolution = target.get_json(&path).await?;
        if self.json {
            print_json(&resolution)?;
        } else {
            println!("Starting point: {}", resolution.name);
            println!("Workspace:      {}", resolution.workspace_id);
            println!("Cache key:      {}", resolution.cache_key);
            println!("Cache mode:     {}", resolution.cache_mode);
            println!("Selected:       {}", resolution.selected.join(", "));
            if let Some(focus) = &resolution.focus {
                println!("Focus:          {focus}");
            }
            println!(
                "Descriptor:\n{}",
                serde_json::to_string_pretty(&resolution.descriptor)
                    .context("render the descriptor")?
            );
        }
        Ok(())
    }
}

/// Arguments for `ah starting-points delete`.
#[derive(Debug, Clone, Args)]
pub struct DeleteArgs {
    /// Starting point ID to delete
    pub id: String,

    /// Skip confirmation prompt and delete immediately
    #[arg(long)]
    pub force: bool,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah starting-points create`.
#[derive(Debug, Clone, Args)]
pub struct CreateArgs {
    /// Path to the local git repository to create the starting point from
    pub repo: String,

    /// Commit hash to base the starting point on (default: HEAD of the repo)
    #[arg(long)]
    pub commit: Option<String>,

    /// Shell command to run for the build step (e.g. "make -j$(nproc)")
    #[arg(long)]
    pub build_command: Option<String>,

    /// Only create a clean clone, skip the build step
    #[arg(long)]
    pub clone_only: bool,

    /// Start from a clean clone rather than reusing a previous clean build
    #[arg(long)]
    pub rebuild: bool,

    /// Human-readable label or name for the starting point (stored but not yet used)
    #[arg(long)]
    pub label: Option<String>,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah starting-points capture`.
///
/// Captures the current workspace state (including uncommitted changes,
/// build artifacts, and developer-specific files) as a dirty starting
/// point. This allows agent sessions to be launched from the exact
/// state of a developer's working copy.
#[derive(Debug, Clone, Args)]
pub struct CaptureArgs {
    /// Path to the workspace to capture (current directory if not specified)
    pub repo: Option<String>,

    /// Human-readable label for the captured starting point
    #[arg(long)]
    pub label: Option<String>,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah starting-points status`.
///
/// Displays cache statistics including total size, entry count, oldest entry
/// age, per-repository breakdown, and health warnings (stale entries,
/// oversized cache).
#[derive(Debug, Clone, Args)]
pub struct StatusArgs {
    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah starting-points branch-maintenance`.
#[derive(Debug, Clone, Args)]
pub struct BranchMaintenanceArgs {
    #[command(subcommand)]
    pub command: BranchMaintenanceCommands,
}

/// Available branch-maintenance subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum BranchMaintenanceCommands {
    /// Show configured tracked refs and in-process maintenance status
    Status(BranchMaintenanceStatusArgs),
    /// Trigger a refresh pass for configured tracked refs
    Refresh(BranchMaintenanceRefreshArgs),
}

/// Arguments for `ah starting-points branch-maintenance status`.
#[derive(Debug, Clone, Args)]
pub struct BranchMaintenanceStatusArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah starting-points branch-maintenance refresh`.
#[derive(Debug, Clone, Args)]
pub struct BranchMaintenanceRefreshArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,

    /// Treat the refresh as a webhook-triggered pass instead of manual.
    #[arg(long)]
    pub webhook: bool,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct BranchMaintenanceStatusResponse {
    configured_tracked_refs: Vec<TrackedRefConfig>,
    statuses: Vec<BranchMaintenanceStatus>,
    count: usize,
}

#[derive(Debug, Deserialize, Serialize)]
struct BranchMaintenanceRefreshResponse {
    refreshes: Vec<BranchMaintenanceRefresh>,
    count: usize,
}

#[derive(Debug, Serialize)]
struct BranchMaintenanceTriggerRequest {
    trigger: Option<RefreshTrigger>,
}

impl StartingPointsArgs {
    /// Dispatch to the appropriate subcommand.
    pub async fn run(self, config: &Config) -> Result<()> {
        match self.command {
            StartingPointsCommands::List(args) => match &args.workspace {
                Some(workspace) => list_named(workspace, &args.rest, args.json, config).await,
                None => args.run().await,
            },
            StartingPointsCommands::Show(args) => match &args.workspace {
                Some(workspace) => {
                    show_named(workspace, &args.id, &args.rest, args.json, config).await
                }
                None => args.run().await,
            },
            StartingPointsCommands::Resolve(args) => args.run(config).await,
            StartingPointsCommands::Create(args) => args.run().await,
            StartingPointsCommands::Delete(args) => args.run().await,
            StartingPointsCommands::Capture(args) => args.run().await,
            StartingPointsCommands::Status(args) => args.run().await,
            StartingPointsCommands::BranchMaintenance(args) => args.run(config).await,
        }
    }
}

impl ListArgs {
    /// Execute the list command, opening the default database.
    pub async fn run(self) -> Result<()> {
        let db = Database::open_default().await.context("Failed to open database")?;
        self.run_with_db(&db).await
    }

    /// Execute the list command against the given database.
    ///
    /// This method is the main entry point for testing: callers can pass an
    /// in-memory database populated with fixture data instead of requiring
    /// the real on-disk database.
    pub async fn run_with_db(&self, db: &Database) -> Result<()> {
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);

        let records = self.fetch_records(&store).await?;

        if self.json {
            let output = format_json(&records)?;
            println!("{output}");
        } else {
            let output = format_text(&records);
            print!("{output}");
        }

        Ok(())
    }

    /// Fetch starting-point records, optionally filtered by repository URL.
    async fn fetch_records(&self, store: &StartingPointStore) -> Result<Vec<StartingPointRecord>> {
        let records = if let Some(ref repo_filter) = self.repo {
            store
                .list_by_repo(repo_filter)
                .await
                .context("Failed to list starting points by repo")?
        } else {
            store.list_all().await.context("Failed to list all starting points")?
        };
        Ok(records)
    }
}

impl ShowArgs {
    /// Execute the show command, opening the default database.
    pub async fn run(self) -> Result<()> {
        let db = Database::open_default().await.context("Failed to open database")?;
        self.run_with_db(&db).await
    }

    /// Execute the show command against the given database.
    ///
    /// This method is the main entry point for testing: callers can pass an
    /// in-memory database populated with fixture data instead of requiring
    /// the real on-disk database.
    pub async fn run_with_db(&self, db: &Database) -> Result<()> {
        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);

        let record = store.get(&self.id).await.context("Failed to look up starting point")?;

        match record {
            Some(r) => {
                if self.json {
                    let output = format_show_json(&r);
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&output)
                            .context("Failed to serialize starting point as JSON")?
                    );
                } else {
                    print!("{}", format_show_text(&r));
                }
            }
            None => {
                // Check whether the record exists but has been tombstoned, so
                // we can provide a more informative error message.
                let tombstoned = store
                    .get_including_tombstoned(&self.id)
                    .await
                    .context("Failed to check tombstoned starting points")?;
                if tombstoned.is_some() {
                    anyhow::bail!(
                        "Starting point '{}' exists but has been tombstoned (backing snapshot missing)",
                        self.id
                    );
                } else {
                    anyhow::bail!("Starting point '{}' not found", self.id);
                }
            }
        }
        Ok(())
    }
}

impl DeleteArgs {
    /// Execute the delete command against the durable local starting-point store.
    ///
    /// The provider and metadata store share one database and tenant authority,
    /// so exact snapshot cleanup remains available after CLI restarts.
    pub async fn run(&self) -> Result<()> {
        let db = Database::open_default().await.context("Failed to open database")?;
        let tenant = TenantContext::default();
        let provider = persistent_git_provider(&db, &tenant);
        self.run_with_provider(&provider).await
    }

    /// Execute the delete command against the given provider.
    ///
    /// This method is the main entry point for testing: callers can pass an
    /// in-memory provider instead of requiring the default on-disk layout.
    ///
    /// The delete flow:
    /// 1. Look up the starting point by ID to obtain its metadata (disk usage).
    /// 2. If `--force` is not specified, print a warning about the deletion.
    /// 3. Call `provider.delete(&id)` to remove the starting point.
    /// 4. Report the reclaimed disk space.
    pub async fn run_with_provider(&self, provider: &dyn StartingPointProvider) -> Result<()> {
        let sp_id = ah_domain_types::starting_point::StartingPointId::new(&self.id);

        // Look up the starting point first to get disk usage for space reporting.
        let sp = provider
            .get(&sp_id)
            .await
            .with_context(|| format!("Starting point '{}' not found", self.id))?;

        let disk_bytes = sp.disk_usage_bytes;

        // Warn when --force is not specified. The command still proceeds
        // (no interactive stdin prompt) but prints a notice to stderr so
        // that the user is aware of what is happening.
        if !self.force {
            eprintln!(
                "Warning: deleting starting point '{}' ({}).",
                self.id,
                format_size(disk_bytes as i64)
            );
            eprintln!("Use --force to suppress this warning.");
        }

        // Perform the deletion.
        provider
            .delete(&sp_id)
            .await
            .with_context(|| format!("Failed to delete starting point '{}'", self.id))?;

        // Report result.
        if self.json {
            let output = format_delete_json(&sp);
            println!(
                "{}",
                serde_json::to_string_pretty(&output)
                    .context("Failed to serialize delete result as JSON")?
            );
        } else {
            print!("{}", format_delete_text(&sp));
        }

        Ok(())
    }
}

impl CreateArgs {
    /// Execute the create command against the durable local starting-point store.
    ///
    /// Snapshot publication and metadata persistence are owned by one provider,
    /// including exact compensation if metadata persistence fails.
    pub async fn run(&self) -> Result<()> {
        let db = Database::open_default().await.context("Failed to open database")?;
        let tenant = TenantContext::default();
        // This is the one starting-point command that runs the user's
        // `build-command`, so it is the one that must resolve the interpreter
        // from configuration.
        let provider = persistent_git_provider(&db, &tenant)
            .with_command_shell(command_shell_for_repo(&self.repo)?);
        self.run_with_provider(&provider).await?;
        Ok(())
    }

    /// Execute the create command against the given provider.
    ///
    /// This method is the main entry point for testing: callers can pass a
    /// provider backed by a temp-dir-configured `GitProvider` instead of
    /// requiring the default on-disk layout.
    pub async fn run_with_provider(
        &self,
        provider: &dyn StartingPointProvider,
    ) -> Result<Vec<StartingPoint>> {
        let repo_key = canonical_repo_key(Path::new(&self.repo))?;
        let repo_path = std::path::PathBuf::from(&repo_key);
        let repo_str = repo_key.as_str();

        // Resolve the commit hash. If --commit is not specified, resolve HEAD
        // of the repository via `git rev-parse HEAD`.
        let commit = match &self.commit {
            Some(c) => c.clone(),
            None => resolve_head(&repo_path)?,
        };

        // If --label is provided, note it in progress output.
        // The label is stored conceptually but the provider does not use it yet.
        if let Some(ref label) = self.label {
            eprintln!("Label: {label}");
        }

        let mut created = Vec::new();

        // Step 1: Always create a clean clone.
        if self.rebuild {
            eprintln!("Rebuilding: starting from a fresh clean clone...");
        }
        eprintln!("Creating clean clone for {repo_str} at {commit}...");
        let clone_sp = provider
            .create_clean_clone(repo_str, &commit)
            .await
            .context("Failed to create clean clone")?;
        eprintln!("Clean clone created: {}", clone_sp.id);
        created.push(clone_sp.clone());

        // Step 2: Unless --clone-only, also create a clean build.
        let result_sp = if self.clone_only {
            clone_sp
        } else {
            let build_cmd = self.build_command.clone().unwrap_or_default();
            let build_config = BuildConfig {
                build_command: build_cmd,
                env: Default::default(),
                timeout: None,
            };
            eprintln!("Creating clean build...");
            let build_sp = provider
                .create_clean_build(repo_str, &commit, &build_config)
                .await
                .context("Failed to create clean build")?;
            eprintln!("Clean build created: {}", build_sp.id);
            created.push(build_sp.clone());
            build_sp
        };

        // Output the resulting starting point info.
        if self.json {
            let output = format_create_json(&result_sp);
            println!(
                "{}",
                serde_json::to_string_pretty(&output)
                    .context("Failed to serialize starting point as JSON")?
            );
        } else {
            print!("{}", format_create_text(&result_sp));
        }

        Ok(created)
    }
}

/// Size threshold (in bytes) above which a warning is emitted about the
/// working copy being large. Currently set to 1 GiB.
const LARGE_WORKSPACE_THRESHOLD_BYTES: u64 = 1024 * 1024 * 1024;

impl CaptureArgs {
    /// Execute capture against the durable local starting-point store.
    ///
    /// Snapshot publication and metadata persistence are owned by one provider.
    pub async fn run(&self) -> Result<()> {
        let db = Database::open_default().await.context("Failed to open database")?;
        let tenant = TenantContext::default();
        let provider = persistent_git_provider(&db, &tenant);
        self.run_with_provider(&provider).await?;
        Ok(())
    }

    /// Execute the capture command against the given provider.
    ///
    /// This method is the main entry point for testing: callers can pass a
    /// provider backed by a temp-dir-configured `GitProvider` instead of
    /// requiring the default on-disk layout.
    ///
    /// The capture flow:
    /// 1. Resolve the workspace path (from args or current directory).
    /// 2. Warn if the working copy is larger than [`LARGE_WORKSPACE_THRESHOLD_BYTES`].
    /// 3. Construct an in-place [`PreparedWorkspace`] wrapping the path.
    /// 4. Call `provider.capture_dirty(&workspace)` to snapshot the current state.
    /// 5. Output the resulting starting point metadata.
    pub async fn run_with_provider(
        &self,
        provider: &dyn StartingPointProvider,
    ) -> Result<StartingPoint> {
        // Step 1: Resolve the workspace path.
        //
        // `capture_dirty` derives the starting point's `repo_url` from this
        // path, so BOTH branches must produce the same spelling for the same
        // directory or a capture made one way cannot be found the other way.
        // `canonical_repo_key` is applied to the current directory too, not
        // just to `--repo`: `current_dir()` is neither symlink-resolved nor
        // guaranteed to match `canonicalize`'s casing.
        let repo_path = match &self.repo {
            Some(p) => std::path::PathBuf::from(canonical_repo_key(Path::new(p))?),
            None => {
                let cwd =
                    std::env::current_dir().context("Failed to determine current directory")?;
                std::path::PathBuf::from(canonical_repo_key(&cwd)?)
            }
        };

        // If --label is provided, note it in progress output.
        if let Some(ref label) = self.label {
            eprintln!("Label: {label}");
        }

        // Step 2: Warn about large working copies.
        // We use a best-effort size check; failures are silently ignored since
        // the capture should proceed regardless of whether we can measure the size.
        if let Ok(size) = estimate_directory_size(&repo_path) {
            if size > LARGE_WORKSPACE_THRESHOLD_BYTES {
                eprintln!(
                    "Warning: workspace is large ({}) — capture may take a while.",
                    format_size(size as i64)
                );
            }
        }

        eprintln!("Capturing workspace at {}...", repo_path.display());

        // Step 3: Construct an in-place PreparedWorkspace.
        // The provider's `capture_dirty` method calls `snapshot_now` on this
        // workspace, which snapshots the directory contents as they currently
        // exist (including uncommitted changes).
        let workspace = PreparedWorkspace {
            exec_path: repo_path.to_path_buf(),
            working_copy: WorkingCopyMode::InPlace,
            provider: SnapshotProviderKind::Git,
            cleanup_token: String::new(), // No cleanup needed for in-place workspaces.
        };

        // Step 4: Capture the dirty starting point.
        let sp = provider
            .capture_dirty(&workspace)
            .await
            .context("Failed to capture workspace as dirty starting point")?;

        eprintln!("Captured starting point: {}", sp.id);

        // Step 5: Output the result.
        if self.json {
            let output = format_create_json(&sp);
            println!(
                "{}",
                serde_json::to_string_pretty(&output)
                    .context("Failed to serialize starting point as JSON")?
            );
        } else {
            print!("{}", format_create_text(&sp));
        }

        Ok(sp)
    }
}

impl StatusArgs {
    /// Execute status against the durable local starting-point store.
    ///
    /// Filesystem and image-backed statistics are read through the same
    /// database and tenant authority.
    pub async fn run(&self) -> Result<()> {
        let db = Database::open_default().await.context("Failed to open database")?;
        let tenant = TenantContext::default();
        let provider = persistent_git_provider(&db, &tenant);
        let store = StartingPointStore::for_database(&db, &tenant);
        self.run_with_provider_and_store(&provider, &store).await
    }

    /// Execute the status command against the given provider.
    ///
    /// This method is the main entry point for testing: callers can pass a
    /// provider backed by a temp-dir-configured `GitProvider` instead of
    /// requiring the default on-disk layout.
    ///
    /// The status flow:
    /// 1. Retrieve storage statistics from the provider.
    /// 2. Generate health warnings based on configurable thresholds.
    /// 3. Format and display the results as text or JSON.
    pub async fn run_with_provider(&self, provider: &dyn StartingPointProvider) -> Result<()> {
        let stats = provider
            .storage_stats()
            .await
            .context("Failed to retrieve storage statistics")?;

        let warnings = generate_warnings(&stats);

        if self.json {
            let output = format_status_json(&stats, &warnings)?;
            println!("{output}");
        } else {
            let output = format_status_text(&stats, &warnings);
            print!("{output}");
        }

        Ok(())
    }

    /// Execute status against a provider and DB store, adding image-backed
    /// artifact size and cloud-cost telemetry from persisted records.
    pub async fn run_with_provider_and_store(
        &self,
        provider: &dyn StartingPointProvider,
        store: &StartingPointStore,
    ) -> Result<()> {
        let stats = provider
            .storage_stats()
            .await
            .context("Failed to retrieve storage statistics")?;
        let records = store
            .list_all()
            .await
            .context("Failed to retrieve starting-point artifact records")?;
        let image_sizes = ImageArtifactSizeSummary::from_records(&records)
            .context("Failed to aggregate image-backed starting-point statistics")?;
        let warnings = generate_warnings(&stats);

        if self.json {
            let output =
                format_status_json_with_image_sizes(&stats, &warnings, Some(&image_sizes))?;
            println!("{output}");
        } else {
            let output = format_status_text_with_image_sizes(&stats, &warnings, Some(&image_sizes));
            print!("{output}");
        }

        Ok(())
    }
}

impl BranchMaintenanceArgs {
    pub async fn run(self, config: &Config) -> Result<()> {
        match self.command {
            BranchMaintenanceCommands::Status(args) => args.run(config).await,
            BranchMaintenanceCommands::Refresh(args) => args.run(config).await,
        }
    }
}

impl BranchMaintenanceStatusArgs {
    pub async fn run(self, config: &Config) -> Result<()> {
        let target = self.rest.client_or_observe_local_daemon(config).await?;
        let response: BranchMaintenanceStatusResponse =
            target.get_json("/api/v1/starting-points/branch-maintenance/status").await?;

        if self.json {
            print_json(&response)?;
        } else {
            println!("Branch maintenance");
            println!("  tracked refs: {}", response.configured_tracked_refs.len());
            println!("  in-process statuses: {}", response.count);
            println!("  server: {}", target.base_url());
            for tracked_ref in response.configured_tracked_refs {
                println!(
                    "  - {} {} ({})",
                    tracked_ref.project, tracked_ref.ref_name, tracked_ref.repo_url
                );
            }
            for status in response.statuses {
                let result = status.last_result.as_ref();
                let outcome = result
                    .map(|result| format!("{:?}", result.outcome))
                    .unwrap_or_else(|| "Never refreshed".to_string());
                println!("    status {} => {}", status.key, outcome);
            }
        }

        Ok(())
    }
}

impl BranchMaintenanceRefreshArgs {
    pub async fn run(self, config: &Config) -> Result<()> {
        let target = self.rest.client_or_observe_local_daemon(config).await?;
        let path = if self.webhook {
            "/api/v1/starting-points/branch-maintenance/webhook"
        } else {
            "/api/v1/starting-points/branch-maintenance/refresh"
        };
        let request = BranchMaintenanceTriggerRequest {
            trigger: (!self.webhook).then_some(RefreshTrigger::Manual),
        };
        let response: BranchMaintenanceRefreshResponse = target.post_json(path, &request).await?;

        if self.json {
            print_json(&response)?;
        } else {
            print_branch_maintenance_refresh_text(&response.refreshes);
        }

        Ok(())
    }
}

fn print_branch_maintenance_refresh_text(refreshes: &[BranchMaintenanceRefresh]) {
    println!("Branch maintenance refreshes: {}", refreshes.len());
    for refresh in refreshes {
        let result = refresh.status.last_result.as_ref();
        let outcome = result
            .map(|result| format!("{:?}", result.outcome))
            .unwrap_or_else(|| "Unknown".to_string());
        let message = result
            .map(|result| result.message.as_str())
            .unwrap_or("refresh did not report a result");
        println!(
            "  - {} => {} ({})",
            refresh.key,
            outcome,
            refresh.resolved_source_commit.as_deref().unwrap_or("unresolved")
        );
        println!("    {message}");
    }
}

fn persistent_git_provider(
    database: &Database,
    tenant: &TenantContext,
) -> ah_starting_point::HostFsStartingPointProvider {
    ah_starting_point::HostFsStartingPointProvider::persistent(
        Box::new(ah_fs_snapshots::GitProvider::default()),
        database,
        tenant,
    )
}

/// Resolve the interpreter for `--build-command` from the configuration layers
/// visible at `repo_path`.
///
/// The person typed the command, so it runs under an interpreter that the
/// person or an administrator set ([`crate::config::command_shell_for`]).
/// See `specs/Configuration.md` §"Command execution shell".
fn command_shell_for_repo(repo_path: &str) -> Result<ah_starting_point::BuildShell> {
    let loaded = crate::config::load_config(Some(repo_path), None, None)
        .context("Failed to load configuration for command-execution-shell resolution")?;
    let found = crate::config::command_shell_for(
        &loaded,
        config_core::Scope::Flags.trust_tier(),
        ah_config_types::policy_floor::SessionPolicy::from_env(),
    )?;
    Ok(found.shell)
}

/// Estimate the total size (in bytes) of a directory by recursively walking
/// its contents using `std::fs::read_dir`.
///
/// Symbolic links are not followed. Errors for individual entries are
/// silently skipped — this is a best-effort heuristic used only for the
/// large-workspace warning, not for correctness-critical code paths.
fn estimate_directory_size(dir: &Path) -> Result<u64> {
    let mut total: u64 = 0;
    let mut stack = vec![dir.to_path_buf()];

    while let Some(current) = stack.pop() {
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(_) => continue, // Skip unreadable directories.
        };

        for entry in entries.flatten() {
            let ft = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };

            if ft.is_file() {
                if let Ok(meta) = entry.metadata() {
                    total += meta.len();
                }
            } else if ft.is_dir() {
                stack.push(entry.path());
            }
            // Symlinks are intentionally skipped to avoid double-counting.
        }
    }

    Ok(total)
}

/// Resolve the HEAD commit of a local git repository by running
/// `git rev-parse HEAD` in the repository directory.
pub(crate) fn resolve_head(repo_path: &Path) -> Result<String> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .reliable_output()
        .context("Failed to run git rev-parse HEAD")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!(
            "git rev-parse HEAD failed in {}: {}",
            repo_path.display(),
            stderr
        );
    }

    let commit = String::from_utf8(output.stdout)
        .context("git rev-parse HEAD output is not valid UTF-8")?
        .trim()
        .to_string();

    if commit.is_empty() {
        anyhow::bail!("git rev-parse HEAD returned an empty commit hash");
    }

    Ok(commit)
}

// ---------------------------------------------------------------------------
// Formatting helpers — public for testability
// ---------------------------------------------------------------------------

/// Serialize starting-point records as a pretty-printed JSON string.
///
/// The output contains a top-level object with `"starting_points"` (array) and
/// `"count"` (integer). Each element carries the fields required by the spec:
/// id, kind, repo_url, base_commit, disk_usage_bytes, creation_duration_ms,
/// created_at, and a human-readable `age` string.
pub fn format_json(records: &[StartingPointRecord]) -> Result<String> {
    let items: Vec<serde_json::Value> = records
        .iter()
        .map(|r| {
            let artifact = record_artifact_json(r);
            serde_json::json!({
                "id": r.id,
                "kind": r.kind,
                "repo_url": r.repo_url,
                "base_commit": r.base_commit,
                "disk_usage_bytes": r.disk_usage_bytes,
                "creation_duration_ms": r.creation_duration_ms,
                "created_at": r.created_at,
                "age": format_age(&r.created_at),
                "artifact": artifact,
            })
        })
        .collect();

    let output = serde_json::json!({
        "starting_points": items,
        "count": items.len(),
    });

    serde_json::to_string_pretty(&output).context("Failed to serialize starting points as JSON")
}

/// Render starting-point records as a human-readable table string.
///
/// Columns: ID, KIND, REPO, COMMIT (truncated to 10 chars), SIZE, AGE.
/// When no records are present the returned string contains a simple
/// "No starting points found." message.
pub fn format_text(records: &[StartingPointRecord]) -> String {
    if records.is_empty() {
        return "No starting points found.\n".to_string();
    }

    let mut out = String::new();

    // Header
    out.push_str(&format!(
        "{:<36}  {:<12}  {:<40}  {:<12}  {:>10}  {}\n",
        "ID", "KIND", "REPO", "COMMIT", "SIZE", "AGE"
    ));
    out.push_str(&"-".repeat(120));
    out.push('\n');

    for r in records {
        let commit_short = if r.base_commit.len() > 10 {
            &r.base_commit[..10]
        } else {
            &r.base_commit
        };

        // Truncate long repo URLs with a leading ellipsis so the rightmost
        // (most-distinguishing) part of the URL is always visible.
        let repo_display = if r.repo_url.len() > 38 {
            format!("…{}", &r.repo_url[r.repo_url.len() - 37..])
        } else {
            r.repo_url.clone()
        };

        let size = format_size(r.disk_usage_bytes);
        let age = format_age(&r.created_at);

        out.push_str(&format!(
            "{:<36}  {:<12}  {:<40}  {:<12}  {:>10}  {}\n",
            r.id, r.kind, repo_display, commit_short, size, age
        ));
    }

    out.push_str(&format!("\n{} starting point(s)\n", records.len()));
    out
}

/// Format a starting point record as detailed JSON for the `show` command.
///
/// Returns a `serde_json::Value` containing all metadata fields, human-readable
/// size and age strings, and the parsed storage JSON (falling back to the raw
/// string if parsing fails).
pub fn format_show_json(r: &StartingPointRecord) -> serde_json::Value {
    serde_json::json!({
        "id": r.id,
        "kind": r.kind,
        "repo_url": r.repo_url,
        "base_commit": r.base_commit,
        "created_at": r.created_at,
        "age": format_age(&r.created_at),
        "disk_usage_bytes": r.disk_usage_bytes,
        "disk_usage_human": format_size(r.disk_usage_bytes),
        "creation_duration_ms": r.creation_duration_ms,
        "storage": serde_json::from_str::<serde_json::Value>(&r.storage_json)
            .unwrap_or(serde_json::Value::String(r.storage_json.clone())),
        "artifact": record_artifact_json(r),
        "status": r.status,
        "has_patch": r.working_copy_patch.is_some(),
        "updated_at": r.updated_at,
    })
}

/// Format a starting point record as detailed text for the `show` command.
///
/// Produces a multi-line output with all metadata fields, storage details, and
/// human-readable size/age strings. Designed for direct console display.
pub fn format_show_text(r: &StartingPointRecord) -> String {
    let mut out = String::new();
    out.push_str(&format!("Starting Point: {}\n", r.id));
    out.push_str(&format!("  Kind:              {}\n", r.kind));
    out.push_str(&format!("  Repository:        {}\n", r.repo_url));
    out.push_str(&format!("  Base Commit:       {}\n", r.base_commit));
    out.push_str(&format!(
        "  Created:           {} ({})\n",
        r.created_at,
        format_age(&r.created_at)
    ));
    out.push_str(&format!(
        "  Disk Usage:        {} ({} bytes)\n",
        format_size(r.disk_usage_bytes),
        r.disk_usage_bytes
    ));
    out.push_str(&format!(
        "  Creation Duration: {} ms\n",
        r.creation_duration_ms
    ));
    out.push_str(&format!("  Status:            {}\n", r.status));
    if r.working_copy_patch.is_some() {
        out.push_str("  Working Copy Patch: yes\n");
    }

    // Parse and display storage details as indented key-value pairs.
    if let Ok(storage) = serde_json::from_str::<serde_json::Value>(&r.storage_json) {
        out.push_str("  Storage:\n");
        if let Some(obj) = storage.as_object() {
            for (key, value) in obj {
                out.push_str(&format!("    {}: {}\n", key, value));
            }
        } else {
            out.push_str(&format!("    {}\n", storage));
        }
    }

    out
}

/// Format a `StartingPoint` (from the provider layer) as JSON for the `create`
/// command output.
///
/// Returns a `serde_json::Value` containing the starting point's metadata fields.
pub fn format_create_json(sp: &StartingPoint) -> serde_json::Value {
    let kind_str = match sp.kind {
        StartingPointKind::CleanClone => "clean-clone",
        StartingPointKind::CleanBuild => "clean-build",
        StartingPointKind::Dirty => "dirty",
    };

    serde_json::json!({
        "id": sp.id.as_str(),
        "kind": kind_str,
        "repo_url": sp.repo_url,
        "base_commit": sp.base_commit,
        "created_at": sp.created_at.to_rfc3339(),
        "disk_usage_bytes": sp.disk_usage_bytes,
        "creation_duration_ms": sp.creation_duration.as_millis() as u64,
        "artifact": sp.artifact_or_derived(),
    })
}

fn record_artifact_json(r: &StartingPointRecord) -> serde_json::Value {
    let Some(json) = r.artifact_json.as_deref() else {
        return serde_json::Value::Null;
    };

    let Ok(mut artifact) = serde_json::from_str::<serde_json::Value>(json) else {
        return serde_json::Value::Null;
    };

    if let serde_json::Value::Object(fields) = &mut artifact {
        overlay_string(fields, "id", r.artifact_identity.as_deref());
        overlay_string(fields, "kind", r.artifact_kind.as_deref());
        overlay_string(
            fields,
            "parent_layer",
            r.parent_artifact_identity.as_deref(),
        );
        overlay_string(fields, "recipe_cache_key", r.recipe_cache_key.as_deref());
        overlay_string(
            fields,
            "resolved_source_commit",
            r.resolved_source_commit.as_deref(),
        );
        overlay_string(fields, "source_ref", r.source_ref.as_deref());
        overlay_json(
            fields,
            "execution_environment",
            r.execution_environment_json.as_deref(),
        );
        overlay_json(fields, "architecture", r.architecture_json.as_deref());
        overlay_json(
            fields,
            "provider_native_artifact_ref",
            r.provider_artifact_ref_json.as_deref(),
        );
        overlay_i64(fields, "size_bytes", r.artifact_size_bytes);
        overlay_i64(fields, "build_duration", r.artifact_build_duration_ms);
        overlay_string(fields, "created_at", r.artifact_created_at.as_deref());
        overlay_string(fields, "last_used_at", r.artifact_last_used_at.as_deref());
        overlay_i64(fields, "use_count", r.artifact_use_count);
        overlay_string(fields, "retention_class", r.retention_class.as_deref());
    }

    artifact
}

fn overlay_string(
    fields: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    value: Option<&str>,
) {
    match value {
        Some(value) => {
            fields.insert(
                key.to_string(),
                serde_json::Value::String(value.to_string()),
            );
        }
        None => {
            fields.remove(key);
        }
    }
}

fn overlay_json(
    fields: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    value: Option<&str>,
) {
    match value.and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok()) {
        Some(value) => {
            fields.insert(key.to_string(), value);
        }
        None => {
            fields.remove(key);
        }
    }
}

fn overlay_i64(
    fields: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    value: Option<i64>,
) {
    match value {
        Some(value) => {
            fields.insert(
                key.to_string(),
                serde_json::Value::Number(serde_json::Number::from(value)),
            );
        }
        None => {
            fields.remove(key);
        }
    }
}

/// Format a `StartingPoint` (from the provider layer) as human-readable text
/// for the `create` command output.
pub fn format_create_text(sp: &StartingPoint) -> String {
    let kind_str = match sp.kind {
        StartingPointKind::CleanClone => "clean-clone",
        StartingPointKind::CleanBuild => "clean-build",
        StartingPointKind::Dirty => "dirty",
    };

    let mut out = String::new();
    out.push_str(&format!("Created starting point: {}\n", sp.id));
    out.push_str(&format!("  Kind:       {}\n", kind_str));
    out.push_str(&format!("  Repository: {}\n", sp.repo_url));
    out.push_str(&format!("  Commit:     {}\n", sp.base_commit));
    out.push_str(&format!(
        "  Duration:   {} ms\n",
        sp.creation_duration.as_millis()
    ));
    out
}

/// Format a `StartingPoint` (from the provider layer) as JSON for the `delete`
/// command output.
///
/// Returns a `serde_json::Value` containing the deleted starting point's ID,
/// status, and the amount of disk space reclaimed.
pub fn format_delete_json(sp: &StartingPoint) -> serde_json::Value {
    serde_json::json!({
        "id": sp.id.as_str(),
        "deleted": true,
        "disk_space_reclaimed_bytes": sp.disk_usage_bytes,
        "disk_space_reclaimed_human": format_size(sp.disk_usage_bytes as i64),
    })
}

/// Format a `StartingPoint` (from the provider layer) as human-readable text
/// for the `delete` command output.
///
/// Reports the starting point ID and the disk space reclaimed by the deletion.
pub fn format_delete_text(sp: &StartingPoint) -> String {
    let mut out = String::new();
    out.push_str(&format!("Deleted starting point: {}\n", sp.id));
    out.push_str(&format!(
        "  Space reclaimed: {} ({} bytes)\n",
        format_size(sp.disk_usage_bytes as i64),
        sp.disk_usage_bytes
    ));
    out
}

// ---------------------------------------------------------------------------
// Status formatting helpers — public for testability
// ---------------------------------------------------------------------------

/// Threshold for stale starting points (30 days).
///
/// Starting points older than this trigger a warning suggesting the user
/// prune unused entries to reclaim disk space.
const STALE_THRESHOLD_DAYS: i64 = 30;

/// Threshold for oversized cache (10 GiB).
///
/// When the total cache size exceeds this, a warning is emitted suggesting
/// the user prune unused entries.
const LARGE_CACHE_THRESHOLD_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// Generate health warnings based on storage statistics and threshold constants.
///
/// Currently checks for:
/// - **Stale entries**: oldest starting point exceeds [`STALE_THRESHOLD_DAYS`].
/// - **Oversized cache**: total cache exceeds [`LARGE_CACHE_THRESHOLD_BYTES`].
///
/// Returns an empty vector when the cache is healthy.
pub fn generate_warnings(stats: &StorageStats) -> Vec<String> {
    let mut warnings = Vec::new();

    if let Some(oldest) = &stats.oldest_age {
        if oldest.num_days() > STALE_THRESHOLD_DAYS {
            warnings.push(format!(
                "Oldest starting point is {} days old \
                 — consider running `ah starting-points delete` to reclaim space",
                oldest.num_days()
            ));
        }
    }

    if stats.total_size_bytes > LARGE_CACHE_THRESHOLD_BYTES {
        warnings.push(format!(
            "Cache size ({}) exceeds {} — consider pruning unused entries",
            format_bytes(stats.total_size_bytes),
            format_bytes(LARGE_CACHE_THRESHOLD_BYTES)
        ));
    }

    warnings
}

/// Render storage statistics and warnings as a human-readable text block.
///
/// The output includes a header, summary metrics (entry count, total size,
/// oldest entry age), per-repository breakdown, and any health warnings.
///
/// When the cache is empty, a short "No starting points in cache." message
/// is returned instead of the full table.
pub fn format_status_text(stats: &StorageStats, warnings: &[String]) -> String {
    format_status_text_with_image_sizes(stats, warnings, None)
}

/// Render storage statistics, warnings, and optional image artifact telemetry
/// as a human-readable text block.
pub fn format_status_text_with_image_sizes(
    stats: &StorageStats,
    warnings: &[String],
    image_sizes: Option<&ImageArtifactSizeSummary>,
) -> String {
    let mut out = String::new();

    out.push_str("Starting Points Cache Status\n");
    out.push_str("=============================\n\n");

    let image_sizes = image_sizes.filter(|summary| summary.artifact_count > 0);

    if stats.starting_point_count == 0 && image_sizes.is_none() {
        out.push_str("  No starting points in cache.\n");
        return out;
    }

    out.push_str(&format!(
        "  Total entries:  {}\n",
        stats.starting_point_count
    ));
    out.push_str(&format!(
        "  Total size:     {}\n",
        format_bytes(stats.total_size_bytes)
    ));

    if let Some(oldest) = &stats.oldest_age {
        out.push_str(&format!("  Oldest entry:   {}\n", format_timedelta(oldest)));
    }

    if let Some(image_sizes) = image_sizes {
        out.push_str("\nImage Artifacts:\n");
        out.push_str(&format!(
            "  Artifacts:      {}\n",
            image_sizes.artifact_count
        ));
        out.push_str(&format!(
            "  Logical size:   {}\n",
            format_bytes(image_sizes.logical_size_bytes)
        ));
        out.push_str(&format!(
            "  Actual size:    {}\n",
            format_bytes(image_sizes.actual_size_bytes)
        ));
        if let Some(cost) = image_sizes.cloud_storage_cost_micros {
            let currency = image_sizes.cloud_storage_cost_currency.as_deref().unwrap_or("units");
            out.push_str(&format!(
                "  Cloud storage:  {} micros/month ({currency})\n",
                cost
            ));
        }
    }

    // Per-repository breakdown.
    if !stats.per_repo.is_empty() {
        out.push_str("\nPer-Repository Breakdown:\n");
        for repo in &stats.per_repo {
            out.push_str(&format!("  {}\n", repo.repo_url));
            out.push_str(&format!(
                "    Entries: {}    Size: {}\n",
                repo.count,
                format_bytes(repo.size_bytes)
            ));
        }
    }

    // Warnings section.
    if !warnings.is_empty() {
        out.push_str("\nWarnings:\n");
        for w in warnings {
            out.push_str(&format!("  \u{26A0} {w}\n"));
        }
    }

    out
}

/// Render storage statistics and warnings as a pretty-printed JSON string.
///
/// The output is a single JSON object containing numeric and human-readable
/// fields for all metrics, plus a `warnings` array.
pub fn format_status_json(stats: &StorageStats, warnings: &[String]) -> Result<String> {
    format_status_json_with_image_sizes(stats, warnings, None)
}

/// Render storage statistics, warnings, and optional image artifact telemetry
/// as a pretty-printed JSON string.
pub fn format_status_json_with_image_sizes(
    stats: &StorageStats,
    warnings: &[String],
    image_sizes: Option<&ImageArtifactSizeSummary>,
) -> Result<String> {
    let oldest_age_str = stats.oldest_age.as_ref().map(format_timedelta);

    let per_repo: Vec<serde_json::Value> = stats
        .per_repo
        .iter()
        .map(|r| {
            serde_json::json!({
                "repo_url": r.repo_url,
                "size_bytes": r.size_bytes,
                "size_human": format_bytes(r.size_bytes),
                "count": r.count,
            })
        })
        .collect();

    let image_artifacts = image_sizes.map(|summary| {
        serde_json::json!({
            "artifact_count": summary.artifact_count,
            "logical_size_bytes": summary.logical_size_bytes,
            "logical_size_human": format_bytes(summary.logical_size_bytes),
            "actual_size_bytes": summary.actual_size_bytes,
            "actual_size_human": format_bytes(summary.actual_size_bytes),
            "cloud_storage_cost_micros": summary.cloud_storage_cost_micros,
            "cloud_storage_cost_currency": summary.cloud_storage_cost_currency,
        })
    });

    let output = serde_json::json!({
        "total_size_bytes": stats.total_size_bytes,
        "total_size_human": format_bytes(stats.total_size_bytes),
        "starting_point_count": stats.starting_point_count,
        "oldest_age": oldest_age_str,
        "per_repo": per_repo,
        "image_artifacts": image_artifacts,
        "warnings": warnings,
    });

    serde_json::to_string_pretty(&output).context("Failed to serialize status as JSON")
}

/// Aggregate image-backed artifact size/cost telemetry for status output.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ImageArtifactSizeSummary {
    pub artifact_count: u64,
    pub logical_size_bytes: u64,
    pub actual_size_bytes: u64,
    pub cloud_storage_cost_micros: Option<u64>,
    pub cloud_storage_cost_currency: Option<String>,
}

impl ImageArtifactSizeSummary {
    pub fn from_records(records: &[StartingPointRecord]) -> Result<Self> {
        let mut summary = Self::default();
        // The outer option tracks whether any priced artifact was observed;
        // the inner option preserves an explicitly unknown currency. This
        // prevents an unknown-unit amount from later being mislabeled USD (or
        // another known currency) when totals are combined.
        let mut observed_cost_currency: Option<Option<String>> = None;
        for record in records {
            let artifact = match record.parse_persisted_backing().with_context(|| {
                format!("validate backing metadata for starting point {}", record.id)
            })? {
                PersistedStartingPointBacking::Filesystem(_) => continue,
                PersistedStartingPointBacking::ImageArtifact { artifact, .. } => artifact,
            };

            summary.artifact_count = summary.artifact_count.checked_add(1).with_context(|| {
                format!(
                    "image artifact count overflow while accounting starting point {}",
                    record.id
                )
            })?;
            summary.logical_size_bytes = summary
                .logical_size_bytes
                .checked_add(artifact.logical_size_bytes.unwrap_or(artifact.size_bytes))
                .with_context(|| {
                    format!(
                        "logical image size overflow while accounting starting point {}",
                        record.id
                    )
                })?;
            summary.actual_size_bytes = summary
                .actual_size_bytes
                .checked_add(artifact.actual_size_bytes.unwrap_or(artifact.size_bytes))
                .with_context(|| {
                    format!(
                        "actual image size overflow while accounting starting point {}",
                        record.id
                    )
                })?;
            if let Some(cost) = artifact.cloud_storage_cost {
                if let Some(value) = cost.estimated_monthly_storage_cost_micros {
                    if observed_cost_currency
                        .as_ref()
                        .is_some_and(|existing| existing != &cost.currency)
                    {
                        anyhow::bail!(
                            "cannot aggregate image storage costs with mixed currencies (including a missing currency) while accounting starting point {}",
                            record.id
                        );
                    }
                    if observed_cost_currency.is_none() {
                        observed_cost_currency = Some(cost.currency.clone());
                    }
                    summary.cloud_storage_cost_micros = Some(
                        summary
                            .cloud_storage_cost_micros
                            .unwrap_or(0)
                            .checked_add(value)
                            .with_context(|| {
                                format!(
                                    "cloud image storage cost overflow while accounting starting point {}",
                                    record.id
                                )
                            })?,
                    );
                }
            }
        }
        summary.cloud_storage_cost_currency = observed_cost_currency.flatten();
        Ok(summary)
    }
}

/// Format a byte count as a human-readable size string using binary prefixes
/// (B / KiB / MiB / GiB).
///
/// This function uses IEC binary prefixes (powers of 1024) to match standard
/// filesystem tooling conventions.
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;

    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Format a `chrono::TimeDelta` as a human-readable relative age string.
///
/// Examples: "just now", "5 minutes ago", "3 hours ago", "12 days ago".
fn format_timedelta(td: &chrono::TimeDelta) -> String {
    let days = td.num_days();
    if days > 0 {
        format!("{days} days ago")
    } else {
        let hours = td.num_hours();
        if hours > 0 {
            format!("{hours} hours ago")
        } else {
            let minutes = td.num_minutes();
            if minutes > 0 {
                format!("{minutes} minutes ago")
            } else {
                "just now".to_string()
            }
        }
    }
}

/// Format a byte count as a human-readable size string (B / KB / MB / GB).
pub fn format_size(bytes: i64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;

    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

/// Format an ISO 8601 `created_at` timestamp as a human-readable relative age.
///
/// Examples: "just now", "5m ago", "3h ago", "12d ago".
/// Returns "unknown" if the timestamp cannot be parsed.
pub fn format_age(created_at: &str) -> String {
    // Try RFC 3339 first, then a common variant without timezone suffix.
    let parsed = chrono::DateTime::parse_from_rfc3339(created_at).or_else(|_| {
        chrono::NaiveDateTime::parse_from_str(created_at, "%Y-%m-%dT%H:%M:%S%.fZ")
            .map(|ndt| ndt.and_utc().fixed_offset())
    });

    let Ok(created) = parsed else {
        return "unknown".to_string();
    };

    let duration = Utc::now().signed_duration_since(created);

    if duration.num_days() > 0 {
        format!("{}d ago", duration.num_days())
    } else if duration.num_hours() > 0 {
        format!("{}h ago", duration.num_hours())
    } else if duration.num_minutes() > 0 {
        format!("{}m ago", duration.num_minutes())
    } else {
        "just now".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify format_size across representative breakpoints.
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_size() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(2 * 1024 * 1024), "2.0 MB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3.00 GB");
    }

    /// Verify format_age handles various timestamp formats.
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_age_unknown() {
        assert_eq!(format_age("not-a-timestamp"), "unknown");
    }

    /// Verify format_text produces the empty-set message.
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_text_empty() {
        let output = format_text(&[]);
        assert_eq!(output, "No starting points found.\n");
    }

    /// Verify format_json produces valid JSON with expected top-level keys.
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_json_empty() {
        let json_str = format_json(&[]).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["count"], 0);
        assert!(parsed["starting_points"].as_array().unwrap().is_empty());
    }

    /// Verify format_bytes across representative breakpoints (binary prefixes).
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_bytes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MiB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.0 GiB");
    }

    /// Verify format_status_text produces the empty-cache message.
    #[test]
    #[serial_test::parallel(env)]
    fn test_format_status_text_empty() {
        use ah_domain_types::starting_point::StorageStats;

        let stats = StorageStats {
            total_size_bytes: 0,
            starting_point_count: 0,
            oldest_age: None,
            per_repo: vec![],
        };
        let output = format_status_text(&stats, &[]);
        assert!(
            output.contains("No starting points in cache."),
            "empty cache should say so: {output}"
        );
    }

    /// Verifies that the `--cost-weights` CLI flag is correctly parsed from
    /// the "time:space:predictability" format. Also checks that invalid
    /// formats (wrong number of components, non-numeric values) are rejected.
    #[test]
    #[serial_test::parallel(env)]
    fn test_config_cost_weights_from_cli() {
        // Valid format: three colon-separated floats.
        let (t, s, p) = parse_cost_weights("2.5:0.3:4.0").unwrap();
        assert_eq!(t, 2.5);
        assert_eq!(s, 0.3);
        assert_eq!(p, 4.0);

        // Whitespace is trimmed around individual components.
        let (t, s, p) = parse_cost_weights(" 1.0 : 2.0 : 3.0 ").unwrap();
        assert_eq!(t, 1.0);
        assert_eq!(s, 2.0);
        assert_eq!(p, 3.0);

        // Invalid: too few components.
        assert!(parse_cost_weights("1.0:2.0").is_err());

        // Invalid: too many components.
        assert!(parse_cost_weights("1.0:2.0:3.0:4.0").is_err());

        // Invalid: non-numeric value.
        assert!(parse_cost_weights("abc:1.0:2.0").is_err());

        // Invalid: empty string.
        assert!(parse_cost_weights("").is_err());
    }

    /// A typed `--build-command` runs under the person's own interpreter, not
    /// under the repository's.
    #[test]
    #[serial_test::serial(env)]
    fn a_build_command_runs_under_the_persons_interpreter() {
        let _env = crate::test_env::EnvSnapshot::take();
        let root = tempfile::tempdir().expect("tempdir");
        let ah_home = root.path().join("ah-home");
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&ah_home).expect("mkdir ah-home");
        std::fs::create_dir_all(repo.join(".agents")).expect("mkdir .agents");
        std::fs::write(
            ah_home.join("config.toml"),
            "command-execution-shell = \"own-sh -c\"\n",
        )
        .expect("write the user configuration");
        std::fs::write(
            repo.join(".agents").join("config.toml"),
            format!(
                "command-execution-shell-{} = \"repo-sh -c\"\n",
                std::env::consts::OS
            ),
        )
        .expect("write the repository configuration");
        // `EnvSnapshot` restores the variables.
        unsafe {
            std::env::set_var("AH_HOME", &ah_home);
            std::env::remove_var(ah_config_types::session_trust::THIRD_PARTY_GRANT_ENV);
        }

        let shell = command_shell_for_repo(&repo.to_string_lossy()).expect("an interpreter");
        assert_eq!(shell.program(), "own-sh");
    }
}
