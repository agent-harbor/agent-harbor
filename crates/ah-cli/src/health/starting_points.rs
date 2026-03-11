// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Starting point health diagnostics for the `ah health --starting-points` command.
//!
//! This module collects diagnostic information about the starting-point cache
//! and reports issues such as stale entries, tombstoned (missing-snapshot)
//! records, and corrupted metadata. It produces structured reports that can be
//! rendered as human-readable text or JSON.
//!
//! The health check is *read-only* — it never modifies the database. When
//! issues are found it suggests remediation commands (e.g. `ah gc starting-points`).

use std::collections::HashMap;

use ah_local_db::{Database, StartingPointStore, TenantContext};
use anyhow::{Context, Result};
use serde::Serialize;
use tracing::debug;

use crate::gc::detect_corruption;
use crate::starting_points::{format_bytes, format_size};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Starting points older than this many days are considered stale.
const STALE_THRESHOLD_DAYS: i64 = 30;

// ---------------------------------------------------------------------------
// Report types
// ---------------------------------------------------------------------------

/// Health diagnostics report for the starting-point cache.
///
/// Contains aggregate counts, per-repository breakdowns, and actionable
/// remediation suggestions. The `status` field summarises the overall health
/// as one of `"healthy"`, `"warning"`, or `"unhealthy"`.
#[derive(Debug, Clone, Serialize)]
pub struct StartingPointHealthReport {
    /// Whether the cache directory exists and is writable.
    pub cache_accessible: bool,
    /// Path to the cache directory (for display purposes).
    pub cache_path: Option<String>,
    /// Total number of active starting points.
    pub active_count: usize,
    /// Total number of tombstoned starting points (backing snapshot missing).
    pub tombstoned_count: usize,
    /// Total disk usage of active starting points in bytes.
    pub total_disk_usage_bytes: i64,
    /// Number of stale starting points (older than [`STALE_THRESHOLD_DAYS`]).
    pub stale_count: usize,
    /// Number of corrupted starting points (detected by [`detect_corruption`]).
    pub corrupted_count: usize,
    /// Per-repository breakdown of active starting points.
    pub per_repo: Vec<RepoHealthSummary>,
    /// Actionable remediation suggestions (e.g. `ah gc starting-points`).
    pub suggestions: Vec<String>,
    /// Diagnostic warnings.
    pub warnings: Vec<String>,
    /// Overall status: `"healthy"`, `"warning"`, or `"unhealthy"`.
    pub status: String,
}

/// Per-repository summary of starting-point health.
#[derive(Debug, Clone, Serialize)]
pub struct RepoHealthSummary {
    /// Repository URL.
    pub repo_url: String,
    /// Number of active starting points for this repository.
    pub count: usize,
    /// Total disk usage in bytes for this repository's starting points.
    pub disk_usage_bytes: i64,
}

// ---------------------------------------------------------------------------
// Collection
// ---------------------------------------------------------------------------

/// Collect starting-point health diagnostics from the given database.
///
/// This function is *read-only*: it queries all starting-point records
/// (including tombstoned ones) and analyses them without making any changes.
///
/// The resulting [`StartingPointHealthReport`] contains aggregate counts,
/// per-repo breakdowns, and remediation suggestions that guide the user
/// towards appropriate cleanup commands.
pub async fn collect_starting_point_health(db: &Database) -> Result<StartingPointHealthReport> {
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    // Fetch all records including tombstoned ones so we can report on both.
    let all_records = store
        .list_all_including_tombstoned()
        .await
        .context("Failed to list starting points for health check")?;

    debug!(
        "Starting-point health: {} total records (active + tombstoned)",
        all_records.len()
    );

    // Partition into active and tombstoned.
    let mut active_count: usize = 0;
    let mut tombstoned_count: usize = 0;
    let mut total_disk_usage_bytes: i64 = 0;
    let mut stale_count: usize = 0;
    let mut corrupted_count: usize = 0;

    // Per-repo aggregation for active records.
    let mut repo_map: HashMap<String, (usize, i64)> = HashMap::new();

    let stale_cutoff = chrono::Utc::now() - chrono::Duration::days(STALE_THRESHOLD_DAYS);
    let stale_cutoff_str = stale_cutoff.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    for record in &all_records {
        if record.status == "tombstone" {
            tombstoned_count += 1;
            continue;
        }

        // Active record.
        active_count += 1;
        total_disk_usage_bytes += record.disk_usage_bytes;

        // Check staleness: compare created_at with the cutoff timestamp.
        if record.created_at <= stale_cutoff_str {
            stale_count += 1;
        }

        // Check corruption.
        if detect_corruption(record).is_some() {
            corrupted_count += 1;
        }

        // Accumulate per-repo stats.
        let entry = repo_map.entry(record.repo_url.clone()).or_insert((0, 0));
        entry.0 += 1;
        entry.1 += record.disk_usage_bytes;
    }

    // Build sorted per-repo breakdown (sort by repo URL for deterministic output).
    let mut per_repo: Vec<RepoHealthSummary> = repo_map
        .into_iter()
        .map(|(repo_url, (count, disk_usage_bytes))| RepoHealthSummary {
            repo_url,
            count,
            disk_usage_bytes,
        })
        .collect();
    per_repo.sort_by(|a, b| a.repo_url.cmp(&b.repo_url));

    // Generate warnings and suggestions.
    let mut warnings: Vec<String> = Vec::new();
    let mut suggestions: Vec<String> = Vec::new();

    if tombstoned_count > 0 {
        warnings.push(format!(
            "{tombstoned_count} tombstoned starting point(s) with missing backing snapshots"
        ));
        suggestions.push("Run `ah gc starting-points` to purge tombstoned records".to_string());
    }

    if stale_count > 0 {
        warnings.push(format!(
            "{stale_count} starting point(s) older than {STALE_THRESHOLD_DAYS} days"
        ));
        suggestions.push(format!(
            "Run `ah gc starting-points --max-age {STALE_THRESHOLD_DAYS}` to remove stale entries"
        ));
    }

    if corrupted_count > 0 {
        warnings.push(format!(
            "{corrupted_count} starting point(s) with corrupted metadata"
        ));
        suggestions.push("Run `ah gc starting-points` to remove corrupted entries".to_string());
    }

    if active_count == 0 && tombstoned_count == 0 {
        warnings.push("No starting points found in cache".to_string());
    }

    // Determine overall status.
    //
    // - "unhealthy": the cache directory is not accessible (placeholder —
    //   we currently always report it as accessible since we query the DB
    //   successfully if we reach this point).
    // - "warning": there are tombstoned, stale, or corrupted entries.
    // - "healthy": no issues detected.
    let cache_accessible = true; // We reached the DB successfully.
    let status = if !cache_accessible {
        "unhealthy".to_string()
    } else if !warnings.is_empty() {
        "warning".to_string()
    } else {
        "healthy".to_string()
    };

    Ok(StartingPointHealthReport {
        cache_accessible,
        cache_path: None, // Populated by callers that know the on-disk path.
        active_count,
        tombstoned_count,
        total_disk_usage_bytes,
        stale_count,
        corrupted_count,
        per_repo,
        suggestions,
        warnings,
        status,
    })
}

// ---------------------------------------------------------------------------
// Formatting — human-readable text
// ---------------------------------------------------------------------------

/// Render a [`StartingPointHealthReport`] as a human-readable text block.
///
/// The output follows the same visual style as the existing health command
/// sections (separator, header, indented details, warnings, suggestions).
pub fn format_starting_point_health_text(report: &StartingPointHealthReport) -> String {
    let mut out = String::new();

    out.push_str(&format!("{:-<40}\n", ""));
    out.push_str("Starting Points Health\n");
    out.push_str(&format!("{:-<40}\n", ""));

    // Overall status indicator.
    let status_indicator = match report.status.as_str() {
        "healthy" => "OK",
        "warning" => "WARNING",
        "unhealthy" => "UNHEALTHY",
        other => other,
    };
    out.push_str(&format!("Status: {status_indicator}\n"));

    if let Some(ref path) = report.cache_path {
        out.push_str(&format!("Cache directory: {path}\n"));
    }

    out.push('\n');

    // Summary counts.
    out.push_str(&format!(
        "  Active starting points:     {}\n",
        report.active_count
    ));
    out.push_str(&format!(
        "  Tombstoned (missing snap):  {}\n",
        report.tombstoned_count
    ));
    out.push_str(&format!(
        "  Total disk usage (active):  {}\n",
        format_size(report.total_disk_usage_bytes)
    ));
    out.push_str(&format!(
        "  Stale (>{STALE_THRESHOLD_DAYS} days):            {}\n",
        report.stale_count
    ));
    out.push_str(&format!(
        "  Corrupted metadata:         {}\n",
        report.corrupted_count
    ));

    // Per-repository breakdown.
    if !report.per_repo.is_empty() {
        out.push_str("\n  Per-Repository Breakdown:\n");
        for repo in &report.per_repo {
            out.push_str(&format!(
                "    {} — {} entry/entries, {}\n",
                repo.repo_url,
                repo.count,
                format_bytes(repo.disk_usage_bytes as u64)
            ));
        }
    }

    // Warnings.
    if !report.warnings.is_empty() {
        out.push_str("\n  Warnings:\n");
        for w in &report.warnings {
            out.push_str(&format!("    - {w}\n"));
        }
    }

    // Suggestions.
    if !report.suggestions.is_empty() {
        out.push_str("\n  Suggestions:\n");
        for s in &report.suggestions {
            out.push_str(&format!("    - {s}\n"));
        }
    }

    out.push('\n');
    out
}

// ---------------------------------------------------------------------------
// Formatting — JSON
// ---------------------------------------------------------------------------

/// Render a [`StartingPointHealthReport`] as a JSON value.
///
/// The output is suitable for embedding in the top-level health JSON report
/// or for standalone `--json` output.
pub fn format_starting_point_health_json(report: &StartingPointHealthReport) -> serde_json::Value {
    let per_repo_json: Vec<serde_json::Value> = report
        .per_repo
        .iter()
        .map(|r| {
            serde_json::json!({
                "repo_url": r.repo_url,
                "count": r.count,
                "disk_usage_bytes": r.disk_usage_bytes,
                "disk_usage_human": format_bytes(r.disk_usage_bytes as u64),
            })
        })
        .collect();

    serde_json::json!({
        "status": report.status,
        "cache_accessible": report.cache_accessible,
        "cache_path": report.cache_path,
        "active_count": report.active_count,
        "tombstoned_count": report.tombstoned_count,
        "total_disk_usage_bytes": report.total_disk_usage_bytes,
        "total_disk_usage_human": format_size(report.total_disk_usage_bytes),
        "stale_count": report.stale_count,
        "corrupted_count": report.corrupted_count,
        "per_repo": per_repo_json,
        "warnings": report.warnings,
        "suggestions": report.suggestions,
    })
}
