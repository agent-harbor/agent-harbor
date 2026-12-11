// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `HostFsStartingPointProvider` behaviour that needs no real filesystem
//! backend: catalog lookups and aggregates, over `StubFsSnapshotProvider`
//! and an in-memory `ah-local-db` database.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use ah_domain_types::fs_snapshots::{SnapshotProviderKind, WorkingCopyMode};
use ah_domain_types::starting_point::StorageBackend;
use ah_fs_snapshots_traits::PreparedWorkspace;
use ah_local_db::{CreateStartingPointParams, Database, StartingPointStore, TenantContext};
use ah_starting_point::{
    HostFsStartingPointProvider, StartingPointProvider, StubFsSnapshotProvider,
};

use crate::support::ContractLog;

/// A synthetic workspace for `capture_dirty`. The stub never touches the path;
/// the provider records it as the starting point's repository.
fn synthetic_dirty_workspace(path: &str) -> PreparedWorkspace {
    PreparedWorkspace {
        exec_path: PathBuf::from(path),
        working_copy: WorkingCopyMode::Worktree,
        provider: SnapshotProviderKind::Git,
        cleanup_token: "test-cleanup".to_string(),
    }
}

/// Insert one filesystem-backed row into the shared starting-point catalog, as
/// any other writer of it would, with the given disk usage.
///
/// The persistent provider is a reader of this catalog (`HostFsStartingPointProvider::
/// persistent`), so what the store holds is what the provider must report.
async fn seed_filesystem_starting_point(
    store: &StartingPointStore,
    id: &str,
    repo_url: &str,
    disk_usage_bytes: i64,
) {
    let storage = StorageBackend::FsSnapshot {
        snapshot_id: format!("seeded-snapshot-{id}"),
        provider_kind: SnapshotProviderKind::Git,
        snapshot_meta: HashMap::new(),
    };
    store
        .insert(&CreateStartingPointParams {
            id: Some(id.to_string()),
            kind: "clean-build".to_string(),
            repo_url: repo_url.to_string(),
            base_commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
            working_copy_patch: None,
            storage_json: serde_json::to_string(&storage).expect("serialize seeded storage"),
            disk_usage_bytes,
            creation_duration_ms: 250,
            artifact: None,
        })
        .await
        .unwrap_or_else(|error| panic!("seed starting point {id}: {error}"));
}

/// `find` returns the newest starting point whose repository AND commit both
/// match (`StartingPointProvider::find`: "Searches for starting points by
/// repository URL and commit hash"). A newer starting point of another
/// repository at the same commit, or one of the same repository at another
/// commit, is never a match.
///
/// Kills: `src/host_fs.rs:1514:50: replace && with || in <impl StartingPointProvider for HostFsStartingPointProvider>::find`
#[tokio::test]
async fn test_host_fs_provider_find_requires_matching_repo_and_commit() {
    let mut log = ContractLog::new("find-requires-matching-repo-and-commit");
    let provider = HostFsStartingPointProvider::new(Box::new(StubFsSnapshotProvider::new()));

    // A dirty capture records its workspace path as the repository and the
    // fixed commit "dirty-capture", so two workspaces give two repositories
    // that share one commit. Repository B's capture is the newer one.
    let workspace_a = synthetic_dirty_workspace("/tmp/test-find-repo-a");
    let workspace_b = synthetic_dirty_workspace("/tmp/test-find-repo-b");
    let sp_a = provider.capture_dirty(&workspace_a).await.expect("capture repository A");
    let sp_b = provider.capture_dirty(&workspace_b).await.expect("capture repository B");
    let repo_a = workspace_a.exec_path.display().to_string();
    log.record(format!("sp_a={} sp_b={} repo_a={repo_a}", sp_a.id, sp_b.id));

    // Same commit, other repository: the newer capture of B must not be returned.
    let found = provider
        .find(&repo_a, "dirty-capture", None)
        .await
        .expect("find in repository A")
        .expect("repository A's capture must be found");
    log.record(format!("found={}", found.id));
    assert_eq!(
        found.id, sp_a.id,
        "find must not return another repository's starting point"
    );

    // Same repository, a commit it has no starting point for.
    let other_commit = provider
        .find(&repo_a, "0123456789abcdef0123456789abcdef01234567", None)
        .await
        .expect("find at an unknown commit");
    assert!(
        other_commit.is_none(),
        "a starting point at another commit must not match"
    );

    // A repository without starting points, at a commit other repositories have.
    let unknown_repo = provider
        .find(
            "/tmp/test-find-repo-without-starting-points",
            "dirty-capture",
            None,
        )
        .await
        .expect("find in an unknown repository");
    assert!(
        unknown_repo.is_none(),
        "a starting point of another repository must not match"
    );
}

/// A persistent provider reports a starting point's lifecycle metadata as the
/// catalog holds it: the use count and last-used time that launches record
/// (the LRU input of `specs/Session-Starting-Points.md` "Cache Management";
/// `docs/starting-points.md`: "last-used timestamp, use count ... may be
/// updated as the cache is used"), and the disk usage and creation duration
/// recorded when it was created, after a round trip through the database.
///
/// Kills: `src/host_fs.rs:1425:5: replace nonnegative_u64 -> Result<u64> with Ok(1)`
#[tokio::test]
async fn test_host_fs_provider_persistent_get_reports_persisted_usage_metadata() {
    let mut log = ContractLog::new("persistent-get-reports-usage-metadata");
    let database = Database::open_in_memory().await.expect("open in-memory database");
    let tenant = TenantContext::default();
    let provider = HostFsStartingPointProvider::persistent(
        Box::new(StubFsSnapshotProvider::new()),
        &database,
        &tenant,
    );
    let workspace = synthetic_dirty_workspace("/tmp/test-persistent-usage-workspace");
    let captured = provider.capture_dirty(&workspace).await.expect("capture dirty");

    // Two launches record their use through the shared catalog.
    let store = StartingPointStore::for_database(&database, &tenant);
    store.record_usage(captured.id.as_str()).await.expect("record first use");
    store.record_usage(captured.id.as_str()).await.expect("record second use");

    let fetched = provider.get(&captured.id).await.expect("get persisted starting point");
    let listed = provider
        .list(&workspace.exec_path.display().to_string())
        .await
        .expect("list persisted starting points");
    log.record(format!(
        "captured: disk={} duration={:?}\nfetched: disk={} duration={:?} use_count={} \
             last_used_at={:?}\nlisted={}",
        captured.disk_usage_bytes,
        captured.creation_duration,
        fetched.disk_usage_bytes,
        fetched.creation_duration,
        fetched.use_count,
        fetched.last_used_at,
        listed.len()
    ));

    assert_eq!(fetched.use_count, 2);
    assert!(fetched.last_used_at.is_some());
    assert_eq!(fetched.disk_usage_bytes, captured.disk_usage_bytes);
    assert_eq!(fetched.creation_duration, captured.creation_duration);
    assert_eq!(captured.creation_duration, Duration::ZERO);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].use_count, 2);
}

/// `storage_stats` sums the disk usage the catalog records, in total and per
/// repository (`StartingPointProvider::storage_stats`: "aggregate statistics
/// including total size, count, and per-repository breakdowns";
/// `docs/starting-points.md`: "Per-repository breakdown with disk usage").
///
/// Kills: `src/host_fs.rs:1565:21: replace += with -= in <impl StartingPointProvider for HostFsStartingPointProvider>::storage_stats`
/// Kills: `src/host_fs.rs:1425:5: replace nonnegative_u64 -> Result<u64> with Ok(1)`
#[tokio::test]
async fn test_host_fs_provider_persistent_storage_stats_sums_disk_usage_per_repo() {
    const REPO_X: &str = "/tmp/test-storage-stats-repo-x";
    const REPO_Y: &str = "/tmp/test-storage-stats-repo-y";

    let mut log = ContractLog::new("persistent-storage-stats-sums-disk-usage");
    let database = Database::open_in_memory().await.expect("open in-memory database");
    let tenant = TenantContext::default();
    let store = StartingPointStore::for_database(&database, &tenant);
    seed_filesystem_starting_point(&store, "stats-x-1", REPO_X, 1_000).await;
    seed_filesystem_starting_point(&store, "stats-x-2", REPO_X, 3_000).await;
    seed_filesystem_starting_point(&store, "stats-y-1", REPO_Y, 500).await;
    let provider = HostFsStartingPointProvider::persistent(
        Box::new(StubFsSnapshotProvider::new()),
        &database,
        &tenant,
    );

    let stats = provider.storage_stats().await.expect("storage stats");
    log.record(format!("stats={stats:?}"));
    // `per_repo` comes from a hash map, so index it by repository.
    let per_repo: HashMap<&str, (u64, u64)> = stats
        .per_repo
        .iter()
        .map(|repo| (repo.repo_url.as_str(), (repo.size_bytes, repo.count)))
        .collect();

    assert_eq!(stats.starting_point_count, 3);
    assert_eq!(stats.total_size_bytes, 4_500);
    assert_eq!(per_repo.len(), 2);
    assert_eq!(
        per_repo.get(REPO_X),
        Some(&(4_000, 2)),
        "repository X holds 1000 + 3000 bytes in two starting points"
    );
    assert_eq!(
        per_repo.get(REPO_Y),
        Some(&(500, 1)),
        "repository Y holds 500 bytes in one starting point"
    );
}
