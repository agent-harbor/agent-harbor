// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `HostFsStartingPointProvider` with Git backend.
//!
//! These tests use real temp git repos and the Git `FsSnapshotProvider`,
//! exercising the full Layer 2 -> Layer 1 path. Unlike the stub-based
//! tests in `host_fs_provider.rs`, these perform real VCS operations
//! (checkout, clean, snapshot, branch) through the `GitProvider`.

use std::path::Path;
use std::process::Command;

use ah_domain_types::fs_snapshots::WorkingCopyMode;
use ah_domain_types::starting_point::{BuildConfig, StartingPointKind};
use ah_fs_snapshots::GitProvider;
use ah_starting_point::{HostFsStartingPointProvider, StartingPointProvider};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Create a temp git repo with initial tracked files and return the
/// (`TempDir`, commit_hash) pair.
///
/// The repo contains:
/// - `README.md`
/// - `src.txt`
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
    std::fs::write(repo.join("README.md"), "# Test Repo\n").unwrap();
    std::fs::write(repo.join("src.txt"), "source code\n").unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();

    // Commit.
    run_git(repo, &["add", "."]);
    run_git(repo, &["commit", "-m", "initial commit"]);

    // Get the commit hash.
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output()
        .expect("git rev-parse");
    let commit = String::from_utf8(output.stdout).unwrap().trim().to_string();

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

/// Create a `GitProvider` configured to use temp directories for shadows
/// and worktrees, avoiding interference with the user's real cache.
fn create_git_provider(temp_base: &Path) -> GitProvider {
    GitProvider::with_config(
        temp_base.join("shadows"),
        temp_base.join("worktrees"),
        false, // don't include untracked files in snapshots
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Verify that `list()` starts empty and reflects newly created starting
/// points.
#[tokio::test]
async fn test_host_fs_provider_list_git() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());
    let provider = HostFsStartingPointProvider::new(Box::new(git));

    // Empty at first.
    let list = provider.list(repo_dir.path().to_str().unwrap()).await.unwrap();
    assert!(list.is_empty());

    // Create a starting point, then list again.
    provider
        .create_clean_clone(repo_dir.path().to_str().unwrap(), &commit)
        .await
        .unwrap();

    let list = provider.list(repo_dir.path().to_str().unwrap()).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].kind, StartingPointKind::CleanClone);
}

/// Create a clean clone starting point from a real git repo and verify
/// all metadata fields.
#[tokio::test]
async fn test_host_fs_provider_create_clean_clone_git() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());
    let provider = HostFsStartingPointProvider::new(Box::new(git));

    let sp = provider
        .create_clean_clone(repo_dir.path().to_str().unwrap(), &commit)
        .await
        .unwrap();

    assert_eq!(sp.kind, StartingPointKind::CleanClone);
    assert_eq!(sp.base_commit, commit);
    assert!(
        sp.creation_duration.as_millis() > 0,
        "should have non-zero creation duration"
    );

    // Should be findable.
    let found = provider.find(repo_dir.path().to_str().unwrap(), &commit, None).await.unwrap();
    assert!(found.is_some());
}

/// Create a clean build starting point (with a trivial build command)
/// from a real git repo.
#[tokio::test]
async fn test_host_fs_provider_create_clean_build_git() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());
    let provider = HostFsStartingPointProvider::new(Box::new(git));

    let build_config = BuildConfig {
        build_command: "echo built > build_flag.txt".to_string(),
        env: Default::default(),
        timeout: None,
    };

    let sp = provider
        .create_clean_build(repo_dir.path().to_str().unwrap(), &commit, &build_config)
        .await
        .unwrap();

    assert_eq!(sp.kind, StartingPointKind::CleanBuild);
    assert_eq!(sp.base_commit, commit);
}

/// Advancing a clean build to a descendant commit should start from the
/// previous clean build snapshot so build caches/artifacts remain warm.
#[tokio::test]
async fn test_host_fs_provider_incremental_clean_build_reuses_previous_build_git() {
    let (repo_dir, commit_a) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());
    let provider = HostFsStartingPointProvider::new(Box::new(git));

    let build_config = BuildConfig {
        build_command: r#"if [ -f cache-marker.txt ]; then echo warm > cache-reused.txt; else echo cold > cache-marker.txt; fi"#.to_string(),
        env: Default::default(),
        timeout: None,
    };

    let sp_a = provider
        .create_clean_build(repo_dir.path().to_str().unwrap(), &commit_a, &build_config)
        .await
        .expect("commit A clean build should succeed");
    assert_eq!(sp_a.kind, StartingPointKind::CleanBuild);

    std::fs::write(repo_dir.path().join("src.txt"), "source code v2\n").unwrap();
    run_git(repo_dir.path(), &["add", "."]);
    run_git(repo_dir.path(), &["commit", "-m", "second commit"]);
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo_dir.path())
        .output()
        .expect("git rev-parse");
    assert!(output.status.success(), "git rev-parse HEAD failed");
    let commit_b = String::from_utf8(output.stdout).unwrap().trim().to_string();
    assert_ne!(commit_a, commit_b);

    let sp_b = provider
        .create_clean_build(repo_dir.path().to_str().unwrap(), &commit_b, &build_config)
        .await
        .expect("commit B clean build should succeed");
    assert_eq!(sp_b.kind, StartingPointKind::CleanBuild);
    assert_eq!(sp_b.base_commit, commit_b);

    let workspace = provider
        .prepare_workspace(&sp_b, WorkingCopyMode::Worktree)
        .await
        .expect("prepare workspace from commit B clean build");

    let reused = std::fs::read_to_string(workspace.exec_path.join("cache-reused.txt"))
        .expect("commit B build should observe commit A cache marker");
    assert_eq!(reused.trim(), "warm");
    assert!(
        workspace.exec_path.join("cache-marker.txt").exists(),
        "cache marker from commit A should remain present in commit B build snapshot"
    );
    let src = std::fs::read_to_string(workspace.exec_path.join("src.txt")).unwrap();
    assert_eq!(src, "source code v2\n");
}

/// Verify that a clean clone workspace is truly pristine: it should
/// contain only tracked files and none of the untracked "build
/// artifacts" that were present in the source repo.
#[tokio::test]
async fn test_host_fs_provider_clean_clone_pristine_git() {
    let (repo_dir, commit) = create_test_repo();

    // Add untracked "build artifacts" to the repo working directory.
    std::fs::write(repo_dir.path().join("build_output.o"), "binary junk").unwrap();
    std::fs::create_dir_all(repo_dir.path().join("target")).unwrap();
    std::fs::write(repo_dir.path().join("target/debug"), "build artifact").unwrap();
    std::fs::write(repo_dir.path().join(".editor_config"), "editor settings").unwrap();

    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());
    let provider = HostFsStartingPointProvider::new(Box::new(git));

    let sp = provider
        .create_clean_clone(repo_dir.path().to_str().unwrap(), &commit)
        .await
        .unwrap();

    // Prepare a workspace from the clean clone and verify it's pristine.
    let workspace = provider.prepare_workspace(&sp, WorkingCopyMode::Worktree).await.unwrap();

    // The workspace should contain ONLY the tracked files.
    assert!(
        workspace.exec_path.join("README.md").exists(),
        "tracked file README.md should exist"
    );
    assert!(
        workspace.exec_path.join("src.txt").exists(),
        "tracked file src.txt should exist"
    );
    assert!(
        workspace.exec_path.join("src/main.rs").exists(),
        "tracked file src/main.rs should exist"
    );

    // Build artifacts should NOT be present.
    assert!(
        !workspace.exec_path.join("build_output.o").exists(),
        "untracked file build_output.o should not exist"
    );
    assert!(
        !workspace.exec_path.join("target").exists(),
        "untracked directory target should not exist"
    );
    assert!(
        !workspace.exec_path.join(".editor_config").exists(),
        "untracked file .editor_config should not exist"
    );
}

/// Prepare a workspace from a clean clone starting point and verify the
/// returned `PreparedWorkspace` has valid on-disk state.
#[tokio::test]
async fn test_host_fs_provider_prepare_workspace_git() {
    let (repo_dir, commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let git = create_git_provider(work_dir.path());
    let provider = HostFsStartingPointProvider::new(Box::new(git));

    let sp = provider
        .create_clean_clone(repo_dir.path().to_str().unwrap(), &commit)
        .await
        .unwrap();

    let workspace = provider.prepare_workspace(&sp, WorkingCopyMode::Worktree).await.unwrap();

    // Workspace should be a real directory with the repo contents.
    assert!(
        workspace.exec_path.exists(),
        "workspace should exist on disk"
    );
    assert!(
        workspace.exec_path.join("README.md").exists(),
        "should have tracked files"
    );
    assert!(
        !workspace.cleanup_token.is_empty(),
        "should have cleanup token"
    );
}
