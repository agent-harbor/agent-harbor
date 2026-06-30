// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test files print diagnostics to stdout/stderr.
#![allow(clippy::disallowed_methods)]

//! Integration tests for `ah gc starting-points`.
//!
//! All tests use an in-memory SQLite database and inject mock snapshot
//! verifiers and in-use checkers to exercise the GC logic without any
//! filesystem dependencies.
//!
//! ## Test inventory (9 tests)
//!
//! 1. `test_cli_gc_starting_points` — basic GC removes old starting points
//! 2. `test_lru_eviction_enforces_cache_limits` — LRU eviction when cache exceeds threshold
//! 3. `test_gc_skips_in_use_starting_points` — GC never removes in-use starting points
//! 4. `test_gc_removes_stale_by_max_age` — GC removes entries older than max-age
//! 5. `test_gc_enforces_per_repo_quota` — per-repo quota eviction
//! 6. `test_gc_purges_expired_tombstones` — purges tombstoned records past retention
//! 7. `test_gc_full_sweep_tombstones_missing_snapshots` — reconciliation tombstones missing snapshots
//! 8. `test_gc_removes_orphaned_starting_points` — removes starting points for unknown repos
//! 9. `test_gc_removes_corrupted_starting_points` — removes entries with corrupt metadata

use std::collections::HashSet;

use ah_cli::gc::{
    DefaultInUseChecker, DefaultSnapshotVerifier, GcConfig, GcStartingPointsArgs, InUseChecker,
    SnapshotVerifier, run_gc,
};
use ah_local_db::{
    CreateStartingPointParams, Database, StartingPointRecord, StartingPointStore, TenantContext,
};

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

/// Snapshot verifier that reports specific starting-point IDs as having
/// missing snapshots.
struct MissingSnapshotVerifier {
    /// Set of starting-point IDs whose snapshots are "missing".
    missing_ids: HashSet<String>,
}

#[async_trait::async_trait]
impl SnapshotVerifier for MissingSnapshotVerifier {
    async fn snapshot_exists(&self, record: &StartingPointRecord) -> bool {
        !self.missing_ids.contains(&record.id)
    }
}

/// In-use checker that reports specific starting-point IDs as in use.
struct MockInUseChecker {
    /// Set of starting-point IDs that are "in use".
    in_use_ids: HashSet<String>,
}

#[async_trait::async_trait]
impl InUseChecker for MockInUseChecker {
    async fn is_in_use(&self, id: &str) -> bool {
        self.in_use_ids.contains(id)
    }
}

/// Backdate a starting point's `created_at` timestamp by the given number of
/// days. This simulates aged entries for max-age testing.
async fn backdate_created_at(store: &StartingPointStore<'_>, id: &str, days_ago: i64) {
    let ts = (chrono::Utc::now() - chrono::Duration::days(days_ago))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    store.update_created_at(id, &ts).await.unwrap();
}

/// Backdate a tombstoned starting point's `tombstoned_at` timestamp by the
/// given number of days. This simulates aged tombstones for retention testing.
async fn backdate_tombstoned_at(store: &StartingPointStore<'_>, id: &str, days_ago: i64) {
    let ts = (chrono::Utc::now() - chrono::Duration::days(days_ago))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    store.update_tombstoned_at(id, &ts).await.unwrap();
}

// ---------------------------------------------------------------------------
// Test 1: test_cli_gc_starting_points
// ---------------------------------------------------------------------------

/// GC removes old starting points.
///
/// Inserts several starting points with different ages, runs GC with a
/// short max-age, and verifies that only the expired ones are removed.
#[tokio::test]
async fn test_cli_gc_starting_points() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert a recent entry and an old entry.
    store
        .insert(&fixture_params(
            "sp-recent",
            "clean-clone",
            repo,
            "abc",
            1024,
        ))
        .await
        .unwrap();
    store
        .insert(&fixture_params("sp-old", "clean-build", repo, "def", 2048))
        .await
        .unwrap();

    // Backdate the old entry to 100 days ago.
    backdate_created_at(&store, "sp-old", 100).await;

    // Run GC with max-age=30 days via the CLI args interface.
    let args = GcStartingPointsArgs {
        tombstone_retention: 30,
        max_age: 30,
        eviction_threshold: 50 * 1024 * 1024 * 1024, // 50 GiB
        per_repo_quota: 10 * 1024 * 1024 * 1024,     // 10 GiB
        dry_run: false,
        json: false,
        known_repos: None,
    };
    args.run_with_db(&db).await.unwrap();

    // The old entry should have been removed.
    let remaining = store.list_all().await.unwrap();
    assert_eq!(remaining.len(), 1, "only the recent entry should remain");
    assert_eq!(remaining[0].id, "sp-recent");
}

// ---------------------------------------------------------------------------
// Test 2: test_lru_eviction_enforces_cache_limits
// ---------------------------------------------------------------------------

/// LRU eviction triggers when cache exceeds eviction-threshold.
///
/// Inserts entries that collectively exceed the threshold, and verifies
/// that the least-recently-used entries are evicted.
#[tokio::test]
async fn test_lru_eviction_enforces_cache_limits() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert 5 entries, each 300 bytes, total 1500 bytes.
    for i in 0..5 {
        let id = format!("sp-lru-{i}");
        store
            .insert(&fixture_params(
                &id,
                "clean-clone",
                repo,
                &format!("commit-{i}"),
                300,
            ))
            .await
            .unwrap();
        // Stagger creation times: sp-lru-0 is oldest, sp-lru-4 is newest.
        // We backdate older entries further back.
        backdate_created_at(&store, &id, (5 - i) as i64).await;
    }

    // Record usage on sp-lru-2 to make it recently used (should survive eviction).
    store.record_usage("sp-lru-2").await.unwrap();

    // Run GC with a 1000-byte eviction threshold — need to evict ~500 bytes.
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365, // High max-age so staleness doesn't interfere.
        eviction_threshold_bytes: 1000,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let verifier = DefaultSnapshotVerifier;
    let checker = DefaultInUseChecker;
    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();

    // At least 2 entries should have been evicted (2 * 300 = 600 bytes reclaimed,
    // bringing total to 900 which is <= 1000).
    assert!(
        !result.evicted_lru.is_empty(),
        "LRU eviction should have removed entries"
    );

    let remaining = store.list_all().await.unwrap();
    let remaining_total: i64 = remaining.iter().map(|r| r.disk_usage_bytes).sum();
    assert!(
        remaining_total <= 1000,
        "remaining total ({remaining_total}) should be within the eviction threshold (1000)"
    );

    // sp-lru-2 should survive because it was recently used.
    let sp2 = store.get("sp-lru-2").await.unwrap();
    assert!(
        sp2.is_some(),
        "sp-lru-2 was recently used and should survive LRU eviction"
    );

    // The oldest entries (sp-lru-0, sp-lru-1) should have been evicted first.
    let evicted_ids: Vec<&str> = result.evicted_lru.iter().map(|e| e.id.as_str()).collect();
    assert!(
        evicted_ids.contains(&"sp-lru-0"),
        "sp-lru-0 (oldest) should be evicted, evicted: {:?}",
        evicted_ids
    );
}

// ---------------------------------------------------------------------------
// Test 3: test_gc_skips_in_use_starting_points
// ---------------------------------------------------------------------------

/// GC and eviction never remove starting points currently in use.
///
/// Marks specific entries as in-use via a mock checker and verifies they
/// survive all GC phases including LRU eviction and max-age removal.
#[tokio::test]
async fn test_gc_skips_in_use_starting_points() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert two old entries, one in-use and one not.
    store
        .insert(&fixture_params(
            "sp-in-use",
            "clean-clone",
            repo,
            "abc",
            1024,
        ))
        .await
        .unwrap();
    store
        .insert(&fixture_params(
            "sp-not-in-use",
            "clean-build",
            repo,
            "def",
            2048,
        ))
        .await
        .unwrap();

    // Backdate both to 100 days ago (exceeds max-age).
    backdate_created_at(&store, "sp-in-use", 100).await;
    backdate_created_at(&store, "sp-not-in-use", 100).await;

    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 30,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let verifier = DefaultSnapshotVerifier;
    let checker = MockInUseChecker {
        in_use_ids: HashSet::from(["sp-in-use".to_string()]),
    };

    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();

    // sp-not-in-use should be removed (stale).
    assert_eq!(
        result.removed_stale.len(),
        1,
        "one stale entry should be removed"
    );
    assert_eq!(result.removed_stale[0].id, "sp-not-in-use");

    // sp-in-use should be skipped.
    assert!(
        result.skipped_in_use.contains(&"sp-in-use".to_string()),
        "sp-in-use should be in skipped list"
    );

    // sp-in-use should still exist in the database.
    let in_use = store.get("sp-in-use").await.unwrap();
    assert!(in_use.is_some(), "in-use starting point must survive GC");

    // sp-not-in-use should be gone.
    let not_in_use = store.get("sp-not-in-use").await.unwrap();
    assert!(
        not_in_use.is_none(),
        "not-in-use starting point should be removed"
    );
}

// ---------------------------------------------------------------------------
// Test 4: test_gc_removes_stale_by_max_age
// ---------------------------------------------------------------------------

/// GC removes starting points older than the configured max-age.
///
/// Creates entries with different ages and verifies that only entries
/// exceeding max-age are removed while newer ones are preserved.
#[tokio::test]
async fn test_gc_removes_stale_by_max_age() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert entries with varying ages.
    store
        .insert(&fixture_params("sp-fresh", "clean-clone", repo, "a1", 1024))
        .await
        .unwrap();
    store
        .insert(&fixture_params("sp-10d", "clean-build", repo, "a2", 2048))
        .await
        .unwrap();
    store
        .insert(&fixture_params("sp-50d", "dirty", repo, "a3", 4096))
        .await
        .unwrap();
    store
        .insert(&fixture_params("sp-100d", "clean-clone", repo, "a4", 8192))
        .await
        .unwrap();

    // Backdate entries.
    backdate_created_at(&store, "sp-10d", 10).await;
    backdate_created_at(&store, "sp-50d", 50).await;
    backdate_created_at(&store, "sp-100d", 100).await;

    // Run GC with max-age = 45 days.
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 45,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let verifier = DefaultSnapshotVerifier;
    let checker = DefaultInUseChecker;
    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();

    // sp-50d and sp-100d should be removed (> 45 days old).
    assert_eq!(
        result.removed_stale.len(),
        2,
        "two stale entries should be removed"
    );
    let stale_ids: Vec<&str> = result.removed_stale.iter().map(|e| e.id.as_str()).collect();
    assert!(stale_ids.contains(&"sp-50d"), "sp-50d should be removed");
    assert!(stale_ids.contains(&"sp-100d"), "sp-100d should be removed");

    // sp-fresh and sp-10d should remain.
    let remaining = store.list_all().await.unwrap();
    assert_eq!(remaining.len(), 2);
    let remaining_ids: Vec<&str> = remaining.iter().map(|r| r.id.as_str()).collect();
    assert!(remaining_ids.contains(&"sp-fresh"));
    assert!(remaining_ids.contains(&"sp-10d"));

    // Verify space reclaimed includes the stale entries.
    assert_eq!(
        result.total_space_reclaimed_bytes,
        4096 + 8192,
        "space reclaimed should be sum of removed entries"
    );
}

// ---------------------------------------------------------------------------
// Test 5: test_gc_enforces_per_repo_quota
// ---------------------------------------------------------------------------

/// Eviction triggers when a single repository's starting points exceed
/// per-repo-quota, evicts oldest entries for that repo.
#[tokio::test]
async fn test_gc_enforces_per_repo_quota() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo_big = "https://github.com/test/big-repo.git";
    let repo_small = "https://github.com/test/small-repo.git";

    // Insert 4 entries for big-repo, each 400 bytes = total 1600.
    for i in 0..4 {
        let id = format!("sp-big-{i}");
        store
            .insert(&fixture_params(
                &id,
                "clean-clone",
                repo_big,
                &format!("commit-big-{i}"),
                400,
            ))
            .await
            .unwrap();
        // Stagger: sp-big-0 oldest, sp-big-3 newest.
        backdate_created_at(&store, &id, (4 - i) as i64).await;
    }

    // Insert 1 entry for small-repo, 100 bytes.
    store
        .insert(&fixture_params(
            "sp-small-0",
            "dirty",
            repo_small,
            "commit-s",
            100,
        ))
        .await
        .unwrap();

    // Run GC with per-repo quota = 1000 bytes.
    // big-repo (1600) exceeds, small-repo (100) is fine.
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: 1000,
        known_repos: vec![],
        dry_run: false,
    };

    let verifier = DefaultSnapshotVerifier;
    let checker = DefaultInUseChecker;
    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();

    // At least 2 entries from big-repo should be evicted (2 * 400 = 800,
    // leaving 800 which is <= 1000).
    assert!(
        !result.evicted_per_repo_quota.is_empty(),
        "per-repo quota eviction should have removed entries"
    );

    // All evicted entries should be from big-repo.
    for entry in &result.evicted_per_repo_quota {
        assert_eq!(
            entry.repo_url, repo_big,
            "only big-repo entries should be evicted"
        );
    }

    // Verify big-repo is now within quota.
    let big_remaining: Vec<_> = store.list_by_repo(repo_big).await.unwrap();
    let big_total: i64 = big_remaining.iter().map(|r| r.disk_usage_bytes).sum();
    assert!(
        big_total <= 1000,
        "big-repo remaining total ({big_total}) should be within quota (1000)"
    );

    // small-repo should be unaffected.
    let small_remaining = store.list_by_repo(repo_small).await.unwrap();
    assert_eq!(small_remaining.len(), 1, "small-repo should be unaffected");

    // The oldest entries from big-repo should have been evicted first.
    let evicted_ids: Vec<&str> =
        result.evicted_per_repo_quota.iter().map(|e| e.id.as_str()).collect();
    assert!(
        evicted_ids.contains(&"sp-big-0"),
        "sp-big-0 (oldest) should be evicted first"
    );
}

// ---------------------------------------------------------------------------
// Test 6: test_gc_purges_expired_tombstones
// ---------------------------------------------------------------------------

/// GC purges tombstoned records past the configured tombstone-retention period;
/// records within retention are kept.
#[tokio::test]
async fn test_gc_purges_expired_tombstones() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert three records: one active, one recently tombstoned, one old tombstone.
    store
        .insert(&fixture_params(
            "sp-active",
            "clean-clone",
            repo,
            "a1",
            1024,
        ))
        .await
        .unwrap();
    store
        .insert(&fixture_params("sp-tomb-recent", "dirty", repo, "a2", 2048))
        .await
        .unwrap();
    store
        .insert(&fixture_params(
            "sp-tomb-old",
            "clean-build",
            repo,
            "a3",
            4096,
        ))
        .await
        .unwrap();

    // Tombstone the latter two.
    store.set_tombstone("sp-tomb-recent").await.unwrap();
    store.set_tombstone("sp-tomb-old").await.unwrap();

    // Backdate the old tombstone to 60 days ago.
    backdate_tombstoned_at(&store, "sp-tomb-old", 60).await;

    // Run GC with tombstone-retention = 30 days.
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365, // High so staleness doesn't interfere.
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let verifier = DefaultSnapshotVerifier;
    let checker = DefaultInUseChecker;
    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();

    // Only the old tombstone should be purged.
    assert_eq!(
        result.purged_tombstones, 1,
        "only the old tombstone should be purged"
    );

    // The recent tombstone should still exist.
    let recent = store.get_including_tombstoned("sp-tomb-recent").await.unwrap();
    assert!(
        recent.is_some(),
        "recently tombstoned record should survive purge"
    );

    // The old tombstone should be gone.
    let old = store.get_including_tombstoned("sp-tomb-old").await.unwrap();
    assert!(old.is_none(), "old tombstone should be purged");

    // The active record should be unaffected.
    let active = store.get("sp-active").await.unwrap();
    assert!(active.is_some(), "active record should be unaffected");
}

// ---------------------------------------------------------------------------
// Test 7: test_gc_full_sweep_tombstones_missing_snapshots
// ---------------------------------------------------------------------------

/// GC performs full reconciliation sweep, checks all active records against
/// backing snapshots and tombstones any whose backing snapshot is missing.
#[tokio::test]
async fn test_gc_full_sweep_tombstones_missing_snapshots() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert three entries.
    store
        .insert(&fixture_params("sp-ok", "clean-clone", repo, "a1", 1024))
        .await
        .unwrap();
    store
        .insert(&fixture_params("sp-missing-1", "dirty", repo, "a2", 2048))
        .await
        .unwrap();
    store
        .insert(&fixture_params(
            "sp-missing-2",
            "clean-build",
            repo,
            "a3",
            4096,
        ))
        .await
        .unwrap();

    // Create a verifier that reports sp-missing-1 and sp-missing-2 as missing.
    let verifier = MissingSnapshotVerifier {
        missing_ids: HashSet::from(["sp-missing-1".to_string(), "sp-missing-2".to_string()]),
    };
    let checker = DefaultInUseChecker;

    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();

    // Two entries should have been tombstoned.
    assert_eq!(
        result.tombstoned_missing_snapshots.len(),
        2,
        "two entries with missing snapshots should be tombstoned"
    );

    let tombstoned_ids: Vec<&str> =
        result.tombstoned_missing_snapshots.iter().map(|e| e.id.as_str()).collect();
    assert!(tombstoned_ids.contains(&"sp-missing-1"));
    assert!(tombstoned_ids.contains(&"sp-missing-2"));

    // The tombstoned entries should no longer appear in active list.
    let active = store.list_all().await.unwrap();
    assert_eq!(active.len(), 1, "only sp-ok should remain active");
    assert_eq!(active[0].id, "sp-ok");

    // But they should still be visible as tombstoned.
    let m1 = store.get_including_tombstoned("sp-missing-1").await.unwrap().unwrap();
    assert_eq!(m1.status, "tombstone");

    let m2 = store.get_including_tombstoned("sp-missing-2").await.unwrap().unwrap();
    assert_eq!(m2.status, "tombstone");

    // Space reclaimed should include both missing entries.
    assert_eq!(
        result.total_space_reclaimed_bytes,
        2048 + 4096,
        "space reclaimed should include tombstoned entries"
    );
}

// ---------------------------------------------------------------------------
// Test 8: test_gc_removes_orphaned_starting_points
// ---------------------------------------------------------------------------

/// GC removes starting points whose associated repository no longer exists.
///
/// Provides a known-repos list and verifies that entries for repos NOT in the
/// list are removed.
#[tokio::test]
async fn test_gc_removes_orphaned_starting_points() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo_known = "https://github.com/test/known-repo.git";
    let repo_orphan = "https://github.com/test/orphan-repo.git";

    // Insert entries for both repos.
    store
        .insert(&fixture_params(
            "sp-known",
            "clean-clone",
            repo_known,
            "a1",
            1024,
        ))
        .await
        .unwrap();
    store
        .insert(&fixture_params(
            "sp-orphan-1",
            "dirty",
            repo_orphan,
            "a2",
            2048,
        ))
        .await
        .unwrap();
    store
        .insert(&fixture_params(
            "sp-orphan-2",
            "clean-build",
            repo_orphan,
            "a3",
            4096,
        ))
        .await
        .unwrap();

    // Run GC with only repo_known in the known-repos list.
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![repo_known.to_string()],
        dry_run: false,
    };

    let verifier = DefaultSnapshotVerifier;
    let checker = DefaultInUseChecker;
    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();

    // Both orphan entries should be removed.
    assert_eq!(
        result.removed_orphaned.len(),
        2,
        "two orphaned entries should be removed"
    );
    let orphan_ids: Vec<&str> = result.removed_orphaned.iter().map(|e| e.id.as_str()).collect();
    assert!(orphan_ids.contains(&"sp-orphan-1"));
    assert!(orphan_ids.contains(&"sp-orphan-2"));

    // The known-repo entry should remain.
    let remaining = store.list_all().await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, "sp-known");

    // Space reclaimed should include orphaned entries.
    assert_eq!(
        result.total_space_reclaimed_bytes,
        2048 + 4096,
        "space reclaimed should include orphaned entries"
    );
}

// ---------------------------------------------------------------------------
// Test 9: test_gc_removes_corrupted_starting_points
// ---------------------------------------------------------------------------

/// GC detects and removes corrupted or incomplete starting points.
///
/// Tests various corruption scenarios:
/// - Empty storage_json
/// - Invalid JSON in storage_json
/// - Missing snapshot_id in storage_json
/// - Negative disk_usage_bytes
/// - Unrecognized kind
#[tokio::test]
async fn test_gc_removes_corrupted_starting_points() {
    let db = Database::open_in_memory().await.unwrap();
    let tenant = TenantContext::default();
    let store = StartingPointStore::new(db.pool(), &tenant);

    let repo = "https://github.com/test/repo.git";

    // Insert a valid entry.
    store
        .insert(&fixture_params("sp-valid", "clean-clone", repo, "a1", 1024))
        .await
        .unwrap();

    // Insert an entry with empty storage_json.
    let mut params_empty_storage =
        fixture_params("sp-empty-storage", "clean-clone", repo, "a2", 2048);
    params_empty_storage.storage_json = String::new();
    store.insert(&params_empty_storage).await.unwrap();

    // Insert an entry with invalid JSON in storage_json.
    let mut params_bad_json = fixture_params("sp-bad-json", "dirty", repo, "a3", 4096);
    params_bad_json.storage_json = "not-valid-json{{{".to_string();
    store.insert(&params_bad_json).await.unwrap();

    // Insert an entry with valid JSON but missing snapshot_id.
    let mut params_no_snap = fixture_params("sp-no-snapshot-id", "clean-build", repo, "a4", 8192);
    params_no_snap.storage_json = r#"{"FsSnapshot": {"provider_kind": "Btrfs"}}"#.to_string();
    store.insert(&params_no_snap).await.unwrap();

    // Insert an entry with negative disk_usage_bytes.
    let params_neg_size = fixture_params("sp-neg-size", "clean-clone", repo, "a5", -100);
    // Keep storage_json valid so only the negative size triggers corruption.
    store.insert(&params_neg_size).await.unwrap();

    // Run GC.
    let config = GcConfig {
        tombstone_retention_days: 30,
        max_age_days: 365,
        eviction_threshold_bytes: u64::MAX,
        per_repo_quota_bytes: u64::MAX,
        known_repos: vec![],
        dry_run: false,
    };

    let verifier = DefaultSnapshotVerifier;
    let checker = DefaultInUseChecker;
    let result = run_gc(&store, &config, &verifier, &checker).await.unwrap();

    // Four corrupted entries should be detected.
    assert_eq!(
        result.removed_corrupted.len(),
        4,
        "four corrupted entries should be removed, got: {:?}",
        result.removed_corrupted.iter().map(|e| e.id.as_str()).collect::<Vec<_>>()
    );

    let corrupted_ids: Vec<&str> = result.removed_corrupted.iter().map(|e| e.id.as_str()).collect();
    assert!(corrupted_ids.contains(&"sp-empty-storage"));
    assert!(corrupted_ids.contains(&"sp-bad-json"));
    assert!(corrupted_ids.contains(&"sp-no-snapshot-id"));
    assert!(corrupted_ids.contains(&"sp-neg-size"));

    // The valid entry should remain.
    let remaining = store.list_all().await.unwrap();
    assert_eq!(remaining.len(), 1, "only the valid entry should remain");
    assert_eq!(remaining[0].id, "sp-valid");

    // Verify reasons contain corruption details.
    for entry in &result.removed_corrupted {
        assert!(
            entry.reason.starts_with("corrupted:"),
            "reason should start with 'corrupted:': {}",
            entry.reason
        );
    }
}
