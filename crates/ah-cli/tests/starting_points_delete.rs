// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `ah starting-points delete`.
//!
//! These tests exercise the delete command against real temp git repos using
//! the Git-backed `FsSnapshotProvider`. Each test creates a temporary
//! repository, configures a `HostFsStartingPointProvider` with a temp-dir
//! `GitProvider`, creates a starting point, and then verifies the deletion
//! logic through `DeleteArgs::run_with_provider`.
//!
//! ## Test matrix
//!
//! 1. `test_cli_starting_points_delete` — deletes an existing starting point
//!    and reports the reclaimed disk space.
//! 2. `test_cli_starting_points_delete_in_use` — refuses to delete a starting
//!    point that does not exist (simulating an in-use or already-removed
//!    scenario), returning an informative error.

#![allow(clippy::disallowed_methods)] // tests print diagnostics

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;

use ah_cli::starting_points::DeleteArgs;
use ah_domain_types::starting_point::StartingPointKind;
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
        .reliable_output()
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
        .reliable_output()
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

/// The `repo_url` key the starting-point commands are expected to record for
/// `path`.
///
/// `dunce::canonicalize` is used as an INDEPENDENT ORACLE rather than calling
/// the product's own `canonical_repo_key`: it performs the same resolution as
/// `std::fs::canonicalize` and then strips the Windows `\\?\` verbatim prefix,
/// so the assertion still pins an exact string and is not tautological. On
/// non-Windows targets it is a re-export of `std::fs::canonicalize`, so this
/// is byte-identical to what the tests asserted before.
fn canonical_repo_key(path: &Path) -> String {
    let canonical = dunce::canonicalize(path).expect("canonicalize repo path");
    assert!(
        !canonical.to_string_lossy().starts_with(r"\\?\"),
        "the repo_url key must never carry a Windows verbatim prefix, got {}",
        canonical.display()
    );
    canonical.to_str().expect("repo path is valid UTF-8").to_string()
}

// ---------------------------------------------------------------------------
// Test 1: Delete an existing starting point
// ---------------------------------------------------------------------------

/// Create a clean clone starting point, then delete it with `--force`.
/// Verify the provider no longer lists it and that the command succeeds,
/// reporting the reclaimed disk space.
#[tokio::test]
async fn test_cli_starting_points_delete() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());
    let repo_str = canonical_repo_key(repo_dir.path());

    // Create a clean clone starting point.
    let sp = provider
        .create_clean_clone(&repo_str, &commit)
        .await
        .expect("create clean clone should succeed");

    // Verify the starting point exists before deletion.
    let before = provider.list(&repo_str).await.unwrap();
    assert_eq!(
        before.len(),
        1,
        "should have exactly one starting point before deletion"
    );

    // Record the ID for the delete command.
    let sp_id_str = sp.id.as_str().to_string();

    // Delete the starting point using the CLI command.
    let delete_args = DeleteArgs {
        id: sp_id_str.clone(),
        force: true,
        json: false,
    };

    delete_args.run_with_provider(&provider).await.expect("delete should succeed");

    // Verify the starting point no longer exists.
    let after = provider.list(&repo_str).await.unwrap();
    assert!(
        after.is_empty(),
        "starting point should be removed after deletion, but found {} entries",
        after.len()
    );

    // Verify that trying to get the deleted starting point fails.
    let sp_id = ah_domain_types::starting_point::StartingPointId::new(&sp_id_str);
    let get_result = provider.get(&sp_id).await;
    assert!(
        get_result.is_err(),
        "get should fail for a deleted starting point"
    );
}

/// Create a clean clone starting point, delete it with `--json` output,
/// and verify the JSON output contains the expected fields including
/// reclaimed disk space.
#[tokio::test]
async fn test_cli_starting_points_delete_json_output() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());
    let repo_str = canonical_repo_key(repo_dir.path());

    // Create a clean clone starting point.
    let sp = provider
        .create_clean_clone(&repo_str, &commit)
        .await
        .expect("create clean clone should succeed");

    let sp_id_str = sp.id.as_str().to_string();

    // Verify the formatting function produces expected JSON structure.
    let json_output = ah_cli::starting_points::format_delete_json(&sp);
    assert_eq!(
        json_output["id"].as_str().unwrap(),
        sp_id_str,
        "JSON should contain the starting point ID"
    );
    assert!(
        json_output["deleted"].as_bool().unwrap(),
        "JSON should indicate deleted=true"
    );
    assert!(
        json_output["disk_space_reclaimed_bytes"].is_number(),
        "JSON should contain disk_space_reclaimed_bytes"
    );
    assert!(
        json_output["disk_space_reclaimed_human"].is_string(),
        "JSON should contain disk_space_reclaimed_human"
    );

    // Delete using JSON output mode.
    let delete_args = DeleteArgs {
        id: sp_id_str,
        force: true,
        json: true,
    };

    delete_args
        .run_with_provider(&provider)
        .await
        .expect("delete with JSON output should succeed");

    // Verify deletion.
    let after = provider.list(&repo_str).await.unwrap();
    assert!(
        after.is_empty(),
        "starting point should be removed after deletion"
    );
}

// ---------------------------------------------------------------------------
// Test 2: Attempt to delete a non-existent starting point (simulates in-use)
// ---------------------------------------------------------------------------

/// Attempt to delete a starting point that does not exist. This exercises
/// the error-handling path that would also be triggered if the starting point
/// were in use by an active session (the provider returns an error in both
/// cases). Verify the command returns a descriptive error.
#[tokio::test]
async fn test_cli_starting_points_delete_in_use() {
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());

    // Attempt to delete a non-existent starting point ID.
    let delete_args = DeleteArgs {
        id: "nonexistent-starting-point-id".to_string(),
        force: true,
        json: false,
    };

    let result = delete_args.run_with_provider(&provider).await;
    assert!(
        result.is_err(),
        "delete should fail for a non-existent starting point"
    );

    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("not found") || err_msg.contains("nonexistent"),
        "error should mention 'not found' or the ID: {err_msg}"
    );
}

// ---------------------------------------------------------------------------
// Test 3: Delete one of multiple starting points
// ---------------------------------------------------------------------------

/// Create two starting points (CleanClone + CleanBuild), delete just the
/// CleanClone, and verify the CleanBuild still exists.
#[tokio::test]
async fn test_cli_starting_points_delete_selective() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());
    let repo_str = canonical_repo_key(repo_dir.path());

    // Create two starting points: clone and build.
    let clone_sp = provider
        .create_clean_clone(&repo_str, &commit)
        .await
        .expect("create clean clone should succeed");

    let build_config = ah_domain_types::starting_point::BuildConfig::default();
    let _build_sp = provider
        .create_clean_build(&repo_str, &commit, &build_config)
        .await
        .expect("create clean build should succeed");

    // Verify we have 2 starting points.
    let before = provider.list(&repo_str).await.unwrap();
    assert_eq!(
        before.len(),
        2,
        "should have 2 starting points before deletion"
    );

    // Delete only the CleanClone.
    let delete_args = DeleteArgs {
        id: clone_sp.id.as_str().to_string(),
        force: true,
        json: false,
    };

    delete_args.run_with_provider(&provider).await.expect("delete should succeed");

    // Verify only the CleanBuild remains.
    let after = provider.list(&repo_str).await.unwrap();
    assert_eq!(
        after.len(),
        1,
        "should have exactly 1 starting point after deleting one"
    );
    assert_eq!(
        after[0].kind,
        StartingPointKind::CleanBuild,
        "remaining starting point should be the CleanBuild"
    );
}
