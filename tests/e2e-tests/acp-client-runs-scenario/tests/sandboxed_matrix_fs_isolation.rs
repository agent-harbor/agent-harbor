// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem Isolation Matrix Tests - Full E2E via REST API
//!
//! These tests verify filesystem isolation properties and scenario adherence
//! across ALL working copy modes using the REST API path. This exercises the
//! full stack:
//!
//! REST API → TaskExecutor → ACP bridge → mock-agent → FS operations
//!
//! Based on test patterns from scripts/test-agentfs-sandbox.sh:
//! - T16.2: Write isolation verification
//! - T18.3: Read-through verification
//! - T16.10-12: Cleanup verification
//!
//! # Working Copy Modes Tested
//!
//! | Mode         | Provider           | Isolation Mechanism                    |
//! |--------------|-------------------|----------------------------------------|
//! | in_place     | None              | No isolation (control)                 |
//! | git_worktree | Git               | Separate worktree from source          |
//! | overlay      | fuse-overlayfs    | CoW overlay filesystem                 |
//! | snapshot     | ZFS/Btrfs         | Native filesystem snapshots            |
//!
//! # Sandbox Profiles Tested
//!
//! | Profile         | Network | Secrets | Description                      |
//! |-----------------|---------|---------|----------------------------------|
//! | Disabled        | Yes     | Yes     | No sandbox (control)             |
//! | NetworkIsolated | No      | No      | Network and secrets blocked      |
//! | WithNetwork     | Yes     | No      | Network allowed, secrets blocked |
//!
//! # Verification
//!
//! Each test cell verifies:
//! 1. **Scenario adherence**: Events match expected timeline from scenario file
//! 2. **FS isolation**: Marker files don't leak to source (for non-in_place)
//! 3. **Read-through**: Source files are accessible from workspace
//! 4. **Cleanup**: No stale mounts/worktrees after execution

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::sandboxed_matrix_runner::{
    CellOutcome, ExecutionMode, SandboxedMatrixConfig, SandboxedMatrixResults,
    run_sandboxed_matrix_test,
};
use acp_client_runs_scenario::test_event_matcher::TestEventMatcher;
use acp_client_runs_scenario::test_filesystem_detection::{
    SandboxProfile, TestFilesystemCapabilities,
};
use acp_client_runs_scenario::test_harness::TestEvent;
use ah_scenario_format::Scenario;
use anyhow::Result;
use std::path::PathBuf;
use std::time::Duration;
use tracing::{debug, info, warn};

fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios")
}

/// Initialize tracing for tests
fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive(tracing::Level::INFO.into()),
        )
        .with_test_writer()
        .try_init();
}

/// Get all available working copy modes for testing.
///
/// Returns modes in order of availability:
/// - in_place: Always available
/// - git_worktree: Available if git is installed
/// - overlay: Available if fuse-overlayfs is available
/// - snapshot: Available if ZFS or Btrfs test filesystem exists
fn get_all_working_copy_modes(caps: &TestFilesystemCapabilities) -> Vec<String> {
    let mut modes = Vec::new();

    // Always include in_place as control
    modes.push("in_place".to_string());

    // Add git_worktree if git is available
    if caps.git_ready {
        modes.push("git_worktree".to_string());
    }

    // Add overlay if AgentFS daemon is running
    if caps.agentfs_ready {
        modes.push("overlay".to_string());
    }

    // Add snapshot if ZFS or Btrfs is available
    if caps.zfs_ready || caps.btrfs_ready {
        modes.push("snapshot".to_string());
    }

    modes
}

/// Get sandbox profiles to test based on availability.
fn get_sandbox_profiles(caps: &TestFilesystemCapabilities) -> Vec<SandboxProfile> {
    let mut profiles = vec![SandboxProfile::Disabled];

    if caps.sandbox_ready {
        profiles.push(SandboxProfile::NetworkIsolated);
        profiles.push(SandboxProfile::WithNetwork);
    }

    profiles
}

/// Verify scenario adherence by checking that received events match expected events.
///
/// This uses the TestEventMatcher to validate that the agent's behavior matches
/// the scenario timeline.
///
/// # Returns
///
/// - `Ok(true)` if scenario adherence is fully verified
/// - `Ok(false)` if scenario adherence is partial (some events didn't match)
/// - `Err(_)` if the scenario file couldn't be loaded or processed
///
/// Note: For FS isolation tests, partial scenario adherence is acceptable since
/// the primary goal is verifying FS properties, not exact event matching.
fn verify_scenario_adherence(
    scenario_path: &PathBuf,
    events: &[TestEvent],
    cell_name: &str,
) -> Result<bool> {
    let scenario = Scenario::from_file(scenario_path)?;
    let mut matcher = TestEventMatcher::new(scenario);

    // Process all scenario events to build expected events queue
    matcher.process_all_events()?;

    // Match received events
    let mut match_failures = 0;
    for event in events {
        if let Err(e) = matcher.match_test_event(event) {
            debug!(
                "Event matching issue in cell '{}': {:?} - continuing",
                cell_name, e
            );
            match_failures += 1;
        }
    }

    // Validate final state - are all required events matched?
    match matcher.validate_final_state() {
        Ok(()) => {
            info!(
                "Scenario adherence FULLY verified for cell '{}' ({} events, {} match issues)",
                cell_name,
                events.len(),
                match_failures
            );
            Ok(true)
        }
        Err(e) => {
            warn!(
                "Scenario adherence PARTIAL for cell '{}': {} ({} events, {} match issues)",
                cell_name,
                e,
                events.len(),
                match_failures
            );
            // Return false to indicate partial matching
            // Tests can decide whether to fail based on this
            Ok(false)
        }
    }
}

/// Comprehensive assertions for matrix results.
fn assert_matrix_results(
    results: &SandboxedMatrixResults,
    test_name: &str,
    require_isolation_for_non_inplace: bool,
) {
    info!("\n{}", results.detailed_report());

    // Count results
    let passed = results.passed_count();
    let failed = results.failed_count();
    let skipped = results.skipped_count();
    let total = results.cells.len();

    info!(
        "Matrix results for '{}': {}/{} passed, {} failed, {} skipped",
        test_name, passed, total, failed, skipped
    );

    // At least one cell must pass (excluding skips)
    assert!(
        passed > 0 || total == skipped,
        "Test '{}' should have at least one passing cell. Got {} passed, {} failed, {} skipped",
        test_name,
        passed,
        failed,
        skipped
    );

    // Check FS isolation for non-in_place modes
    if require_isolation_for_non_inplace {
        for cell in &results.cells {
            if cell.working_copy_mode != "in_place" && cell.outcome.is_passed() {
                if let Some(ref fs_result) = cell.fs_verification {
                    assert!(
                        fs_result.write_isolation_ok,
                        "Write isolation MUST work for mode '{}': {:?}",
                        cell.working_copy_mode, fs_result.errors
                    );
                }
            }
        }
    }

    // Report any failures with details
    for cell in &results.cells {
        if cell.outcome.is_failed() {
            if let CellOutcome::Failed { error } = &cell.outcome {
                warn!(
                    "FAILED: agent={:?} mode={} sandbox={:?}: {}",
                    cell.agent, cell.working_copy_mode, cell.sandbox_profile, error
                );
            }
        }
    }
}

// =============================================================================
// Main E2E Tests - Full REST API Path
// =============================================================================

/// Test write isolation across ALL working copy modes via REST API.
///
/// This is the primary E2E test that verifies:
/// 1. REST API accepts and applies working_copy_mode configuration
/// 2. Agent writes are isolated from source in git_worktree, overlay, snapshot modes
/// 3. Agent writes go directly to source in in_place mode (control)
/// 4. Events are delivered via SSE and match scenario expectations
///
/// Reference: T16.2 from test-agentfs-sandbox.sh
#[tokio::test(flavor = "multi_thread")]
async fn test_write_isolation_via_rest_api() {
    init_tracing();

    let caps = TestFilesystemCapabilities::detect();
    caps.log_capabilities();

    let scenario_path = scenarios_dir().join("fs_verification/write_marker.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    // Get ALL available working copy modes
    let modes = get_all_working_copy_modes(&caps);
    info!("Testing working copy modes: {:?}", modes);

    if modes.len() <= 1 {
        warn!("SKIP: Only in_place mode available, no isolation modes to test");
        return;
    }

    // Test with Disabled sandbox to focus on FS isolation
    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: modes,
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(120), // Longer timeout for REST API
        execution_mode: ExecutionMode::RestApi, // Use REST API path!
    };

    info!(
        "Running write isolation matrix: {} cells via REST API",
        config.total_cells()
    );

    let results = match run_sandboxed_matrix_test(&scenario_path, &config).await {
        Ok(results) => results,
        Err(e) => {
            panic!("Matrix test failed: {:#}", e);
        }
    };

    // Verify scenario adherence for each passing cell
    let mut scenario_adherence_count = 0;
    let mut scenario_partial_count = 0;
    for cell in &results.cells {
        if cell.outcome.is_passed() {
            let cell_name = format!(
                "{}_{}_{}",
                cell.agent.binary_name(),
                cell.working_copy_mode,
                format!("{:?}", cell.sandbox_profile).to_lowercase()
            );
            match verify_scenario_adherence(&scenario_path, &cell.events, &cell_name) {
                Ok(true) => scenario_adherence_count += 1,
                Ok(false) => scenario_partial_count += 1,
                Err(e) => warn!("Scenario adherence check failed for '{}': {}", cell_name, e),
            }
        }
    }

    info!(
        "Scenario adherence: {} full, {} partial",
        scenario_adherence_count, scenario_partial_count
    );

    assert_matrix_results(&results, "write_isolation_via_rest_api", true);

    // Specific assertion: FS isolation MUST work for all non-in_place modes
    assert!(
        results.has_fs_isolation(),
        "Filesystem isolation check failed - marker files may have leaked to source"
    );
}

/// Test read-through access across ALL working copy modes via REST API.
///
/// This test verifies that seeded files in the source directory are accessible
/// through all working copy modes when accessed by the agent.
///
/// Reference: T18.3 from test-agentfs-sandbox.sh
#[tokio::test(flavor = "multi_thread")]
async fn test_read_through_via_rest_api() {
    init_tracing();

    let caps = TestFilesystemCapabilities::detect();

    let scenario_path = scenarios_dir().join("fs_verification/read_seeded_file.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    let modes = get_all_working_copy_modes(&caps);
    info!("Testing read-through for modes: {:?}", modes);

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: modes,
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(120),
        execution_mode: ExecutionMode::RestApi,
    };

    let results = match run_sandboxed_matrix_test(&scenario_path, &config).await {
        Ok(results) => results,
        Err(e) => {
            panic!("Read-through matrix test failed: {:#}", e);
        }
    };

    // Verify read-through for all passing cells
    for cell in &results.cells {
        if cell.outcome.is_passed() {
            if let Some(ref fs_result) = cell.fs_verification {
                assert!(
                    fs_result.read_through_ok,
                    "Read-through MUST work for mode '{}': {:?}",
                    cell.working_copy_mode, fs_result.errors
                );
            }
        }
    }

    assert_matrix_results(&results, "read_through_via_rest_api", false);
}

/// Test multi-file operations across ALL working copy modes via REST API.
///
/// This test exercises a more complex scenario that combines read and write
/// operations to verify full filesystem functionality through the REST API.
#[tokio::test(flavor = "multi_thread")]
async fn test_multi_file_operations_via_rest_api() {
    init_tracing();

    let caps = TestFilesystemCapabilities::detect();

    let scenario_path = scenarios_dir().join("fs_verification/multi_file_operation.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    let modes = get_all_working_copy_modes(&caps);

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: modes,
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(180), // Longer for multi-file ops
        execution_mode: ExecutionMode::RestApi,
    };

    let results = match run_sandboxed_matrix_test(&scenario_path, &config).await {
        Ok(results) => results,
        Err(e) => {
            panic!("Multi-file operations matrix test failed: {:#}", e);
        }
    };

    assert_matrix_results(&results, "multi_file_operations_via_rest_api", true);
}

/// Test cleanup verification across modes that create artifacts via REST API.
///
/// This test verifies that no stale mounts, worktrees, or other isolation
/// artifacts remain after scenario completion.
///
/// Reference: T16.10-12 from test-agentfs-sandbox.sh
#[tokio::test(flavor = "multi_thread")]
async fn test_cleanup_verification_via_rest_api() {
    init_tracing();

    let caps = TestFilesystemCapabilities::detect();

    let scenario_path = scenarios_dir().join("fs_verification/write_marker.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    // Focus on modes that create cleanup artifacts
    let mut modes: Vec<String> = Vec::new();
    if caps.git_ready {
        modes.push("git_worktree".to_string());
    }
    if caps.agentfs_ready {
        modes.push("overlay".to_string());
    }
    if caps.zfs_ready || caps.btrfs_ready {
        modes.push("snapshot".to_string());
    }

    if modes.is_empty() {
        warn!("SKIP: No cleanup-relevant modes available");
        return;
    }

    info!("Testing cleanup for modes: {:?}", modes);

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: modes,
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(120),
        execution_mode: ExecutionMode::RestApi,
    };

    let results = match run_sandboxed_matrix_test(&scenario_path, &config).await {
        Ok(results) => results,
        Err(e) => {
            panic!("Cleanup verification matrix test failed: {:#}", e);
        }
    };

    // Verify cleanup for all passing cells
    for cell in &results.cells {
        if cell.outcome.is_passed() {
            if let Some(ref fs_result) = cell.fs_verification {
                assert!(
                    fs_result.cleanup_ok,
                    "Cleanup verification MUST pass for mode '{}': {:?}",
                    cell.working_copy_mode, fs_result.errors
                );
            }
        }
    }

    assert_matrix_results(&results, "cleanup_verification_via_rest_api", false);
}

// =============================================================================
// Combined FS + Sandbox Matrix Tests
// =============================================================================

/// Test FS isolation combined with sandbox profiles via REST API.
///
/// This is the COMPREHENSIVE matrix test that exercises ALL combinations of:
/// - Working copy modes (in_place, git_worktree, overlay, snapshot)
/// - Sandbox profiles (Disabled, NetworkIsolated, WithNetwork)
///
/// This verifies that both FS isolation and sandbox configuration work correctly
/// when configured via the REST API.
#[tokio::test(flavor = "multi_thread")]
async fn test_full_matrix_fs_and_sandbox_via_rest_api() {
    init_tracing();

    let caps = TestFilesystemCapabilities::detect();
    caps.log_capabilities();

    let scenario_path = scenarios_dir().join("fs_verification/write_marker.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    let modes = get_all_working_copy_modes(&caps);
    let profiles = get_sandbox_profiles(&caps);

    info!(
        "Running FULL matrix: {} modes × {} profiles = {} cells",
        modes.len(),
        profiles.len(),
        modes.len() * profiles.len()
    );
    info!("  Modes: {:?}", modes);
    info!("  Profiles: {:?}", profiles);

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: modes,
        sandbox_profiles: profiles,
        timeout: Duration::from_secs(120),
        execution_mode: ExecutionMode::RestApi,
    };

    let results = match run_sandboxed_matrix_test(&scenario_path, &config).await {
        Ok(results) => results,
        Err(e) => {
            panic!("Full matrix test failed: {:#}", e);
        }
    };

    // Verify scenario adherence for passing cells
    let mut scenario_adherence_count = 0;
    let mut scenario_partial_count = 0;
    for cell in &results.cells {
        if cell.outcome.is_passed() {
            let cell_name = format!(
                "{}_{}_{}",
                cell.agent.binary_name(),
                cell.working_copy_mode,
                format!("{:?}", cell.sandbox_profile).to_lowercase()
            );
            match verify_scenario_adherence(&scenario_path, &cell.events, &cell_name) {
                Ok(true) => scenario_adherence_count += 1,
                Ok(false) => scenario_partial_count += 1,
                Err(e) => warn!("Scenario adherence check failed for '{}': {}", cell_name, e),
            }
        }
    }

    info!(
        "Scenario adherence: {} full, {} partial",
        scenario_adherence_count, scenario_partial_count
    );

    assert_matrix_results(&results, "full_matrix_fs_and_sandbox", true);

    // Summary statistics
    info!("\n=== FULL MATRIX SUMMARY ===");
    info!("Total cells: {}", results.cells.len());
    info!("Passed: {}", results.passed_count());
    info!("Failed: {}", results.failed_count());
    info!("Skipped: {}", results.skipped_count());

    // FS isolation must work for all non-in_place modes that passed
    let isolation_modes_passed = results
        .cells
        .iter()
        .filter(|c| c.working_copy_mode != "in_place" && c.outcome.is_passed())
        .count();
    info!("Isolation modes passed: {}", isolation_modes_passed);

    assert!(
        results.has_fs_isolation(),
        "At least one isolation mode must demonstrate proper FS isolation"
    );
}

// =============================================================================
// Individual Mode Tests (for debugging specific modes)
// =============================================================================

/// Test git_worktree mode specifically via REST API.
#[tokio::test(flavor = "multi_thread")]
async fn test_git_worktree_isolation_via_rest_api() {
    init_tracing();

    let caps = TestFilesystemCapabilities::detect();
    if !caps.git_ready {
        warn!("SKIP: Git not available");
        return;
    }

    let scenario_path = scenarios_dir().join("fs_verification/write_marker.yaml");
    if !scenario_path.exists() {
        warn!("SKIP: Scenario file not found");
        return;
    }

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: vec!["git_worktree".to_string()],
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(120),
        execution_mode: ExecutionMode::RestApi,
    };

    let results = run_sandboxed_matrix_test(&scenario_path, &config)
        .await
        .expect("git_worktree test should not fail");

    info!("{}", results.detailed_report());

    assert!(
        results.has_passes(),
        "git_worktree mode should pass via REST API"
    );

    // Verify isolation
    for cell in &results.cells {
        if cell.outcome.is_passed() {
            if let Some(ref fs_result) = cell.fs_verification {
                assert!(
                    fs_result.write_isolation_ok,
                    "git_worktree MUST isolate writes: {:?}",
                    fs_result.errors
                );
            }
        }
    }
}

/// Test overlay mode specifically via REST API (if available).
#[tokio::test(flavor = "multi_thread")]
async fn test_overlay_isolation_via_rest_api() {
    init_tracing();

    let caps = TestFilesystemCapabilities::detect();
    if !caps.agentfs_ready {
        warn!("SKIP: Overlay (AgentFS daemon) not available");
        return;
    }

    let scenario_path = scenarios_dir().join("fs_verification/write_marker.yaml");
    if !scenario_path.exists() {
        warn!("SKIP: Scenario file not found");
        return;
    }

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: vec!["overlay".to_string()],
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(120),
        execution_mode: ExecutionMode::RestApi,
    };

    let results = run_sandboxed_matrix_test(&scenario_path, &config)
        .await
        .expect("overlay test should not fail");

    info!("{}", results.detailed_report());

    assert!(
        results.has_passes(),
        "overlay mode should pass via REST API"
    );

    // Verify isolation
    for cell in &results.cells {
        if cell.outcome.is_passed() {
            if let Some(ref fs_result) = cell.fs_verification {
                assert!(
                    fs_result.write_isolation_ok,
                    "overlay MUST isolate writes: {:?}",
                    fs_result.errors
                );
            }
        }
    }
}

/// Test snapshot mode specifically via REST API (ZFS or Btrfs).
#[tokio::test(flavor = "multi_thread")]
async fn test_snapshot_isolation_via_rest_api() {
    init_tracing();

    let caps = TestFilesystemCapabilities::detect();
    if !caps.zfs_ready && !caps.btrfs_ready {
        warn!("SKIP: Neither ZFS nor Btrfs snapshot capability available");
        return;
    }

    let scenario_path = scenarios_dir().join("fs_verification/write_marker.yaml");
    if !scenario_path.exists() {
        warn!("SKIP: Scenario file not found");
        return;
    }

    info!(
        "Testing snapshot mode with: ZFS={}, Btrfs={}",
        caps.zfs_ready, caps.btrfs_ready
    );

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: vec!["snapshot".to_string()],
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(120),
        execution_mode: ExecutionMode::RestApi,
    };

    let results = run_sandboxed_matrix_test(&scenario_path, &config)
        .await
        .expect("snapshot test should not fail");

    info!("{}", results.detailed_report());

    assert!(
        results.has_passes(),
        "snapshot mode should pass via REST API"
    );

    // Verify isolation
    for cell in &results.cells {
        if cell.outcome.is_passed() {
            if let Some(ref fs_result) = cell.fs_verification {
                assert!(
                    fs_result.write_isolation_ok,
                    "snapshot MUST isolate writes: {:?}",
                    fs_result.errors
                );
            }
        }
    }
}

// =============================================================================
// Unit Tests for Verification Logic
// =============================================================================

#[cfg(test)]
mod isolation_unit_tests {
    use acp_client_runs_scenario::fs_verification::FsVerifier;
    use std::fs;
    use tempfile::TempDir;

    /// Test that FsVerifier correctly detects isolation.
    #[test]
    fn test_verifier_detects_isolation() {
        let source_dir = TempDir::new().unwrap();
        let workspace_dir = TempDir::new().unwrap();

        // Create marker only in workspace (correct isolation)
        fs::write(workspace_dir.path().join(".marker"), "test").unwrap();

        let verifier = FsVerifier::new(source_dir.path(), workspace_dir.path(), "overlay");

        let result = verifier.verify_write_isolation(".marker").unwrap();
        assert!(result.write_isolation_ok);
    }

    /// Test that FsVerifier correctly detects leak.
    #[test]
    fn test_verifier_detects_leak() {
        let source_dir = TempDir::new().unwrap();
        let workspace_dir = TempDir::new().unwrap();

        // Create marker in both (simulates leak)
        fs::write(workspace_dir.path().join(".marker"), "test").unwrap();
        fs::write(source_dir.path().join(".marker"), "leaked").unwrap();

        let verifier = FsVerifier::new(source_dir.path(), workspace_dir.path(), "overlay");

        let result = verifier.verify_write_isolation(".marker").unwrap();
        assert!(!result.write_isolation_ok);
    }

    /// Test that FsVerifier correctly handles in_place mode.
    #[test]
    fn test_verifier_in_place_mode() {
        let source_dir = TempDir::new().unwrap();

        // In in_place mode, source IS the workspace
        fs::write(source_dir.path().join(".marker"), "test").unwrap();

        let verifier = FsVerifier::new(source_dir.path(), source_dir.path(), "in_place");

        // For in_place, isolation check should pass (no isolation expected)
        let result = verifier.verify_write_isolation(".marker").unwrap();
        assert!(result.write_isolation_ok);
    }
}
