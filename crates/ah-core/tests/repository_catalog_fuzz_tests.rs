// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Property-based (proptest) fuzz tests for the repository catalog layer.
//!
//! These tests operate at the `RepositoryRegistry` level directly — no git
//! repo on disk is needed. We generate random `RepositoryInfo` structs and
//! verify invariants of add / get / list / touch operations.
//!
//! Async operations are bridged with `tokio::runtime::Runtime::new()` because
//! proptest does not natively support async test bodies.

use ah_core::repository::{
    RepositoryInfo, RepositoryRegistry, RepositoryRegistryConfig, RepositoryState,
};
use ah_local_db::{Database, PoolConfig};
use ah_repo::VcsType;
use proptest::prelude::*;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;
use tempfile::NamedTempFile;

// ---------------------------------------------------------------------------
// Proptest strategies
// ---------------------------------------------------------------------------

/// Random repository ID — hex-encoded u64 (matches the hash-based IDs used
/// by `ensure_in_repository_catalog`).
fn arb_repo_id() -> impl Strategy<Value = String> {
    // Use a u64 and format as hex to get unique, non-empty IDs.
    any::<u64>().prop_map(|v| format!("{:016x}", v))
}

/// Random repository name — 1–64 printable characters. Empty names are
/// intentionally excluded since `RepositoryInfo::new` expects a meaningful
/// name and the registry keyed by ID, not name.
fn arb_repo_name() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9_. /-]{1,64}"
}

/// Random path under /tmp/fuzz-repo-* so it doesn't collide with real files.
/// The path does NOT need to exist on disk — the registry stores it as
/// metadata only.
fn arb_repo_path() -> impl Strategy<Value = PathBuf> {
    "[a-zA-Z0-9_-]{1,32}".prop_map(|name| PathBuf::from(format!("/tmp/fuzz-repo-{}", name)))
}

/// Optional branch name.
fn arb_branch_name() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        Just(None),
        Just(Some("main".to_string())),
        Just(Some("develop".to_string())),
        "[a-zA-Z0-9_/.-]{1,32}".prop_map(Some),
    ]
}

/// Optional remote URL.
fn arb_remote_url() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        Just(None),
        "[a-zA-Z0-9_.-]{1,20}"
            .prop_map(|name| Some(format!("https://github.com/fuzz/{}.git", name))),
    ]
}

/// Build a complete `RepositoryInfo` from random components.
fn arb_repository_info() -> impl Strategy<Value = RepositoryInfo> {
    (
        arb_repo_id(),
        arb_repo_name(),
        arb_repo_path(),
        arb_branch_name(),
        arb_remote_url(),
    )
        .prop_map(|(id, name, path, branch, remote)| {
            let mut info = RepositoryInfo::new(id, name, path, VcsType::Git);
            info.current_branch = branch.clone();
            info.default_branch = branch;
            info.remote_url = remote;
            info.state = RepositoryState::Healthy;
            info
        })
}

// ---------------------------------------------------------------------------
// Helper: create an in-memory registry inside a tokio runtime
// ---------------------------------------------------------------------------

/// A fully-migrated SQLite database file, built exactly once per test binary.
///
/// `Database::open` runs every sqlx migration on each call — dozens of
/// `ALTER TABLE` statements that cost several seconds. With 32 proptest cases
/// per test that per-case migration setup dominates wall-clock time and tips
/// the whole binary over the nextest 120 s timeout under parallel load.
///
/// We pay that cost a single time to produce a migrated *template* file, then
/// each case obtains a fresh, isolated, writable database by copying the
/// template (a filesystem copy is far cheaper than re-running migrations).
/// Opening a copy still calls the migrator, but it sees every migration
/// already applied in `ah_schema_migrations` and returns immediately.
///
/// The template is leaked (kept alive via the `OnceLock`) for the lifetime of
/// the test binary so its backing path stays valid for every copy.
fn migrated_template_path() -> &'static std::path::Path {
    static TEMPLATE: OnceLock<NamedTempFile> = OnceLock::new();
    TEMPLATE
        .get_or_init(|| {
            let db_file = NamedTempFile::new().expect("temp sqlite template db");
            let db_url = format!("sqlite:{}", db_file.path().display());
            // Build the runtime here (rather than reusing the per-case one) so
            // the template is constructed lazily on first use regardless of
            // which test triggers it. Opening migrates the file; dropping the
            // returned `Database` (file-based, so its pool is closed and
            // checkpointed) leaves a complete, self-contained DB on disk.
            let rt = tokio::runtime::Runtime::new().unwrap();
            let db = rt
                .block_on(Database::open(&db_url, &PoolConfig::default()))
                .expect("migrate sqlite template");
            rt.block_on(db.close());
            db_file
        })
        .path()
}

fn make_registry(rt: &tokio::runtime::Runtime) -> (Arc<RepositoryRegistry>, NamedTempFile) {
    // Use a unique on-disk sqlite file per proptest case to avoid shared
    // state bleed between cases under heavy parallel CI load. Each case starts
    // from a copy of the pre-migrated template so it never re-runs migrations
    // from scratch — the migrator opens the copy, sees all migrations already
    // applied, and returns immediately.
    let db_file = NamedTempFile::new().expect("temp sqlite db");
    std::fs::copy(migrated_template_path(), db_file.path()).expect("copy migrated template");
    let db_url = format!("sqlite:{}", db_file.path().display());
    let db = rt.block_on(Database::open(&db_url, &PoolConfig::default())).expect("sqlite db");
    (
        Arc::new(
            RepositoryRegistry::new(db, RepositoryRegistryConfig::default()).expect("registry"),
        ),
        db_file,
    )
}

// ---------------------------------------------------------------------------
// Proptest configuration
// ---------------------------------------------------------------------------

fn proptest_config() -> ProptestConfig {
    // Each case creates a fresh tokio runtime + on-disk SQLite database
    // with migrations — much heavier per-case I/O than in-memory fuzz
    // tests. We tune the default case count to comfortably fit the
    // nextest 120s timeout (configured in `.config/nextest.toml` for
    // this binary) under workspace-wide shard contention in CI:
    //
    //   * Linux/macOS dev hosts: 32 cases ≈ 2-4 s wall-clock per test.
    //     Even under heavy CI contention this stays well under 120 s
    //     across all 5 proptest functions.
    //   * Windows: 16 cases — file I/O is slower and the nextest Job
    //     Object kills the process at 120 s.
    //
    // Override via PROPTEST_CASES for deeper local runs (e.g. nightly
    // QA campaigns):
    //
    //     PROPTEST_CASES=256 cargo nextest run -p ah-core \
    //         --test repository_catalog_fuzz_tests
    //
    // We previously defaulted to 64 cases on Linux, but that exceeded
    // the 120 s timeout under workspace-wide CI contention which
    // forced a `skip_in_ci_result!` guard on each test. Halving the
    // default makes the tests robust enough to run unconditionally.
    let default_cases: u32 = if cfg!(windows) { 16 } else { 32 };
    ProptestConfig {
        cases: std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(default_cases),
        max_shrink_iters: 2048,
        // Explicitly use WithSource to avoid SourceParallel's directory
        // traversal which fails in integration-test crates (no lib.rs/main.rs).
        failure_persistence: Some(Box::new(
            proptest::test_runner::FileFailurePersistence::WithSource("proptest-regressions"),
        )),
        ..ProptestConfig::default()
    }
}

// ---------------------------------------------------------------------------
// Fuzz test 1: add → get_by_path roundtrip
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(proptest_config())]

    /// Adding a repository and then retrieving it by path must yield the
    /// same ID, name, and path.
    #[test]
    fn fuzz_add_then_get_by_path_roundtrip(info in arb_repository_info()) {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (registry, _db_file) = make_registry(&rt);

        rt.block_on(async {
            let expected_id = info.id.clone();
            let expected_name = info.name.clone();
            let expected_path = info.path.clone();

            registry.add(info).await.expect("add");

            let found = registry
                .get_by_path(&expected_path)
                .await
                .expect("get_by_path")
                .expect("repo must exist after add");

            assert_eq!(found.id, expected_id, "ID roundtrip mismatch");
            assert_eq!(found.name, expected_name, "name roundtrip mismatch");
            assert_eq!(found.path, expected_path, "path roundtrip mismatch");
        });
    }
}

// ---------------------------------------------------------------------------
// Fuzz test 2: add → list_all includes repo
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(proptest_config())]

    /// After adding a repository, `list_all` must include it.
    #[test]
    fn fuzz_add_then_list_includes_repo(info in arb_repository_info()) {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (registry, _db_file) = make_registry(&rt);

        rt.block_on(async {
            let expected_id = info.id.clone();
            registry.add(info).await.expect("add");

            let all = registry.list_all().await.expect("list_all");
            assert!(
                all.iter().any(|r| r.id == expected_id),
                "list_all must include the added repo (id={})",
                expected_id
            );
        });
    }
}

// ---------------------------------------------------------------------------
// Fuzz test 3: duplicate add is rejected
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(proptest_config())]

    /// Adding the same repository twice (same ID) must fail on the second
    /// insert because the registry enforces uniqueness by primary key.
    #[test]
    fn fuzz_duplicate_add_is_rejected(info in arb_repository_info()) {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (registry, _db_file) = make_registry(&rt);

        rt.block_on(async {
            registry.add(info.clone()).await.expect("first add");
            let second = registry.add(info).await;
            assert!(
                second.is_err(),
                "duplicate add must return an error"
            );
        });
    }
}

// ---------------------------------------------------------------------------
// Fuzz test 4: touch is idempotent — still 1 repo, timestamp non-decreasing
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(proptest_config())]

    /// Touching a repo N times must not create duplicates and must keep
    /// `last_accessed` monotonically non-decreasing.
    #[test]
    fn fuzz_touch_is_idempotent(
        info in arb_repository_info(),
        touches in 1u8..5,
    ) {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (registry, _db_file) = make_registry(&rt);

        rt.block_on(async {
            let id = info.id.clone();
            registry.add(info).await.expect("add");

            let mut prev_ts = SystemTime::UNIX_EPOCH;

            for _ in 0..touches {
                registry.touch(&id).await.expect("touch");

                let all = registry.list_all().await.expect("list_all");
                assert_eq!(all.len(), 1, "touch must not create duplicates");

                let repo = &all[0];
                assert!(
                    repo.last_accessed >= prev_ts,
                    "last_accessed must be non-decreasing"
                );
                prev_ts = repo.last_accessed;
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Fuzz test 5: multi-repo add/list invariant
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(proptest_config())]

    /// Adding N repositories (with distinct IDs) and then listing must
    /// return all of them, retrievable individually by path.
    #[test]
    fn fuzz_multi_repo_operations(
        repos in prop::collection::vec(arb_repository_info(), 2..=10)
    ) {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (registry, _db_file) = make_registry(&rt);

        rt.block_on(async {
            // Deduplicate by ID and path — proptest may generate collisions.
            let mut seen_ids = std::collections::HashSet::new();
            let mut seen_paths = std::collections::HashSet::new();
            let mut unique_repos = Vec::new();

            for repo in repos {
                if seen_ids.insert(repo.id.clone()) && seen_paths.insert(repo.path.clone()) {
                    unique_repos.push(repo);
                }
            }

            let expected_count = unique_repos.len();

            for repo in &unique_repos {
                registry.add(repo.clone()).await.expect("add");
            }

            let all = registry.list_all().await.expect("list_all");
            assert_eq!(
                all.len(),
                expected_count,
                "list_all count must match number of unique repos added"
            );

            // Every added repo must be individually retrievable by path.
            for repo in &unique_repos {
                let found = registry
                    .get_by_path(&repo.path)
                    .await
                    .expect("get_by_path")
                    .expect("repo must be retrievable by path");
                assert_eq!(found.id, repo.id);
            }
        });
    }
}
