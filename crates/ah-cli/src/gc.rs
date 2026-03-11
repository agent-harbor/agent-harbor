// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// CLI commands intentionally print to stdout.
#![allow(clippy::disallowed_methods)]

//! Garbage collection for session starting points.
//!
//! The `ah gc --starting-points` subcommand performs a multi-phase cleanup of
//! the starting-point cache:
//!
//! 1. **Reconciliation sweep** — verifies all active records against their
//!    backing snapshots and tombstones any whose snapshot is missing.
//! 2. **Purge expired tombstones** — removes tombstoned records that have
//!    exceeded the configured retention period.
//! 3. **Remove orphaned starting points** — removes starting points whose
//!    associated repository is no longer in the known-repos list.
//! 4. **Remove stale starting points** — removes entries older than the
//!    configured max-age.
//! 5. **Detect and remove corrupted starting points** — removes entries with
//!    missing or invalid storage metadata.
//! 6. **LRU eviction** — if total cache size exceeds the eviction threshold,
//!    evicts least-recently-used entries until within budget.
//! 7. **Per-repo quota eviction** — if a single repository's starting points
//!    exceed the per-repo quota, evicts the oldest entries for that repo.
//!
//! ## Example Usage
//!
//! ```sh
//! # Run GC with default settings
//! ah gc --starting-points
//!
//! # Dry run to see what would be removed
//! ah gc --starting-points --dry-run
//!
//! # Custom retention and age limits
//! ah gc --starting-points --tombstone-retention 7 --max-age 30
//!
//! # JSON output for scripting
//! ah gc --starting-points --json
//!
//! # Detect orphaned starting points
//! ah gc --starting-points --known-repos https://github.com/org/repo1.git,https://github.com/org/repo2.git
//! ```

use std::collections::HashMap;

use ah_local_db::{Database, StartingPointRecord, StartingPointStore, TenantContext};
use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use serde::Serialize;
use tracing::{debug, info, warn};

use crate::starting_points::{format_bytes, format_size};

// ---------------------------------------------------------------------------
// Default configuration constants
// ---------------------------------------------------------------------------

/// Default number of days to retain tombstoned records before purging.
const DEFAULT_TOMBSTONE_RETENTION_DAYS: u32 = 30;

/// Default maximum age (in days) for starting points before they are considered stale.
const DEFAULT_MAX_AGE_DAYS: u32 = 90;

/// Default total cache size threshold (in bytes) to trigger LRU eviction (50 GiB).
const DEFAULT_EVICTION_THRESHOLD_BYTES: u64 = 50 * 1024 * 1024 * 1024;

/// Default per-repository size quota (in bytes) (10 GiB).
const DEFAULT_PER_REPO_QUOTA_BYTES: u64 = 10 * 1024 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Traits for testability
// ---------------------------------------------------------------------------

/// Trait for verifying whether a starting point's backing snapshot exists.
///
/// The production implementation calls `StartingPointProvider::get()` which
/// performs self-healing (tombstones on missing snapshot). For testing, a stub
/// can return `false` for specific snapshot IDs.
#[async_trait::async_trait]
pub trait SnapshotVerifier: Send + Sync {
    /// Returns `true` if the backing snapshot for the given starting point
    /// record still exists and is intact.
    async fn snapshot_exists(&self, record: &StartingPointRecord) -> bool;
}

/// Default snapshot verifier that assumes all snapshots exist.
///
/// In production, the reconciliation sweep is driven by
/// `StartingPointProvider::get()` which tombstones missing snapshots
/// automatically. This default is used when no verifier is provided.
pub struct DefaultSnapshotVerifier;

#[async_trait::async_trait]
impl SnapshotVerifier for DefaultSnapshotVerifier {
    async fn snapshot_exists(&self, _record: &StartingPointRecord) -> bool {
        true
    }
}

/// Trait for checking whether a starting point is currently in use by an
/// active session.
///
/// The default implementation always returns `false` (no active sessions).
/// Tests can provide a mock that reports specific IDs as in-use.
#[async_trait::async_trait]
pub trait InUseChecker: Send + Sync {
    /// Returns `true` if the starting point with the given ID is currently
    /// being used by an active session and must not be removed.
    async fn is_in_use(&self, id: &str) -> bool;
}

/// Default in-use checker that reports no starting points as in use.
///
/// In a production system with session tracking, this would check the session
/// store for active sessions referencing the given starting point.
pub struct DefaultInUseChecker;

#[async_trait::async_trait]
impl InUseChecker for DefaultInUseChecker {
    async fn is_in_use(&self, _id: &str) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// GC configuration
// ---------------------------------------------------------------------------

/// Configuration for the garbage collection process.
///
/// All thresholds have reasonable defaults that can be overridden via CLI flags.
#[derive(Debug, Clone)]
pub struct GcConfig {
    /// How long to keep tombstoned records before purging (days).
    pub tombstone_retention_days: u32,
    /// Remove starting points older than this many days.
    pub max_age_days: u32,
    /// Total cache size threshold (bytes) to trigger LRU eviction.
    pub eviction_threshold_bytes: u64,
    /// Per-repository size quota (bytes).
    pub per_repo_quota_bytes: u64,
    /// List of known repository URLs for orphan detection.
    /// If empty, orphan detection is skipped.
    pub known_repos: Vec<String>,
    /// If true, report what would be done without making changes.
    pub dry_run: bool,
}

impl Default for GcConfig {
    fn default() -> Self {
        Self {
            tombstone_retention_days: DEFAULT_TOMBSTONE_RETENTION_DAYS,
            max_age_days: DEFAULT_MAX_AGE_DAYS,
            eviction_threshold_bytes: DEFAULT_EVICTION_THRESHOLD_BYTES,
            per_repo_quota_bytes: DEFAULT_PER_REPO_QUOTA_BYTES,
            known_repos: Vec::new(),
            dry_run: false,
        }
    }
}

// ---------------------------------------------------------------------------
// GC result types
// ---------------------------------------------------------------------------

/// A single entry in the GC report describing one affected starting point.
#[derive(Debug, Clone, Serialize)]
pub struct GcEntry {
    /// Starting point ID.
    pub id: String,
    /// Repository URL associated with this starting point.
    pub repo_url: String,
    /// Disk usage in bytes of this starting point.
    pub disk_usage_bytes: i64,
    /// Human-readable reason why this entry was affected.
    pub reason: String,
}

/// The complete result of a GC run, broken down by category.
#[derive(Debug, Clone, Default, Serialize)]
pub struct GcResult {
    /// Records tombstoned during reconciliation sweep (missing snapshots).
    pub tombstoned_missing_snapshots: Vec<GcEntry>,
    /// Tombstoned records purged (past retention period).
    pub purged_tombstones: u64,
    /// Orphaned starting points removed (repo no longer exists).
    pub removed_orphaned: Vec<GcEntry>,
    /// Stale starting points removed (older than max-age).
    pub removed_stale: Vec<GcEntry>,
    /// Corrupted/incomplete starting points removed.
    pub removed_corrupted: Vec<GcEntry>,
    /// LRU-evicted starting points (cache exceeded eviction-threshold).
    pub evicted_lru: Vec<GcEntry>,
    /// Per-repo quota evictions.
    pub evicted_per_repo_quota: Vec<GcEntry>,
    /// Total space reclaimed in bytes.
    pub total_space_reclaimed_bytes: i64,
    /// Starting points that were skipped because they are in use.
    pub skipped_in_use: Vec<String>,
}

// ---------------------------------------------------------------------------
// CLI argument types
// ---------------------------------------------------------------------------

/// Garbage collection commands.
#[derive(Debug, Clone, Args)]
pub struct GcArgs {
    #[command(subcommand)]
    pub command: GcCommands,
}

/// Available GC subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum GcCommands {
    /// Garbage-collect the starting-points cache
    #[command(name = "starting-points")]
    StartingPoints(GcStartingPointsArgs),
}

/// Arguments for `ah gc starting-points`.
#[derive(Debug, Clone, Args)]
pub struct GcStartingPointsArgs {
    /// How long to keep tombstoned records before purging (days)
    #[arg(long, default_value_t = DEFAULT_TOMBSTONE_RETENTION_DAYS)]
    pub tombstone_retention: u32,

    /// Remove starting points older than this many days
    #[arg(long, default_value_t = DEFAULT_MAX_AGE_DAYS)]
    pub max_age: u32,

    /// Total cache size threshold (bytes) to trigger LRU eviction
    #[arg(long, default_value_t = DEFAULT_EVICTION_THRESHOLD_BYTES)]
    pub eviction_threshold: u64,

    /// Per-repository size quota (bytes)
    #[arg(long, default_value_t = DEFAULT_PER_REPO_QUOTA_BYTES)]
    pub per_repo_quota: u64,

    /// Show what would be removed without actually removing
    #[arg(long)]
    pub dry_run: bool,

    /// Output in JSON format
    #[arg(long)]
    pub json: bool,

    /// Known repository URLs; starting points for repos not in this list are
    /// considered orphaned. Comma-separated. If not provided, orphan detection
    /// is skipped.
    #[arg(long, value_delimiter = ',')]
    pub known_repos: Option<Vec<String>>,
}

impl GcArgs {
    /// Dispatch to the appropriate GC subcommand using the default database.
    pub async fn run(self) -> Result<()> {
        match self.command {
            GcCommands::StartingPoints(args) => args.run().await,
        }
    }
}

impl GcStartingPointsArgs {
    /// Execute GC against the default (on-disk) database.
    pub async fn run(&self) -> Result<()> {
        let db = Database::open_default().await.context("Failed to open database")?;
        self.run_with_db(&db).await
    }

    /// Execute GC against the given database.
    ///
    /// This is the main entry point for testing: callers can pass an in-memory
    /// database populated with fixture data and custom verifier/checker
    /// implementations.
    pub async fn run_with_db(&self, db: &Database) -> Result<()> {
        let verifier = DefaultSnapshotVerifier;
        let checker = DefaultInUseChecker;
        self.run_with_db_and_deps(db, &verifier, &checker).await
    }

    /// Execute GC with full dependency injection for testability.
    ///
    /// Accepts the database, a snapshot verifier, and an in-use checker so
    /// that tests can control exactly which snapshots are "missing" and which
    /// starting points are "in use".
    pub async fn run_with_db_and_deps(
        &self,
        db: &Database,
        verifier: &dyn SnapshotVerifier,
        checker: &dyn InUseChecker,
    ) -> Result<()> {
        let config = GcConfig {
            tombstone_retention_days: self.tombstone_retention,
            max_age_days: self.max_age,
            eviction_threshold_bytes: self.eviction_threshold,
            per_repo_quota_bytes: self.per_repo_quota,
            known_repos: self.known_repos.clone().unwrap_or_default(),
            dry_run: self.dry_run,
        };

        let tenant = TenantContext::default();
        let store = StartingPointStore::new(db.pool(), &tenant);

        let result = run_gc(&store, &config, verifier, checker).await?;

        if self.json {
            let output = format_gc_json(&result)?;
            println!("{output}");
        } else {
            let output = format_gc_text(&result, self.dry_run);
            print!("{output}");
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Core GC logic
// ---------------------------------------------------------------------------

/// Run the full garbage collection process against the given store.
///
/// The GC phases execute in order:
///
/// 1. Reconciliation sweep (tombstone missing snapshots)
/// 2. Purge expired tombstones
/// 3. Remove orphaned starting points
/// 4. Remove stale starting points (max-age exceeded)
/// 5. Detect and remove corrupted starting points
/// 6. LRU eviction (total cache budget)
/// 7. Per-repo quota eviction
///
/// Each phase respects the `dry_run` flag and the in-use checker. Starting
/// points that are in use are never removed.
pub async fn run_gc(
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    verifier: &dyn SnapshotVerifier,
    checker: &dyn InUseChecker,
) -> Result<GcResult> {
    let mut result = GcResult::default();

    // Phase 1: Reconciliation sweep — verify all active records against
    // their backing snapshots. Tombstone any whose snapshot is missing.
    info!("Phase 1: Reconciliation sweep (verifying backing snapshots)");
    reconciliation_sweep(store, config, verifier, checker, &mut result).await?;

    // Phase 2: Purge tombstoned records past retention period.
    info!(
        "Phase 2: Purging tombstoned records older than {} days",
        config.tombstone_retention_days
    );
    purge_expired_tombstones(store, config, &mut result).await?;

    // Phase 3: Remove orphaned starting points (no associated repository).
    if !config.known_repos.is_empty() {
        info!("Phase 3: Removing orphaned starting points");
        remove_orphaned(store, config, checker, &mut result).await?;
    } else {
        debug!("Phase 3: Skipping orphan detection (no --known-repos provided)");
    }

    // Phase 4: Remove stale starting points (older than max-age).
    info!(
        "Phase 4: Removing starting points older than {} days",
        config.max_age_days
    );
    remove_stale(store, config, checker, &mut result).await?;

    // Phase 5: Detect and remove corrupted/incomplete starting points.
    info!("Phase 5: Detecting corrupted/incomplete starting points");
    remove_corrupted(store, config, checker, &mut result).await?;

    // Phase 6: LRU eviction if total cache exceeds threshold.
    info!("Phase 6: LRU eviction check");
    lru_eviction(store, config, checker, &mut result).await?;

    // Phase 7: Per-repo quota eviction.
    info!("Phase 7: Per-repo quota eviction check");
    per_repo_quota_eviction(store, config, checker, &mut result).await?;

    Ok(result)
}

// ---------------------------------------------------------------------------
// Phase 1: Reconciliation sweep
// ---------------------------------------------------------------------------

/// Verify all active records against their backing snapshots via the
/// `SnapshotVerifier`. Tombstone any whose backing snapshot is missing.
async fn reconciliation_sweep(
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    verifier: &dyn SnapshotVerifier,
    checker: &dyn InUseChecker,
    result: &mut GcResult,
) -> Result<()> {
    let active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for reconciliation")?;

    for record in &active_records {
        if checker.is_in_use(&record.id).await {
            debug!(
                "Skipping in-use starting point {} during reconciliation",
                record.id
            );
            // Only add to skipped_in_use if it would have been affected
            if !verifier.snapshot_exists(record).await {
                result.skipped_in_use.push(record.id.clone());
            }
            continue;
        }

        if !verifier.snapshot_exists(record).await {
            info!(
                "Snapshot missing for starting point {}, tombstoning",
                record.id
            );
            let entry = GcEntry {
                id: record.id.clone(),
                repo_url: record.repo_url.clone(),
                disk_usage_bytes: record.disk_usage_bytes,
                reason: "backing snapshot missing".to_string(),
            };

            if !config.dry_run {
                store.set_tombstone(&record.id).await.with_context(|| {
                    format!(
                        "Failed to tombstone starting point '{}' with missing snapshot",
                        record.id
                    )
                })?;
            }

            result.total_space_reclaimed_bytes += record.disk_usage_bytes;
            result.tombstoned_missing_snapshots.push(entry);
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 2: Purge expired tombstones
// ---------------------------------------------------------------------------

/// Purge tombstoned records that have exceeded the configured retention period.
async fn purge_expired_tombstones(
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    result: &mut GcResult,
) -> Result<()> {
    if config.dry_run {
        // In dry-run mode, count how many would be purged without actually purging.
        // We inspect all tombstoned records to determine which ones are past retention.
        let all_records = store
            .list_all_including_tombstoned()
            .await
            .context("Failed to list all records for dry-run tombstone count")?;

        let cutoff =
            chrono::Utc::now() - chrono::Duration::days(i64::from(config.tombstone_retention_days));
        let cutoff_str = cutoff.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

        let mut count = 0u64;
        for record in &all_records {
            if record.status == "tombstone" {
                if let Some(ref tombstoned_at) = record.tombstoned_at {
                    if tombstoned_at <= &cutoff_str {
                        count += 1;
                    }
                }
            }
        }
        result.purged_tombstones = count;
    } else {
        let purged = store
            .purge_tombstoned(config.tombstone_retention_days)
            .await
            .context("Failed to purge expired tombstones")?;
        result.purged_tombstones = purged;
        info!("Purged {} expired tombstoned records", purged);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 3: Remove orphaned starting points
// ---------------------------------------------------------------------------

/// Remove starting points whose repository URL is not in the known-repos list.
async fn remove_orphaned(
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    result: &mut GcResult,
) -> Result<()> {
    let active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for orphan detection")?;

    for record in &active_records {
        if !config.known_repos.contains(&record.repo_url) {
            if checker.is_in_use(&record.id).await {
                debug!("Skipping in-use orphaned starting point {}", record.id);
                result.skipped_in_use.push(record.id.clone());
                continue;
            }

            info!(
                "Orphaned starting point {} (repo {} not in known repos)",
                record.id, record.repo_url
            );
            let entry = GcEntry {
                id: record.id.clone(),
                repo_url: record.repo_url.clone(),
                disk_usage_bytes: record.disk_usage_bytes,
                reason: format!(
                    "orphaned: repository '{}' not in known repos",
                    record.repo_url
                ),
            };

            if !config.dry_run {
                store.delete(&record.id).await.with_context(|| {
                    format!("Failed to delete orphaned starting point '{}'", record.id)
                })?;
            }

            result.total_space_reclaimed_bytes += record.disk_usage_bytes;
            result.removed_orphaned.push(entry);
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 4: Remove stale starting points
// ---------------------------------------------------------------------------

/// Remove starting points that are older than the configured max-age.
async fn remove_stale(
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    result: &mut GcResult,
) -> Result<()> {
    let active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for staleness check")?;

    let cutoff = chrono::Utc::now() - chrono::Duration::days(i64::from(config.max_age_days));
    let cutoff_str = cutoff.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    for record in &active_records {
        if record.created_at <= cutoff_str {
            if checker.is_in_use(&record.id).await {
                debug!("Skipping in-use stale starting point {}", record.id);
                result.skipped_in_use.push(record.id.clone());
                continue;
            }

            info!(
                "Stale starting point {} (created {})",
                record.id, record.created_at
            );
            let entry = GcEntry {
                id: record.id.clone(),
                repo_url: record.repo_url.clone(),
                disk_usage_bytes: record.disk_usage_bytes,
                reason: format!("stale: older than {} days", config.max_age_days),
            };

            if !config.dry_run {
                store.delete(&record.id).await.with_context(|| {
                    format!("Failed to delete stale starting point '{}'", record.id)
                })?;
            }

            result.total_space_reclaimed_bytes += record.disk_usage_bytes;
            result.removed_stale.push(entry);
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 5: Detect and remove corrupted starting points
// ---------------------------------------------------------------------------

/// Detect and remove starting points with corrupted or incomplete metadata.
///
/// A starting point is considered corrupted if:
/// - Its `storage_json` is empty or not valid JSON
/// - Its `storage_json` does not contain a `snapshot_id` field
/// - Its `disk_usage_bytes` is negative
/// - Its `kind` is not one of the recognized values
async fn remove_corrupted(
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    result: &mut GcResult,
) -> Result<()> {
    let active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for corruption check")?;

    for record in &active_records {
        if let Some(reason) = detect_corruption(record) {
            if checker.is_in_use(&record.id).await {
                debug!("Skipping in-use corrupted starting point {}", record.id);
                result.skipped_in_use.push(record.id.clone());
                continue;
            }

            warn!(
                "Corrupted starting point {} ({}): {}",
                record.id, record.repo_url, reason
            );
            let entry = GcEntry {
                id: record.id.clone(),
                repo_url: record.repo_url.clone(),
                disk_usage_bytes: record.disk_usage_bytes,
                reason: format!("corrupted: {reason}"),
            };

            if !config.dry_run {
                store.delete(&record.id).await.with_context(|| {
                    format!("Failed to delete corrupted starting point '{}'", record.id)
                })?;
            }

            result.total_space_reclaimed_bytes += record.disk_usage_bytes;
            result.removed_corrupted.push(entry);
        }
    }

    Ok(())
}

/// Check a starting point record for signs of corruption.
///
/// Returns `Some(reason)` if the record is corrupted, `None` if it is valid.
///
/// This function is used by:
/// - The GC corruption-removal phase (`ah gc starting-points`).
/// - The health check starting-point diagnostics (`ah health --starting-points`).
pub fn detect_corruption(record: &StartingPointRecord) -> Option<String> {
    // Check 1: storage_json must be non-empty valid JSON.
    if record.storage_json.is_empty() {
        return Some("empty storage_json".to_string());
    }

    let storage: serde_json::Value = match serde_json::from_str(&record.storage_json) {
        Ok(v) => v,
        Err(_) => return Some("storage_json is not valid JSON".to_string()),
    };

    // Check 2: storage_json must contain a snapshot_id somewhere in its structure.
    // The expected format is either `{"FsSnapshot": {"snapshot_id": "..."}}` or
    // `{"snapshot_id": "..."}`.
    if !json_contains_key(&storage, "snapshot_id") {
        return Some("storage_json missing snapshot_id".to_string());
    }

    // Check 3: disk_usage_bytes should not be negative.
    if record.disk_usage_bytes < 0 {
        return Some(format!(
            "negative disk_usage_bytes ({})",
            record.disk_usage_bytes
        ));
    }

    // Check 4: kind must be a recognized value.
    let valid_kinds = ["clean-clone", "clean-build", "dirty"];
    if !valid_kinds.contains(&record.kind.as_str()) {
        return Some(format!("unrecognized kind '{}'", record.kind));
    }

    None
}

/// Recursively check whether a JSON value contains a key with the given name.
fn json_contains_key(value: &serde_json::Value, key: &str) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            if map.contains_key(key) {
                return true;
            }
            map.values().any(|v| json_contains_key(v, key))
        }
        serde_json::Value::Array(arr) => arr.iter().any(|v| json_contains_key(v, key)),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Phase 6: LRU eviction
// ---------------------------------------------------------------------------

/// If total cache size exceeds the eviction threshold, evict least-recently-used
/// entries until the total is within budget.
///
/// "Last used" is determined by `last_used_at` (falling back to `created_at`
/// if the starting point has never been used). Entries that are in use by
/// active sessions are never evicted.
async fn lru_eviction(
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    result: &mut GcResult,
) -> Result<()> {
    let active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for LRU eviction")?;

    let total_bytes: i64 = active_records.iter().map(|r| r.disk_usage_bytes).sum();

    // Guard against overflow: if the threshold exceeds i64::MAX (e.g. u64::MAX),
    // the cache is trivially within budget.
    if config.eviction_threshold_bytes > i64::MAX as u64
        || total_bytes <= config.eviction_threshold_bytes as i64
    {
        debug!(
            "Total cache size ({}) within eviction threshold ({}), no LRU eviction needed",
            format_bytes(total_bytes as u64),
            format_bytes(config.eviction_threshold_bytes)
        );
        return Ok(());
    }

    info!(
        "Total cache size ({}) exceeds eviction threshold ({}), starting LRU eviction",
        format_bytes(total_bytes as u64),
        format_bytes(config.eviction_threshold_bytes)
    );

    // Sort by last_used_at (or created_at as fallback), oldest first — these
    // are the candidates for eviction.
    let mut candidates: Vec<&StartingPointRecord> = active_records.iter().collect();
    candidates.sort_by(|a, b| {
        let a_time = a.last_used_at.as_deref().unwrap_or(&a.created_at);
        let b_time = b.last_used_at.as_deref().unwrap_or(&b.created_at);
        a_time.cmp(b_time)
    });

    let threshold_i64 = config.eviction_threshold_bytes.min(i64::MAX as u64) as i64;
    let mut current_total = total_bytes;
    for record in candidates {
        if current_total <= threshold_i64 {
            break;
        }

        if checker.is_in_use(&record.id).await {
            debug!(
                "Skipping in-use starting point {} during LRU eviction",
                record.id
            );
            result.skipped_in_use.push(record.id.clone());
            continue;
        }

        info!(
            "LRU evicting starting point {} ({})",
            record.id,
            format_size(record.disk_usage_bytes)
        );
        let entry = GcEntry {
            id: record.id.clone(),
            repo_url: record.repo_url.clone(),
            disk_usage_bytes: record.disk_usage_bytes,
            reason: format!(
                "LRU eviction: total cache ({}) exceeds threshold ({})",
                format_bytes(total_bytes as u64),
                format_bytes(config.eviction_threshold_bytes)
            ),
        };

        if !config.dry_run {
            store.delete(&record.id).await.with_context(|| {
                format!(
                    "Failed to delete starting point '{}' during LRU eviction",
                    record.id
                )
            })?;
        }

        current_total -= record.disk_usage_bytes;
        result.total_space_reclaimed_bytes += record.disk_usage_bytes;
        result.evicted_lru.push(entry);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Phase 7: Per-repo quota eviction
// ---------------------------------------------------------------------------

/// If any single repository's starting points exceed the per-repo quota,
/// evict the oldest entries for that repo until within budget.
async fn per_repo_quota_eviction(
    store: &StartingPointStore<'_>,
    config: &GcConfig,
    checker: &dyn InUseChecker,
    result: &mut GcResult,
) -> Result<()> {
    let active_records = store
        .list_all()
        .await
        .context("Failed to list active starting points for per-repo quota check")?;

    // Group by repo_url.
    let mut by_repo: HashMap<String, Vec<&StartingPointRecord>> = HashMap::new();
    for record in &active_records {
        by_repo.entry(record.repo_url.clone()).or_default().push(record);
    }

    // Guard against overflow: if the per-repo quota exceeds i64::MAX (e.g. u64::MAX),
    // no repository can possibly exceed it.
    if config.per_repo_quota_bytes > i64::MAX as u64 {
        return Ok(());
    }
    let quota_i64 = config.per_repo_quota_bytes as i64;

    for (repo_url, mut records) in by_repo {
        let repo_total: i64 = records.iter().map(|r| r.disk_usage_bytes).sum();
        if repo_total <= quota_i64 {
            continue;
        }

        info!(
            "Repo '{}' cache size ({}) exceeds per-repo quota ({}), evicting oldest",
            repo_url,
            format_bytes(repo_total as u64),
            format_bytes(config.per_repo_quota_bytes)
        );

        // Sort by created_at ascending (oldest first) for eviction.
        records.sort_by(|a, b| a.created_at.cmp(&b.created_at));

        let mut current_repo_total = repo_total;
        for record in records {
            if current_repo_total <= quota_i64 {
                break;
            }

            if checker.is_in_use(&record.id).await {
                debug!(
                    "Skipping in-use starting point {} during per-repo eviction",
                    record.id
                );
                result.skipped_in_use.push(record.id.clone());
                continue;
            }

            info!(
                "Per-repo quota evicting starting point {} from repo '{}'",
                record.id, repo_url
            );
            let entry = GcEntry {
                id: record.id.clone(),
                repo_url: record.repo_url.clone(),
                disk_usage_bytes: record.disk_usage_bytes,
                reason: format!(
                    "per-repo quota: repo '{}' ({}) exceeds quota ({})",
                    repo_url,
                    format_bytes(repo_total as u64),
                    format_bytes(config.per_repo_quota_bytes)
                ),
            };

            if !config.dry_run {
                store.delete(&record.id).await.with_context(|| {
                    format!(
                        "Failed to delete starting point '{}' during per-repo quota eviction",
                        record.id
                    )
                })?;
            }

            current_repo_total -= record.disk_usage_bytes;
            result.total_space_reclaimed_bytes += record.disk_usage_bytes;
            result.evicted_per_repo_quota.push(entry);
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Output formatting
// ---------------------------------------------------------------------------

/// Format the GC result as a pretty-printed JSON string.
pub fn format_gc_json(result: &GcResult) -> Result<String> {
    serde_json::to_string_pretty(result).context("Failed to serialize GC result as JSON")
}

/// Format the GC result as human-readable text.
pub fn format_gc_text(result: &GcResult, dry_run: bool) -> String {
    let mut out = String::new();

    if dry_run {
        out.push_str("GC Dry Run — Starting Points\n");
        out.push_str("============================\n");
        out.push_str("(no changes were made)\n\n");
    } else {
        out.push_str("GC Report — Starting Points\n");
        out.push_str("===========================\n\n");
    }

    // Phase 1: Reconciliation
    if !result.tombstoned_missing_snapshots.is_empty() {
        out.push_str(&format!(
            "Tombstoned (missing snapshots): {}\n",
            result.tombstoned_missing_snapshots.len()
        ));
        for entry in &result.tombstoned_missing_snapshots {
            out.push_str(&format!(
                "  - {} ({}, {})\n",
                entry.id,
                entry.repo_url,
                format_size(entry.disk_usage_bytes)
            ));
        }
        out.push('\n');
    }

    // Phase 2: Purged tombstones
    if result.purged_tombstones > 0 {
        out.push_str(&format!(
            "Purged expired tombstones: {}\n\n",
            result.purged_tombstones
        ));
    }

    // Phase 3: Orphaned
    if !result.removed_orphaned.is_empty() {
        out.push_str(&format!(
            "Removed orphaned: {}\n",
            result.removed_orphaned.len()
        ));
        for entry in &result.removed_orphaned {
            out.push_str(&format!(
                "  - {} ({}, {})\n",
                entry.id,
                entry.repo_url,
                format_size(entry.disk_usage_bytes)
            ));
        }
        out.push('\n');
    }

    // Phase 4: Stale
    if !result.removed_stale.is_empty() {
        out.push_str(&format!(
            "Removed stale (max-age exceeded): {}\n",
            result.removed_stale.len()
        ));
        for entry in &result.removed_stale {
            out.push_str(&format!(
                "  - {} ({}, {})\n",
                entry.id,
                entry.repo_url,
                format_size(entry.disk_usage_bytes)
            ));
        }
        out.push('\n');
    }

    // Phase 5: Corrupted
    if !result.removed_corrupted.is_empty() {
        out.push_str(&format!(
            "Removed corrupted/incomplete: {}\n",
            result.removed_corrupted.len()
        ));
        for entry in &result.removed_corrupted {
            out.push_str(&format!(
                "  - {} ({}): {}\n",
                entry.id,
                format_size(entry.disk_usage_bytes),
                entry.reason
            ));
        }
        out.push('\n');
    }

    // Phase 6: LRU evictions
    if !result.evicted_lru.is_empty() {
        out.push_str(&format!("LRU evictions: {}\n", result.evicted_lru.len()));
        for entry in &result.evicted_lru {
            out.push_str(&format!(
                "  - {} ({}, {})\n",
                entry.id,
                entry.repo_url,
                format_size(entry.disk_usage_bytes)
            ));
        }
        out.push('\n');
    }

    // Phase 7: Per-repo quota evictions
    if !result.evicted_per_repo_quota.is_empty() {
        out.push_str(&format!(
            "Per-repo quota evictions: {}\n",
            result.evicted_per_repo_quota.len()
        ));
        for entry in &result.evicted_per_repo_quota {
            out.push_str(&format!(
                "  - {} ({}, {})\n",
                entry.id,
                entry.repo_url,
                format_size(entry.disk_usage_bytes)
            ));
        }
        out.push('\n');
    }

    // Skipped in-use
    if !result.skipped_in_use.is_empty() {
        out.push_str(&format!(
            "Skipped (in use by active sessions): {}\n",
            result.skipped_in_use.len()
        ));
        for id in &result.skipped_in_use {
            out.push_str(&format!("  - {id}\n"));
        }
        out.push('\n');
    }

    // Summary
    let any_action = !result.tombstoned_missing_snapshots.is_empty()
        || result.purged_tombstones > 0
        || !result.removed_orphaned.is_empty()
        || !result.removed_stale.is_empty()
        || !result.removed_corrupted.is_empty()
        || !result.evicted_lru.is_empty()
        || !result.evicted_per_repo_quota.is_empty();

    if any_action {
        out.push_str(&format!(
            "Total space reclaimed: {} ({} bytes)\n",
            format_size(result.total_space_reclaimed_bytes),
            result.total_space_reclaimed_bytes
        ));
    } else {
        out.push_str("No starting points needed cleanup.\n");
    }

    out
}
