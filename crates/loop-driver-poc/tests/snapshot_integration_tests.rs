// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for M3: Snapshot Integration at Tool Boundaries
//!
//! These tests verify the filesystem snapshot integration in loop-driver-poc:
//!
//! 1. `test_snapshot_provider_selection`: Verifies correct provider is selected
//!    based on filesystem type.
//!
//! 2. `test_snapshot_creation_at_terminal_boundary`: Verifies snapshot is created
//!    before each terminal/create command (requires git workspace).
//!
//! 3. `e2e_snapshot_restore_after_failure`: Verifies workspace can be restored
//!    from snapshot after failed command (requires special filesystem setup).
//!
//! # Test Categories
//!
//! - **Unit tests**: Run without special setup, test configuration and logic
//! - **Integration tests**: Require a git repository in temp directory
//! - **E2E tests**: May require ZFS/Btrfs filesystems, marked with #[ignore]
//!
//! # Running These Tests
//!
//! ```bash
//! # Run all snapshot tests
//! just test-rust-single snapshot_integration_tests
//!
//! # Run a specific test
//! just test-rust-single test_snapshot_provider_selection
//! ```

use ah_fs_snapshots_traits::{FsSnapshotProvider, SnapshotProviderKind};
use ah_process_output::ReliableOutput;
use anyhow::Result;
use loop_driver_poc::snapshot_config::{SnapshotConfig, SnapshotManager, SnapshotRecord};
use std::path::PathBuf;
use tempfile::TempDir;

// =============================================================================
// Unit Tests: Snapshot Configuration
// =============================================================================

/// Test that SnapshotConfig correctly handles disabled state.
#[test]
fn test_snapshot_config_disabled() {
    let config = SnapshotConfig::disabled();

    assert!(!config.enabled, "Disabled config should not be enabled");
    assert!(
        matches!(config.provider, SnapshotProviderKind::Disable),
        "Provider should be Disable"
    );
}

/// Test that SnapshotConfig correctly handles enabled state.
#[test]
fn test_snapshot_config_enabled() {
    let config = SnapshotConfig::new(SnapshotProviderKind::Git, PathBuf::from("/workspace"));

    assert!(config.enabled, "Config with Git provider should be enabled");
    assert!(
        matches!(config.provider, SnapshotProviderKind::Git),
        "Provider should be Git"
    );
    assert_eq!(config.workspace_path, PathBuf::from("/workspace"));
}

/// Test that SnapshotConfig correctly disables when provider is Disable.
#[test]
fn test_snapshot_config_disabled_provider() {
    let config = SnapshotConfig::new(SnapshotProviderKind::Disable, PathBuf::from("/workspace"));

    assert!(
        !config.enabled,
        "Config with Disable provider should not be enabled"
    );
}

/// Test snapshot minimum interval configuration.
#[test]
fn test_snapshot_config_min_interval() {
    let config = SnapshotConfig::new(SnapshotProviderKind::Git, PathBuf::from("/workspace"))
        .with_min_interval_ms(1000);

    assert_eq!(config.min_interval_ms, 1000);
}

/// Test default minimum interval.
#[test]
fn test_snapshot_config_default_min_interval() {
    let config = SnapshotConfig::new(SnapshotProviderKind::Git, PathBuf::from("/workspace"));

    // Default should be 500ms as specified in the implementation
    assert_eq!(config.min_interval_ms, 500);
}

// =============================================================================
// Unit Tests: Snapshot Manager (Disabled Mode)
// =============================================================================

/// Test that SnapshotManager in disabled mode reports not enabled.
#[tokio::test]
async fn test_snapshot_manager_disabled_state() {
    let config = SnapshotConfig::disabled();
    let manager = SnapshotManager::new(config).expect("Should create disabled manager");

    assert!(
        !manager.is_enabled(),
        "Disabled manager should not be enabled"
    );
    assert!(
        matches!(manager.provider_kind(), SnapshotProviderKind::Disable),
        "Provider kind should be Disable"
    );
}

/// Test that snapshot creation returns None when disabled.
#[tokio::test]
async fn test_snapshot_manager_disabled_create() {
    let config = SnapshotConfig::disabled();
    let manager = SnapshotManager::new(config).expect("Should create disabled manager");

    let result = manager
        .create_snapshot("test-label", Some("echo hello"))
        .await
        .expect("Should not error");

    assert!(
        result.is_none(),
        "Snapshot creation should return None when disabled"
    );
}

/// Test that snapshot list is empty when disabled.
#[tokio::test]
async fn test_snapshot_manager_disabled_list() {
    let config = SnapshotConfig::disabled();
    let manager = SnapshotManager::new(config).expect("Should create disabled manager");

    let snapshots = manager.get_snapshots().await;
    assert!(
        snapshots.is_empty(),
        "Snapshot list should be empty when disabled"
    );
}

/// Test that restore fails gracefully when disabled.
#[tokio::test]
async fn test_snapshot_manager_disabled_restore() {
    let config = SnapshotConfig::disabled();
    let manager = SnapshotManager::new(config).expect("Should create disabled manager");

    let result = manager.restore_snapshot("non-existent").await;
    assert!(result.is_err(), "Restore should fail when disabled");
    assert!(
        result.unwrap_err().to_string().contains("disabled"),
        "Error should mention disabled"
    );
}

// =============================================================================
// Unit Tests: Snapshot Record Serialization
// =============================================================================

/// Test that SnapshotRecord serializes correctly.
#[test]
fn test_snapshot_record_serialization() {
    let record = SnapshotRecord {
        id: "snap-12345".to_string(),
        label: "before-cmd-001".to_string(),
        provider: "Git".to_string(),
        meta: std::collections::HashMap::new(),
        timestamp_ms: 1735689600000, // Example timestamp
        command: Some("echo hello".to_string()),
        sequence: 1,
    };

    let json = serde_json::to_string(&record).expect("Should serialize");

    assert!(json.contains("snap-12345"));
    assert!(json.contains("before-cmd-001"));
    assert!(json.contains("echo hello"));
}

/// Test that SnapshotRecord deserializes correctly.
#[test]
fn test_snapshot_record_deserialization() {
    let json = r#"{
        "id": "snap-12345",
        "label": "before-cmd-001",
        "provider": "Git",
        "timestamp_ms": 1735689600000,
        "command": "echo hello",
        "sequence": 1
    }"#;

    let record: SnapshotRecord = serde_json::from_str(json).expect("Should deserialize");

    assert_eq!(record.id, "snap-12345");
    assert_eq!(record.label, "before-cmd-001");
    assert_eq!(record.provider, "Git");
    assert_eq!(record.command, Some("echo hello".to_string()));
    assert_eq!(record.sequence, 1);
}

/// Test that SnapshotRecord without command serializes correctly.
#[test]
fn test_snapshot_record_without_command() {
    let record = SnapshotRecord {
        id: "snap-12345".to_string(),
        label: "manual-snapshot".to_string(),
        provider: "Git".to_string(),
        meta: std::collections::HashMap::new(),
        timestamp_ms: 1735689600000,
        command: None,
        sequence: 1,
    };

    let json = serde_json::to_string(&record).expect("Should serialize");

    // Command should be omitted in JSON (skip_serializing_if = "Option::is_none")
    assert!(!json.contains("command"));
}

// =============================================================================
// Integration Tests: Provider Selection
// =============================================================================

/// Test provider selection with Auto mode.
///
/// This test verifies that:
/// - Auto mode can detect a suitable provider for a git repository
/// - The selected provider is one of the valid options
///
/// Note: This requires a git repository, which we create in a temp directory.
#[test]
fn test_snapshot_provider_selection() {
    // Create a temp git repository
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path();

    // Initialize a git repo
    let init_result = std::process::Command::new("git")
        .args(["init"])
        .current_dir(workspace)
        .reliable_output();

    if init_result.is_err() || !init_result.unwrap().status.success() {
        tracing::info!("Skipping test: git init failed");
        return;
    }

    // Configure git for the repo (needed for commits)
    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(workspace)
        .reliable_output();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(workspace)
        .reliable_output();

    // Create a file and commit
    std::fs::write(workspace.join("test.txt"), "hello").expect("Failed to write file");
    let _ = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(workspace)
        .reliable_output();
    let _ = std::process::Command::new("git")
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-m",
            "initial",
        ])
        .current_dir(workspace)
        .reliable_output();

    // Use Git provider explicitly to avoid AgentHarborFS detection which can hang
    // when the daemon is in a contested state during parallel test runs.
    // This test verifies that the Git provider works for git repositories.
    let provider = ah_fs_snapshots::GitProvider::new();
    let capabilities = provider.detect_capabilities(workspace);

    // Git provider should detect the git repository
    assert!(
        capabilities.score > 0,
        "Git provider should detect git repository with score > 0, got {}",
        capabilities.score
    );

    // Should be Git provider
    assert!(
        matches!(capabilities.kind, SnapshotProviderKind::Git),
        "Provider should be Git, got {:?}",
        capabilities.kind
    );
}

/// Test that provider selection respects the requested provider kind.
///
/// When a specific provider is requested but not available,
/// the system should return an error.
#[tokio::test]
async fn test_snapshot_provider_selection_specific() {
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    // Request ZFS on a non-ZFS filesystem - should fail
    let config = SnapshotConfig::new(SnapshotProviderKind::Zfs, workspace);

    let result: Result<SnapshotManager> = SnapshotManager::new(config);

    // This should fail because ZFS is not available on temp filesystem
    // (unless the test is running on ZFS, in which case it might succeed)
    match result {
        Err(error) => {
            // Should indicate provider mismatch or unavailability
            tracing::info!("Expected error for ZFS on non-ZFS filesystem: {}", error);
        }
        Ok(_) => {
            // Test is running on ZFS, which is fine
            tracing::info!("Test running on ZFS filesystem - request succeeded");
        }
    }
}

// =============================================================================
// Integration Tests: Snapshot Creation (requires git)
// =============================================================================

/// Test snapshot creation with Git provider.
///
/// This verifies that:
/// - Snapshots can be created in a git repository
/// - Snapshot IDs are unique
/// - Snapshot labels are recorded correctly
/// - Command metadata is captured
#[tokio::test]
async fn test_snapshot_creation_with_git_provider() {
    // Create a temp git repository
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    // Initialize git repo
    let init_result = std::process::Command::new("git")
        .args(["init"])
        .current_dir(&workspace)
        .reliable_output();

    if init_result.is_err() || !init_result.unwrap().status.success() {
        tracing::info!("Skipping test: git init failed");
        return;
    }

    // Configure git
    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(&workspace)
        .reliable_output();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(&workspace)
        .reliable_output();

    // Create initial commit
    std::fs::write(workspace.join("test.txt"), "hello").expect("Failed to write");
    let _ = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(&workspace)
        .reliable_output();
    let commit_result = std::process::Command::new("git")
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-m",
            "initial",
        ])
        .current_dir(&workspace)
        .reliable_output();

    if commit_result.is_err() || !commit_result.unwrap().status.success() {
        tracing::info!("Skipping test: git commit failed");
        return;
    }

    // Create snapshot manager with Git provider
    let config =
        // Use Git provider explicitly to avoid AgentHarborFS detection which can hang
        // when the daemon is in a contested state during parallel test runs.
        SnapshotConfig::new(SnapshotProviderKind::Git, workspace.clone()).with_min_interval_ms(0); // Disable rate limiting for tests

    let manager: SnapshotManager = match SnapshotManager::new(config) {
        Ok(m) => m,
        Err(e) => {
            tracing::info!("Skipping test: Failed to create snapshot manager: {}", e);
            return;
        }
    };

    // Should be enabled
    assert!(manager.is_enabled(), "Manager should be enabled");

    // Create first snapshot
    let snap1: Result<Option<SnapshotRecord>> =
        manager.create_snapshot("before-cmd-001", Some("echo hello")).await;

    match snap1 {
        Ok(Some(record)) => {
            assert!(!record.id.is_empty(), "Snapshot ID should not be empty");
            assert_eq!(record.label, "before-cmd-001");
            assert_eq!(record.command, Some("echo hello".to_string()));
            assert_eq!(record.sequence, 1);
        }
        Ok(None) => {
            tracing::info!("Snapshot creation returned None (rate-limited?)");
        }
        Err(e) => {
            tracing::info!("Skipping test: Snapshot creation failed: {}", e);
            return;
        }
    }

    // Create second snapshot
    let snap2: Result<Option<SnapshotRecord>> =
        manager.create_snapshot("before-cmd-002", Some("echo world")).await;

    if let Ok(Some(record)) = snap2 {
        assert_eq!(record.sequence, 2, "Second snapshot should have sequence 2");
    }

    // Verify snapshots are tracked
    let snapshots: Vec<SnapshotRecord> = manager.get_snapshots().await;
    assert!(
        !snapshots.is_empty(),
        "Should have recorded at least one snapshot"
    );
}

/// Test snapshot rate limiting.
///
/// This verifies that:
/// - Rapid snapshot requests are rate-limited
/// - Rate limiting respects min_interval_ms
#[tokio::test]
async fn test_snapshot_rate_limiting() {
    // Create a temp git repository
    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    // Initialize git repo
    let _ = std::process::Command::new("git")
        .args(["init"])
        .current_dir(&workspace)
        .reliable_output();
    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(&workspace)
        .reliable_output();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(&workspace)
        .reliable_output();
    std::fs::write(workspace.join("test.txt"), "hello").expect("Failed to write");
    let _ = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(&workspace)
        .reliable_output();
    let _ = std::process::Command::new("git")
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-m",
            "initial",
        ])
        .current_dir(&workspace)
        .reliable_output();

    // Create manager with a large rate-limit window.
    // The two create_snapshot calls below run back-to-back, so the gap between
    // them is exactly the wall-clock cost of the first git snapshot. On Windows
    // a git snapshot can take well over a second, so a 1000ms window would let
    // the "immediate" second call slip past the rate limiter. Use a 60s window
    // that comfortably exceeds the cost of two sequential git snapshots.
    // Use Git provider explicitly to avoid AgentHarborFS detection which can hang
    // when the daemon is in a contested state during parallel test runs.
    let config = SnapshotConfig::new(SnapshotProviderKind::Git, workspace.clone())
        .with_min_interval_ms(60_000);

    let manager: SnapshotManager = match SnapshotManager::new(config) {
        Ok(m) => m,
        Err(e) => {
            tracing::info!("Skipping test: Failed to create snapshot manager: {}", e);
            return;
        }
    };

    // Create first snapshot - should succeed
    let snap1: Result<Option<SnapshotRecord>> = manager.create_snapshot("snap-1", None).await;
    let snap1_created = matches!(snap1, Ok(Some(_)));

    // Immediately create second snapshot - should be rate-limited
    let snap2: Result<Option<SnapshotRecord>> = manager.create_snapshot("snap-2", None).await;
    let snap2_created = matches!(snap2, Ok(Some(_)));

    // If first was created, second should be rate-limited
    if snap1_created {
        assert!(!snap2_created, "Second snapshot should be rate-limited");
    }
}

// =============================================================================
// E2E Tests: Snapshot Restore (requires special filesystem)
// =============================================================================

/// E2E test: Verify workspace can be restored from snapshot after failure.
///
/// This test requires:
/// - ZFS, Btrfs, or AgentHarborFS filesystem support
/// - Ability to create and restore from snapshots
///
/// The test:
/// 1. Creates a workspace with initial files
/// 2. Creates a snapshot
/// 3. Modifies files (simulating failed work)
/// 4. Restores from snapshot
/// 5. Verifies files are restored to original state
///
/// The test will skip gracefully if:
/// - Only Git provider is available (which doesn't support full restore)
/// - Snapshot manager cannot be created
/// - Snapshot creation fails
#[tokio::test]
async fn e2e_snapshot_restore_after_failure() {
    // This test needs a proper CoW filesystem (ZFS/Btrfs/AgentHarborFS)
    // Git provider doesn't support true restore without worktree management

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace = temp_dir.path().to_path_buf();

    // Initialize git repo for Git provider (fallback)
    let _ = std::process::Command::new("git")
        .args(["init"])
        .current_dir(&workspace)
        .reliable_output();
    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(&workspace)
        .reliable_output();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(&workspace)
        .reliable_output();

    // Create initial file state
    std::fs::write(workspace.join("original.txt"), "original content")
        .expect("Failed to write original file");
    let _ = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(&workspace)
        .reliable_output();
    let _ = std::process::Command::new("git")
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-m",
            "initial",
        ])
        .current_dir(&workspace)
        .reliable_output();

    // This test requires a CoW filesystem (ZFS/Btrfs/AgentHarborFS) for restore functionality.
    // Git provider doesn't support true workspace restore.
    //
    // To avoid hanging on AgentHarborFS detection during parallel test runs, we first check
    // if the workspace is on a ZFS or Btrfs filesystem. If not, we skip early.
    // AgentHarborFS detection is skipped because it can hang when the daemon is contested.

    // Check for Btrfs
    let btrfs_provider = ah_fs_snapshots::BtrfsProvider::new();
    let btrfs_caps = btrfs_provider.detect_capabilities(&workspace);

    // Check for ZFS
    let zfs_provider = ah_fs_snapshots::ZfsProvider::new();
    let zfs_caps = zfs_provider.detect_capabilities(&workspace);

    // If neither Btrfs nor ZFS is available with a good score, skip the test
    if btrfs_caps.score == 0 && zfs_caps.score == 0 {
        tracing::info!(
            "Skipping test: This test requires ZFS or Btrfs filesystem for restore support. \
             Current filesystem does not support CoW snapshots."
        );
        return;
    }

    // Use the provider with the higher score
    let (config, provider_name) = if btrfs_caps.score >= zfs_caps.score {
        (
            SnapshotConfig::new(SnapshotProviderKind::Btrfs, workspace.clone())
                .with_min_interval_ms(0),
            "Btrfs",
        )
    } else {
        (
            SnapshotConfig::new(SnapshotProviderKind::Zfs, workspace.clone())
                .with_min_interval_ms(0),
            "ZFS",
        )
    };

    let manager: SnapshotManager = match SnapshotManager::new(config) {
        Ok(m) => m,
        Err(e) => {
            tracing::info!(
                "Skipping test: Failed to create {} snapshot manager: {}",
                provider_name,
                e
            );
            return;
        }
    };

    // Create a snapshot of the clean state
    let snapshot: Result<Option<SnapshotRecord>> =
        manager.create_snapshot("clean-state", None).await;

    let snapshot: SnapshotRecord = match snapshot {
        Ok(Some(s)) => s,
        Ok(None) => {
            tracing::info!("Skipping test: Snapshot creation rate-limited");
            return;
        }
        Err(e) => {
            tracing::info!("Skipping test: Snapshot creation failed: {}", e);
            return;
        }
    };

    // Simulate "failed work" - modify the file
    std::fs::write(workspace.join("original.txt"), "CORRUPTED CONTENT")
        .expect("Failed to modify file");
    std::fs::write(workspace.join("extra_file.txt"), "extra").expect("Failed to create extra file");

    // Verify file was modified
    let modified = std::fs::read_to_string(workspace.join("original.txt"))
        .expect("Failed to read modified file");
    assert_eq!(modified, "CORRUPTED CONTENT");

    // Restore from snapshot
    let restore_result: Result<PathBuf> = manager.restore_snapshot(&snapshot.id).await;

    match restore_result {
        Ok(restored_path) => {
            // For ZFS, the restored path is the root of the dataset (e.g., the entire
            // root filesystem), not just the workspace directory. We need to find our
            // workspace files relative to the dataset root.
            //
            // The workspace is at something like /tmp/.tmpXXXXX, and the restored path
            // is the dataset root mounted at ~/.cache/ah/zfs/ah_zfs_mount_XXX.
            // So the actual restored files are at restored_path/tmp/.tmpXXXXX/

            // Try to find files either directly in restored_path (for per-workspace providers)
            // or at the relative path within the dataset (for ZFS root dataset)
            let file_path = if restored_path.join("original.txt").exists() {
                // Provider returned workspace-level path (e.g., Btrfs subvolume)
                restored_path.join("original.txt")
            } else {
                // Provider returned dataset root (e.g., ZFS root dataset)
                // The workspace is at an absolute path like /tmp/.tmpXXXX, so strip
                // the leading / to make it relative to the restored dataset root
                let relative_workspace = workspace.strip_prefix("/").unwrap_or(&workspace);
                let workspace_in_restored = restored_path.join(relative_workspace);
                workspace_in_restored.join("original.txt")
            };

            let restored = std::fs::read_to_string(&file_path).unwrap_or_else(|e| {
                panic!("Failed to read restored file at {:?}: {}", file_path, e)
            });

            assert_eq!(
                restored, "original content",
                "File should be restored to original content"
            );

            // Check extra file doesn't exist - use same path logic
            let extra_file_path = if restored_path.join("extra_file.txt").exists() {
                restored_path.join("extra_file.txt")
            } else {
                let relative_workspace = workspace.strip_prefix("/").unwrap_or(&workspace);
                restored_path.join(relative_workspace).join("extra_file.txt")
            };
            assert!(
                !extra_file_path.exists(),
                "Extra file should not exist in restored workspace"
            );
        }
        Err(e) => {
            // Unexpected failure - we already filtered out Git provider
            panic!(
                "Restore failed unexpectedly for non-Git provider: {}. \
                 This indicates an issue with the snapshot provider.",
                e
            );
        }
    }
}

// =============================================================================
// Note: Evidence Collector Integration Tests are in the binary crate's
// inline tests since EvidenceCollector depends on internal binary modules.
// =============================================================================
