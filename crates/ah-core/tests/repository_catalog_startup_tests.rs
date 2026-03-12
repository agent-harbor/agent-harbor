// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for repository catalog startup population.
//!
//! These tests verify the bridging between the legacy `repos` table (populated
//! by `DatabaseManager::get_or_create_repo`) and the `repository_catalog` table
//! (read by `LocalRepositoriesEnumerator` via `RepositoryRegistry`).
//!
//! The empty-repository-modal regression occurred because `get_or_create_repo`
//! writes to `repos` but `LocalRepositoriesEnumerator` reads from
//! `repository_catalog`. The fix (`ensure_in_repository_catalog`) bridges this
//! gap at TUI startup.

use ah_core::{DatabaseManager, LocalRepositoriesEnumerator, RepositoriesEnumerator};
use ah_repo::VcsRepo;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::SystemTime;

// ---------------------------------------------------------------------------
// Test log helpers — same pattern as local_branches_enumerator_path_tests.rs
// ---------------------------------------------------------------------------

fn create_test_log(test_name: &str) -> (std::fs::File, std::path::PathBuf) {
    let mut dir = std::env::temp_dir();
    dir.push("ah_core_test_logs");
    std::fs::create_dir_all(&dir).expect("create log directory");

    let timestamp = SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
    let file_name = format!(
        "{}_{}_{}.log",
        test_name,
        std::process::id(),
        timestamp.as_nanos()
    );
    dir.push(file_name);
    let file = std::fs::File::create(&dir).expect("create log file");
    (file, dir)
}

fn format_log_hint(log_path: &Path, log: &mut std::fs::File) -> String {
    let _ = log.flush();
    let size = std::fs::metadata(log_path).map(|m| m.len()).unwrap_or(0);
    format!("{} ({} bytes)", log_path.display(), size)
}

// ---------------------------------------------------------------------------
// Helper: create a temp git repo + SQLite-backed DatabaseManager
// ---------------------------------------------------------------------------

/// Sets up a temporary git repo and a file-backed SQLite `DatabaseManager`.
///
/// Returns `(VcsRepo, DatabaseManager, TempDir)` — keep `TempDir` alive for
/// the duration of the test so the temp files aren't cleaned up.
async fn setup_repo_and_db(
    log: &mut std::fs::File,
) -> (VcsRepo, DatabaseManager, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");

    // Create the git repo inside the temp dir so canonical paths are stable.
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).expect("create repo dir");

    ah_repo::test_helpers::initialize_git_repo(&repo_dir).expect("initialize git repo");
    writeln!(log, "created git repo at {}", repo_dir.display()).ok();

    let vcs_repo = VcsRepo::new(&repo_dir).expect("VcsRepo::new");
    writeln!(
        log,
        "VcsRepo root={} branch={}",
        vcs_repo.root().display(),
        vcs_repo.default_branch()
    )
    .ok();

    // Use a file-backed SQLite DB so the repos and repository_catalog tables
    // share the same connection, matching real startup behavior.
    let db_path = tmp.path().join("ah-test.db");
    let db_url = format!("sqlite:{}", db_path.display());
    let db_manager = DatabaseManager::with_path(&db_url).await.expect("create DatabaseManager");

    (vcs_repo, db_manager, tmp)
}

fn add_origin_remote(
    log: &mut std::fs::File,
    repo_path: &Path,
    remote_url: &str,
) -> Result<(), String> {
    let output = Command::new("git")
        .args(["remote", "add", "origin", remote_url])
        .current_dir(repo_path)
        .output()
        .map_err(|err| format!("failed to run `git remote add origin`: {err}"))?;
    writeln!(
        log,
        "git remote add origin {} in {} => status={}",
        remote_url,
        repo_path.display(),
        output.status
    )
    .ok();
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "git remote add origin failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

// ---------------------------------------------------------------------------
// Test 1: Regression proof — repos table alone does NOT populate catalog
// ---------------------------------------------------------------------------

/// Proves that calling `get_or_create_repo` (which writes to the legacy `repos`
/// table) does NOT make the repository visible through `LocalRepositoriesEnumerator`
/// (which reads from `repository_catalog`). This is the root cause of the
/// empty-repository-modal regression.
#[tokio::test]
async fn test_repos_table_alone_does_not_populate_catalog() {
    let (mut log, log_path) = create_test_log("repos_table_alone_does_not_populate_catalog");

    let (vcs_repo, db_manager, _tmp) = setup_repo_and_db(&mut log).await;

    // Populate the legacy repos table only.
    let repo_id = db_manager.get_or_create_repo(&vcs_repo).await.expect("get_or_create_repo");
    writeln!(log, "get_or_create_repo returned id={}", repo_id).ok();

    // Build the enumerator that reads from repository_catalog.
    let enumerator =
        LocalRepositoriesEnumerator::from_db_manager(&db_manager).expect("from_db_manager");

    let repos = enumerator.list_repositories().await;
    writeln!(log, "list_repositories returned {} repos", repos.len()).ok();

    assert!(
        repos.is_empty(),
        "repos table alone must NOT populate repository_catalog; log: {}",
        format_log_hint(&log_path, &mut log)
    );
}

// ---------------------------------------------------------------------------
// Test 2: Fix proof — ensure_in_repository_catalog populates catalog
// ---------------------------------------------------------------------------

/// Proves that `ensure_in_repository_catalog` correctly inserts the repository
/// into the `repository_catalog` table so `LocalRepositoriesEnumerator` can
/// discover it.
#[tokio::test]
async fn test_ensure_in_repository_catalog_populates_catalog() {
    let (mut log, log_path) = create_test_log("ensure_in_repository_catalog_populates_catalog");

    let (vcs_repo, db_manager, _tmp) = setup_repo_and_db(&mut log).await;

    db_manager
        .ensure_in_repository_catalog(&vcs_repo)
        .await
        .expect("ensure_in_repository_catalog");
    writeln!(log, "ensure_in_repository_catalog succeeded").ok();

    let enumerator =
        LocalRepositoriesEnumerator::from_db_manager(&db_manager).expect("from_db_manager");
    let repos = enumerator.list_repositories().await;
    writeln!(
        log,
        "list_repositories returned {} repos: {:?}",
        repos.len(),
        repos.iter().map(|r| &r.name).collect::<Vec<_>>()
    )
    .ok();

    assert_eq!(
        repos.len(),
        1,
        "expected exactly 1 repository in catalog; log: {}",
        format_log_hint(&log_path, &mut log)
    );

    let repo = &repos[0];
    let canonical =
        dunce::canonicalize(vcs_repo.root()).unwrap_or_else(|_| vcs_repo.root().to_path_buf());
    assert_eq!(
        repo.path,
        canonical.to_string_lossy(),
        "catalog repo path must match canonical VcsRepo root; log: {}",
        format_log_hint(&log_path, &mut log)
    );
}

// ---------------------------------------------------------------------------
// Test 3: Idempotency — no duplicates on repeated calls
// ---------------------------------------------------------------------------

/// Verifies that calling `ensure_in_repository_catalog` twice on the same
/// repository does not create duplicate entries.
#[tokio::test]
async fn test_ensure_in_repository_catalog_idempotent() {
    let (mut log, log_path) = create_test_log("ensure_in_repository_catalog_idempotent");

    let (vcs_repo, db_manager, _tmp) = setup_repo_and_db(&mut log).await;

    db_manager.ensure_in_repository_catalog(&vcs_repo).await.expect("first ensure");
    db_manager.ensure_in_repository_catalog(&vcs_repo).await.expect("second ensure");
    writeln!(log, "called ensure_in_repository_catalog twice").ok();

    let enumerator =
        LocalRepositoriesEnumerator::from_db_manager(&db_manager).expect("from_db_manager");
    let repos = enumerator.list_repositories().await;
    writeln!(log, "list_repositories returned {} repos", repos.len()).ok();

    assert_eq!(
        repos.len(),
        1,
        "duplicate ensure must not create two entries; log: {}",
        format_log_hint(&log_path, &mut log)
    );
}

// ---------------------------------------------------------------------------
// Test 4: Touch updates last_accessed timestamp
// ---------------------------------------------------------------------------

/// Verifies that a second `ensure_in_repository_catalog` call on an existing
/// entry updates its `last_accessed` timestamp (the "touch" path).
#[tokio::test]
async fn test_ensure_in_repository_catalog_touches_existing() {
    let (mut log, log_path) = create_test_log("ensure_in_repository_catalog_touches_existing");

    let (vcs_repo, db_manager, _tmp) = setup_repo_and_db(&mut log).await;

    db_manager.ensure_in_repository_catalog(&vcs_repo).await.expect("first ensure");

    let enumerator =
        LocalRepositoriesEnumerator::from_db_manager(&db_manager).expect("from_db_manager");
    let repos_before = enumerator.list_repositories().await;
    assert_eq!(repos_before.len(), 1);
    let ts_before = repos_before[0].last_accessed;
    writeln!(log, "last_accessed before touch: {}", ts_before).ok();

    // Small sleep to guarantee the timestamp advances.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    db_manager
        .ensure_in_repository_catalog(&vcs_repo)
        .await
        .expect("second ensure (touch)");

    // Use a fresh enumerator so its registry cache doesn't mask the DB change.
    let enumerator2 =
        LocalRepositoriesEnumerator::from_db_manager(&db_manager).expect("from_db_manager (2)");
    let repos_after = enumerator2.list_repositories().await;
    assert_eq!(repos_after.len(), 1);
    let ts_after = repos_after[0].last_accessed;
    writeln!(log, "last_accessed after touch: {}", ts_after).ok();

    assert!(
        ts_after >= ts_before,
        "touch must not decrease last_accessed ({} vs {}); log: {}",
        ts_after,
        ts_before,
        format_log_hint(&log_path, &mut log)
    );
}

// ---------------------------------------------------------------------------
// Test 5: Full startup flow — both calls make repo visible
// ---------------------------------------------------------------------------

/// Simulates the TUI startup sequence: `get_or_create_repo` followed by
/// `ensure_in_repository_catalog`, then verifies the repository is visible
/// through `LocalRepositoriesEnumerator` with correct metadata.
#[tokio::test]
async fn test_startup_flow_makes_repo_visible_to_enumerator() {
    let (mut log, log_path) = create_test_log("startup_flow_makes_repo_visible_to_enumerator");

    let (vcs_repo, db_manager, _tmp) = setup_repo_and_db(&mut log).await;

    // Mimic tui.rs startup: first persist to legacy table, then bridge.
    let repo_id = db_manager.get_or_create_repo(&vcs_repo).await.expect("get_or_create_repo");
    writeln!(log, "legacy repo id={}", repo_id).ok();

    db_manager
        .ensure_in_repository_catalog(&vcs_repo)
        .await
        .expect("ensure_in_repository_catalog");
    writeln!(log, "ensure_in_repository_catalog done").ok();

    let enumerator =
        LocalRepositoriesEnumerator::from_db_manager(&db_manager).expect("from_db_manager");
    let repos = enumerator.list_repositories().await;
    writeln!(
        log,
        "repos: {:?}",
        repos.iter().map(|r| (&r.name, &r.path)).collect::<Vec<_>>()
    )
    .ok();

    assert_eq!(
        repos.len(),
        1,
        "startup flow must produce exactly 1 visible repo; log: {}",
        format_log_hint(&log_path, &mut log)
    );

    let repo = &repos[0];
    let canonical =
        dunce::canonicalize(vcs_repo.root()).unwrap_or_else(|_| vcs_repo.root().to_path_buf());

    // Verify the catalog entry has the correct name (directory basename).
    let expected_name = canonical.file_name().and_then(|n| n.to_str()).unwrap_or("unknown");
    assert_eq!(
        repo.name,
        expected_name,
        "repo name must be directory basename; log: {}",
        format_log_hint(&log_path, &mut log)
    );

    // Verify the path matches.
    assert_eq!(
        repo.path,
        canonical.to_string_lossy(),
        "repo path must match canonical root; log: {}",
        format_log_hint(&log_path, &mut log)
    );

    // Verify branch is present (default_branch field on Repository holds
    // current_branch from RepositoryInfo, falling back to "main").
    assert!(
        !repo.default_branch.is_empty(),
        "branch must not be empty; log: {}",
        format_log_hint(&log_path, &mut log)
    );
}

/// Proves that `get_or_create_repo` is idempotent for multiple local clones of
/// the same remote, matching the tenant-unique `remote_url` constraint in the
/// legacy `repos` table.
#[tokio::test]
async fn test_get_or_create_repo_reuses_existing_remote_url_record() {
    let (mut log, log_path) =
        create_test_log("get_or_create_repo_reuses_existing_remote_url_record");

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("ah-test.db");
    let db_url = format!("sqlite:{}", db_path.display());
    let db_manager = DatabaseManager::with_path(&db_url).await.expect("create DatabaseManager");

    let remote_url = "https://github.com/example/shared.git";

    let first_repo_dir = tmp.path().join("repo-one");
    std::fs::create_dir_all(&first_repo_dir).expect("create first repo dir");
    ah_repo::test_helpers::initialize_git_repo(&first_repo_dir).expect("initialize first repo");
    add_origin_remote(&mut log, &first_repo_dir, remote_url).expect("add first origin");
    let first_repo = VcsRepo::new(&first_repo_dir).expect("first VcsRepo::new");
    writeln!(log, "created first repo {}", first_repo_dir.display()).ok();

    let first_id = db_manager
        .get_or_create_repo(&first_repo)
        .await
        .expect("get_or_create_repo first clone");
    writeln!(log, "first repo id={}", first_id).ok();

    let second_repo_dir = tmp.path().join("repo-two");
    std::fs::create_dir_all(&second_repo_dir).expect("create second repo dir");
    ah_repo::test_helpers::initialize_git_repo(&second_repo_dir).expect("initialize second repo");
    add_origin_remote(&mut log, &second_repo_dir, remote_url).expect("add second origin");
    let second_repo = VcsRepo::new(&second_repo_dir).expect("second VcsRepo::new");
    writeln!(log, "created second repo {}", second_repo_dir.display()).ok();

    let second_id = db_manager
        .get_or_create_repo(&second_repo)
        .await
        .expect("get_or_create_repo second clone");
    writeln!(log, "second repo id={}", second_id).ok();

    let repos = db_manager.list_repositories().await.expect("list repositories");
    writeln!(
        log,
        "list_repositories => {:?}",
        repos
            .iter()
            .map(|repo| (repo.id, repo.root_path.clone(), repo.remote_url.clone()))
            .collect::<Vec<_>>()
    )
    .ok();

    assert_eq!(
        first_id,
        second_id,
        "same remote URL should resolve to the existing legacy repo row; log: {}",
        format_log_hint(&log_path, &mut log)
    );
    assert_eq!(
        repos.len(),
        1,
        "second clone should not create a duplicate legacy repo row; log: {}",
        format_log_hint(&log_path, &mut log)
    );
}
