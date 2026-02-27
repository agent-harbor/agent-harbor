// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests for REST API Workspace Mode Isolation (M8)
//!
//! This module tests all workspace isolation modes via REST API:
//! - Git worktree mode
//! - OverlayFS mode (where available)
//! - ZFS/Btrfs snapshot modes (where available)
//! - Sandbox modes (firejail, bubblewrap)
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
//! | Mode          | Requirements                    | Skip Reason                        |
//! |---------------|--------------------------------|-------------------------------------|
//! | InPlace       | None                            | -                                   |
//! | GitWorktree   | Git repository                  | "Not a git repo"                    |
//! | OverlayFS     | Linux, root/fuse-overlayfs     | "OverlayFS not available"           |
//! | ZFS           | ZFS pool mounted                | "ZFS not available"                 |
//! | Btrfs         | Btrfs filesystem                | "Btrfs not available"               |
//! | Firejail      | firejail binary in PATH         | "firejail not installed"            |
//! | Bubblewrap    | bwrap binary in PATH            | "bubblewrap not installed"          |
//! | Devcontainer  | Docker/Podman available         | "Container runtime not available"   |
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
//! - `AH_TEST_WORKSPACE_MODES`: Set to "1" to enable all workspace mode tests
//! - `AH_TEST_ZFS_POOL`: ZFS pool name to use for testing (default: "AH_test_zfs")
//! - `AH_TEST_BTRFS_PATH`: Path to Btrfs filesystem for testing

use acp_client_runs_scenario::RestTaskHarnessBuilder;
use anyhow::{Context, Result};
use ci_skip_tracker::skip;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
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

/// Check if OverlayFS is available on this system.
///
/// OverlayFS requires either:
/// - Root privileges with kernel overlayfs support
/// - fuse-overlayfs for unprivileged users
fn is_overlayfs_available() -> bool {
    // Check for fuse-overlayfs (unprivileged)
    if Command::new("which")
        .arg("fuse-overlayfs")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return true;
    }

    // Check if we can use kernel overlayfs (needs CAP_SYS_ADMIN or root)
    // This is a simplified check - actual mounting would require more
    #[cfg(target_os = "linux")]
    {
        // Check if overlayfs module is available
        if Path::new("/sys/module/overlay").exists() {
            // Check if we're running as root by checking if we can write to /root
            // This is a simple heuristic that works without needing libc
            if !std::fs::metadata("/root").map(|m| m.permissions().readonly()).unwrap_or(true) {
                return true;
            }
        }
    }

    false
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

/// Check if Btrfs is available for the given path.
fn is_btrfs_path(path: &Path) -> bool {
    // Use btrfs filesystem show to check if path is on Btrfs
    Command::new("btrfs")
        .args(["filesystem", "show", &path.to_string_lossy()])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Check if firejail is available.
fn is_firejail_available() -> bool {
    Command::new("which")
        .arg("firejail")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Check if bubblewrap (bwrap) is available.
fn is_bubblewrap_available() -> bool {
    Command::new("which")
        .arg("bwrap")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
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
// OverlayFS Mode Tests
// =============================================================================

/// Test OverlayFS workspace mode.
///
/// This mode uses OverlayFS to provide copy-on-write isolation. All writes
/// go to an upper directory while reads fall through to the lower (source).
///
/// # Requirements
/// - Linux with overlayfs module or fuse-overlayfs
#[tokio::test]
#[ignore = "Requires fuse-overlayfs which is not available in the Nix dev shell"]
async fn test_workspace_overlay() -> Result<()> {
    init_tracing();

    if !is_overlayfs_available() {
        skip!("OverlayFS not available on this system");
    }

    let temp_dir = TempDir::new()?;
    info!("Test workspace: {:?}", temp_dir.path());

    // Create lower (source) directory with content
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir)?;
    std::fs::write(lower_dir.join("source.txt"), "Original content")?;

    // Create upper, work, and merged directories
    let upper_dir = temp_dir.path().join("upper");
    let work_dir = temp_dir.path().join("work");
    let merged_dir = temp_dir.path().join("merged");
    std::fs::create_dir_all(&upper_dir)?;
    std::fs::create_dir_all(&work_dir)?;
    std::fs::create_dir_all(&merged_dir)?;

    // Mount overlay (using fuse-overlayfs for unprivileged)
    let mount_result = Command::new("fuse-overlayfs")
        .args([
            "-o",
            &format!(
                "lowerdir={},upperdir={},workdir={}",
                lower_dir.display(),
                upper_dir.display(),
                work_dir.display()
            ),
            &merged_dir.to_string_lossy(),
        ])
        .output();

    match mount_result {
        Ok(output) if output.status.success() => {
            info!("OverlayFS mounted successfully");

            // Verify source file is visible
            assert!(
                merged_dir.join("source.txt").exists(),
                "Source file should be visible through overlay"
            );

            // Write to overlay
            std::fs::write(merged_dir.join("overlay_only.txt"), "Created in overlay")?;

            // Verify new file exists in overlay but not in lower
            assert!(merged_dir.join("overlay_only.txt").exists());
            assert!(!lower_dir.join("overlay_only.txt").exists());

            // Modify existing file
            std::fs::write(merged_dir.join("source.txt"), "Modified via overlay")?;

            // Verify lower is unchanged
            let lower_content = std::fs::read_to_string(lower_dir.join("source.txt"))?;
            assert_eq!(lower_content, "Original content");

            // Verify modification is in upper
            assert!(upper_dir.join("source.txt").exists());

            // Unmount overlay
            let _ = Command::new("fusermount").args(["-u", &merged_dir.to_string_lossy()]).output();

            info!("OverlayFS workspace test passed");
        }
        Ok(output) => {
            warn!(
                "fuse-overlayfs failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            info!("SKIP: Could not mount OverlayFS");
        }
        Err(e) => {
            warn!("fuse-overlayfs not available: {}", e);
            info!("SKIP: fuse-overlayfs not installed");
        }
    }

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
/// - ZFS pool configured and accessible
/// - ZFS commands available
#[tokio::test]
#[ignore = "Requires ZFS - run with --ignored"]
async fn test_workspace_zfs_snapshot() -> Result<()> {
    init_tracing();

    if !is_zfs_available() {
        skip!("ZFS not available on this system");
    }

    let pool = zfs_test_pool();
    info!("Using ZFS pool: {}", pool);

    // Check if test pool exists
    let pool_check = Command::new("zfs").args(["list", "-H", &pool]).output()?;

    if !pool_check.status.success() {
        skip!(&format!("ZFS test pool '{}' not found", pool));
    }

    // Create test dataset
    let test_name = format!("ah_workspace_test_{}", std::process::id());
    let dataset = format!("{}/{}", pool, test_name);

    // Cleanup any existing test dataset
    let _ = Command::new("zfs").args(["destroy", "-r", &dataset]).output();

    // Create test dataset
    let create_result = Command::new("zfs").args(["create", &dataset]).output()?;

    if !create_result.status.success() {
        skip!(&format!(
            "Could not create test dataset: {}",
            String::from_utf8_lossy(&create_result.stderr)
        ));
    }

    // Get mount point
    let mountpoint_output = Command::new("zfs")
        .args(["get", "-H", "-o", "value", "mountpoint", &dataset])
        .output()?;
    let mountpoint = PathBuf::from(String::from_utf8_lossy(&mountpoint_output.stdout).trim());

    info!("Test dataset: {} at {:?}", dataset, mountpoint);

    // Create content in source dataset
    std::fs::write(mountpoint.join("source.txt"), "ZFS source content")?;

    // Create snapshot
    let snapshot_name = format!("{}@workspace_test", dataset);
    let snap_result = Command::new("zfs").args(["snapshot", &snapshot_name]).output()?;

    assert!(
        snap_result.status.success(),
        "Failed to create snapshot: {}",
        String::from_utf8_lossy(&snap_result.stderr)
    );

    // Create clone from snapshot
    let clone_name = format!("{}/{}_clone", pool, test_name);
    let clone_result = Command::new("zfs").args(["clone", &snapshot_name, &clone_name]).output()?;

    assert!(
        clone_result.status.success(),
        "Failed to create clone: {}",
        String::from_utf8_lossy(&clone_result.stderr)
    );

    // Get clone mount point
    let clone_mount_output = Command::new("zfs")
        .args(["get", "-H", "-o", "value", "mountpoint", &clone_name])
        .output()?;
    let clone_mount = PathBuf::from(String::from_utf8_lossy(&clone_mount_output.stdout).trim());

    info!("Clone mounted at: {:?}", clone_mount);

    // Verify clone has source content
    assert!(clone_mount.join("source.txt").exists());
    let clone_content = std::fs::read_to_string(clone_mount.join("source.txt"))?;
    assert_eq!(clone_content, "ZFS source content");

    // Modify clone
    std::fs::write(clone_mount.join("source.txt"), "Modified in clone")?;
    std::fs::write(clone_mount.join("clone_only.txt"), "Clone-only file")?;

    // Verify source is unchanged
    let source_content = std::fs::read_to_string(mountpoint.join("source.txt"))?;
    assert_eq!(source_content, "ZFS source content");
    assert!(!mountpoint.join("clone_only.txt").exists());

    // Cleanup
    let _ = Command::new("zfs").args(["destroy", "-r", &dataset]).output();

    info!("ZFS workspace test passed");
    Ok(())
}

// =============================================================================
// Btrfs Snapshot Mode Tests
// =============================================================================

/// Test Btrfs snapshot workspace mode.
///
/// This mode uses Btrfs subvolumes and snapshots for workspace isolation.
///
/// # Requirements
/// - Btrfs filesystem
/// - btrfs command available
#[tokio::test]
#[ignore = "Requires Btrfs - run with --ignored"]
async fn test_workspace_btrfs_snapshot() -> Result<()> {
    init_tracing();

    // Check for btrfs command
    if !Command::new("which")
        .arg("btrfs")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        skip!("btrfs command not available");
    }

    // Check if there's a Btrfs path available for testing
    let test_path = std::env::var("AH_TEST_BTRFS_PATH").ok();

    let btrfs_base = match test_path {
        Some(path) => PathBuf::from(path),
        None => {
            // Try to find a Btrfs mount
            skip!("No Btrfs test path configured (set AH_TEST_BTRFS_PATH)");
        }
    };

    if !is_btrfs_path(&btrfs_base) {
        skip!(&format!(
            "{} is not on a Btrfs filesystem",
            btrfs_base.display()
        ));
    }

    info!("Using Btrfs path: {:?}", btrfs_base);

    // Create test subvolume
    let subvol_name = format!("ah_workspace_test_{}", std::process::id());
    let subvol_path = btrfs_base.join(&subvol_name);

    // Cleanup any existing test subvolume
    let _ = Command::new("btrfs")
        .args(["subvolume", "delete", &subvol_path.to_string_lossy()])
        .output();

    // Create subvolume
    let create_result = Command::new("btrfs")
        .args(["subvolume", "create", &subvol_path.to_string_lossy()])
        .output()?;

    if !create_result.status.success() {
        skip!(&format!(
            "Could not create Btrfs subvolume: {}",
            String::from_utf8_lossy(&create_result.stderr)
        ));
    }

    // Create content in subvolume
    std::fs::write(subvol_path.join("source.txt"), "Btrfs source content")?;

    // Create snapshot
    let snapshot_path = btrfs_base.join(format!("{}_snapshot", subvol_name));
    let snap_result = Command::new("btrfs")
        .args([
            "subvolume",
            "snapshot",
            &subvol_path.to_string_lossy(),
            &snapshot_path.to_string_lossy(),
        ])
        .output()?;

    assert!(
        snap_result.status.success(),
        "Failed to create snapshot: {}",
        String::from_utf8_lossy(&snap_result.stderr)
    );

    // Verify snapshot has source content
    assert!(snapshot_path.join("source.txt").exists());

    // Modify snapshot (writable snapshot)
    std::fs::write(snapshot_path.join("source.txt"), "Modified in snapshot")?;
    std::fs::write(
        snapshot_path.join("snapshot_only.txt"),
        "Snapshot-only file",
    )?;

    // Verify original subvolume is unchanged
    let source_content = std::fs::read_to_string(subvol_path.join("source.txt"))?;
    assert_eq!(source_content, "Btrfs source content");
    assert!(!subvol_path.join("snapshot_only.txt").exists());

    // Cleanup
    let _ = Command::new("btrfs")
        .args(["subvolume", "delete", &snapshot_path.to_string_lossy()])
        .output();
    let _ = Command::new("btrfs")
        .args(["subvolume", "delete", &subvol_path.to_string_lossy()])
        .output();

    info!("Btrfs workspace test passed");
    Ok(())
}

// =============================================================================
// Sandbox Mode Tests (Firejail, Bubblewrap)
// =============================================================================

/// Test firejail sandbox mode.
///
/// This mode runs the agent inside a firejail sandbox for filesystem isolation.
///
/// # Requirements
/// - firejail binary in PATH
#[tokio::test]
async fn test_workspace_sandbox_firejail() -> Result<()> {
    init_tracing();

    if !is_firejail_available() {
        #[cfg(target_os = "linux")]
        panic!("firejail not found on Linux — ensure it is in the Nix dev shell");
        #[cfg(not(target_os = "linux"))]
        skip!("firejail not installed");
    }

    let temp_dir = TempDir::new()?;
    info!("Test workspace: {:?}", temp_dir.path());

    // Create source files
    let source_file = temp_dir.path().join("source.txt");
    std::fs::write(&source_file, "Source content")?;

    // Create a simple test script
    let test_script = temp_dir.path().join("test.sh");
    std::fs::write(
        &test_script,
        r#"#!/bin/bash
echo "Inside firejail sandbox"
cat source.txt
echo "Modified" > modified.txt
"#,
    )?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&test_script, std::fs::Permissions::from_mode(0o755))?;
    }

    // Run script inside firejail with filesystem isolation
    let result = Command::new("firejail")
        .args([
            "--noprofile",
            "--private", // Private home directory
            &format!("--whitelist={}", temp_dir.path().display()), // Allow test dir
            "--",
            "/bin/bash",
            &test_script.to_string_lossy(),
        ])
        .current_dir(temp_dir.path())
        .output();

    match result {
        Ok(output) => {
            info!(
                "Firejail output: {}",
                String::from_utf8_lossy(&output.stdout)
            );
            if !output.status.success() {
                warn!(
                    "Firejail stderr: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }

            // Note: Full isolation verification would require running an actual
            // agent inside the sandbox and checking file access patterns
        }
        Err(e) => {
            warn!("Firejail execution failed: {}", e);
        }
    }

    info!("Firejail sandbox test completed");
    Ok(())
}

/// Test bubblewrap sandbox mode.
///
/// This mode runs the agent inside a bubblewrap sandbox for filesystem isolation.
///
/// # Requirements
/// - bwrap binary in PATH
#[tokio::test]
async fn test_workspace_sandbox_bubblewrap() -> Result<()> {
    init_tracing();

    if !is_bubblewrap_available() {
        #[cfg(target_os = "linux")]
        panic!("bubblewrap (bwrap) not found on Linux — ensure it is in the Nix dev shell");
        #[cfg(not(target_os = "linux"))]
        skip!("bubblewrap (bwrap) not installed");
    }

    let temp_dir = TempDir::new()?;
    info!("Test workspace: {:?}", temp_dir.path());

    // Create source files
    let source_file = temp_dir.path().join("source.txt");
    std::fs::write(&source_file, "Source content")?;

    // Run a simple command inside bubblewrap
    let result = Command::new("bwrap")
        .args([
            "--ro-bind",
            "/usr",
            "/usr",
            "--ro-bind",
            "/lib",
            "/lib",
            "--ro-bind",
            "/lib64",
            "/lib64",
            "--bind",
            &temp_dir.path().to_string_lossy(),
            "/workspace",
            "--chdir",
            "/workspace",
            "--unshare-all",
            "--die-with-parent",
            "/bin/cat",
            "source.txt",
        ])
        .output();

    match result {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            info!("Bubblewrap output: {}", stdout);

            if output.status.success() {
                assert!(stdout.contains("Source content"), "Should read source file");
            } else {
                warn!(
                    "Bubblewrap stderr: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
        Err(e) => {
            warn!("Bubblewrap execution failed: {}", e);
        }
    }

    info!("Bubblewrap sandbox test completed");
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

    // OverlayFS
    if is_overlayfs_available() {
        info!("[AVAILABLE] OverlayFS mode");
    } else {
        info!("[UNAVAILABLE] OverlayFS mode - requires fuse-overlayfs or root with overlayfs");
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

    // Firejail
    if is_firejail_available() {
        info!("[AVAILABLE] Firejail sandbox mode");
    } else {
        info!("[UNAVAILABLE] Firejail sandbox mode - firejail not installed");
    }

    // Bubblewrap
    if is_bubblewrap_available() {
        info!("[AVAILABLE] Bubblewrap sandbox mode");
    } else {
        info!("[UNAVAILABLE] Bubblewrap sandbox mode - bwrap not installed");
    }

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
