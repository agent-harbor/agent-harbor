// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `ah starting-points create`.
//!
//! These tests exercise the create command against real temp git repos using
//! the Git-backed `FsSnapshotProvider`. Each test creates a temporary
//! repository, configures a `HostFsStartingPointProvider` with a temp-dir
//! `GitProvider`, and verifies the CLI logic through `CreateArgs::run_with_provider`.
//!
//! ## Test matrix
//!
//! 1. `test_cli_starting_points_create_head` — default HEAD resolution
//! 2. `test_cli_starting_points_create_specific_commit` — explicit commit hash
//! 3. `test_cli_starting_points_create_clone_only` — --clone-only skips build
//! 4. `test_cli_starting_points_create_rebuild` — --rebuild creates clean clone + build
//! 5. `test_cli_starting_points_create_with_build` — build command produces artifacts
//! 6. `test_cli_starting_points_create_advance_incremental` — two commits, both work
//! 7. `test_cli_starting_points_create_advance_clean_rebuild` — two commits with --rebuild
//! 8. `test_cli_starting_points_create_build_failure` — build command fails cleanly

#![allow(clippy::disallowed_methods)] // tests print diagnostics

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;

use ah_cli::starting_points::CreateArgs;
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

/// The `repo_url` key `ah starting-points create` is expected to record for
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
// Test 1: Create starting point from HEAD
// ---------------------------------------------------------------------------

/// Creates clean clone and build from HEAD. Verify both starting points are
/// created (CleanClone + CleanBuild).
#[tokio::test]
async fn test_cli_starting_points_create_head() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());

    let args = CreateArgs {
        repo: repo_dir.path().to_str().unwrap().to_string(),
        commit: None, // should resolve to HEAD
        build_command: None,
        clone_only: false,
        rebuild: false,
        label: None,
        json: false,
    };

    args.run_with_provider(&provider).await.unwrap();

    // The provider should have both a CleanClone and a CleanBuild.
    let repo_str = canonical_repo_key(repo_dir.path());
    let all = provider.list(&repo_str).await.unwrap();
    assert_eq!(all.len(), 2, "should have CleanClone + CleanBuild");

    let kinds: Vec<StartingPointKind> = all.iter().map(|sp| sp.kind).collect();
    assert!(
        kinds.contains(&StartingPointKind::CleanClone),
        "should contain CleanClone"
    );
    assert!(
        kinds.contains(&StartingPointKind::CleanBuild),
        "should contain CleanBuild"
    );

    // Both should reference the HEAD commit.
    for sp in &all {
        assert_eq!(sp.base_commit, commit, "commit should match HEAD");
    }
}

// ---------------------------------------------------------------------------
// Test 2: Create with specific commit
// ---------------------------------------------------------------------------

/// Pass a specific commit hash, verify the created starting point has that commit.
#[tokio::test]
async fn test_cli_starting_points_create_specific_commit() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());

    let args = CreateArgs {
        repo: repo_dir.path().to_str().unwrap().to_string(),
        commit: Some(commit.clone()),
        build_command: None,
        clone_only: true, // just clone to keep it simple
        rebuild: false,
        label: None,
        json: true, // test JSON output path
    };

    args.run_with_provider(&provider).await.unwrap();

    let repo_str = canonical_repo_key(repo_dir.path());
    let all = provider.list(&repo_str).await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(
        all[0].base_commit, commit,
        "commit should match the specified hash"
    );
    assert_eq!(all[0].kind, StartingPointKind::CleanClone);
}

// ---------------------------------------------------------------------------
// Test 3: Clone-only mode
// ---------------------------------------------------------------------------

/// Use --clone-only, verify only CleanClone is created, no CleanBuild.
#[tokio::test]
async fn test_cli_starting_points_create_clone_only() {
    let (repo_dir, _commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());

    let args = CreateArgs {
        repo: repo_dir.path().to_str().unwrap().to_string(),
        commit: None,
        build_command: Some("echo should-not-run".to_string()),
        clone_only: true,
        rebuild: false,
        label: None,
        json: false,
    };

    args.run_with_provider(&provider).await.unwrap();

    let repo_str = canonical_repo_key(repo_dir.path());
    let all = provider.list(&repo_str).await.unwrap();
    assert_eq!(
        all.len(),
        1,
        "clone-only should produce exactly one starting point"
    );
    assert_eq!(all[0].kind, StartingPointKind::CleanClone);

    // Verify no CleanBuild was created.
    let build = provider
        .find(
            &repo_str,
            &all[0].base_commit,
            Some(StartingPointKind::CleanBuild),
        )
        .await
        .unwrap();
    assert!(
        build.is_none(),
        "no CleanBuild should exist with --clone-only"
    );
}

// ---------------------------------------------------------------------------
// Test 4: Rebuild flag
// ---------------------------------------------------------------------------

/// Use --rebuild flag, verify it creates clean clone + build (same behavior
/// currently since no caching exists).
#[tokio::test]
async fn test_cli_starting_points_create_rebuild() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());

    let args = CreateArgs {
        repo: repo_dir.path().to_str().unwrap().to_string(),
        commit: None,
        build_command: None,
        clone_only: false,
        rebuild: true,
        label: Some("rebuild-test".to_string()),
        json: false,
    };

    args.run_with_provider(&provider).await.unwrap();

    let repo_str = canonical_repo_key(repo_dir.path());
    let all = provider.list(&repo_str).await.unwrap();
    assert_eq!(
        all.len(),
        2,
        "--rebuild should produce CleanClone + CleanBuild"
    );

    let kinds: Vec<StartingPointKind> = all.iter().map(|sp| sp.kind).collect();
    assert!(kinds.contains(&StartingPointKind::CleanClone));
    assert!(kinds.contains(&StartingPointKind::CleanBuild));

    for sp in &all {
        assert_eq!(sp.base_commit, commit);
    }
}

// ---------------------------------------------------------------------------
// Test 5: Build command produces artifacts
// ---------------------------------------------------------------------------

/// Pass --build-command "echo built > flag.txt", verify the build command runs
/// by checking the build artifact exists in the prepared workspace.
#[tokio::test]
async fn test_cli_starting_points_create_with_build() {
    let (repo_dir, _commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());

    // Build outputs are normally ignored. A clean-build starting point is the
    // post-build filesystem state, so it must retain the artifact even though
    // this Git provider's ordinary snapshot policy is tracked-files only.
    std::fs::write(repo_dir.path().join(".gitignore"), "flag.txt\n").unwrap();
    run_git(repo_dir.path(), &["add", ".gitignore"]);
    run_git(repo_dir.path(), &["commit", "-m", "ignore build artifact"]);

    let args = CreateArgs {
        repo: repo_dir.path().to_str().unwrap().to_string(),
        commit: None,
        build_command: Some("echo built > flag.txt".to_string()),
        clone_only: false,
        rebuild: false,
        label: None,
        json: false,
    };

    args.run_with_provider(&provider).await.unwrap();

    let repo_str = canonical_repo_key(repo_dir.path());

    // Find both starting points. The pristine baseline must not gain the
    // ignored artifact merely because clean builds require a complete
    // post-build snapshot.
    let all = provider.list(&repo_str).await.unwrap();
    let clone_sp = all
        .iter()
        .find(|sp| sp.kind == StartingPointKind::CleanClone)
        .expect("should have a CleanClone starting point");
    let build_sp = all
        .iter()
        .find(|sp| sp.kind == StartingPointKind::CleanBuild)
        .expect("should have a CleanBuild starting point");

    let clone_workspace = provider
        .prepare_workspace(
            clone_sp,
            ah_domain_types::fs_snapshots::WorkingCopyMode::Worktree,
        )
        .await
        .unwrap();
    assert!(
        !clone_workspace.exec_path.join("flag.txt").exists(),
        "clean clone must remain free of the ignored build artifact"
    );
    provider.cleanup_workspace(&clone_workspace).await.unwrap();

    // Prepare a workspace from the build starting point and verify the
    // build artifact exists.
    let workspace = provider
        .prepare_workspace(
            build_sp,
            ah_domain_types::fs_snapshots::WorkingCopyMode::Worktree,
        )
        .await
        .unwrap();

    assert!(
        workspace.exec_path.join("flag.txt").exists(),
        "build artifact flag.txt should exist in prepared workspace"
    );
    let content = std::fs::read_to_string(workspace.exec_path.join("flag.txt")).unwrap();
    assert!(
        content.trim() == "built",
        "flag.txt should contain 'built', got: {content:?}"
    );
    provider.cleanup_workspace(&workspace).await.unwrap();
}

// ---------------------------------------------------------------------------
// Test 6: Advance incremental — two commits
// ---------------------------------------------------------------------------

/// Create starting point for commit A, then for commit B (child of A).
/// Verify both work. The second creation should succeed, and provider
/// should list all starting points from both.
#[tokio::test]
async fn test_cli_starting_points_create_advance_incremental() {
    let (repo_dir, commit_a) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());
    let repo_str = canonical_repo_key(repo_dir.path());

    // Create starting point for commit A (clone only to keep it fast).
    let args_a = CreateArgs {
        repo: repo_dir.path().to_str().unwrap().to_string(),
        commit: Some(commit_a.clone()),
        build_command: None,
        clone_only: true,
        rebuild: false,
        label: None,
        json: false,
    };
    args_a.run_with_provider(&provider).await.unwrap();

    // Add a second commit (commit B).
    std::fs::write(repo_dir.path().join("new_file.txt"), "new content\n").unwrap();
    run_git(repo_dir.path(), &["add", "."]);
    run_git(repo_dir.path(), &["commit", "-m", "second commit"]);
    let commit_b = get_head_commit(repo_dir.path());
    assert_ne!(commit_a, commit_b, "commits should differ");

    // Create starting point for commit B.
    let args_b = CreateArgs {
        repo: repo_dir.path().to_str().unwrap().to_string(),
        commit: Some(commit_b.clone()),
        build_command: None,
        clone_only: true,
        rebuild: false,
        label: None,
        json: false,
    };
    args_b.run_with_provider(&provider).await.unwrap();

    // Provider should list starting points for both commits.
    let all = provider.list(&repo_str).await.unwrap();
    assert_eq!(
        all.len(),
        2,
        "should have 2 starting points (one per commit)"
    );

    let commits: Vec<&str> = all.iter().map(|sp| sp.base_commit.as_str()).collect();
    assert!(
        commits.contains(&commit_a.as_str()),
        "commit A should be present"
    );
    assert!(
        commits.contains(&commit_b.as_str()),
        "commit B should be present"
    );
}

// ---------------------------------------------------------------------------
// Test 7: Advance clean rebuild — two commits with --rebuild
// ---------------------------------------------------------------------------

/// Similar to the incremental test but with --rebuild flag. Verify it works
/// via clean clone path for both commits.
#[tokio::test]
async fn test_cli_starting_points_create_advance_clean_rebuild() {
    let (repo_dir, commit_a) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());
    let repo_str = canonical_repo_key(repo_dir.path());

    // Create starting point for commit A with --rebuild.
    let args_a = CreateArgs {
        repo: repo_dir.path().to_str().unwrap().to_string(),
        commit: Some(commit_a.clone()),
        build_command: None,
        clone_only: false,
        rebuild: true,
        label: None,
        json: false,
    };
    args_a.run_with_provider(&provider).await.unwrap();

    // Add a second commit.
    std::fs::write(repo_dir.path().join("extra.txt"), "extra\n").unwrap();
    run_git(repo_dir.path(), &["add", "."]);
    run_git(repo_dir.path(), &["commit", "-m", "second commit"]);
    let commit_b = get_head_commit(repo_dir.path());

    // Create starting point for commit B with --rebuild.
    let args_b = CreateArgs {
        repo: repo_dir.path().to_str().unwrap().to_string(),
        commit: Some(commit_b.clone()),
        build_command: None,
        clone_only: false,
        rebuild: true,
        label: None,
        json: false,
    };
    args_b.run_with_provider(&provider).await.unwrap();

    // Should have 4 starting points total: 2 per commit (CleanClone + CleanBuild).
    let all = provider.list(&repo_str).await.unwrap();
    assert_eq!(all.len(), 4, "should have 4 starting points (2 per commit)");

    // Verify both commits are represented.
    let commit_a_sps: Vec<_> = all.iter().filter(|sp| sp.base_commit == commit_a).collect();
    let commit_b_sps: Vec<_> = all.iter().filter(|sp| sp.base_commit == commit_b).collect();
    assert_eq!(
        commit_a_sps.len(),
        2,
        "commit A should have 2 starting points"
    );
    assert_eq!(
        commit_b_sps.len(),
        2,
        "commit B should have 2 starting points"
    );
}

// ---------------------------------------------------------------------------
// Test 8: Build failure — clean error, no partial state
// ---------------------------------------------------------------------------

/// Use build command "exit 1", verify it returns an error and no CleanBuild
/// starting point remains.
#[tokio::test]
async fn test_cli_starting_points_create_build_failure() {
    let (repo_dir, _commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());

    let args = CreateArgs {
        repo: repo_dir.path().to_str().unwrap().to_string(),
        commit: None,
        build_command: Some("exit 1".to_string()),
        clone_only: false,
        rebuild: false,
        label: None,
        json: false,
    };

    let result = args.run_with_provider(&provider).await;
    assert!(
        result.is_err(),
        "create should fail when build command exits with non-zero"
    );

    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("build") || err_msg.contains("Failed"),
        "error should mention build failure: {err_msg}"
    );

    // The clean clone may have been created before the build failure, but
    // no CleanBuild starting point should exist.
    let repo_str = canonical_repo_key(repo_dir.path());
    let all = provider.list(&repo_str).await.unwrap();

    // The CleanClone was created before the build step, so it should still exist.
    // But no CleanBuild should be present since the build failed.
    for sp in &all {
        assert_ne!(
            sp.kind,
            StartingPointKind::CleanBuild,
            "no CleanBuild should exist after a build failure"
        );
    }
}
