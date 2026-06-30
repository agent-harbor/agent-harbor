// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test files print diagnostics to stdout/stderr.
#![allow(clippy::disallowed_methods)]

//! Integration tests for `ah health --starting-points`.
//!
//! All tests use an in-memory SQLite database to exercise the starting-point
//! health diagnostics without any filesystem or network dependencies.
//!
//! ## Test inventory (2 tests)
//!
//! 1. `test_cli_health_starting_points` — Health command reports starting point
//!    diagnostics correctly including stale entries and per-repo breakdown.
//! 2. `test_cli_health_starting_points_tombstone_report` — Health check reports
//!    count of tombstoned starting points (backing snapshots missing) as a warning.

use ah_cli::health::starting_points::collect_starting_point_health;
use ah_local_db::{CreateStartingPointParams, Database, StartingPointStore, TenantContext};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a `CreateStartingPointParams` with sensible defaults for tests.
fn fixture_params(
    id: &str,
    kind: &str,
    repo_url: &str,
    commit: &str,
    disk_usage_bytes: i64,
) -> CreateStartingPointParams {
    CreateStartingPointParams {
        id: Some(id.to_string()),
        kind: kind.to_string(),
        repo_url: repo_url.to_string(),
        base_commit: commit.to_string(),
        working_copy_patch: None,
        storage_json: serde_json::json!({
            "FsSnapshot": {
                "snapshot_id": format!("snap-{id}"),
                "provider_kind": "Btrfs",
                "snapshot_meta": {}
            }
        })
        .to_string(),
        disk_usage_bytes,
        creation_duration_ms: 500,
        artifact: None,
    }
}

/// Backdate a starting point's `created_at` timestamp by the given number of
/// days. This simulates aged entries for staleness testing.
async fn backdate_created_at(store: &StartingPointStore<'_>, id: &str, days_ago: i64) {
    let ts = (chrono::Utc::now() - chrono::Duration::days(days_ago))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    store.update_created_at(id, &ts).await.unwrap();
}

// ---------------------------------------------------------------------------
// Test 1: test_cli_health_starting_points
// ---------------------------------------------------------------------------

/// Health command reports starting point diagnostics correctly.
///
/// Inserts several active starting points — some recent, some stale (> 30 days
/// old) — into an in-memory database, then runs the health collection and
/// verifies:
///
/// - `active_count` matches the number of inserted records.
/// - `stale_count` is correct (only entries older than 30 days).
/// - `status` is `"warning"` when stale entries are present.
/// - `suggestions` include a `gc` recommendation.
/// - `per_repo` breakdown is accurate.
#[tokio::test]
async fn test_cli_health_starting_points() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo_a = "https://github.com/org/repo-a.git";
    let repo_b = "https://github.com/org/repo-b.git";

    // Insert two recent entries for repo-a.
    store
        .insert(&fixture_params(
            "sp-a-recent-1",
            "clean-clone",
            repo_a,
            "aaa",
            1024,
        ))
        .await
        .unwrap();
    store
        .insert(&fixture_params(
            "sp-a-recent-2",
            "clean-build",
            repo_a,
            "bbb",
            2048,
        ))
        .await
        .unwrap();

    // Insert one stale entry for repo-a (45 days old).
    store
        .insert(&fixture_params("sp-a-old", "dirty", repo_a, "ccc", 4096))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-a-old", 45).await;

    // Insert one recent entry for repo-b.
    store
        .insert(&fixture_params(
            "sp-b-recent",
            "clean-clone",
            repo_b,
            "ddd",
            512,
        ))
        .await
        .unwrap();

    // Insert one stale entry for repo-b (60 days old).
    store
        .insert(&fixture_params(
            "sp-b-old",
            "clean-build",
            repo_b,
            "eee",
            8192,
        ))
        .await
        .unwrap();
    backdate_created_at(&store, "sp-b-old", 60).await;

    // --- Run the health collection ---
    let report = collect_starting_point_health(&db).await.unwrap();

    // Verify active count (all 5 are active — none are tombstoned).
    assert_eq!(
        report.active_count, 5,
        "expected 5 active starting points, got {}",
        report.active_count
    );

    // Verify tombstoned count (none tombstoned in this test).
    assert_eq!(
        report.tombstoned_count, 0,
        "expected 0 tombstoned, got {}",
        report.tombstoned_count
    );

    // Verify stale count: sp-a-old (45d) and sp-b-old (60d) are both > 30 days.
    assert_eq!(
        report.stale_count, 2,
        "expected 2 stale entries, got {}",
        report.stale_count
    );

    // Status should be "warning" because of stale entries.
    assert_eq!(
        report.status, "warning",
        "expected 'warning' status due to stale entries, got '{}'",
        report.status
    );

    // Suggestions should mention `ah gc`.
    let has_gc_suggestion = report.suggestions.iter().any(|s| s.contains("ah gc"));
    assert!(
        has_gc_suggestion,
        "suggestions should include 'ah gc' recommendation: {:?}",
        report.suggestions
    );

    // Verify per-repo breakdown.
    assert_eq!(
        report.per_repo.len(),
        2,
        "expected 2 repos in breakdown, got {}",
        report.per_repo.len()
    );

    // Find repo-a summary. The per_repo list is sorted by repo_url.
    let repo_a_summary = report
        .per_repo
        .iter()
        .find(|r| r.repo_url == repo_a)
        .expect("repo-a should be in the per-repo breakdown");
    assert_eq!(
        repo_a_summary.count, 3,
        "repo-a should have 3 entries, got {}",
        repo_a_summary.count
    );
    assert_eq!(
        repo_a_summary.disk_usage_bytes,
        1024 + 2048 + 4096,
        "repo-a disk usage should be {}, got {}",
        1024 + 2048 + 4096,
        repo_a_summary.disk_usage_bytes
    );

    let repo_b_summary = report
        .per_repo
        .iter()
        .find(|r| r.repo_url == repo_b)
        .expect("repo-b should be in the per-repo breakdown");
    assert_eq!(
        repo_b_summary.count, 2,
        "repo-b should have 2 entries, got {}",
        repo_b_summary.count
    );
    assert_eq!(
        repo_b_summary.disk_usage_bytes,
        512 + 8192,
        "repo-b disk usage should be {}, got {}",
        512 + 8192,
        repo_b_summary.disk_usage_bytes
    );

    // Verify total disk usage.
    let expected_total = 1024 + 2048 + 4096 + 512 + 8192;
    assert_eq!(
        report.total_disk_usage_bytes, expected_total,
        "total disk usage should be {expected_total}, got {}",
        report.total_disk_usage_bytes
    );

    // Verify warnings mention stale entries.
    let has_stale_warning =
        report.warnings.iter().any(|w| w.contains("stale") || w.contains("older than"));
    assert!(
        has_stale_warning,
        "warnings should mention stale entries: {:?}",
        report.warnings
    );
}

// ---------------------------------------------------------------------------
// Test 2: test_cli_health_starting_points_tombstone_report
// ---------------------------------------------------------------------------

/// Health check reports count of tombstoned starting points (backing snapshots
/// missing) as a warning.
///
/// Inserts some active and some tombstoned records into an in-memory database,
/// then runs the health collection and verifies:
///
/// - `tombstoned_count` is correct.
/// - Warnings mention tombstoned/missing snapshots.
/// - Suggestions include `ah gc starting-points`.
/// - Active records are counted correctly (tombstoned ones excluded from active).
#[tokio::test]
async fn test_cli_health_starting_points_tombstone_report() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert 3 active entries.
    store
        .insert(&fixture_params(
            "sp-active-1",
            "clean-clone",
            repo,
            "a1",
            1024,
        ))
        .await
        .unwrap();
    store
        .insert(&fixture_params("sp-active-2", "dirty", repo, "a2", 2048))
        .await
        .unwrap();
    store
        .insert(&fixture_params(
            "sp-active-3",
            "clean-build",
            repo,
            "a3",
            4096,
        ))
        .await
        .unwrap();

    // Insert 2 entries that will be tombstoned (simulating missing snapshots).
    store
        .insert(&fixture_params(
            "sp-tomb-1",
            "clean-clone",
            repo,
            "t1",
            8192,
        ))
        .await
        .unwrap();
    store
        .insert(&fixture_params("sp-tomb-2", "dirty", repo, "t2", 16384))
        .await
        .unwrap();

    // Tombstone the entries.
    store.set_tombstone("sp-tomb-1").await.unwrap();
    store.set_tombstone("sp-tomb-2").await.unwrap();

    // --- Run the health collection ---
    let report = collect_starting_point_health(&db).await.unwrap();

    // Verify active count (only the 3 non-tombstoned).
    assert_eq!(
        report.active_count, 3,
        "expected 3 active starting points, got {}",
        report.active_count
    );

    // Verify tombstoned count.
    assert_eq!(
        report.tombstoned_count, 2,
        "expected 2 tombstoned starting points, got {}",
        report.tombstoned_count
    );

    // Verify total disk usage only counts active entries.
    let expected_active_disk = 1024 + 2048 + 4096;
    assert_eq!(
        report.total_disk_usage_bytes, expected_active_disk,
        "disk usage should only count active entries: expected {expected_active_disk}, got {}",
        report.total_disk_usage_bytes
    );

    // Warnings should mention tombstoned/missing snapshots.
    let has_tombstone_warning = report
        .warnings
        .iter()
        .any(|w| w.contains("tombstoned") || w.contains("missing"));
    assert!(
        has_tombstone_warning,
        "warnings should mention tombstoned entries: {:?}",
        report.warnings
    );

    // Suggestions should recommend `ah gc starting-points`.
    let has_gc_suggestion = report.suggestions.iter().any(|s| s.contains("ah gc starting-points"));
    assert!(
        has_gc_suggestion,
        "suggestions should recommend 'ah gc starting-points': {:?}",
        report.suggestions
    );

    // Status should be "warning" because of tombstoned entries.
    assert_eq!(
        report.status, "warning",
        "expected 'warning' status due to tombstoned entries, got '{}'",
        report.status
    );

    // Per-repo should only count active entries.
    assert_eq!(
        report.per_repo.len(),
        1,
        "expected 1 repo in breakdown, got {}",
        report.per_repo.len()
    );
    assert_eq!(report.per_repo[0].count, 3);
    assert_eq!(report.per_repo[0].disk_usage_bytes, expected_active_disk);
}
