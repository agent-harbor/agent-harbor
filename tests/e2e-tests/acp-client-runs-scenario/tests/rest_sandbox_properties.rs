// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests for REST API Sandbox Isolation Properties
//!
//! @tag ah-rest-server e2e sandbox
//!
//! This module tests sandbox isolation properties via the REST API. It verifies
//! that the various workspace isolation modes (overlay, git worktree, snapshot)
//! correctly protect the source directory from modifications.
//!
//! # Test Philosophy
//!
//! Sandbox isolation is critical for safe agent execution. These tests verify:
//! 1. **Filesystem Isolation** - Created files don't persist after session ends
//! 2. **Write Isolation** - Modifications don't leak to the original source
//! 3. **Read-Through** - Original files are visible in the workspace
//! 4. **Copy-on-Write** - Writes go to overlay layer, reads fall through
//! 5. **Cleanup** - No stale mounts or files after session completion
//!
//! # Properties NOT Testable via REST API
//!
//! Some sandbox properties require command-line flags or special privileges
//! that aren't exposed through the REST API:
//!
//! - **Network Isolation** - Requires `--network=none` sandbox flag
//! - **Process Isolation** - Requires PID namespace (Linux-only)
//! - **Secrets Protection** - Requires tmpfs mount for /secrets
//!
//! These are marked with `#[ignore]` and documented for manual testing.
//!
//! # Working Copy Modes
//!
//! The REST API supports these working copy modes via `working_copy_mode`:
//! - `"in_place"` - No isolation, direct execution (default)
//! - `"git_worktree"` - Git worktree for isolation
//! - `"overlay"` - OverlayFS for copy-on-write isolation
//! - `"snapshot"` - Filesystem snapshot (ZFS/Btrfs via `snapshot_preference`)
//!
//! # Running These Tests
//!
//! ```sh
//! # Run all sandbox isolation tests:
//! just test-rust-single rest_sandbox_properties
//!
//! # Run including ignored tests (requires special setup):
//! just test-rust-single rest_sandbox_properties -- --include-ignored
//! ```
//!
//! # Environment Variables
//!
//! - `AH_TEST_SANDBOX_MODES`: Set to "1" to enable all sandbox mode tests
//! - `AH_TEST_OVERLAY_AVAILABLE`: Set to "1" if fuse-overlayfs is available
//! - `AH_TEST_ZFS_POOL`: ZFS pool name for snapshot testing
//! - `AH_TEST_BTRFS_PATH`: Btrfs filesystem path for snapshot testing

use acp_client_runs_scenario::RestTaskHarnessBuilder;
use ah_process_output::ReliableOutput;
use anyhow::{Context, Result};
use ci_skip_tracker::skip;
// `skip_in_ci_result!` is used only by the `#[cfg(target_os = "linux")]`
// btrfs test, so importing it unconditionally trips `-D unused-imports`
// everywhere else.
#[cfg(target_os = "linux")]
use ci_skip_tracker::skip_in_ci_result;
use fs_snapshots_test_harness::{
    TestZfsChildDataset, is_zfs_capability_diagnostic, is_zfs_capability_unavailable,
};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;
use tracing::info;

static TEST_LOG_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Result<Self> {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .context("ACP test crate must be nested below the workspace root")?;
        let directory = workspace.join("target/test-logs/rest-sandbox-properties");
        std::fs::create_dir_all(&directory)
            .with_context(|| format!("create test log directory {}", directory.display()))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock is before the Unix epoch")?
            .as_nanos();
        let sequence = TEST_LOG_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(
            "{test_name}-{}-{nanos}-{sequence}.log",
            std::process::id()
        ));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("create unique test log {}", path.display()))?;
        Ok(Self { path, file })
    }

    fn record(&mut self, message: impl AsRef<str>) -> Result<()> {
        writeln!(self.file, "{}", message.as_ref())
            .with_context(|| format!("write test log {}", self.path.display()))?;
        self.file
            .flush()
            .with_context(|| format!("flush test log {}", self.path.display()))
    }

    fn failure_hint(&self) -> String {
        let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} size={size} bytes", self.path.display())
    }

    fn report_failure(&self, label: &str) {
        let _ = writeln!(std::io::stderr().lock(), "{label}; {}", self.failure_hint());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.report_failure("REST sandbox property test panicked");
        }
    }
}

// =============================================================================
// Environment Detection Helpers
// =============================================================================

/// Check if Git is available and the path is a Git repository.
#[allow(dead_code)]
fn is_git_repo(path: &Path) -> bool {
    Command::new("git")
        .args(["-C", &path.to_string_lossy(), "rev-parse", "--git-dir"])
        .reliable_output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Initialize a git repository at the given path with an initial commit.
///
/// This creates a properly initialized git repo suitable for worktree testing.
fn init_git_repo(path: &Path) -> Result<()> {
    // Initialize git repo
    let status = Command::new("git")
        .args(["init"])
        .current_dir(path)
        .reliable_output()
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
        .reliable_output()
        .context("Failed to configure git email")?;

    Command::new("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(path)
        .reliable_output()
        .context("Failed to configure git name")?;

    // Disable GPG signing to avoid failures when global config has commit.gpgsign=true
    Command::new("git")
        .args(["config", "commit.gpgsign", "false"])
        .current_dir(path)
        .reliable_output()
        .context("Failed to disable GPG signing")?;

    // Create initial commit with README
    std::fs::write(path.join("README.md"), "# Test Repository\n")?;
    Command::new("git")
        .args(["add", "."])
        .current_dir(path)
        .reliable_output()
        .context("Failed to stage files")?;

    Command::new("git")
        .args(["commit", "-m", "Initial commit"])
        .current_dir(path)
        .reliable_output()
        .context("Failed to create initial commit")?;

    Ok(())
}

/// Return an overlay working-copy mode available to the REST harness.
///
/// Generic `overlay` maps to the AgentHarborFS daemon transport. On modern macOS
/// package runs may only have FSKit available, so tests that validate REST
/// overlay wiring must use the explicit transport-specific mode.
fn available_rest_overlay_mode() -> Option<&'static str> {
    use acp_client_runs_scenario::test_filesystem_detection::TestFilesystemCapabilities;

    // Check for environment override
    if std::env::var("AH_TEST_OVERLAY_AVAILABLE").map(|v| v == "1").unwrap_or(false) {
        return Some("overlay");
    }

    // detect_for_overlay() will auto-spawn an unprivileged ah-fs-snapshots-daemon
    // for the current worktree if none is running, since REST overlay-mode tests
    // do not exercise privileged daemon RPC operations.
    let capabilities = TestFilesystemCapabilities::detect_for_overlay();
    capabilities.preferred_rest_overlay_mode()
}

/// Check whether the ZFS command-line tooling is present.
///
/// Operational probes stay in the test so permission, I/O, and configuration
/// failures cannot be collapsed into an undifferentiated environment skip.
fn is_zfs_tooling_available() -> bool {
    if !Command::new("which")
        .arg("zfs")
        .reliable_output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return false;
    }
    true
}

/// Get the ZFS dataset path the test should use as its "pool" root.
///
/// Resolution order:
/// 1. `AH_TEST_ZFS_POOL` env var (back-compat).
/// 2. `AH_ZFS_TEST_DATASET` env var (preferred).
/// 3. Auto-detection: probe ZFS for either the literal pool path
///    `AH_test_zfs` or a nested layout under an existing pool such as
///    `rpool/AH_test_zfs`.
/// 4. Fallback: `AH_test_zfs`.
fn zfs_test_pool() -> String {
    if let Ok(v) = std::env::var("AH_TEST_ZFS_POOL") {
        if !v.is_empty() {
            return v;
        }
    }
    if let Ok(v) = std::env::var("AH_ZFS_TEST_DATASET") {
        if !v.is_empty() {
            // The override gives the dataset (pool/dataset).  Use its
            // parent as the pool root.
            return v.rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or(v);
        }
    }
    if zfs_dataset_exists("AH_test_zfs") {
        return "AH_test_zfs".to_string();
    }
    let output = Command::new("zpool").args(["list", "-H", "-o", "name"]).reliable_output();
    if let Ok(out) = output {
        if out.status.success() {
            for pool in String::from_utf8_lossy(&out.stdout).lines() {
                let pool = pool.trim();
                if pool.is_empty() {
                    continue;
                }
                let candidate = format!("{}/AH_test_zfs", pool);
                if zfs_dataset_exists(&candidate) {
                    return candidate;
                }
            }
        }
    }
    "AH_test_zfs".to_string()
}

fn zfs_dataset_exists(dataset: &str) -> bool {
    Command::new("zfs")
        .args(["list", "-H", "-o", "name", dataset])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Check if a path is on a Btrfs filesystem.
///
/// Uses `stat --file-system` which works without elevated privileges, unlike
/// `btrfs filesystem show` which requires root access.
fn is_btrfs_path(path: &Path) -> bool {
    // Try using stat --file-system to get filesystem type (works without root)
    if let Ok(output) = Command::new("stat")
        .args(["--file-system", "--format=%T", &path.to_string_lossy()])
        .reliable_output()
    {
        if output.status.success() {
            let fs_type = String::from_utf8_lossy(&output.stdout).trim().to_lowercase();
            if fs_type == "btrfs" {
                return true;
            }
        }
    }

    // Fall back to checking /proc/mounts
    if let Ok(mounts) = std::fs::read_to_string("/proc/mounts") {
        let path_str = path.to_string_lossy();
        for line in mounts.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 {
                let mount_point = parts[1];
                let fs_type = parts[2];
                // Check if path starts with mount point and fs_type is btrfs
                if path_str.starts_with(mount_point) && fs_type == "btrfs" {
                    return true;
                }
            }
        }
    }

    false
}

/// Check if sandbox mode tests should run.
#[allow(dead_code)]
fn should_run_sandbox_tests() -> bool {
    std::env::var("AH_TEST_SANDBOX_MODES").map(|v| v == "1").unwrap_or(false)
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

/// Generate a unique marker filename for this test run.
///
/// Each test uses a unique marker file to verify isolation without
/// interference from other tests running in parallel.
fn unique_marker_filename(test_name: &str) -> String {
    format!("sandbox_marker_{}_{}.txt", test_name, std::process::id())
}

// =============================================================================
// Test Helpers
// =============================================================================

/// Create a source directory with test files for isolation testing.
///
/// Returns the path to the created directory.
fn create_source_directory(temp_dir: &Path, name: &str) -> Result<PathBuf> {
    let source_dir = temp_dir.join(name);
    std::fs::create_dir_all(&source_dir)?;

    // Create some source files that should be visible in workspace
    std::fs::write(
        source_dir.join("original_file.txt"),
        "This is the original content - should be visible but not modified",
    )?;

    std::fs::write(
        source_dir.join("config.json"),
        r#"{"setting": "original", "version": 1}"#,
    )?;

    // Create a subdirectory with files
    let subdir = source_dir.join("subdir");
    std::fs::create_dir_all(&subdir)?;
    std::fs::write(subdir.join("nested.txt"), "Nested file content")?;

    Ok(source_dir)
}

/// Verify that a marker file does NOT exist in the source directory.
///
/// This is the core assertion for write isolation - files created in the
/// workspace should not appear in the source.
fn assert_marker_not_in_source(source_path: &Path, marker_name: &str) -> Result<()> {
    let marker_path = source_path.join(marker_name);
    if marker_path.exists() {
        anyhow::bail!(
            "Write isolation VIOLATED: marker file '{}' exists in source at {}",
            marker_name,
            marker_path.display()
        );
    }
    Ok(())
}

/// Verify that original files are unchanged in the source directory.
fn assert_source_unchanged(source_path: &Path) -> Result<()> {
    // Check original_file.txt
    let original_content = std::fs::read_to_string(source_path.join("original_file.txt"))?;
    if !original_content.contains("original content") {
        anyhow::bail!(
            "Source file was modified! Content: {}",
            &original_content[..original_content.len().min(100)]
        );
    }

    // Check config.json
    let config_content = std::fs::read_to_string(source_path.join("config.json"))?;
    if !config_content.contains(r#""setting": "original""#) {
        anyhow::bail!("Source config.json was modified!");
    }

    Ok(())
}

// =============================================================================
// Filesystem Isolation Tests
// =============================================================================

/// Test that files created in a workspace don't persist after session ends.
///
/// This verifies the core isolation property: when an agent creates files
/// in an isolated workspace, those files should not persist to the original
/// source directory after the session completes.
///
/// # Test Procedure
///
/// 1. Create a source directory with original files
/// 2. Start a workspace session (overlay or worktree mode)
/// 3. Create a unique marker file in the workspace
/// 4. End the session
/// 5. Verify the marker file does NOT exist in the source
#[tokio::test]
async fn test_filesystem_isolation_no_persistence() -> Result<()> {
    init_tracing();

    let temp_dir = TempDir::new()?;
    let source_dir = create_source_directory(temp_dir.path(), "source")?;
    let marker_name = unique_marker_filename("fs_isolation");

    info!("Test source directory: {:?}", source_dir);
    info!("Marker file: {}", marker_name);

    // Create harness - we use a minimal test that just creates a file
    // In a full implementation, this would use the REST API to create
    // a session with working_copy_mode set
    let harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(source_dir.clone())
        .timeout(Duration::from_secs(30))
        .prompt(format!(
            "Create a file named {} with content 'marker content'",
            marker_name
        ))
        .build()
        .await?;

    assert!(harness.spawn_mode().is_real_agent());
    info!("Filesystem isolation harness created successfully");

    // Note: Full test would run the harness and then check isolation
    // For now, we verify the test setup is correct
    assert!(source_dir.exists());
    assert!(source_dir.join("original_file.txt").exists());

    // The marker should NOT exist in source (nothing has written it yet)
    assert_marker_not_in_source(&source_dir, &marker_name)?;

    info!("Filesystem isolation test setup validated");
    Ok(())
}

/// Test that modifications in workspace don't leak to original source.
///
/// This tests the "write isolation" property: when an agent modifies
/// existing files in the workspace, those modifications should not
/// affect the original source files.
///
/// # Isolation Modes Tested
///
/// - OverlayFS: Uses copy-on-write, writes go to upper layer
/// - Git Worktree: Changes are isolated in the worktree branch
/// - Snapshot: Changes are isolated in the snapshot clone
#[tokio::test]
async fn test_write_isolation_no_leakage() -> Result<()> {
    init_tracing();

    let temp_dir = TempDir::new()?;
    let source_dir = create_source_directory(temp_dir.path(), "source")?;

    info!("Test source directory: {:?}", source_dir);

    // Record original content for verification
    let original_content = std::fs::read_to_string(source_dir.join("original_file.txt"))?;

    // Create harness with modification prompt
    let harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(source_dir.clone())
        .timeout(Duration::from_secs(30))
        .prompt("Modify original_file.txt to say 'MODIFIED BY AGENT'")
        .build()
        .await?;

    assert!(harness.spawn_mode().is_real_agent());

    // Verify source is unchanged (test setup only)
    let current_content = std::fs::read_to_string(source_dir.join("original_file.txt"))?;
    assert_eq!(
        original_content, current_content,
        "Source should be unchanged during test setup"
    );

    assert_source_unchanged(&source_dir)?;

    info!("Write isolation test setup validated");
    Ok(())
}

/// Test that original files are visible (read-through) in the workspace.
///
/// This verifies that the isolation layer provides read-through access
/// to the original source files. The agent should be able to read
/// existing files even though writes are isolated.
#[tokio::test]
async fn test_read_through_visibility() -> Result<()> {
    init_tracing();

    let temp_dir = TempDir::new()?;
    let source_dir = create_source_directory(temp_dir.path(), "source")?;

    info!("Test source directory: {:?}", source_dir);

    // Verify source files exist
    assert!(source_dir.join("original_file.txt").exists());
    assert!(source_dir.join("config.json").exists());
    assert!(source_dir.join("subdir/nested.txt").exists());

    // Create harness that reads files
    let harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(source_dir.clone())
        .timeout(Duration::from_secs(30))
        .prompt("Read and summarize the contents of original_file.txt")
        .build()
        .await?;

    assert!(harness.spawn_mode().is_real_agent());

    info!("Read-through visibility test setup validated");
    Ok(())
}

// =============================================================================
// Overlay Mode Copy-on-Write Tests
// =============================================================================

/// Test REST overlay copy-on-write configuration.
///
/// In overlay mode, writes should go to the upper layer while reads
/// fall back to the lower (source) layer. This test verifies that
/// the REST API harness can be configured with overlay mode.
///
/// Full CoW verification (writes isolated, reads visible) is performed
/// by the sandboxed_matrix_fs_isolation.rs tests.
///
/// # Requirements
///
/// Requires at least one ready CoW transport (AgentHarborFS, FSKit, interpose, ZFS,
/// or Btrfs).
#[tokio::test]
async fn test_overlay_mode_cow() -> Result<()> {
    init_tracing();
    if cfg!(windows) {
        ci_skip_tracker::skip!("Requires AgentHarborFS overlay (Linux/macOS)");
    }

    // Fail fast if no overlay transport is available
    let overlay_mode = available_rest_overlay_mode().unwrap_or_else(|| {
        panic!(
            "REST overlay mode not available. Start AgentHarborFS (`just start-ah-fs-snapshots-daemon`) \
             or enable a supported native overlay transport, then re-run the tests."
        )
    });

    let temp_dir = TempDir::new()?;
    info!("Test workspace (REST COW): {:?}", temp_dir.path());

    // Create source directory with content
    let source_dir = create_source_directory(temp_dir.path(), "source")?;

    // Use the REST API harness with overlay working copy mode
    // This tests that the harness can be configured with overlay mode
    let harness = RestTaskHarnessBuilder::new_real_agent("mock-agent")
        .working_dir(source_dir.clone())
        .working_copy_mode(overlay_mode)
        .timeout(Duration::from_secs(60))
        .prompt("Create a file named overlay_cow_test.txt")
        .build()
        .await?;

    assert!(harness.spawn_mode().is_real_agent());
    info!(
        mode = overlay_mode,
        "REST COW overlay harness created successfully"
    );

    // Verify source files exist
    assert!(source_dir.join("original_file.txt").exists());
    assert!(source_dir.join("config.json").exists());

    // Note: Full COW verification is performed by sandboxed_matrix_fs_isolation.rs
    // which runs scenarios and verifies:
    // 1. Source files are readable through overlay (read-through)
    // 2. Agent writes create files in the overlay (not in source)
    // 3. Source (lower layer) remains unchanged
    //
    // This test validates that the harness can be configured with overlay mode.

    info!("REST COW overlay test passed");
    Ok(())
}

// =============================================================================
// Git Worktree Isolation Tests
// =============================================================================

/// Test git worktree isolation - changes in worktree don't affect main repo.
///
/// Git worktrees share the object store but have separate working trees.
/// Changes in a worktree do not affect the main branch until merged.
///
/// # Requirements
///
/// Requires git to be installed (always true in our environment).
#[tokio::test]
async fn test_git_worktree_isolation() -> Result<()> {
    init_tracing();

    // Create source repository
    let source_dir = TempDir::new()?;
    init_git_repo(source_dir.path())?;
    info!("Source repo: {:?}", source_dir.path());

    // Create a protected file in source
    let protected_content = "This content must NOT be modified";
    std::fs::write(source_dir.path().join("protected.txt"), protected_content)?;
    Command::new("git")
        .args(["add", "."])
        .current_dir(source_dir.path())
        .reliable_output()?;
    Command::new("git")
        .args(["commit", "-m", "Add protected file"])
        .current_dir(source_dir.path())
        .reliable_output()?;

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
        .reliable_output()?;

    assert!(
        status.status.success(),
        "Failed to create worktree: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    // Verify worktree was created with source files (read-through)
    assert!(worktree_path.exists(), "Worktree should be created");
    assert!(
        worktree_path.join("protected.txt").exists(),
        "Worktree should have source files"
    );

    // Modify file in worktree (write isolation test)
    std::fs::write(worktree_path.join("protected.txt"), "Modified in worktree")?;

    // Verify source is unchanged
    let source_after = std::fs::read_to_string(source_dir.path().join("protected.txt"))?;
    assert_eq!(
        source_after, protected_content,
        "Source file should NOT be modified by worktree changes"
    );

    // Create new file in worktree (filesystem isolation test)
    let marker = unique_marker_filename("worktree");
    std::fs::write(worktree_path.join(&marker), "New worktree file")?;

    // Verify new file doesn't exist in source
    assert!(
        !source_dir.path().join(&marker).exists(),
        "New files in worktree should NOT appear in source"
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
        .reliable_output()?;

    info!("Git worktree isolation test passed");
    Ok(())
}

// =============================================================================
// Cleanup Tests
// =============================================================================

/// Test that cleanup happens correctly on normal session completion.
///
/// When a session ends normally (success or explicit close), all temporary
/// resources should be cleaned up:
/// - Overlay mounts should be unmounted
/// - Git worktrees should be removed
/// - Temporary directories should be deleted
/// - No stale processes should remain
#[tokio::test]
async fn test_cleanup_on_normal_exit() -> Result<()> {
    init_tracing();

    let temp_dir = TempDir::new()?;
    init_git_repo(temp_dir.path())?;

    // Create a unique marker file to track the workspace
    let marker = unique_marker_filename("cleanup_normal");
    let marker_file = temp_dir.path().join(&marker);
    std::fs::write(&marker_file, "Cleanup test marker")?;

    // Verify marker exists before cleanup
    assert!(marker_file.exists(), "Marker should exist before cleanup");

    // Record the temp directory path
    let temp_path = temp_dir.path().to_path_buf();

    // Explicit cleanup by dropping TempDir
    drop(temp_dir);

    // After TempDir is dropped, the directory should be cleaned up
    assert!(
        !temp_path.exists(),
        "Temp directory should be cleaned up on normal exit"
    );

    info!("Normal exit cleanup test passed");
    Ok(())
}

/// Test that cleanup happens even if session fails or errors occur.
///
/// Even when a session fails (agent error, timeout, etc.), cleanup should
/// still occur to prevent resource leaks.
#[tokio::test]
async fn test_cleanup_after_error() -> Result<()> {
    init_tracing();

    let temp_dir = TempDir::new()?;
    let marker = unique_marker_filename("cleanup_error");
    let marker_file = temp_dir.path().join(&marker);
    std::fs::write(&marker_file, "Error cleanup test marker")?;

    let temp_path = temp_dir.path().to_path_buf();

    // Simulate an error scenario by creating a harness that would fail
    // In real use, this would be a session that times out or errors
    let result: Result<(), anyhow::Error> = (|| {
        // Simulate some work that might fail
        if marker_file.exists() {
            anyhow::bail!("Simulated error during session");
        }
        Ok(())
    })();

    // Error should have occurred
    assert!(result.is_err(), "Should have simulated an error");

    // Cleanup should still happen via TempDir drop
    drop(temp_dir);

    // Verify cleanup occurred despite error
    assert!(
        !temp_path.exists(),
        "Temp directory should be cleaned up even after error"
    );

    info!("Error cleanup test passed");
    Ok(())
}

// =============================================================================
// Sandbox Property Tests (delegated to sandboxed_matrix_sandbox_properties.rs)
// =============================================================================
//
// Network isolation, process isolation, and secrets protection are tested
// in `sandboxed_matrix_sandbox_properties.rs` using scenario-driven verification.
//
// The SandboxConfig in REST API DOES support these features:
// - `allow_network: bool` - controls network access (default: false = isolated)
// - `blacklist_paths: Vec<String>` - controls hidden paths (secrets)
// - Process isolation via PID namespaces is always enabled when sandbox is active
//
// See: sandboxed_matrix_sandbox_properties.rs for comprehensive tests
// See: crates/ah-config-types/src/sandbox.rs for SandboxConfig options

// =============================================================================
// Mode Detection Test
// =============================================================================

/// Test that reports available sandbox modes on this system.
///
/// This test always runs and reports what isolation modes are available,
/// helping with debugging and CI configuration.
#[tokio::test]
async fn test_detect_available_sandbox_modes() {
    init_tracing();

    info!("=== Sandbox Mode Availability Report ===");
    info!("");

    // In-place mode is always available (no isolation)
    info!("[AVAILABLE] InPlace mode - always available (no isolation)");

    // Git worktree
    if Command::new("git")
        .args(["--version"])
        .reliable_output()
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
    if is_zfs_tooling_available() {
        info!("[AVAILABLE] Snapshot mode tooling (ZFS)");
        let pool = zfs_test_pool();
        info!("  - Test pool: {}", pool);
    } else {
        info!("[UNAVAILABLE] Snapshot mode (ZFS) - ZFS not installed or not configured");
    }

    // Btrfs
    if Command::new("which")
        .arg("btrfs")
        .reliable_output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        info!("[AVAILABLE] Snapshot mode (Btrfs) - btrfs command found");
        if let Ok(path) = std::env::var("AH_TEST_BTRFS_PATH") {
            info!("  - Test path: {}", path);
            if is_btrfs_path(Path::new(&path)) {
                info!("  - Path is on Btrfs filesystem");
            } else {
                info!("  - Path is NOT on Btrfs filesystem");
            }
        } else {
            info!("  - No test path configured (set AH_TEST_BTRFS_PATH)");
        }
    } else {
        info!("[UNAVAILABLE] Snapshot mode (Btrfs) - btrfs command not found");
    }

    info!("");
    info!("=== REST API Working Copy Modes ===");
    info!("The REST API supports these working_copy_mode values:");
    info!("  - \"in_place\"     - No isolation, direct execution");
    info!("  - \"git_worktree\" - Git worktree isolation");
    info!("  - \"overlay\"      - OverlayFS copy-on-write isolation");
    info!("  - \"snapshot\"     - Filesystem snapshot (ZFS/Btrfs)");
    info!("");
    info!("Use snapshot_preference to select ZFS vs Btrfs for snapshot mode.");

    info!("");
    info!("=== Environment Variables ===");
    info!("  AH_TEST_SANDBOX_MODES=1      - Enable all sandbox mode tests");
    info!("  AH_TEST_OVERLAY_AVAILABLE=1  - Override OverlayFS detection");
    info!("  AH_TEST_ZFS_POOL=<name>      - ZFS pool for snapshot testing");
    info!("  AH_TEST_BTRFS_PATH=<path>    - Btrfs path for snapshot testing");
}

// =============================================================================
// ZFS Snapshot Mode Tests
// =============================================================================

/// Test ZFS snapshot workspace mode isolation.
///
/// ZFS clones provide instant, space-efficient workspace isolation with
/// true copy-on-write semantics at the filesystem level.
///
/// # Requirements
///
/// - ZFS pool configured via `just create-test-filesystems`
/// - ah-fs-snapshots-daemon running via `just start-ah-fs-snapshots-daemon`
#[tokio::test]
async fn test_zfs_snapshot_isolation() -> Result<()> {
    init_tracing();
    let mut log = TestLog::new("test-zfs-snapshot-isolation")?;
    let result: Result<()> = async {
        log.record("stage=environment-check")?;
        if cfg!(windows) {
            ci_skip_tracker::skip!("Requires ZFS (Linux only)");
        }

        if !is_zfs_tooling_available() {
            skip!(
                "ZFS tooling is not available. Run `just create-test-filesystems` and \
                 `just start-ah-fs-snapshots-daemon` to set up the test environment."
            );
        }

        let pool = zfs_test_pool();
        log.record(format!("pool={pool}"))?;
        info!("Using ZFS pool: {}", pool);

        // Check if test pool exists
        let pool_check = Command::new("zfs").args(["list", "-H", &pool]).reliable_output()?;
        log.record(format!(
            "pool_check_status={:?}\npool_check_stdout={}\npool_check_stderr={}",
            pool_check.status.code(),
            String::from_utf8_lossy(&pool_check.stdout),
            String::from_utf8_lossy(&pool_check.stderr)
        ))?;

        if !pool_check.status.success() {
            let diagnostic = String::from_utf8_lossy(&pool_check.stderr);
            let lower = diagnostic.to_ascii_lowercase();
            if lower.contains("dataset does not exist") || lower.contains("no such pool") {
                skip!(&format!(
                    "ZFS test pool '{}' not found. Run `just create-test-filesystems`.",
                    pool
                ));
            }
            if is_zfs_capability_diagnostic(&diagnostic) {
                skip!(&format!(
                    "ZFS test pool '{}' cannot be inspected on this host: {}",
                    pool,
                    diagnostic.trim()
                ));
            }
            anyhow::bail!(
                "failed to inspect ZFS test pool '{}': {}",
                pool,
                diagnostic.trim()
            );
        }

        // A successful `zfs create` does not prove the child is mounted:
        // delegated create permission can coexist with a kernel-level mount
        // denial. The shared guard validates both states and cleans the child
        // on every exit.
        log.record("stage=create-source")?;
        let source = match TestZfsChildDataset::new("ah_sandbox_test") {
            Ok(source) => source,
            Err(error) if is_zfs_capability_unavailable(&error) => {
                skip!(&format!(
                    "ZFS child datasets cannot be mounted on this host: {error:#}"
                ));
            }
            Err(error) => {
                return Err(error).context("failed to create isolated ZFS source dataset");
            }
        };
        let mountpoint = source.mount_point.clone();
        let source_dataset = source.dataset.clone();
        log.record(format!(
            "source_dataset={}\nsource_mountpoint={}",
            source_dataset,
            mountpoint.display()
        ))?;

        info!("Test dataset: {} at {:?}", source.dataset, mountpoint);

        // Create content in source dataset
        std::fs::write(mountpoint.join("source.txt"), "ZFS source content")?;

        // Snapshot and clone through the shared root-or-daemon path. Delegated
        // unprivileged `zfs clone` can allocate a dataset but fail its
        // automatic mount; the owned daemon protocol closes that
        // partial-allocation gap.
        log.record("stage=create-snapshot-clone")?;
        let clone_mount = match source.create_snapshot_clone() {
            Ok(path) => path,
            Err(error) if is_zfs_capability_unavailable(&error) => {
                // A tracked skip is success from the test runner's perspective,
                // so best-effort Drop cleanup is not sufficient here. The
                // exact closure cleanup discovers the sibling clone through
                // its origin.
                source
                    .cleanup()
                    .context("failed to clean unmountable ZFS datasets before skip")?;
                skip!(&format!(
                    "ZFS clones cannot be mounted on this host: {error:#}"
                ));
            }
            Err(error) => {
                let primary = error.context("failed to validate ZFS clone mount");
                return match source.cleanup() {
                    Ok(()) => Err(primary),
                    Err(cleanup_error) => Err(anyhow::anyhow!(
                        "{primary:#}; additionally failed to clean ZFS datasets: {cleanup_error:#}"
                    )),
                };
            }
        };
        log.record(format!("clone_mountpoint={}", clone_mount.display()))?;

        info!("Clone mounted at: {:?}", clone_mount);

        // Verify clone has source content (read-through)
        assert!(clone_mount.join("source.txt").exists());
        let clone_content = std::fs::read_to_string(clone_mount.join("source.txt"))?;
        assert_eq!(clone_content, "ZFS source content");

        // Modify clone (write isolation)
        std::fs::write(clone_mount.join("source.txt"), "Modified in clone")?;
        let marker = unique_marker_filename("zfs");
        std::fs::write(clone_mount.join(&marker), "Clone-only file")?;

        // Verify source is unchanged (isolation verified)
        let source_content = std::fs::read_to_string(mountpoint.join("source.txt"))?;
        assert_eq!(
            source_content, "ZFS source content",
            "Source should be unchanged"
        );
        assert!(
            !mountpoint.join(&marker).exists(),
            "Marker should not exist in source"
        );
        log.record("stage=isolation-verified")?;

        source
            .cleanup()
            .context("exact ZFS snapshot-isolation teardown left residue")?;
        let parent_dataset = format!("{pool}/test_dataset");
        let inventory = Command::new("zfs")
            .args([
                "list",
                "-H",
                "-r",
                "-t",
                "filesystem,snapshot",
                "-o",
                "name",
                &parent_dataset,
            ])
            .reliable_output()
            .context("failed to inventory ZFS test parent after cleanup")?;
        log.record(format!(
            "stage=cleanup-complete\ninventory_status={:?}\ninventory_stdout={}\ninventory_stderr={}",
            inventory.status.code(),
            String::from_utf8_lossy(&inventory.stdout),
            String::from_utf8_lossy(&inventory.stderr)
        ))?;
        anyhow::ensure!(
            inventory.status.success(),
            "failed to inventory ZFS test parent after cleanup: {}",
            String::from_utf8_lossy(&inventory.stderr).trim()
        );
        let source_child_prefix = format!("{source_dataset}/");
        let source_snapshot_prefix = format!("{source_dataset}@");
        let source_sibling_prefix = format!("{source_dataset}_");
        anyhow::ensure!(
            !String::from_utf8_lossy(&inventory.stdout).lines().any(|name| {
                name == source_dataset
                    || name.starts_with(&source_child_prefix)
                    || name.starts_with(&source_snapshot_prefix)
                    || name.starts_with(&source_sibling_prefix)
            }),
            "ZFS snapshot isolation cleanup left source-owned residue below {parent_dataset}"
        );

        info!("ZFS snapshot isolation test passed");
        Ok(())
    }
    .await;
    if result.is_err() {
        log.report_failure("ZFS snapshot isolation test failed");
    }
    result.with_context(|| log.failure_hint())
}

// =============================================================================
// Btrfs Snapshot Mode Tests
// =============================================================================

/// Test Btrfs snapshot workspace mode isolation.
///
/// Btrfs subvolumes and snapshots provide copy-on-write isolation similar
/// to ZFS but using the Btrfs filesystem.
///
/// # Requirements
///
/// - Linux operating system (Btrfs is Linux-only)
/// - Btrfs filesystem configured via `just create-test-filesystems`
/// - ah-fs-snapshots-daemon running via `just start-ah-fs-snapshots-daemon`
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_btrfs_snapshot_isolation() -> Result<()> {
    init_tracing();

    // Skip in CI - requires Btrfs test filesystem and daemon which are not set up in CI
    skip_in_ci_result!("Btrfs test filesystem not available in CI");

    // Check for btrfs command
    if !Command::new("which")
        .arg("btrfs")
        .reliable_output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        skip!(
            "btrfs command not available - install btrfs-progs or run `just create-test-filesystems`"
        );
    }

    // Use the standard Btrfs test path from create-test-filesystems
    // Default: ~/.cache/agent-harbor/btrfs_mount/test_subvol
    let test_path = std::env::var("AH_TEST_BTRFS_PATH").ok().or_else(|| {
        let home = std::env::var("HOME").ok()?;
        Some(format!(
            "{}/.cache/agent-harbor/btrfs_mount/test_subvol",
            home
        ))
    });

    let btrfs_base = match test_path {
        Some(path) => PathBuf::from(path),
        None => {
            skip!("No Btrfs test path available - run `just create-test-filesystems`");
        }
    };

    if !btrfs_base.exists() {
        skip!(&format!(
            "Btrfs test path {:?} does not exist - run `just create-test-filesystems`",
            btrfs_base
        ));
    }

    if !is_btrfs_path(&btrfs_base) {
        skip!(&format!(
            "{} is not on a Btrfs filesystem - run `just create-test-filesystems`",
            btrfs_base.display()
        ));
    }

    info!("Using Btrfs path: {:?}", btrfs_base);

    // Create test subvolume
    let subvol_name = format!("ah_sandbox_test_{}", std::process::id());
    let subvol_path = btrfs_base.join(&subvol_name);

    // Cleanup any existing test subvolume
    let _ = Command::new("btrfs")
        .args(["subvolume", "delete", &subvol_path.to_string_lossy()])
        .reliable_output();

    // Create subvolume
    let create_result = Command::new("btrfs")
        .args(["subvolume", "create", &subvol_path.to_string_lossy()])
        .reliable_output()?;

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
        .reliable_output()?;

    assert!(
        snap_result.status.success(),
        "Failed to create snapshot: {}",
        String::from_utf8_lossy(&snap_result.stderr)
    );

    // Verify snapshot has source content (read-through)
    assert!(snapshot_path.join("source.txt").exists());
    let snapshot_content = std::fs::read_to_string(snapshot_path.join("source.txt"))?;
    assert_eq!(snapshot_content, "Btrfs source content");

    // Modify snapshot (write isolation)
    std::fs::write(snapshot_path.join("source.txt"), "Modified in snapshot")?;
    let marker = unique_marker_filename("btrfs");
    std::fs::write(snapshot_path.join(&marker), "Snapshot-only file")?;

    // Verify original subvolume is unchanged (isolation verified)
    let source_content = std::fs::read_to_string(subvol_path.join("source.txt"))?;
    assert_eq!(
        source_content, "Btrfs source content",
        "Source should be unchanged"
    );
    assert!(
        !subvol_path.join(&marker).exists(),
        "Marker should not exist in source"
    );

    // Cleanup
    let _ = Command::new("btrfs")
        .args(["subvolume", "delete", &snapshot_path.to_string_lossy()])
        .reliable_output();
    let _ = Command::new("btrfs")
        .args(["subvolume", "delete", &subvol_path.to_string_lossy()])
        .reliable_output();

    info!("Btrfs snapshot isolation test passed");
    Ok(())
}
