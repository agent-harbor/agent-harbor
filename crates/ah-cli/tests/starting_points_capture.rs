// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `ah starting-points capture`.
//!
//! These tests exercise the capture command against real temp git repos using
//! the Git-backed `FsSnapshotProvider`. Each test creates a temporary
//! repository, configures a `HostFsStartingPointProvider` with a temp-dir
//! `GitProvider`, and verifies the CLI logic through `CaptureArgs::run_with_provider`.
//!
//! ## Test matrix
//!
//! 1. `test_cli_starting_points_capture` — captures current workspace as a
//!    dirty starting point and verifies it appears in the provider's list.
//! 2. `test_cli_starting_points_capture_includes_uncommitted` — verifies that
//!    captured starting points include uncommitted changes (modified tracked
//!    files and new untracked files).
//! 3. `test_cli_starting_points_capture_excludes_configured_paths` — verifies
//!    that the dirty capture respects exclusion configuration (e.g. `.gitignore`
//!    patterns) when `include_untracked` is disabled on the Git provider.

#![allow(clippy::disallowed_methods)] // tests print diagnostics

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;

use ah_cli::starting_points::CaptureArgs;
use ah_domain_types::fs_snapshots::WorkingCopyMode;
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

/// Create a `GitProvider` with `include_untracked` set to `true`, so that
/// untracked files are captured in snapshots.
fn create_git_provider_with_untracked(temp_base: &Path) -> GitProvider {
    GitProvider::with_config(
        temp_base.join("shadows"),
        temp_base.join("worktrees"),
        true, // include untracked files in snapshots
    )
}

/// Build a `HostFsStartingPointProvider` backed by a `GitProvider` that
/// includes untracked files.
fn create_provider_with_untracked(temp_base: &Path) -> HostFsStartingPointProvider {
    let git = create_git_provider_with_untracked(temp_base);
    HostFsStartingPointProvider::new(Box::new(git))
}

/// The `repo_url` key `ah starting-points capture` is expected to record for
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
// Test 1: Capture current workspace as a dirty starting point
// ---------------------------------------------------------------------------

/// Creates a temp git repo, captures it via `CaptureArgs::run_with_provider`,
/// and verifies:
/// - The resulting starting point has `kind == Dirty`.
/// - The starting point appears in the provider's list.
/// - The starting point is retrievable by ID via `provider.get()`.
#[tokio::test]
async fn test_cli_starting_points_capture() {
    let (repo_dir, _commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());

    let repo_str = canonical_repo_key(repo_dir.path());

    let args = CaptureArgs {
        repo: Some(repo_str.clone()),
        label: Some("test-capture".to_string()),
        json: false,
    };

    args.run_with_provider(&provider).await.unwrap();

    // The provider should have exactly one starting point of kind Dirty.
    // The capture_dirty method uses the workspace path as the repo_url, so
    // we query by the canonicalised path.
    let all = provider.list(&repo_str).await.unwrap();
    assert_eq!(
        all.len(),
        1,
        "should have exactly one starting point after capture"
    );

    let sp = &all[0];
    assert_eq!(
        sp.kind,
        StartingPointKind::Dirty,
        "captured starting point should be of kind Dirty"
    );

    // Verify the starting point is retrievable by ID.
    let fetched = provider.get(&sp.id).await.expect("get by ID should succeed");
    assert_eq!(fetched.id, sp.id, "fetched starting point ID should match");
}

// ---------------------------------------------------------------------------
// Test 2: Captured starting point includes uncommitted changes
// ---------------------------------------------------------------------------

/// Creates a temp git repo with committed files, adds uncommitted changes
/// (both a modified tracked file and a new untracked file), captures the
/// workspace, then prepares a new workspace from the captured starting
/// point and verifies that the uncommitted changes are present.
#[tokio::test]
async fn test_cli_starting_points_capture_includes_uncommitted() {
    let (repo_dir, _commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    // Use a provider that includes untracked files so the new file is captured.
    let provider = create_provider_with_untracked(work_dir.path());

    let repo_str = canonical_repo_key(repo_dir.path());

    // Add uncommitted changes:
    // 1. Modify an existing tracked file.
    std::fs::write(repo_dir.path().join("README.md"), "# Modified Test\n").unwrap();
    // 2. Add a new untracked file.
    std::fs::write(repo_dir.path().join("new_file.txt"), "new content\n").unwrap();

    // Capture the workspace.
    let args = CaptureArgs {
        repo: Some(repo_str.clone()),
        label: None,
        json: true, // exercise the JSON output path
    };

    args.run_with_provider(&provider).await.unwrap();

    // Retrieve the captured starting point.
    let all = provider.list(&repo_str).await.unwrap();
    assert_eq!(all.len(), 1, "should have one captured starting point");
    let sp = &all[0];
    assert_eq!(sp.kind, StartingPointKind::Dirty);

    // Prepare a workspace from the captured starting point and verify
    // that the uncommitted changes are included.
    let workspace = provider
        .prepare_workspace(sp, WorkingCopyMode::Worktree)
        .await
        .expect("prepare_workspace should succeed");

    // The modified README.md should contain the updated content.
    let readme_content = std::fs::read_to_string(workspace.exec_path.join("README.md")).unwrap();
    assert_eq!(
        readme_content, "# Modified Test\n",
        "README.md should contain the uncommitted modification"
    );

    // The new untracked file should be present.
    assert!(
        workspace.exec_path.join("new_file.txt").exists(),
        "new_file.txt should exist in the prepared workspace"
    );
    let new_file_content =
        std::fs::read_to_string(workspace.exec_path.join("new_file.txt")).unwrap();
    assert_eq!(
        new_file_content, "new content\n",
        "new_file.txt should contain the expected content"
    );

    // The original tracked file (src/main.rs) should also be present.
    assert!(
        workspace.exec_path.join("src/main.rs").exists(),
        "src/main.rs should exist in the prepared workspace"
    );
}

// ---------------------------------------------------------------------------
// Test 3: Dirty capture respects exclude configuration
// ---------------------------------------------------------------------------

/// Creates a temp git repo with a `.gitignore` that excludes certain paths
/// (e.g. `target/`). Creates files matching the excluded pattern. Configures
/// a `GitProvider` with `include_untracked = false` so that gitignored files
/// are excluded from the snapshot. Captures the workspace and verifies that
/// the capture succeeds and that when preparing a workspace from the captured
/// starting point, the excluded files are not present.
#[tokio::test]
async fn test_cli_starting_points_capture_excludes_configured_paths() {
    let (repo_dir, _commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();

    // Configure a provider with `include_untracked = false`, which means
    // the Git provider's `git add --all` will respect `.gitignore` and
    // exclude gitignored paths from the snapshot.
    let provider = create_provider(work_dir.path());

    let repo_str = canonical_repo_key(repo_dir.path());

    // Add a .gitignore that excludes `target/` and `*.log` files.
    std::fs::write(repo_dir.path().join(".gitignore"), "target/\n*.log\n").unwrap();
    run_git(repo_dir.path(), &["add", ".gitignore"]);
    run_git(repo_dir.path(), &["commit", "-m", "add gitignore"]);

    // Create files matching the excluded patterns.
    std::fs::create_dir_all(repo_dir.path().join("target")).unwrap();
    std::fs::write(
        repo_dir.path().join("target/debug.bin"),
        "binary artifact\n",
    )
    .unwrap();
    std::fs::write(repo_dir.path().join("build.log"), "build log output\n").unwrap();

    // Also create a non-ignored file to verify it IS captured.
    std::fs::write(repo_dir.path().join("notes.txt"), "developer notes\n").unwrap();

    // Capture the workspace.
    let args = CaptureArgs {
        repo: Some(repo_str.clone()),
        label: Some("exclude-test".to_string()),
        json: false,
    };

    args.run_with_provider(&provider)
        .await
        .expect("capture should succeed with excluded paths present");

    // Verify a starting point was created.
    let all = provider.list(&repo_str).await.unwrap();
    assert_eq!(all.len(), 1, "should have one captured starting point");
    let sp = &all[0];
    assert_eq!(sp.kind, StartingPointKind::Dirty);

    // Prepare a workspace from the captured starting point.
    let workspace = provider
        .prepare_workspace(sp, WorkingCopyMode::Worktree)
        .await
        .expect("prepare_workspace should succeed");

    // The committed tracked files should be present.
    assert!(
        workspace.exec_path.join("README.md").exists(),
        "README.md should exist in the prepared workspace"
    );
    assert!(
        workspace.exec_path.join(".gitignore").exists(),
        ".gitignore should exist in the prepared workspace"
    );

    // The gitignored files should NOT be present because the provider
    // was configured with `include_untracked = false`.
    assert!(
        !workspace.exec_path.join("target/debug.bin").exists(),
        "target/debug.bin should be excluded by .gitignore"
    );
    assert!(
        !workspace.exec_path.join("build.log").exists(),
        "build.log should be excluded by .gitignore"
    );
}

// ---------------------------------------------------------------------------
// Test 4: The repo_url key does not depend on how the repository was named
// ---------------------------------------------------------------------------

/// Restores the process working directory when dropped, so a test that has to
/// exercise the "no `--repo`" branch cannot leak its `cd` into anything else.
struct CurrentDirGuard {
    previous: std::path::PathBuf,
}

impl CurrentDirGuard {
    fn enter(path: &Path) -> Self {
        let previous = std::env::current_dir().expect("read current dir");
        std::env::set_current_dir(path).expect("set current dir");
        Self { previous }
    }
}

impl Drop for CurrentDirGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.previous);
    }
}

/// `ah starting-points capture` must record the SAME `repo_url` key whether
/// the workspace was named with `--repo <path>` or inherited from the current
/// directory.
///
/// This is the Windows regression. `--repo` went through
/// `std::fs::canonicalize`, which returns the *verbatim* extended-length
/// spelling `\\?\C:\…`, while the no-argument branch used
/// `std::env::current_dir()`, which does not. `repo_url` is compared with `=`
/// by the starting-point store, so the two spellings named two different
/// repositories: a capture made one way could never be listed — or resolved by
/// `ah agent start --from-snapshot dirty` — the other way.
///
/// On Unix both spellings were already identical (`dunce::canonicalize` is
/// `std::fs::canonicalize` there), so this is a cheap invariant guard on Linux
/// and macOS and a real regression guard on Windows. The `--repo` argument is
/// deliberately the RAW temp-dir path rather than a pre-canonicalized one, so
/// the command has to do the resolution itself.
#[tokio::test]
async fn test_cli_starting_points_capture_key_is_independent_of_how_repo_is_named() {
    let (repo_dir, _commit) = create_test_repo();
    let work_dir = TempDir::new().unwrap();
    let provider = create_provider(work_dir.path());

    let expected_key = canonical_repo_key(repo_dir.path());

    // (a) Name the repository explicitly, with the un-canonicalized path.
    let explicit = CaptureArgs {
        repo: Some(repo_dir.path().to_str().unwrap().to_string()),
        label: Some("explicit-path".to_string()),
        json: false,
    };
    let sp_explicit = explicit
        .run_with_provider(&provider)
        .await
        .expect("capture with an explicit --repo should succeed");

    // (b) Name it implicitly, by being inside it.
    let sp_cwd = {
        let _cwd = CurrentDirGuard::enter(repo_dir.path());
        let implicit = CaptureArgs {
            repo: None,
            label: Some("current-dir".to_string()),
            json: false,
        };
        implicit
            .run_with_provider(&provider)
            .await
            .expect("capture from the current directory should succeed")
    };

    assert_eq!(
        sp_explicit.repo_url, sp_cwd.repo_url,
        "`--repo <path>` and the current directory must produce the same repo_url key"
    );
    assert_eq!(
        sp_explicit.repo_url, expected_key,
        "the recorded repo_url must be the canonical, non-verbatim repository path"
    );

    // And the key must actually resolve both records back out of the store.
    let listed = provider.list(&expected_key).await.expect("list by repo key");
    assert!(
        !listed.is_empty(),
        "captures must be findable under the canonical repo_url key"
    );
    for sp in &listed {
        assert_eq!(
            sp.repo_url, expected_key,
            "every record listed under the canonical key must carry that key"
        );
    }
    assert!(
        listed.iter().any(|sp| sp.id == sp_cwd.id),
        "the capture made from the current directory must be findable under the canonical key"
    );
}
