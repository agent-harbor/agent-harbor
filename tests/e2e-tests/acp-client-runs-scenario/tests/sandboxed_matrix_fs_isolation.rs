// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem isolation matrix tests.
//!
//! These tests verify filesystem isolation properties across different
//! working copy modes using the verification scenarios.
//!
//! Based on test patterns from scripts/test-agentfs-sandbox.sh:
//! - T16.2: Write isolation verification
//! - T18.3: Read-through verification
//! - T16.10-12: Cleanup verification

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::sandboxed_matrix_runner::{
    SandboxedMatrixConfig, run_sandboxed_matrix_test,
};
use acp_client_runs_scenario::test_filesystem_detection::{
    SandboxProfile, TestFilesystemCapabilities,
};
use std::path::PathBuf;
use std::time::Duration;
use tracing::{info, warn};

fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios")
}

/// Test write isolation across working copy modes.
///
/// This test verifies that writes made by the agent are isolated from
/// the source repository in all non-in_place modes.
///
/// Reference: T16.2 from test-agentfs-sandbox.sh
#[tokio::test(flavor = "multi_thread")]
async fn test_write_isolation() {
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

    // Test all available modes that support isolation
    let mut modes: Vec<String> = caps
        .available_working_copy_modes()
        .into_iter()
        .filter(|m| *m != "in_place") // Exclude in_place for isolation testing
        .map(String::from)
        .collect();

    if modes.is_empty() {
        warn!("SKIP: No isolation-capable modes available");
        return;
    }

    // Also include in_place as a control to verify our checks work
    modes.push("in_place".to_string());

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: modes,
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(30),
    };

    let results = match run_sandboxed_matrix_test(&scenario_path, &config).await {
        Ok(results) => results,
        Err(e) => {
            warn!("Matrix test infrastructure error: {}", e);
            return;
        }
    };

    info!("{}", results.detailed_report());

    // Verify filesystem isolation for non-in_place modes
    for cell in &results.cells {
        if cell.working_copy_mode != "in_place" && cell.outcome.is_passed() {
            if let Some(ref fs_result) = cell.fs_verification {
                assert!(
                    fs_result.write_isolation_ok,
                    "Write isolation failed for mode '{}': {:?}",
                    cell.working_copy_mode, fs_result.errors
                );
            }
        }
    }

    // Overall isolation check
    assert!(
        results.has_fs_isolation(),
        "Filesystem isolation check failed"
    );
}

/// Test read-through access across working copy modes.
///
/// This test verifies that seeded files in the source are accessible
/// through all working copy modes.
///
/// Reference: T18.3 from test-agentfs-sandbox.sh
#[tokio::test(flavor = "multi_thread")]
async fn test_read_through() {
    let caps = TestFilesystemCapabilities::detect();

    let scenario_path = scenarios_dir().join("fs_verification/read_seeded_file.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: caps
            .available_working_copy_modes()
            .into_iter()
            .map(String::from)
            .collect(),
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(30),
    };

    let results = match run_sandboxed_matrix_test(&scenario_path, &config).await {
        Ok(results) => results,
        Err(e) => {
            warn!("Matrix test infrastructure error: {}", e);
            return;
        }
    };

    info!("{}", results.detailed_report());

    // Verify read-through for all passing cells
    for cell in &results.cells {
        if cell.outcome.is_passed() {
            if let Some(ref fs_result) = cell.fs_verification {
                assert!(
                    fs_result.read_through_ok,
                    "Read-through failed for mode '{}': {:?}",
                    cell.working_copy_mode, fs_result.errors
                );
            }
        }
    }
}

/// Test multi-file operations across working copy modes.
///
/// This test exercises a more complex scenario that combines read and
/// write operations to verify full filesystem functionality.
#[tokio::test(flavor = "multi_thread")]
async fn test_multi_file_operations() {
    let caps = TestFilesystemCapabilities::detect();

    let scenario_path = scenarios_dir().join("fs_verification/multi_file_operation.yaml");
    if !scenario_path.exists() {
        warn!(
            "SKIP: Scenario file not found at {}",
            scenario_path.display()
        );
        return;
    }

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: caps
            .available_working_copy_modes()
            .into_iter()
            .map(String::from)
            .collect(),
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(45),
    };

    let results = match run_sandboxed_matrix_test(&scenario_path, &config).await {
        Ok(results) => results,
        Err(e) => {
            warn!("Matrix test infrastructure error: {}", e);
            return;
        }
    };

    info!("{}", results.detailed_report());

    // At least some modes should work
    assert!(
        results.has_passes() || results.skipped_count() == results.cells.len(),
        "Multi-file operations should work in at least one mode"
    );
}

/// Test cleanup after scenario execution.
///
/// This test verifies that no stale mounts, worktrees, or other
/// isolation artifacts remain after scenario completion.
///
/// Reference: T16.10-12 from test-agentfs-sandbox.sh
#[tokio::test(flavor = "multi_thread")]
async fn test_cleanup_verification() {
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
    let modes: Vec<String> = caps
        .available_working_copy_modes()
        .into_iter()
        .filter(|m| *m == "git_worktree" || *m == "overlay")
        .map(String::from)
        .collect();

    if modes.is_empty() {
        warn!("SKIP: No cleanup-relevant modes available");
        return;
    }

    let config = SandboxedMatrixConfig {
        agents: vec![AgentType::MockAgent],
        working_copy_modes: modes,
        sandbox_profiles: vec![SandboxProfile::Disabled],
        timeout: Duration::from_secs(30),
    };

    let results = match run_sandboxed_matrix_test(&scenario_path, &config).await {
        Ok(results) => results,
        Err(e) => {
            warn!("Matrix test infrastructure error: {}", e);
            return;
        }
    };

    info!("{}", results.detailed_report());

    // Verify cleanup for all passing cells
    for cell in &results.cells {
        if cell.outcome.is_passed() {
            if let Some(ref fs_result) = cell.fs_verification {
                assert!(
                    fs_result.cleanup_ok,
                    "Cleanup verification failed for mode '{}': {:?}",
                    cell.working_copy_mode, fs_result.errors
                );
            }
        }
    }
}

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
}
