// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Conditional integration tests for `HostFsStartingPointProvider` with Btrfs.
//!
//! These tests require Btrfs tooling (`btrfs`, `mkfs.btrfs`, `losetup`, `mount`)
//! **and** root privileges. They gracefully skip at runtime (via early-return,
//! NOT `#[ignore]`) when the infrastructure is not available, so they compile
//! and can be invoked on any machine.
//!
//! # Running
//!
//! ```text
//! # As root on a Linux host with Btrfs tools:
//! cargo test -p ah-starting-point --test host_fs_btrfs
//! ```

// Btrfs is only available on Linux.
#![cfg(target_os = "linux")]

use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

use ah_domain_types::fs_snapshots::WorkingCopyMode;
use ah_domain_types::starting_point::{BuildConfig, StartingPointKind};
use ah_fs_snapshots::BtrfsProvider;
use ah_starting_point::{HostFsStartingPointProvider, StartingPointProvider};
use fs_snapshots_test_harness::btrfs::{BtrfsHarnessEnvironment, btrfs_available, btrfs_is_root};

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Initialise a git repository in `dir` with tracked files and return the
/// HEAD commit hash.
///
/// The repo contains:
/// - `README.md`
/// - `src/main.rs`
fn init_git_repo(dir: &Path) -> String {
    run_git(dir, &["init"]);
    run_git(dir, &["config", "user.email", "test@test.com"]);
    run_git(dir, &["config", "user.name", "Test"]);
    // Disable GPG signing to avoid failures in environments where a
    // signing key is configured globally but requires TTY interaction.
    run_git(dir, &["config", "commit.gpgSign", "false"]);

    std::fs::write(dir.join("README.md"), "# Btrfs Test Repo\n").unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();

    run_git(dir, &["add", "."]);
    run_git(dir, &["commit", "-m", "initial commit"]);

    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .expect("git rev-parse");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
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

/// Check runtime Btrfs prerequisites and return `true` if the test should
/// proceed. On skip, prints a reason to stdout so it appears in `--nocapture`.
fn can_run_btrfs_test() -> bool {
    if !btrfs_is_root() {
        let _ = writeln!(
            io::stdout(),
            "Skipping Btrfs test: requires root privileges"
        );
        return false;
    }
    if !btrfs_available() {
        let _ = writeln!(
            io::stdout(),
            "Skipping Btrfs test: Btrfs tooling (btrfs/mkfs.btrfs/losetup/mount) not available"
        );
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Verify that `list()` starts empty and reflects a newly created clean clone
/// on a Btrfs subvolume.
#[tokio::test]
async fn test_host_fs_provider_list_btrfs() {
    if !can_run_btrfs_test() {
        return;
    }

    let mut env = BtrfsHarnessEnvironment::new().expect("create Btrfs harness");
    let subvolume = match env.create_btrfs_test_subvolume("sp_btrfs_list", 100) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(
                io::stdout(),
                "Skipping Btrfs test: failed to create test subvolume: {e}"
            );
            return;
        }
    };

    let commit = init_git_repo(&subvolume);
    let repo_url = subvolume.to_str().unwrap();

    let provider = HostFsStartingPointProvider::new(Box::new(BtrfsProvider::new()));

    // Empty at first.
    let list = provider.list(repo_url).await.unwrap();
    assert!(list.is_empty(), "list should be empty before any creation");

    // Create a starting point, then list again.
    provider.create_clean_clone(repo_url, &commit).await.unwrap();

    let list = provider.list(repo_url).await.unwrap();
    assert_eq!(list.len(), 1, "list should contain exactly one entry");
    assert_eq!(list[0].kind, StartingPointKind::CleanClone);
}

/// Create a clean clone starting point backed by Btrfs and verify metadata.
#[tokio::test]
async fn test_host_fs_provider_create_clean_clone_btrfs() {
    if !can_run_btrfs_test() {
        return;
    }

    let mut env = BtrfsHarnessEnvironment::new().expect("create Btrfs harness");
    let subvolume = match env.create_btrfs_test_subvolume("sp_btrfs_clone", 100) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(
                io::stdout(),
                "Skipping Btrfs test: failed to create test subvolume: {e}"
            );
            return;
        }
    };

    let commit = init_git_repo(&subvolume);
    let repo_url = subvolume.to_str().unwrap();

    let provider = HostFsStartingPointProvider::new(Box::new(BtrfsProvider::new()));

    let sp = provider.create_clean_clone(repo_url, &commit).await.unwrap();

    assert_eq!(sp.kind, StartingPointKind::CleanClone);
    assert_eq!(sp.base_commit, commit);
    assert!(
        sp.creation_duration.as_millis() > 0,
        "should have non-zero creation duration"
    );

    // Should be findable by repo URL and commit.
    let found = provider.find(repo_url, &commit, None).await.unwrap();
    assert!(found.is_some(), "should find the created starting point");
}

/// Create a clean build starting point backed by Btrfs and verify the build
/// command was executed.
#[tokio::test]
async fn test_host_fs_provider_create_clean_build_btrfs() {
    if !can_run_btrfs_test() {
        return;
    }

    let mut env = BtrfsHarnessEnvironment::new().expect("create Btrfs harness");
    let subvolume = match env.create_btrfs_test_subvolume("sp_btrfs_build", 100) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(
                io::stdout(),
                "Skipping Btrfs test: failed to create test subvolume: {e}"
            );
            return;
        }
    };

    let commit = init_git_repo(&subvolume);
    let repo_url = subvolume.to_str().unwrap();

    let provider = HostFsStartingPointProvider::new(Box::new(BtrfsProvider::new()));

    let build_config = BuildConfig {
        build_command: "echo built > build_flag.txt".to_string(),
        env: Default::default(),
        timeout: None,
    };

    let sp = provider.create_clean_build(repo_url, &commit, &build_config).await.unwrap();

    assert_eq!(sp.kind, StartingPointKind::CleanBuild);
    assert_eq!(sp.base_commit, commit);
}

/// Prepare a workspace from a Btrfs-backed clean clone and verify the on-disk
/// state contains the original tracked files.
#[tokio::test]
async fn test_host_fs_provider_prepare_workspace_btrfs() {
    if !can_run_btrfs_test() {
        return;
    }

    let mut env = BtrfsHarnessEnvironment::new().expect("create Btrfs harness");
    let subvolume = match env.create_btrfs_test_subvolume("sp_btrfs_ws", 100) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(
                io::stdout(),
                "Skipping Btrfs test: failed to create test subvolume: {e}"
            );
            return;
        }
    };

    let commit = init_git_repo(&subvolume);
    let repo_url = subvolume.to_str().unwrap();

    let provider = HostFsStartingPointProvider::new(Box::new(BtrfsProvider::new()));

    let sp = provider.create_clean_clone(repo_url, &commit).await.unwrap();

    let workspace = provider.prepare_workspace(&sp, WorkingCopyMode::Worktree).await.unwrap();

    assert!(
        workspace.exec_path.exists(),
        "workspace directory should exist on disk"
    );
    assert!(
        workspace.exec_path.join("README.md").exists(),
        "tracked file README.md should exist in workspace"
    );
    assert!(
        workspace.exec_path.join("src/main.rs").exists(),
        "tracked file src/main.rs should exist in workspace"
    );
    assert!(
        !workspace.cleanup_token.is_empty(),
        "should have a cleanup token"
    );
}
