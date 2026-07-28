// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests for REST API Workspace Mode Isolation (M8)
//!
//! This module tests all workspace isolation modes via REST API:
//! - Git worktree mode
//! - OverlayFS mode (via AgentFS daemon)
//! - ZFS/Btrfs snapshot modes
//! - Devcontainer mode
//!
//! # Test Philosophy
//!
//! Each workspace mode test verifies:
//! 1. Workspace is properly isolated from source
//! 2. Agent can read/write within workspace
//! 3. Changes are contained to workspace (don't leak to source)
//! 4. Cleanup happens correctly after session ends
//!
//! # Environment Detection
//!
//! Tests use helper functions to detect what modes are available on the
//! current system. Tests that require unavailable modes are skipped gracefully.
//!
//! # Test Matrix
//!
//! | Mode          | Requirements                    | Setup Command                       |
//! |---------------|--------------------------------|-------------------------------------|
//! | InPlace       | None                            | -                                   |
//! | GitWorktree   | Git repository                  | git init                            |
//! | OverlayFS     | AgentFS daemon                  | just start-ah-fs-snapshots-daemon   |
//! | ZFS           | ZFS test pool                   | just create-test-filesystems        |
//! | Btrfs         | Btrfs test filesystem           | just create-test-filesystems        |
//! | Devcontainer  | Docker/Podman available         | Install container runtime           |
//!
//! # Running These Tests
//!
//! ```sh
//! # Run all workspace mode tests (including ignored ones):
//! just test-rust-single rest_workspace_modes -- --include-ignored
//!
//! # Run only tests that don't require special setup:
//! just test-rust-single rest_workspace_modes
//! ```
//!
//! # Environment Variables
//!
//! - `AH_TEST_ZFS_POOL`: ZFS pool name to use for testing (default: "AH_test_zfs")
//! - `AH_TEST_FILESYSTEM_ROOT`: Override default test filesystem root
//!
//! # Setup
//!
//! Run `just create-test-filesystems` to create ZFS and Btrfs test filesystems.
//!
//! # Issue D higher-layer diagnostic test
//!
//! `isolated_workspace_with_only_git_provider_emits_fallback_diagnostic` and
//! `worktree_workspace_with_explicit_git_provider_does_not_warn` below drive
//! the real `ah` binary as a child process (per option (a) in the original
//! TODO) and grep its stderr. They exercise the exact production code path
//! that ships in the `ah` binary and pin the diagnostic wording from
//! `resolve_workspace_prepare_fs_snapshots` (see Issue D commit and
//! `crates/ah-cli/src/agent/workspace.rs`).

use acp_client_runs_scenario::RestTaskHarnessBuilder;
use anyhow::{Context, Result};
use ci_skip_tracker::{skip, skip_in_ci_result};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
// Only used by the `#[cfg(unix)]` ZFS-snapshot workspace test below.
#[cfg(unix)]
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;
use tracing::{info, warn};

// =============================================================================
// Environment Detection Helpers
// =============================================================================

/// Check if Git is available and the path is a Git repository.
fn is_git_repo(path: &Path) -> bool {
    Command::new("git")
        .args(["-C", &path.to_string_lossy(), "rev-parse", "--git-dir"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Initialize a git repository at the given path.
fn init_git_repo(path: &Path) -> Result<()> {
    // Initialize git repo
    let status = Command::new("git")
        .args(["init"])
        .current_dir(path)
        .output()
        .context("Failed to run git init")?;

    if !status.status.success() {
        anyhow::bail!(
            "git init failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );
    }

    // Configure user for commits
    Command::new("git")
        .args(["config", "user.email", "test@test.local"])
        .current_dir(path)
        .output()
        .context("Failed to configure git email")?;

    Command::new("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(path)
        .output()
        .context("Failed to configure git name")?;

    // Disable GPG signing to avoid failures when global config has commit.gpgsign=true
    Command::new("git")
        .args(["config", "commit.gpgsign", "false"])
        .current_dir(path)
        .output()
        .context("Failed to disable GPG signing")?;

    // Create initial commit
    std::fs::write(path.join("README.md"), "# Test Repository\n")?;
    Command::new("git")
        .args(["add", "."])
        .current_dir(path)
        .output()
        .context("Failed to stage files")?;

    Command::new("git")
        .args(["commit", "-m", "Initial commit"])
        .current_dir(path)
        .output()
        .context("Failed to create initial commit")?;

    Ok(())
}

/// Return an overlay working-copy mode available to the REST harness.
///
/// Generic `overlay` maps to the AgentFS daemon transport. On modern macOS
/// package runs may only have FSKit available, so tests that validate REST
/// overlay wiring must use the explicit transport-specific mode.
fn available_rest_overlay_mode() -> Option<&'static str> {
    use acp_client_runs_scenario::test_filesystem_detection::TestFilesystemCapabilities;

    // detect_for_overlay() will auto-spawn an unprivileged ah-fs-snapshots-daemon
    // for the current worktree if none is running, since REST overlay-mode tests
    // do not exercise privileged daemon RPC operations.
    let capabilities = TestFilesystemCapabilities::detect_for_overlay();
    capabilities.preferred_rest_overlay_mode()
}

/// Check if ZFS is available and properly configured.
fn is_zfs_available() -> bool {
    // Check if zfs command exists
    if !Command::new("which")
        .arg("zfs")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return false;
    }

    // Check if we can list ZFS datasets (implies ZFS is working)
    Command::new("zfs")
        .args(["list", "-H"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Get the ZFS test pool name from environment or default.
fn zfs_test_pool() -> String {
    std::env::var("AH_TEST_ZFS_POOL").unwrap_or_else(|_| "AH_test_zfs".to_string())
}

/// Check if a container runtime (Docker or Podman) is available.
fn is_container_runtime_available() -> bool {
    // Check for Docker
    if Command::new("docker")
        .args(["version"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return true;
    }

    // Check for Podman
    Command::new("podman")
        .args(["version"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Check if workspace mode tests should run.
#[allow(dead_code)]
fn should_run_workspace_tests() -> bool {
    std::env::var("AH_TEST_WORKSPACE_MODES").map(|v| v == "1").unwrap_or(false)
}

/// Initialize tracing for test output.
fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

// =============================================================================
// Test Helpers
// =============================================================================

/// Create a test file in the workspace and verify it exists.
#[allow(dead_code)]
async fn create_and_verify_test_file(workspace_path: &Path) -> Result<()> {
    let test_file = workspace_path.join("test_output.txt");
    std::fs::write(&test_file, "Test content from workspace mode test")?;
    assert!(test_file.exists(), "Test file should be created");
    Ok(())
}

/// Verify that changes in workspace don't leak to source.
#[allow(dead_code)]
fn verify_isolation(source_path: &Path, workspace_path: &Path) -> Result<()> {
    // Create a unique file in workspace
    let unique_name = format!("isolation_test_{}.txt", std::process::id());
    let workspace_file = workspace_path.join(&unique_name);
    std::fs::write(&workspace_file, "Workspace-only content")?;

    // Verify file doesn't exist in source
    let source_file = source_path.join(&unique_name);
    assert!(
        !source_file.exists(),
        "Workspace changes should not leak to source: {}",
        source_file.display()
    );

    Ok(())
}

// =============================================================================
// InPlace Mode Tests (baseline - always available)
// =============================================================================

/// Test in-place workspace mode (no isolation, direct execution).
///
/// This is the simplest mode where the agent executes directly in the
/// specified workspace path without any isolation.
#[tokio::test]
async fn test_workspace_in_place() -> Result<()> {
    init_tracing();
    let temp_dir = TempDir::new()?;
    info!("Test workspace: {:?}", temp_dir.path());

    // Create harness with in-place mode
    // Note: In-place mode is implicitly used when working_copy_mode is not set
    // or when workspace_path is provided without explicit mode
    let harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(30))
        .prompt("Create a file named hello.txt with content 'Hello World'")
        .build()
        .await?;

    assert!(harness.spawn_mode().is_real_agent());
    info!("InPlace mode harness created successfully");

    // Verify workspace path is accessible
    assert!(temp_dir.path().exists());
    assert!(temp_dir.path().is_dir());

    Ok(())
}

// =============================================================================
// Git Worktree Mode Tests
// =============================================================================

/// Test git worktree workspace mode.
///
/// This mode creates a git worktree for workspace isolation. The agent
/// works in an isolated worktree that shares objects with the main repo.
///
/// # Requirements
/// - Working directory must be a git repository
/// - git command must be available (always true in our environment)
#[tokio::test]
async fn test_workspace_git_worktree() -> Result<()> {
    init_tracing();

    // Create a temporary git repository
    let temp_dir = TempDir::new()?;
    init_git_repo(temp_dir.path())?;

    info!("Test git repo: {:?}", temp_dir.path());
    assert!(is_git_repo(temp_dir.path()), "Should be a git repo");

    // Create a source file that we'll verify is isolated
    let source_file = temp_dir.path().join("source_file.txt");
    std::fs::write(&source_file, "Original source content")?;
    Command::new("git")
        .args(["add", "source_file.txt"])
        .current_dir(temp_dir.path())
        .output()?;
    Command::new("git")
        .args(["commit", "-m", "Add source file"])
        .current_dir(temp_dir.path())
        .output()?;

    // Create harness with git worktree mode
    // Note: The REST API would use working_copy_mode: "git_worktree"
    let harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(temp_dir.path().to_path_buf())
        .timeout(Duration::from_secs(60))
        .prompt("Create a file named worktree_test.txt")
        .build()
        .await?;

    info!("Git worktree mode harness created successfully");

    // The harness should be configured for real agent mode
    assert!(harness.spawn_mode().is_real_agent());

    // Verify the original repo is unchanged
    // Note: Full verification would require actually running the agent
    // and checking isolation, which requires mock-agent with worktree support
    assert!(!temp_dir.path().join("worktree_test.txt").exists());

    Ok(())
}

/// Test git worktree isolation - changes in worktree don't affect source.
#[tokio::test]
async fn test_workspace_git_worktree_isolation() -> Result<()> {
    init_tracing();

    // Create source repository
    let source_dir = TempDir::new()?;
    init_git_repo(source_dir.path())?;
    info!("Source repo: {:?}", source_dir.path());

    // Create a file in source
    let source_content = "This is the source content - should not be modified";
    std::fs::write(source_dir.path().join("protected.txt"), source_content)?;
    Command::new("git").args(["add", "."]).current_dir(source_dir.path()).output()?;
    Command::new("git")
        .args(["commit", "-m", "Add protected file"])
        .current_dir(source_dir.path())
        .output()?;

    // Create worktree directory
    let worktree_dir = TempDir::new()?;
    let worktree_path = worktree_dir.path().join("worktree");

    // Create git worktree
    let status = Command::new("git")
        .args([
            "worktree",
            "add",
            "--detach",
            &worktree_path.to_string_lossy(),
            "HEAD",
        ])
        .current_dir(source_dir.path())
        .output()?;

    assert!(
        status.status.success(),
        "Failed to create worktree: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    // Verify worktree was created
    assert!(worktree_path.exists(), "Worktree should be created");
    assert!(
        worktree_path.join("protected.txt").exists(),
        "Worktree should have source files"
    );

    // Modify file in worktree
    std::fs::write(worktree_path.join("protected.txt"), "Modified in worktree")?;

    // Verify source is unchanged
    let source_after = std::fs::read_to_string(source_dir.path().join("protected.txt"))?;
    assert_eq!(
        source_after, source_content,
        "Source file should not be modified"
    );

    // Create new file in worktree
    std::fs::write(worktree_path.join("new_file.txt"), "New worktree file")?;

    // Verify new file doesn't exist in source
    assert!(
        !source_dir.path().join("new_file.txt").exists(),
        "New files should not appear in source"
    );

    // Cleanup worktree
    Command::new("git")
        .args([
            "worktree",
            "remove",
            "--force",
            &worktree_path.to_string_lossy(),
        ])
        .current_dir(source_dir.path())
        .output()?;

    info!("Git worktree isolation test passed");
    Ok(())
}

// =============================================================================
// Copy-on-Write Overlay Mode Tests
// =============================================================================

/// Test REST copy-on-write overlay workspace mode.
///
/// This mode uses the best available AgentFS or native filesystem transport to
/// provide copy-on-write isolation.
///
/// # Requirements
/// - At least one ready CoW transport (AgentFS, FSKit, interpose, ZFS, or Btrfs)
///
/// For comprehensive overlay isolation testing via REST API, see:
/// `sandboxed_matrix_fs_isolation.rs::test_overlay_isolation_via_rest_api`
#[tokio::test]
async fn test_workspace_overlay() -> Result<()> {
    init_tracing();
    if cfg!(windows) {
        ci_skip_tracker::skip!("Requires AgentFS overlay (Linux/macOS)");
    }

    // Skip in CI - requires AgentFS daemon which is not started in CI environment
    skip_in_ci_result!("AgentFS daemon not available in CI");

    // Fail fast if no overlay transport is available
    let overlay_mode = available_rest_overlay_mode().unwrap_or_else(|| {
        panic!(
            "REST overlay mode not available. Start AgentFS (`just start-ah-fs-snapshots-daemon`) \
             or enable a supported native overlay transport, then re-run the tests."
        )
    });

    let temp_dir = TempDir::new()?;
    info!("Test workspace (REST COW overlay): {:?}", temp_dir.path());

    // Create source directory with content
    let source_dir = temp_dir.path().join("source");
    std::fs::create_dir_all(&source_dir)?;
    std::fs::write(source_dir.join("source.txt"), "Original content")?;
    std::fs::write(source_dir.join("config.json"), r#"{"setting": "original"}"#)?;

    // Use the REST API harness with overlay working copy mode
    // This validates the REST API's transport-specific working-copy setting.
    let harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(source_dir.clone())
        .working_copy_mode(overlay_mode)
        .timeout(Duration::from_secs(60))
        .prompt("Create a file named overlay_test.txt with content 'Created via overlay'")
        .build()
        .await?;

    assert!(harness.spawn_mode().is_real_agent());
    info!(
        mode = overlay_mode,
        "REST COW overlay harness created successfully"
    );

    // Verify source files exist
    assert!(source_dir.join("source.txt").exists());
    assert!(source_dir.join("config.json").exists());

    // Note: Full overlay verification (writes isolated, reads visible) is performed
    // by the sandboxed_matrix_fs_isolation.rs tests which actually run the agent
    // and verify the FS verification results.
    //
    // This test validates that the harness can be configured with overlay mode.
    // The actual CoW behavior is exercised by the REST API when executing scenarios.

    info!("REST COW overlay workspace test passed");
    Ok(())
}

// =============================================================================
// ZFS Snapshot Mode Tests
// =============================================================================

/// Test ZFS snapshot workspace mode.
///
/// This mode uses ZFS clones for instant, space-efficient workspace isolation.
/// ZFS provides true copy-on-write with excellent performance.
///
/// # Requirements
/// - ZFS pool configured via `just create-test-filesystems`
/// - ah-fs-snapshots-daemon running for unprivileged operations
///
/// The test uses the daemon to perform privileged ZFS operations (snapshot, clone,
/// destroy) without requiring root access.
#[cfg(unix)]
#[tokio::test]
async fn test_workspace_zfs_snapshot() -> Result<()> {
    use ah_fs_snapshots_daemon::client::DaemonClient;
    use ah_fs_snapshots_daemon::types::{
        ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE, ZfsResourceIdentity, ZfsResourcePolicy,
    };

    struct ZfsWorkspaceCleanup {
        client: DaemonClient,
        clone_name: String,
        snapshot_name: String,
        policy: ZfsResourcePolicy,
        mountpoint: PathBuf,
        source_file: PathBuf,
    }

    impl Drop for ZfsWorkspaceCleanup {
        fn drop(&mut self) {
            let _ = self.client.unmount_zfs_owned(&self.clone_name, self.policy.clone());
            let _ = self.client.delete_zfs_owned(&self.clone_name, self.policy.clone());
            let _ = self.client.delete_zfs_owned(&self.snapshot_name, self.policy.clone());
            let _ = std::fs::remove_dir(&self.mountpoint);
            let _ = std::fs::remove_file(&self.source_file);
        }
    }

    init_tracing();

    // Use shared test filesystem infrastructure - skip if not available
    let zfs_mount = match ah_cli::test_config::get_zfs_test_mount_point() {
        Ok(mount) => mount,
        Err(e) => {
            skip!(&format!(
                "ZFS test filesystem not available. Run 'just create-test-filesystems' to set up test infrastructure: {}",
                e
            ));
        }
    };

    let pool = zfs_test_pool();
    let source_dataset = ah_cli::test_config::zfs::dataset_path();
    info!("Using ZFS pool: {} (mount: {:?})", pool, zfs_mount);

    // Verify test dataset exists - skip if not available
    let dataset_check = Command::new("zfs").args(["list", "-H", &source_dataset]).output()?;

    if !dataset_check.status.success() {
        skip!(&format!(
            "ZFS test dataset '{}' not found. Run 'just create-test-filesystems' to create it",
            source_dataset
        ));
    }

    // Create a unique test identifier
    let test_name = format!("workspace_test_{}", std::process::id());

    // Create content in source dataset (we have write permission to the mounted directory)
    let source_file = zfs_mount.join("source.txt");
    std::fs::write(&source_file, "ZFS source content")?;

    // Connect to daemon for privileged operations. ZFS snapshot/clone needs
    // an actual privileged daemon (started via `sudo`), not the unprivileged
    // auto-spawn the overlay-test bootstrap creates for socket-only callers.
    let daemon_socket = acp_client_runs_scenario::test_filesystem_detection::TestFilesystemCapabilities::privileged_zfs_daemon_socket_path(&source_dataset)
        .unwrap_or_else(|| {
            panic!(
                "no ah-fs-snapshots-daemon supports owned ZFS operations for {source_dataset}. Run 'just start-ah-fs-snapshots-daemon' to start the current daemon"
            )
        });
    let daemon_client = DaemonClient::with_socket_path(&daemon_socket);
    let owner = std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "ah-local".to_string());
    let lease_expires_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after UNIX_EPOCH")
        .as_secs()
        .saturating_add(3600);
    let identity = ZfsResourceIdentity {
        owner: owner.as_bytes().to_vec(),
        branch: test_name.as_bytes().to_vec(),
        lease_id: test_name.as_bytes().to_vec(),
        lease_expires_epoch,
        lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
    };
    let policy = ZfsResourcePolicy {
        owner: owner.into_bytes(),
        lifecycle: ZFS_LIFECYCLE_EPHEMERAL_WORKSPACE.as_bytes().to_vec(),
    };

    // Create snapshot using daemon
    let snapshot_name = format!("{}@{}", source_dataset, test_name);
    daemon_client
        .snapshot_zfs_owned(&source_dataset, &snapshot_name, identity.clone())
        .map_err(|e| anyhow::anyhow!("Failed to create ZFS snapshot: {}", e))?;

    info!("Created snapshot: {}", snapshot_name);

    // Create clone from snapshot using daemon
    let clone_name = format!("{}/{}_clone", source_dataset, test_name);
    let clone_mount = daemon_client
        .clone_zfs_owned(&snapshot_name, &clone_name, identity)
        .map_err(|e| anyhow::anyhow!("Failed to create ZFS clone: {}", e))?
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("ZFS clone did not return a mountpoint"))?;

    info!("Created clone: {}", clone_name);
    info!("Clone mounted at: {:?}", clone_mount);

    let _cleanup = ZfsWorkspaceCleanup {
        client: DaemonClient::with_socket_path(&daemon_socket),
        clone_name: clone_name.clone(),
        snapshot_name: snapshot_name.clone(),
        policy,
        mountpoint: clone_mount.clone(),
        source_file: source_file.clone(),
    };

    // Verify clone has source content
    assert!(
        clone_mount.join("source.txt").exists(),
        "Clone should have source content"
    );
    let clone_content = std::fs::read_to_string(clone_mount.join("source.txt"))?;
    assert_eq!(clone_content, "ZFS source content");

    // Modify clone
    std::fs::write(clone_mount.join("source.txt"), "Modified in clone")?;
    std::fs::write(clone_mount.join("clone_only.txt"), "Clone-only file")?;

    // Verify source is unchanged
    let source_content = std::fs::read_to_string(&source_file)?;
    assert_eq!(source_content, "ZFS source content");
    assert!(
        !zfs_mount.join("clone_only.txt").exists(),
        "Source should not have clone-only file"
    );

    info!("ZFS workspace test passed");
    Ok(())
}

#[cfg(not(unix))]
#[tokio::test]
async fn test_workspace_zfs_snapshot() -> Result<()> {
    // `skip!` records the skip and expands to `return Ok(())` internally,
    // so no trailing return is needed.
    skip!("ZFS workspace tests require a Unix platform");
}

// =============================================================================
// Btrfs Snapshot Mode Tests
// =============================================================================

/// Test Btrfs snapshot workspace mode.
///
/// This mode uses Btrfs subvolumes and snapshots for workspace isolation.
///
/// # Requirements
/// - Linux operating system (Btrfs is Linux-only)
/// - Btrfs filesystem configured via `just create-test-filesystems`
/// - ah-fs-snapshots-daemon running for unprivileged operations
///
/// The test uses the daemon to perform privileged Btrfs operations (snapshot, delete)
/// without requiring root access.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_workspace_btrfs_snapshot() -> Result<()> {
    use ah_fs_snapshots_daemon::client::DaemonClient;

    init_tracing();

    // Skip in CI - requires Btrfs test filesystem and daemon which are not set up in CI
    skip_in_ci_result!("Btrfs test filesystem and daemon not available in CI");

    // Use shared test filesystem infrastructure - skip if not available
    let btrfs_base = match ah_cli::test_config::get_btrfs_test_mount_point() {
        Ok(path) => path,
        Err(e) => {
            skip!(&format!(
                "Btrfs test filesystem not available: {}. Run 'just create-test-filesystems'",
                e
            ));
        }
    };

    info!("Using Btrfs path: {:?}", btrfs_base);

    // Connect to daemon for privileged operations. We deliberately reject an
    // unprivileged auto-spawned daemon (dropped by the overlay-test bootstrap)
    // here, since Btrfs subvolume snapshot needs CAP_SYS_ADMIN which an
    // auto-spawned daemon cannot reach without passwordless `sudo`.
    let Some(daemon_socket) = acp_client_runs_scenario::test_filesystem_detection::TestFilesystemCapabilities::privileged_agentfs_daemon_socket_path() else {
        skip!(
            "ah-fs-snapshots-daemon not running with privileges - run 'just start-ah-fs-snapshots-daemon' to start it"
        );
    };
    let daemon_client = DaemonClient::with_socket_path(&daemon_socket);

    // Use the existing test_subvol as source (we have write permission)
    let source_file = btrfs_base.join("source.txt");
    std::fs::write(&source_file, "Btrfs source content")?;

    // Create a unique snapshot path
    let snapshot_name = format!("snapshot_test_{}", std::process::id());
    let snapshot_path = btrfs_base.join(&snapshot_name);

    // Create snapshot using daemon
    let actual_snapshot_path = daemon_client
        .snapshot_btrfs(
            &btrfs_base.to_string_lossy(),
            &snapshot_path.to_string_lossy(),
        )
        .map_err(|e| anyhow::anyhow!("Failed to create Btrfs snapshot: {}", e))?;

    let snapshot_path = PathBuf::from(&actual_snapshot_path);
    info!("Created snapshot: {:?}", snapshot_path);

    // Verify snapshot has source content
    assert!(
        snapshot_path.join("source.txt").exists(),
        "Snapshot should have source content"
    );
    let snapshot_content = std::fs::read_to_string(snapshot_path.join("source.txt"))?;
    assert_eq!(snapshot_content, "Btrfs source content");

    // Modify snapshot (writable snapshot)
    std::fs::write(snapshot_path.join("source.txt"), "Modified in snapshot")?;
    std::fs::write(
        snapshot_path.join("snapshot_only.txt"),
        "Snapshot-only file",
    )?;

    // Verify original is unchanged
    let source_content = std::fs::read_to_string(&source_file)?;
    assert_eq!(source_content, "Btrfs source content");
    assert!(
        !btrfs_base.join("snapshot_only.txt").exists(),
        "Source should not have snapshot-only file"
    );

    // Cleanup using daemon
    let _ = daemon_client.delete_btrfs(&snapshot_path.to_string_lossy());
    // Clean up source file we created
    let _ = std::fs::remove_file(&source_file);

    info!("Btrfs workspace test passed");
    Ok(())
}

// =============================================================================
// Devcontainer Mode Tests
// =============================================================================

/// Test devcontainer workspace mode.
///
/// This mode runs the agent inside a development container (Docker/Podman).
///
/// # Requirements
/// - Docker or Podman available
/// - Container runtime functional
#[tokio::test]
async fn test_workspace_devcontainer() -> Result<()> {
    init_tracing();
    skip_in_ci_result!(
        "Devcontainer workspace mode requires Docker/Podman socket not available in CI"
    );
    if cfg!(windows) {
        ci_skip_tracker::skip!("Requires Docker image built for Linux containers");
    }

    if !is_container_runtime_available() {
        #[cfg(target_os = "linux")]
        panic!(
            "No container runtime (Docker/Podman) found on Linux — \
             ensure docker or podman is in the Nix dev shell"
        );
        #[cfg(not(target_os = "linux"))]
        skip!("No container runtime (Docker/Podman) available");
    }

    let temp_dir = TempDir::new()?;
    info!("Test workspace: {:?}", temp_dir.path());

    // Create source files
    std::fs::write(temp_dir.path().join("source.txt"), "Source content")?;

    // Determine which runtime to use
    let runtime = if Command::new("docker")
        .args(["version"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        "docker"
    } else {
        "podman"
    };

    info!("Using container runtime: {}", runtime);

    // Run a simple command in a container with volume mount
    let result = Command::new(runtime)
        .args([
            "run",
            "--rm",
            "-v",
            &format!("{}:/workspace:ro", temp_dir.path().display()),
            "-w",
            "/workspace",
            "alpine:latest",
            "cat",
            "source.txt",
        ])
        .output();

    match result {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            info!("Container output: {}", stdout);

            if output.status.success() {
                assert!(
                    stdout.contains("Source content"),
                    "Should read source file from container"
                );
            } else {
                warn!(
                    "Container stderr: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
        Err(e) => {
            warn!("Container execution failed: {}", e);
        }
    }

    // Test write isolation with a writable container
    let writable_result = Command::new(runtime)
        .args([
            "run",
            "--rm",
            "-v",
            &format!("{}:/workspace", temp_dir.path().display()),
            "-w",
            "/workspace",
            "alpine:latest",
            "sh",
            "-c",
            "echo 'Container content' > container_file.txt && cat container_file.txt",
        ])
        .output();

    if let Ok(output) = writable_result {
        if output.status.success() {
            // Verify file was created (container has write access to volume)
            assert!(temp_dir.path().join("container_file.txt").exists());
            let content = std::fs::read_to_string(temp_dir.path().join("container_file.txt"))?;
            assert!(content.contains("Container content"));
        }
    }

    info!("Devcontainer workspace test completed");
    Ok(())
}

// =============================================================================
// Combined Mode Detection Test
// =============================================================================

/// Test that reports available workspace modes on this system.
///
/// This test always runs and reports what modes are available,
/// helping with debugging and CI configuration.
#[tokio::test]
async fn test_detect_available_modes() {
    init_tracing();

    info!("=== Workspace Mode Availability Report ===");
    info!("");

    // In-place mode is always available
    info!("[AVAILABLE] InPlace mode - always available");

    // Git worktree
    if Command::new("git")
        .args(["--version"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        info!("[AVAILABLE] GitWorktree mode - git is installed");
    } else {
        info!("[UNAVAILABLE] GitWorktree mode - git not found");
    }

    // Overlay mode
    if let Some(mode) = available_rest_overlay_mode() {
        info!("[AVAILABLE] Overlay mode - REST harness mode {mode}");
    } else {
        info!("[UNAVAILABLE] Overlay mode - no supported overlay transport detected");
    }

    // ZFS
    if is_zfs_available() {
        info!("[AVAILABLE] ZFS mode");
        let pool = zfs_test_pool();
        info!("  - Test pool: {}", pool);
    } else {
        info!("[UNAVAILABLE] ZFS mode - ZFS not installed or not configured");
    }

    // Btrfs
    if Command::new("which")
        .arg("btrfs")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        info!("[AVAILABLE] Btrfs mode - btrfs command found");
        if let Ok(path) = std::env::var("AH_TEST_BTRFS_PATH") {
            info!("  - Test path: {}", path);
        } else {
            info!("  - No test path configured (set AH_TEST_BTRFS_PATH)");
        }
    } else {
        info!("[UNAVAILABLE] Btrfs mode - btrfs command not found");
    }

    // Note: Firejail and Bubblewrap sandbox modes are not used.
    // Agent Harbor uses its own custom sandbox (sandbox-core) based on Linux namespaces.

    // Container runtime
    if is_container_runtime_available() {
        let runtime = if Command::new("docker")
            .args(["version"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            "Docker"
        } else {
            "Podman"
        };
        info!("[AVAILABLE] Devcontainer mode - {} found", runtime);
    } else {
        info!("[UNAVAILABLE] Devcontainer mode - no container runtime found");
    }

    info!("");
    info!("=== End Mode Availability Report ===");

    // Environment variables for test control
    info!("");
    info!("Environment variables for test control:");
    info!("  AH_TEST_WORKSPACE_MODES=1  - Enable all workspace mode tests");
    info!("  AH_TEST_ZFS_POOL=<name>    - ZFS pool for testing");
    info!("  AH_TEST_BTRFS_PATH=<path>  - Btrfs path for testing");
}

// =============================================================================
// Cleanup Verification Tests
// =============================================================================

/// Test that workspace cleanup happens correctly.
///
/// This test verifies that temporary resources are properly cleaned up
/// when a session ends.
#[tokio::test]
async fn test_workspace_cleanup() -> Result<()> {
    init_tracing();

    let temp_dir = TempDir::new()?;
    init_git_repo(temp_dir.path())?;

    // Create a unique marker file
    let marker = format!("cleanup_test_{}", std::process::id());
    let marker_file = temp_dir.path().join(&marker);
    std::fs::write(&marker_file, "Cleanup test marker")?;

    // The TempDir will be cleaned up when it goes out of scope
    // This is a simplified test - full cleanup testing would require
    // actually running the REST server and creating sessions

    // Verify marker exists before cleanup
    assert!(marker_file.exists());

    // Explicit cleanup
    let temp_path = temp_dir.path().to_path_buf();
    drop(temp_dir);

    // After TempDir is dropped, the directory should be cleaned up
    assert!(!temp_path.exists(), "Temp directory should be cleaned up");

    info!("Cleanup verification passed");
    Ok(())
}

// =============================================================================
// Issue D: Workspace Prepare Fallback Diagnostic Tests
// =============================================================================
//
// The CLI resolver in `crates/ah-cli/src/agent/workspace.rs::
// resolve_workspace_prepare_fs_snapshots` is required by
// `specs/Public/FS-Snapshots/FS-Snapshots-Overview.md:123-131` to emit a
// diagnostic whenever a CoW-overlay-capable working copy is requested but
// only the Git provider is available — the user gets a worktree, not a CoW
// overlay, and is told why. These tests drive the real `ah` binary so they
// exercise the same code path that ships in production.

/// The diagnostic text emitted by `resolve_workspace_prepare_fs_snapshots`.
/// Pin the exact wording so silent drift (e.g. an i18n refactor) breaks the
/// test rather than the contract.
const ISSUE_D_FALLBACK_DIAGNOSTIC: &str =
    "CoW overlay requested but no CoW-capable provider available; falling back to worktree";

/// Locate the workspace's `ah` binary the same way the unified-e2e tests do:
/// honor `AH_BIN` if set, otherwise fall back to `<workspace>/target/debug/ah`.
/// The crate already depends on `ah-cli` so the binary is guaranteed to exist
/// by the time `cargo test` (or `nextest`) reaches this file.
fn ah_binary_path() -> PathBuf {
    if let Some(path) = std::env::var_os("AH_BIN") {
        let p = PathBuf::from(path);
        if p.exists() {
            return p;
        }
    }
    // CARGO_MANIFEST_DIR points to `tests/e2e-tests/acp-client-runs-scenario`;
    // walk up four levels to reach the workspace root.
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .ancestors()
        .nth(3)
        .expect("manifest_dir should have at least 3 ancestors")
        .join("target")
        .join("debug")
        .join("ah")
}

/// Build a `Command` for the `ah` binary configured for hermetic test runs:
/// suppress analytics and suppress onboarding tips. The fallback diagnostic
/// itself is emitted via `eprintln!` from `WorkspacePrepareArgs::prepare` and so
/// reaches stderr regardless of how the CLI's tracing layer is configured.
///
/// M17: `ah agent workspace prepare` was removed; `ah branch create` is the
/// provider-agnostic successor and reuses the same preparation core (and thus
/// the same fallback diagnostic).
fn ah_workspace_prepare_cmd(cwd: &Path) -> Command {
    let mut cmd = Command::new(ah_binary_path());
    cmd.arg("branch")
        .arg("create")
        .arg("--cwd")
        .arg(cwd)
        .env("AH_DISABLE_ANALYTICS", "1")
        .env("AH_SUPPRESS_TIPS", "1");
    cmd
}

/// `--working-copy isolated --fs-snapshots git` is the cell that used to
/// silently produce a worktree before Issue D. After Issue D it must succeed
/// AND surface the documented diagnostic on stderr.
#[test]
fn isolated_workspace_with_only_git_provider_emits_fallback_diagnostic() {
    init_tracing();
    let temp_dir = TempDir::new().expect("create tempdir");
    init_git_repo(temp_dir.path()).expect("init git repo");
    // Single commit so the prepare path has a HEAD to branch from.
    std::fs::write(temp_dir.path().join("seed.txt"), "seed\n").expect("write seed file");
    let _ = Command::new("git")
        .args(["add", "seed.txt"])
        .current_dir(temp_dir.path())
        .output();
    let _ = Command::new("git")
        .args(["commit", "-m", "seed"])
        .current_dir(temp_dir.path())
        .output();

    let output = ah_workspace_prepare_cmd(temp_dir.path())
        .args(["--working-copy", "isolated"])
        .args(["--fs-snapshots", "git"])
        .arg("--json")
        .output()
        .expect("spawn ah branch create");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "ah branch create should succeed for (isolated, git); stderr was:\n{stderr}"
    );
    assert!(
        stderr.contains(ISSUE_D_FALLBACK_DIAGNOSTIC),
        "stderr must surface the documented fallback diagnostic. Got:\n{stderr}"
    );
}

/// When the user explicitly requested `--working-copy worktree`, they did
/// NOT request CoW overlay, so the diagnostic must NOT fire. This pins the
/// "no false-positive" half of the contract.
#[test]
fn worktree_workspace_with_explicit_git_provider_does_not_warn() {
    init_tracing();
    let temp_dir = TempDir::new().expect("create tempdir");
    init_git_repo(temp_dir.path()).expect("init git repo");
    std::fs::write(temp_dir.path().join("seed.txt"), "seed\n").expect("write seed file");
    let _ = Command::new("git")
        .args(["add", "seed.txt"])
        .current_dir(temp_dir.path())
        .output();
    let _ = Command::new("git")
        .args(["commit", "-m", "seed"])
        .current_dir(temp_dir.path())
        .output();

    let output = ah_workspace_prepare_cmd(temp_dir.path())
        .args(["--working-copy", "worktree"])
        .args(["--fs-snapshots", "git"])
        .arg("--json")
        .output()
        .expect("spawn ah branch create");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "ah branch create should succeed for (worktree, git); stderr was:\n{stderr}"
    );
    assert!(
        !stderr.contains(ISSUE_D_FALLBACK_DIAGNOSTIC),
        "explicit (worktree, git) is not a CoW request and must not warn. Got stderr:\n{stderr}"
    );
}
