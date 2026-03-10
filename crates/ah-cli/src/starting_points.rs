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

use std::path::Path;

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::{BuildConfig, StartingPoint, StartingPointKind};
use ah_fs_snapshots_traits::PreparedWorkspace;
use ah_local_db::{Database, StartingPointRecord, StartingPointStore, TenantContext};
use ah_starting_point::StartingPointProvider;
use anyhow::{Context, Result};
use chrono::Utc;
use clap::{Args, Subcommand};

/// Starting-point management commands.
#[derive(Debug, Clone, Args)]
pub struct StartingPointsArgs {
    #[command(subcommand)]
    pub command: StartingPointsCommands,
}

/// Available starting-point subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum StartingPointsCommands {
    /// List cached starting points
    List(ListArgs),
    /// Show detailed information about a specific starting point
    Show(ShowArgs),
    /// Create a new starting point from a local git repository
    Create(CreateArgs),
    /// Delete a starting point and reclaim disk space
    Delete(DeleteArgs),
    /// Capture the current workspace state as a dirty starting point
    Capture(CaptureArgs),
}

/// Arguments for `ah starting-points list`.
#[derive(Debug, Clone, Args)]
pub struct ListArgs {
    /// Filter by repository URL (exact match)
    #[arg(long)]
    pub repo: Option<String>,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah starting-points show`.
#[derive(Debug, Clone, Args)]
pub struct ShowArgs {
    /// Starting point ID to display
    pub id: String,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,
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

impl StartingPointsArgs {
    /// Dispatch to the appropriate subcommand.
    pub async fn run(self) -> Result<()> {
        match self.command {
            StartingPointsCommands::List(args) => args.run().await,
            StartingPointsCommands::Show(args) => args.run().await,
            StartingPointsCommands::Create(args) => args.run().await,
            StartingPointsCommands::Delete(args) => args.run().await,
            StartingPointsCommands::Capture(args) => args.run().await,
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
    async fn fetch_records(
        &self,
        store: &StartingPointStore<'_>,
    ) -> Result<Vec<StartingPointRecord>> {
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
    /// Execute the delete command, constructing a default `HostFsStartingPointProvider`.
    ///
    /// This is the production entry point. It creates a `GitProvider` with
    /// default configuration and delegates to [`run_with_provider`].
    pub async fn run(&self) -> Result<()> {
        let git_provider = ah_fs_snapshots::GitProvider::default();
        let provider = ah_starting_point::HostFsStartingPointProvider::new(Box::new(git_provider));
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
    /// Execute the create command, constructing a default `HostFsStartingPointProvider`.
    ///
    /// This is the production entry point. It creates a `GitProvider` with
    /// default configuration and delegates to [`run_with_provider`].
    pub async fn run(&self) -> Result<()> {
        let git_provider = ah_fs_snapshots::GitProvider::default();
        let provider = ah_starting_point::HostFsStartingPointProvider::new(Box::new(git_provider));
        self.run_with_provider(&provider).await
    }

    /// Execute the create command against the given provider.
    ///
    /// This method is the main entry point for testing: callers can pass a
    /// provider backed by a temp-dir-configured `GitProvider` instead of
    /// requiring the default on-disk layout.
    pub async fn run_with_provider(&self, provider: &dyn StartingPointProvider) -> Result<()> {
        let repo_path = std::fs::canonicalize(&self.repo)
            .with_context(|| format!("Failed to resolve repository path: {}", self.repo))?;
        let repo_str = repo_path.to_str().context("Repository path is not valid UTF-8")?;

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

        Ok(())
    }
}

/// Size threshold (in bytes) above which a warning is emitted about the
/// working copy being large. Currently set to 1 GiB.
const LARGE_WORKSPACE_THRESHOLD_BYTES: u64 = 1024 * 1024 * 1024;

impl CaptureArgs {
    /// Execute the capture command, constructing a default `HostFsStartingPointProvider`.
    ///
    /// This is the production entry point. It creates a `GitProvider` with
    /// default configuration and delegates to [`run_with_provider`].
    pub async fn run(&self) -> Result<()> {
        let git_provider = ah_fs_snapshots::GitProvider::default();
        let provider = ah_starting_point::HostFsStartingPointProvider::new(Box::new(git_provider));
        self.run_with_provider(&provider).await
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
    pub async fn run_with_provider(&self, provider: &dyn StartingPointProvider) -> Result<()> {
        // Step 1: Resolve the workspace path.
        let repo_path = match &self.repo {
            Some(p) => std::fs::canonicalize(p)
                .with_context(|| format!("Failed to resolve workspace path: {p}"))?,
            None => std::env::current_dir().context("Failed to determine current directory")?,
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

        Ok(())
    }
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
fn resolve_head(repo_path: &Path) -> Result<String> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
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
            serde_json::json!({
                "id": r.id,
                "kind": r.kind,
                "repo_url": r.repo_url,
                "base_commit": r.base_commit,
                "disk_usage_bytes": r.disk_usage_bytes,
                "creation_duration_ms": r.creation_duration_ms,
                "created_at": r.created_at,
                "age": format_age(&r.created_at),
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
    })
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

/// Format a byte count as a human-readable size string (B / KB / MB / GB).
fn format_size(bytes: i64) -> String {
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
    fn test_format_size() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1024), "1.0 KB");
        assert_eq!(format_size(2 * 1024 * 1024), "2.0 MB");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3.00 GB");
    }

    /// Verify format_age handles various timestamp formats.
    #[test]
    fn test_format_age_unknown() {
        assert_eq!(format_age("not-a-timestamp"), "unknown");
    }

    /// Verify format_text produces the empty-set message.
    #[test]
    fn test_format_text_empty() {
        let output = format_text(&[]);
        assert_eq!(output, "No starting points found.\n");
    }

    /// Verify format_json produces valid JSON with expected top-level keys.
    #[test]
    fn test_format_json_empty() {
        let json_str = format_json(&[]).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["count"], 0);
        assert!(parsed["starting_points"].as_array().unwrap().is_empty());
    }
}
