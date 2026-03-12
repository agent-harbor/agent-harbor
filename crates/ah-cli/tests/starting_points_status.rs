// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `ah starting-points status`.
//!
//! These tests exercise the status command against real temp git repos using
//! the Git-backed `FsSnapshotProvider`, and also test the warning generation
//! logic with manually constructed `StorageStats`.
//!
//! ## Test matrix
//!
//! 1. `test_cli_starting_points_status` — Creates starting points, verifies
//!    that `storage_stats()` returns correct statistics and that both text
//!    and JSON output formats are valid.
//! 2. `test_cli_starting_points_status_warnings` — Tests warning generation
//!    for stale entries, oversized cache, and healthy cache.

#![allow(clippy::disallowed_methods)] // tests print diagnostics

use std::path::Path;
use std::process::Command;

use ah_cli::starting_points::{
    StatusArgs, format_bytes, format_status_json, format_status_text, generate_warnings,
};
use ah_domain_types::starting_point::{RepoStorageStats, StorageStats};
use ah_fs_snapshots::GitProvider;
use ah_starting_point::{HostFsStartingPointProvider, StartingPointProvider};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Create a temp git repo with an initial commit containing tracked files.
/// Returns the (`TempDir`, commit_hash) pair.
///
/// The repo contains:
/// - `README.md`
/// - `src/main.rs`
fn create_test_repo() -> (TempDir, String) {
    let dir = TempDir::new().expect("create temp dir");
    let repo = dir.path();

    // Initialise the repository.
    run_git(repo, &["init"]);
    run_git(repo, &["config", "user.email", "test@test.com"]);
    run_git(repo, &["config", "user.name", "Test"]);
    // Disable GPG signing to avoid failures in CI and developer environments
    // where a signing key may be configured globally but requires TTY interaction.
    run_git(repo, &["config", "commit.gpgSign", "false"]);

    // Create tracked files.
    std::fs::write(repo.join("README.md"), "# Test\n").unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();

    // Commit.
    run_git(repo, &["add", "."]);
    run_git(repo, &["commit", "-m", "initial commit"]);

    // Get the commit hash.
    let commit = get_head_commit(repo);

    (dir, commit)
}

/// Run a git command in the given directory, panicking on failure.
fn run_git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .expect("git command failed to execute");
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Get the HEAD commit hash of a git repository.
fn get_head_commit(repo: &Path) -> String {
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output()
        .expect("git rev-parse");
    assert!(output.status.success(), "git rev-parse HEAD failed");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// Create a `GitProvider` configured to use temp directories for shadows
/// and worktrees, avoiding interference with the user's real cache.
fn create_git_provider(temp_base: &Path) -> GitProvider {
    GitProvider::with_config(
        temp_base.join("shadows"),
        temp_base.join("worktrees"),
        false, // don't include untracked files in snapshots
    )
}

/// Build a `HostFsStartingPointProvider` backed by a `GitProvider` using
/// the given temp directory for storage.
fn create_provider(temp_base: &Path) -> HostFsStartingPointProvider {
    let git = create_git_provider(temp_base);
    HostFsStartingPointProvider::new(Box::new(git))
}

// ---------------------------------------------------------------------------
// Test 1: Status displays cache statistics
// ---------------------------------------------------------------------------

/// Create starting points via the provider layer, then verify that
/// `storage_stats()` returns the expected aggregate metrics and that both
/// text and JSON output formats contain the expected information.
#[tokio::test]
async fn test_cli_starting_points_status() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());
    let repo_str = std::fs::canonicalize(repo_dir.path()).unwrap().to_str().unwrap().to_string();

    // Create two starting points (clone + build) to populate the cache.
    provider
        .create_clean_clone(&repo_str, &commit)
        .await
        .expect("create clean clone should succeed");

    let build_config = ah_domain_types::starting_point::BuildConfig::default();
    provider
        .create_clean_build(&repo_str, &commit, &build_config)
        .await
        .expect("create clean build should succeed");

    // Retrieve stats directly from the provider.
    let stats = provider.storage_stats().await.expect("storage_stats should succeed");

    // Verify aggregate statistics.
    assert!(
        stats.starting_point_count >= 2,
        "should have at least 2 starting points, got {}",
        stats.starting_point_count
    );
    // Note: disk_usage_bytes is currently set to 0 at creation time in the
    // HostFsStartingPointProvider (will be populated by Layer 1 queries in
    // a future milestone). We verify the count is correct rather than the
    // size being non-zero.
    assert!(
        !stats.per_repo.is_empty(),
        "per_repo breakdown should be non-empty"
    );

    // Verify per-repo breakdown references our repository.
    let repo_entry = stats.per_repo.iter().find(|r| r.repo_url == repo_str);
    assert!(
        repo_entry.is_some(),
        "per_repo should contain our test repo URL"
    );
    let repo_entry = repo_entry.unwrap();
    assert!(
        repo_entry.count >= 2,
        "repo should have at least 2 entries, got {}",
        repo_entry.count
    );

    // Verify the status command runs without errors (text mode).
    StatusArgs { json: false }
        .run_with_provider(&provider)
        .await
        .expect("status command (text) should succeed");

    // Verify the status command runs without errors (JSON mode).
    StatusArgs { json: true }
        .run_with_provider(&provider)
        .await
        .expect("status command (JSON) should succeed");

    // Verify text output contains expected information.
    let warnings = generate_warnings(&stats);
    let text = format_status_text(&stats, &warnings);
    assert!(
        text.contains("Starting Points Cache Status"),
        "text should contain the header"
    );
    assert!(
        text.contains("Total entries:"),
        "text should contain total entries label"
    );
    assert!(
        text.contains("Total size:"),
        "text should contain total size label"
    );
    assert!(
        text.contains(&repo_str),
        "text should contain the repository URL"
    );

    // Verify JSON output is valid and contains expected fields.
    let json_str = format_status_json(&stats, &warnings).expect("JSON formatting should succeed");
    let parsed: serde_json::Value =
        serde_json::from_str(&json_str).expect("JSON should be parseable");

    assert!(
        parsed["total_size_bytes"].is_number(),
        "JSON should contain total_size_bytes"
    );
    assert!(
        parsed["total_size_human"].is_string(),
        "JSON should contain total_size_human"
    );
    assert!(
        parsed["starting_point_count"].is_number(),
        "JSON should contain starting_point_count"
    );
    assert!(
        parsed["per_repo"].is_array(),
        "JSON should contain per_repo array"
    );
    assert!(
        parsed["warnings"].is_array(),
        "JSON should contain warnings array"
    );

    // Verify the per_repo JSON entries have expected fields.
    let per_repo = parsed["per_repo"].as_array().unwrap();
    assert!(!per_repo.is_empty(), "per_repo should be non-empty in JSON");
    let first_repo = &per_repo[0];
    assert!(
        first_repo["repo_url"].is_string(),
        "per_repo entry should have repo_url"
    );
    assert!(
        first_repo["size_bytes"].is_number(),
        "per_repo entry should have size_bytes"
    );
    assert!(
        first_repo["size_human"].is_string(),
        "per_repo entry should have size_human"
    );
    assert!(
        first_repo["count"].is_number(),
        "per_repo entry should have count"
    );
}

// ---------------------------------------------------------------------------
// Test 2: Status warnings for stale or oversized cache
// ---------------------------------------------------------------------------

/// Tests the warning generation logic with manually constructed `StorageStats`
/// values. Verifies:
/// - Stale entries (oldest > 30 days) produce a warning.
/// - Large cache (> 10 GiB) produces a warning.
/// - Healthy cache produces no warnings.
/// - Warnings appear in both text and JSON output formats.
#[test]
fn test_cli_starting_points_status_warnings() {
    // Case 1: Stale entries — oldest age exceeds 30 days.
    let stale_stats = StorageStats {
        total_size_bytes: 1024,
        starting_point_count: 1,
        oldest_age: Some(chrono::TimeDelta::try_days(60).unwrap()),
        per_repo: vec![RepoStorageStats {
            repo_url: "https://example.com/repo.git".to_string(),
            size_bytes: 1024,
            count: 1,
        }],
    };
    let warnings = generate_warnings(&stale_stats);
    assert!(
        !warnings.is_empty(),
        "should warn about stale entries when oldest is 60 days"
    );
    assert!(
        warnings.iter().any(|w| w.contains("days old")),
        "stale warning should mention 'days old': {warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.contains("60")),
        "stale warning should mention the number of days (60): {warnings:?}"
    );

    // Case 2: Large cache — total size exceeds 10 GiB threshold.
    let large_stats = StorageStats {
        total_size_bytes: 20 * 1024 * 1024 * 1024, // 20 GiB
        starting_point_count: 100,
        oldest_age: Some(chrono::TimeDelta::try_days(1).unwrap()),
        per_repo: vec![],
    };
    let warnings = generate_warnings(&large_stats);
    assert!(
        !warnings.is_empty(),
        "should warn about large cache when size is 20 GiB"
    );
    assert!(
        warnings.iter().any(|w| w.contains("exceeds")),
        "large cache warning should mention 'exceeds': {warnings:?}"
    );

    // Case 3: Both stale and large — should generate two warnings.
    let both_stats = StorageStats {
        total_size_bytes: 20 * 1024 * 1024 * 1024, // 20 GiB
        starting_point_count: 100,
        oldest_age: Some(chrono::TimeDelta::try_days(60).unwrap()),
        per_repo: vec![],
    };
    let warnings = generate_warnings(&both_stats);
    assert_eq!(
        warnings.len(),
        2,
        "both stale and large should produce 2 warnings: {warnings:?}"
    );

    // Case 4: Healthy cache — no warnings expected.
    let ok_stats = StorageStats {
        total_size_bytes: 1024,
        starting_point_count: 1,
        oldest_age: Some(chrono::TimeDelta::try_days(1).unwrap()),
        per_repo: vec![],
    };
    let warnings = generate_warnings(&ok_stats);
    assert!(
        warnings.is_empty(),
        "healthy cache should have no warnings: {warnings:?}"
    );

    // Case 5: Empty cache — no warnings expected.
    let empty_stats = StorageStats {
        total_size_bytes: 0,
        starting_point_count: 0,
        oldest_age: None,
        per_repo: vec![],
    };
    let warnings = generate_warnings(&empty_stats);
    assert!(
        warnings.is_empty(),
        "empty cache should have no warnings: {warnings:?}"
    );

    // Verify text output includes stale warning text.
    let stale_warnings = generate_warnings(&stale_stats);
    let text = format_status_text(&stale_stats, &stale_warnings);
    assert!(
        text.contains("days old"),
        "text output should include stale warning: {text}"
    );
    assert!(
        text.contains("Warnings:"),
        "text output should include Warnings section: {text}"
    );

    // Verify JSON output includes warnings array with entries.
    let large_warnings = generate_warnings(&large_stats);
    let json_str =
        format_status_json(&large_stats, &large_warnings).expect("JSON formatting should succeed");
    let parsed: serde_json::Value =
        serde_json::from_str(&json_str).expect("JSON should be parseable");
    let json_warnings = parsed["warnings"].as_array().expect("warnings should be an array");
    assert!(
        !json_warnings.is_empty(),
        "JSON warnings array should be non-empty for large cache"
    );
    assert!(
        json_warnings.iter().any(|w| w.as_str().unwrap_or("").contains("exceeds")),
        "JSON warnings should contain a message about exceeding threshold"
    );

    // Verify format_bytes helper produces expected output for common values.
    assert_eq!(format_bytes(0), "0 B");
    assert_eq!(format_bytes(1023), "1023 B");
    assert_eq!(format_bytes(1024), "1.0 KiB");
    assert_eq!(format_bytes(1024 * 1024), "1.0 MiB");
    assert_eq!(format_bytes(10 * 1024 * 1024 * 1024), "10.0 GiB");
}
