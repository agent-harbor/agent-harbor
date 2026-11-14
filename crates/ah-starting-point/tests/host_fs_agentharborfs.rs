// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Conditional integration tests for `HostFsStartingPointProvider` with AgentHarborFS.
//!
//! These tests require a running AgentHarborFS snapshots daemon and a FUSE mount.
//! They gracefully skip at runtime (via early-return, NOT `#[ignore]`) when the
//! infrastructure is not available, so they compile and can be invoked on any
//! machine.
//!
//! The source git repository is created on the AgentHarborFS FUSE mount (via
//! `FuseHarness::prepare_repo`).  This exercises the full FUSE adapter path
//! including `readdir` for non-branch overlay paths (see the fix in
//! `agentharborfs-fuse-host/src/adapter.rs`).  The `HostFsStartingPointProvider`
//! stores its starting points on the AgentHarborFS FUSE mount via the
//! `AgentHarborFsProvider`, which is what these tests exercise.
//!
//! # Running
//!
//! ```text
//! # With a running AgentHarborFS daemon:
//! cargo test -p ah-starting-point --test host_fs_agentharborfs
//! ```

// AgentHarborFS FUSE provider is available on Linux and macOS.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use ah_process_output::ReliableOutput;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

use ah_domain_types::fs_snapshots::WorkingCopyMode;
use ah_domain_types::starting_point::StartingPointKind;
use ah_fs_snapshots::{AgentHarborFsMode, AgentHarborFsProvider};
use ah_starting_point::{HostFsStartingPointProvider, StartingPointProvider};
use fs_snapshots_test_harness::agentharborfs::{BackstoreSpec, FuseHarness, FuseRepoGuard};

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

    std::fs::write(dir.join("README.md"), "# AgentHarborFS Test Repo\n").unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();

    run_git(dir, &["add", "."]);
    run_git(dir, &["commit", "-m", "initial commit"]);

    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .current_dir("/")
        .reliable_output()
        .expect("git rev-parse");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// Run a git command in the given directory, panicking on failure.
fn run_git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .current_dir("/")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .reliable_output()
        .expect("git command failed to execute");
    assert!(
        output.status.success(),
        "git {} failed:\nstderr: {}\nstdout: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout),
    );
}

/// Attempt to initialise the FUSE harness and mount AgentHarborFS with an in-memory
/// backstore.  Returns `Some((harness, repo_guard))` if successful, or `None`
/// with a printed reason if the daemon is not available.
///
/// The returned `FuseRepoGuard` holds a directory on the FUSE mount where the
/// test's git repository should be created.
fn try_init_fuse_harness(repo_name: &str) -> Option<(FuseHarness, FuseRepoGuard)> {
    let harness = match FuseHarness::new() {
        Ok(h) => h,
        Err(e) => {
            let _ = writeln!(
                io::stdout(),
                "Skipping AgentHarborFS test: failed to create FUSE harness: {e}"
            );
            return None;
        }
    };

    if !harness.daemon_socket_exists() {
        let _ = writeln!(
            io::stdout(),
            "Skipping AgentHarborFS test: AgentHarborFS daemon socket not found at {}",
            harness.socket_path().display()
        );
        return None;
    }

    // Mount with an in-memory backstore for isolation.
    if let Err(e) = harness.ensure_mounted(&BackstoreSpec::InMemory) {
        let _ = writeln!(
            io::stdout(),
            "Skipping AgentHarborFS test: failed to mount AgentHarborFS FUSE: {e}"
        );
        return None;
    }

    // Prepare a directory on the FUSE mount for the test's git repository.
    let repo_guard = match harness.prepare_repo(repo_name) {
        Ok(guard) => guard,
        Err(e) => {
            let _ = writeln!(
                io::stdout(),
                "Skipping AgentHarborFS test: failed to prepare repo dir on FUSE mount: {e}"
            );
            return None;
        }
    };

    Some((harness, repo_guard))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Verify that `list()` starts empty and reflects a newly created clean clone
/// on an AgentHarborFS FUSE mount.
#[tokio::test]
#[serial_test::file_serial(agentharborfs)]
async fn test_host_fs_provider_list_agentharborfs() {
    let (_harness, repo_guard) = match try_init_fuse_harness("host-fs-agentharborfs-list") {
        Some(pair) => pair,
        None => return,
    };

    // Create the source git repo on the FUSE mount (the readdir fix in
    // agentharborfs-fuse-host/src/adapter.rs enables `git add` here).
    let commit = init_git_repo(repo_guard.path());
    let repo_url = repo_guard.path().to_str().unwrap();

    // The provider stores starting points on the AgentHarborFS FUSE mount.
    let provider = HostFsStartingPointProvider::new(Box::new(AgentHarborFsProvider::with_mode(
        AgentHarborFsMode::Fuse,
    )));

    // Empty at first.
    let list = provider.list(repo_url).await.unwrap();
    assert!(list.is_empty(), "list should be empty before any creation");

    // Create a starting point, then list again.
    provider.create_clean_clone(repo_url, &commit).await.unwrap();

    let list = provider.list(repo_url).await.unwrap();
    assert_eq!(list.len(), 1, "list should contain exactly one entry");
    assert_eq!(list[0].kind, StartingPointKind::CleanClone);
}

/// Create a clean clone starting point backed by AgentHarborFS and verify metadata.
#[tokio::test]
#[serial_test::file_serial(agentharborfs)]
async fn test_host_fs_provider_create_clean_clone_agentharborfs() {
    let (_harness, repo_guard) =
        match try_init_fuse_harness("host-fs-agentharborfs-create-clean-clone") {
            Some(pair) => pair,
            None => return,
        };

    // Source repo on the FUSE mount.
    let commit = init_git_repo(repo_guard.path());
    let repo_url = repo_guard.path().to_str().unwrap();

    let provider = HostFsStartingPointProvider::new(Box::new(AgentHarborFsProvider::with_mode(
        AgentHarborFsMode::Fuse,
    )));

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

/// Prepare a workspace from an AgentHarborFS-backed clean clone and verify the
/// on-disk state contains the original tracked files.
///
/// Uses `CowOverlay` mode which is the native working-copy mode for AgentHarborFS
/// FUSE (it does not support `Worktree` mode directly).
#[tokio::test]
#[serial_test::file_serial(agentharborfs)]
async fn test_host_fs_provider_prepare_workspace_agentharborfs() {
    let (_harness, repo_guard) =
        match try_init_fuse_harness("host-fs-agentharborfs-prepare-workspace") {
            Some(pair) => pair,
            None => return,
        };

    // Source repo on the FUSE mount.
    let commit = init_git_repo(repo_guard.path());
    let repo_url = repo_guard.path().to_str().unwrap();

    let provider = HostFsStartingPointProvider::new(Box::new(AgentHarborFsProvider::with_mode(
        AgentHarborFsMode::Fuse,
    )));

    let sp = provider.create_clean_clone(repo_url, &commit).await.unwrap();

    // AgentHarborFS FUSE natively uses CowOverlay mode; use Auto which resolves to
    // the provider's preferred mode.
    let workspace = provider.prepare_workspace(&sp, WorkingCopyMode::Isolated).await.unwrap();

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
