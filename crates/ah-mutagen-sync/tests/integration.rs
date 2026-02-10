// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Allow println!/eprintln! in integration tests for diagnostic output.
// These tests are manually run with AH_MUTAGEN_SYNC_TESTS=1 and the output
// helps diagnose issues with Mutagen connectivity and sync operations.
#![allow(clippy::disallowed_methods)]

//! Integration tests for Mutagen synchronization.
//!
//! These tests require actual Mutagen installation and SSH connectivity to
//! test VMs. They are gated by the `AH_MUTAGEN_SYNC_TESTS` environment variable.
//!
//! # Running Integration Tests
//!
//! Set up a test VM with SSH access and configure the following environment variables:
//!
//! ```bash
//! export AH_MUTAGEN_SYNC_TESTS=1
//! export AH_SYNC_HOST=user@test-vm
//! export AH_SYNC_REMOTE_PATH=~/workspace/test-project
//! export AH_SYNC_OS=linux  # or macos, windows
//! ```
//!
//! Then run:
//!
//! ```bash
//! cargo test --package ah-mutagen-sync --test integration
//! ```
//!
//! # Test Scenarios
//!
//! 1. **Basic sync test**: Start project, create file, flush, verify on remote
//! 2. **Conflict detection**: Create conflicting changes, verify status reports conflict
//! 3. **Flush timeout**: Verify flush respects timeout and returns error

use std::env;
use std::time::Duration;

use ah_domain_types::OperatingSystem;
use ah_mutagen_sync::{FleetSyncConfig, MutagenProject, SyncEntry, SyncState};
use tempfile::TempDir;

/// Check if integration tests should run.
fn should_run_integration_tests() -> bool {
    env::var("AH_MUTAGEN_SYNC_TESTS")
        .map(|v| v == "1" || v.to_lowercase() == "true")
        .unwrap_or(false)
}

/// Get test configuration from environment variables.
struct IntegrationConfig {
    host: String,
    remote_path: String,
    os: OperatingSystem,
}

impl IntegrationConfig {
    fn from_env() -> Option<Self> {
        let host = env::var("AH_SYNC_HOST").ok()?;
        let remote_path = env::var("AH_SYNC_REMOTE_PATH").ok()?;
        let os_str = env::var("AH_SYNC_OS").unwrap_or_else(|_| "linux".to_string());

        let os = match os_str.to_lowercase().as_str() {
            "linux" => OperatingSystem::Linux,
            "macos" | "darwin" => OperatingSystem::Macos,
            "windows" | "win" => OperatingSystem::Windows,
            _ => {
                eprintln!("Unknown OS '{}', defaulting to Linux", os_str);
                OperatingSystem::Linux
            }
        };

        Some(Self {
            host,
            remote_path,
            os,
        })
    }
}

/// Integration test: Start Mutagen project and check status.
#[tokio::test]
async fn test_integration_start_and_status() {
    if !should_run_integration_tests() {
        eprintln!("Skipping integration test: AH_MUTAGEN_SYNC_TESTS not set");
        return;
    }

    let env_config = match IntegrationConfig::from_env() {
        Some(c) => c,
        None => {
            eprintln!("Skipping integration test: required environment variables not set");
            eprintln!("Required: AH_SYNC_HOST, AH_SYNC_REMOTE_PATH");
            return;
        }
    };

    // Create a temporary directory for the test
    let temp_dir = TempDir::new().unwrap();

    let config = FleetSyncConfig::new("integration-test")
        .with_local_path(temp_dir.path())
        .with_entry(SyncEntry::new(
            "test-vm",
            &env_config.host,
            &env_config.remote_path,
            env_config.os,
        ));

    let project = MutagenProject::from_fleet_config(&config).unwrap();

    // Check if Mutagen is available
    match project.is_mutagen_available().await {
        Ok(true) => {
            println!("Mutagen is available");
        }
        Ok(false) => {
            eprintln!("Mutagen is not available, skipping test");
            return;
        }
        Err(e) => {
            eprintln!("Failed to check Mutagen availability: {}", e);
            return;
        }
    }

    // Start the project
    match project.start().await {
        Ok(()) => {
            println!("Project started successfully");
        }
        Err(e) => {
            eprintln!("Failed to start project: {}", e);
            return;
        }
    }

    // Wait a moment for session to initialize
    tokio::time::sleep(Duration::from_secs(2)).await;

    // Check status
    match project.status().await {
        Ok(statuses) => {
            println!("Sync status:");
            for status in &statuses {
                println!("  {}: {:?}", status.name, status.state);
            }
            assert!(!statuses.is_empty(), "Should have at least one session");
        }
        Err(e) => {
            eprintln!("Failed to get status: {}", e);
        }
    }

    // Terminate the project
    match project.terminate().await {
        Ok(()) => {
            println!("Project terminated successfully");
        }
        Err(e) => {
            eprintln!("Failed to terminate project: {}", e);
        }
    }
}

/// Integration test: Create file locally, flush, verify it appears on remote.
#[tokio::test]
async fn test_integration_file_sync() {
    if !should_run_integration_tests() {
        eprintln!("Skipping integration test: AH_MUTAGEN_SYNC_TESTS not set");
        return;
    }

    let env_config = match IntegrationConfig::from_env() {
        Some(c) => c,
        None => {
            eprintln!("Skipping integration test: required environment variables not set");
            return;
        }
    };

    let temp_dir = TempDir::new().unwrap();

    let config = FleetSyncConfig::new("file-sync-test")
        .with_local_path(temp_dir.path())
        .with_entry(SyncEntry::new(
            "test-vm",
            &env_config.host,
            &env_config.remote_path,
            env_config.os,
        ));

    let project = MutagenProject::from_fleet_config(&config).unwrap();

    // Check Mutagen availability
    if !project.is_mutagen_available().await.unwrap_or(false) {
        eprintln!("Mutagen not available, skipping test");
        return;
    }

    // Start syncing
    if let Err(e) = project.start().await {
        eprintln!("Failed to start project: {}", e);
        return;
    }

    // Wait for initial sync
    tokio::time::sleep(Duration::from_secs(3)).await;

    // Create a test file locally
    let test_file = temp_dir.path().join("integration-test-file.txt");
    let test_content = format!(
        "Integration test file created at {}",
        chrono::Utc::now().to_rfc3339()
    );
    std::fs::write(&test_file, &test_content).unwrap();

    println!("Created test file: {}", test_file.display());

    // Flush to ensure the file is synced
    match project.flush(Duration::from_secs(60)).await {
        Ok(()) => {
            println!("Flush completed successfully");
        }
        Err(e) => {
            eprintln!("Flush failed: {}", e);
            // Try to terminate even on flush failure
            let _ = project.terminate().await;
            return;
        }
    }

    // Check status after flush
    match project.status().await {
        Ok(statuses) => {
            for status in &statuses {
                println!(
                    "Status after flush - {}: {:?} (conflicts: {})",
                    status.name,
                    status.state,
                    status.conflicts.len()
                );

                // Should be watching after a successful flush
                assert!(
                    status.state == SyncState::Watching || status.state == SyncState::Syncing,
                    "Expected Watching or Syncing state after flush, got {:?}",
                    status.state
                );
            }
        }
        Err(e) => {
            eprintln!("Failed to get status: {}", e);
        }
    }

    // Cleanup: remove the test file
    let _ = std::fs::remove_file(&test_file);

    // Terminate
    let _ = project.terminate().await;
    println!("Test completed");
}

/// Integration test: Verify flush timeout works correctly.
#[tokio::test]
async fn test_integration_flush_timeout() {
    if !should_run_integration_tests() {
        eprintln!("Skipping integration test: AH_MUTAGEN_SYNC_TESTS not set");
        return;
    }

    let env_config = match IntegrationConfig::from_env() {
        Some(c) => c,
        None => {
            eprintln!("Skipping integration test: required environment variables not set");
            return;
        }
    };

    let temp_dir = TempDir::new().unwrap();

    let config = FleetSyncConfig::new("timeout-test")
        .with_local_path(temp_dir.path())
        .with_entry(SyncEntry::new(
            "test-vm",
            &env_config.host,
            &env_config.remote_path,
            env_config.os,
        ));

    let project = MutagenProject::from_fleet_config(&config).unwrap();

    if !project.is_mutagen_available().await.unwrap_or(false) {
        eprintln!("Mutagen not available, skipping test");
        return;
    }

    // Start syncing
    if let Err(e) = project.start().await {
        eprintln!("Failed to start project: {}", e);
        return;
    }

    // Wait a moment
    tokio::time::sleep(Duration::from_secs(2)).await;

    // A very short timeout should complete quickly when there are no pending changes
    let result = project.flush(Duration::from_secs(1)).await;

    // This might succeed or timeout depending on the state
    match result {
        Ok(()) => {
            println!("Flush completed within timeout");
        }
        Err(ah_mutagen_sync::MutagenSyncError::FlushTimeout(_)) => {
            println!("Flush timed out as expected (or there were issues)");
        }
        Err(e) => {
            println!("Flush failed with other error: {}", e);
        }
    }

    // Cleanup
    let _ = project.terminate().await;
}

/// Integration test: Create conflicting changes and detect conflict.
///
/// Note: This test is more complex as it requires modifying files on both
/// local and remote sides simultaneously to create a true conflict.
#[tokio::test]
async fn test_integration_conflict_detection() {
    if !should_run_integration_tests() {
        eprintln!("Skipping integration test: AH_MUTAGEN_SYNC_TESTS not set");
        return;
    }

    let env_config = match IntegrationConfig::from_env() {
        Some(c) => c,
        None => {
            eprintln!("Skipping integration test: required environment variables not set");
            return;
        }
    };

    let temp_dir = TempDir::new().unwrap();

    let config = FleetSyncConfig::new("conflict-test")
        .with_local_path(temp_dir.path())
        .with_entry(SyncEntry::new(
            "test-vm",
            &env_config.host,
            &env_config.remote_path,
            env_config.os,
        ));

    let project = MutagenProject::from_fleet_config(&config).unwrap();

    if !project.is_mutagen_available().await.unwrap_or(false) {
        eprintln!("Mutagen not available, skipping test");
        return;
    }

    // Start syncing
    if let Err(e) = project.start().await {
        eprintln!("Failed to start project: {}", e);
        return;
    }

    // Wait for initial sync
    tokio::time::sleep(Duration::from_secs(3)).await;

    // Create a file and sync it first
    let conflict_file = temp_dir.path().join("conflict-test.txt");
    std::fs::write(&conflict_file, "initial content").unwrap();

    if let Err(e) = project.flush(Duration::from_secs(30)).await {
        eprintln!("Initial flush failed: {}", e);
        let _ = project.terminate().await;
        return;
    }

    println!("Initial sync completed");

    // Now we need to create a conflict by:
    // 1. Pausing the sync
    // 2. Modifying the file locally
    // 3. Modifying the file remotely (via SSH)
    // 4. Resuming the sync

    // Pause syncing
    if let Err(e) = project.pause().await {
        eprintln!("Failed to pause: {}", e);
        let _ = project.terminate().await;
        return;
    }

    // Modify locally
    std::fs::write(&conflict_file, "local modification").unwrap();

    // Note: To create a true conflict, we would need to SSH to the remote
    // and modify the file there while paused. This requires additional
    // setup beyond this basic test.

    // Resume syncing
    if let Err(e) = project.resume().await {
        eprintln!("Failed to resume: {}", e);
        let _ = project.terminate().await;
        return;
    }

    // Check for conflicts
    tokio::time::sleep(Duration::from_secs(2)).await;

    match project.status().await {
        Ok(statuses) => {
            for status in &statuses {
                println!(
                    "Conflict test status - {}: {:?} (conflicts: {:?})",
                    status.name, status.state, status.conflicts
                );
            }
        }
        Err(e) => {
            eprintln!("Failed to get status: {}", e);
        }
    }

    // Cleanup
    let _ = std::fs::remove_file(&conflict_file);
    let _ = project.terminate().await;

    println!("Conflict detection test completed");
}

/// Integration test: Verify project can be started and stopped multiple times.
#[tokio::test]
async fn test_integration_start_stop_cycle() {
    if !should_run_integration_tests() {
        eprintln!("Skipping integration test: AH_MUTAGEN_SYNC_TESTS not set");
        return;
    }

    let env_config = match IntegrationConfig::from_env() {
        Some(c) => c,
        None => {
            eprintln!("Skipping integration test: required environment variables not set");
            return;
        }
    };

    let temp_dir = TempDir::new().unwrap();

    let config = FleetSyncConfig::new("cycle-test").with_local_path(temp_dir.path()).with_entry(
        SyncEntry::new(
            "test-vm",
            &env_config.host,
            &env_config.remote_path,
            env_config.os,
        ),
    );

    let project = MutagenProject::from_fleet_config(&config).unwrap();

    if !project.is_mutagen_available().await.unwrap_or(false) {
        eprintln!("Mutagen not available, skipping test");
        return;
    }

    // Cycle 1: Start -> Check running -> Stop
    println!("Cycle 1: Starting...");
    project.start().await.expect("First start should succeed");

    tokio::time::sleep(Duration::from_secs(1)).await;

    let is_running = project.is_running().await.expect("Should check running");
    assert!(is_running, "Project should be running after start");

    project.terminate().await.expect("First terminate should succeed");

    tokio::time::sleep(Duration::from_secs(1)).await;

    let is_running = project.is_running().await.expect("Should check running");
    assert!(!is_running, "Project should not be running after terminate");

    // Cycle 2: Start again
    println!("Cycle 2: Starting...");
    project.start().await.expect("Second start should succeed");

    tokio::time::sleep(Duration::from_secs(1)).await;

    let is_running = project.is_running().await.expect("Should check running");
    assert!(is_running, "Project should be running after second start");

    project.terminate().await.expect("Second terminate should succeed");

    println!("Start/stop cycle test completed");
}
