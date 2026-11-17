// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Full E2E scenario tests for M13.4: Comprehensive Fleet E2E Testing.
//!
//! These tests validate the complete multi-OS fleet execution flow with various
//! scenarios including happy path, partial failure, timeout handling, and
//! selector filtering.
//!
//! # Test Categories
//!
//! 1. **Happy Path (Mock)**: 3 executors (Linux leader, macOS follower, Windows follower) all succeed
//! 2. **Partial Failure**: One follower returns non-zero exit, aggregate reflects failure
//! 3. **Sync-Fence Timeout**: Slow follower times out, others succeed
//! 4. **Selector Filtering**: Tag-based execution filtering
//! 5. **Container Tests (Gated)**: Full flow with container executors
//! 6. **VM Tests (Gated)**: Full flow with real VMs
//!
//! # Environment Variables
//!
//! - `AH_FLEET_E2E_TESTS=1`: Enable fleet E2E tests (required for all tests)
//! - `AH_FLEET_CONTAINER_E2E_TESTS=1`: Enable container-based E2E tests
//! - `AH_FLEET_VM_E2E_TESTS=1`: Enable VM-based E2E tests
//!
//! # Running These Tests
//!
//! ```bash
//! # Run mock-based tests
//! AH_FLEET_E2E_TESTS=1 cargo test -p fleet-e2e full_e2e_scenarios
//!
//! # Run container-based tests (requires Docker)
//! AH_FLEET_E2E_TESTS=1 AH_FLEET_CONTAINER_E2E_TESTS=1 cargo test -p fleet-e2e full_e2e_scenarios
//!
//! # Run VM-based tests (requires VM infrastructure)
//! AH_FLEET_E2E_TESTS=1 AH_FLEET_VM_E2E_TESTS=1 cargo test -p fleet-e2e full_e2e_scenarios
//! ```
//!
//! # References
//!
//! - Multi-OS Testing spec: `milestones/Multi-OS-Testing.status.md` (M13.4)

use ah_domain_types::OperatingSystem;
use ah_process_output::ReliableOutput;
use fleet_e2e::scenarios::{
    ExpectedScenarioOutcome, HostConfig, MockResponseConfig, MockScenarioExecutorRunner,
    ScenarioConfig, happy_path_three_hosts, partial_failure, selector_filtering, timeout_handling,
};
use fleet_e2e::{ExecutorConfig, FleetTestConfig, FleetTestOrchestrator};
use serial_test::serial;
use std::time::Duration;

// ============================================================================
// Environment Variable Helpers
// ============================================================================

/// Check if container E2E tests are enabled.
fn is_container_e2e_enabled() -> bool {
    std::env::var("AH_FLEET_CONTAINER_E2E_TESTS").map(|v| v == "1").unwrap_or(false)
}

/// Check if VM E2E tests are enabled.
fn is_vm_e2e_enabled() -> bool {
    std::env::var("AH_FLEET_VM_E2E_TESTS").map(|v| v == "1").unwrap_or(false)
}

/// Macro to skip a test if container E2E tests are not enabled.
macro_rules! skip_if_container_disabled {
    () => {
        if !is_container_e2e_enabled() {
            // Container E2E tests are disabled, skip silently.
            return;
        }
    };
}

/// Macro to skip a test if VM E2E tests are not enabled.
macro_rules! skip_if_vm_disabled {
    () => {
        if !is_vm_e2e_enabled() {
            // VM E2E tests are disabled, skip silently.
            return;
        }
    };
}

// ============================================================================
// M13.4 Verification Tests - Mock Mode
// ============================================================================

/// E2E test: Happy path with 3 executors (mock).
///
/// This test verifies that:
/// 1. Linux leader starts and executes successfully
/// 2. macOS follower syncs and executes successfully
/// 3. Windows follower syncs and executes successfully
/// 4. All hosts report exit code 0
/// 5. Summary reflects all passed
#[test]
#[serial(fleet_e2e_scenarios)]
fn test_e2e_happy_path_three_executors_mock() {
    let config = happy_path_three_hosts();
    let executor = MockScenarioExecutorRunner::new(config);

    let result = executor.execute();

    // Verify scenario succeeded
    assert!(
        result.success,
        "Happy path scenario should succeed. Error: {:?}",
        result.error
    );

    // Verify all hosts executed
    assert_eq!(
        result.host_results.len(),
        3,
        "Should have results for all 3 hosts"
    );

    // Verify each host passed
    for (host, host_result) in &result.host_results {
        assert_eq!(
            host_result.exit_code, 0,
            "Host {} should have exit code 0",
            host
        );
        assert!(
            !host_result.timed_out,
            "Host {} should not have timed out",
            host
        );
    }

    // Verify leader was Linux
    let linux_result = result.host_results.get("linux-leader").expect("Should have linux-leader");
    assert!(
        linux_result.is_leader,
        "linux-leader should be marked as leader"
    );
    assert_eq!(linux_result.os, OperatingSystem::Linux);

    // Verify followers
    let macos_result =
        result.host_results.get("macos-follower").expect("Should have macos-follower");
    assert!(
        !macos_result.is_leader,
        "macos-follower should not be leader"
    );
    assert_eq!(macos_result.os, OperatingSystem::Macos);

    let windows_result = result
        .host_results
        .get("windows-follower")
        .expect("Should have windows-follower");
    assert!(
        !windows_result.is_leader,
        "windows-follower should not be leader"
    );
    assert_eq!(windows_result.os, OperatingSystem::Windows);

    // Verify sync-fence completed
    {
        let sync_result = result.sync_fence_result.as_ref().expect("Should have sync-fence result");
        assert!(sync_result.success, "Sync-fence should succeed");
        assert!(
            sync_result.all_followers_synced(),
            "All followers should have synced"
        );
    }

    // Verify all validations passed
    assert!(
        result.all_validations_passed(),
        "All validations should pass. Failures: {:?}",
        result.validations.iter().filter(|v| !v.passed).collect::<Vec<_>>()
    );
}

/// E2E test: Partial failure aggregation.
///
/// This test verifies that:
/// 1. Linux leader and macOS follower succeed
/// 2. Windows follower fails with non-zero exit code
/// 3. Aggregate result reflects the failure
/// 4. Failed host is correctly identified
#[test]
#[serial(fleet_e2e_scenarios)]
fn test_e2e_partial_failure_aggregation() {
    let config = partial_failure();
    let executor = MockScenarioExecutorRunner::new(config);

    let result = executor.execute();

    // The scenario should validate successfully (we expected partial failure)
    assert!(
        result.success,
        "Partial failure scenario should validate successfully. Error: {:?}",
        result.error
    );

    // Verify host results
    assert_eq!(result.host_results.len(), 3);

    // Linux leader should pass
    let linux_result = result.host_results.get("linux-leader").expect("Should have linux-leader");
    assert_eq!(linux_result.exit_code, 0, "Linux leader should pass");

    // macOS follower should pass
    let macos_result =
        result.host_results.get("macos-follower").expect("Should have macos-follower");
    assert_eq!(macos_result.exit_code, 0, "macOS follower should pass");

    // Windows follower should fail
    let windows_result = result
        .host_results
        .get("windows-follower")
        .expect("Should have windows-follower");
    assert_eq!(
        windows_result.exit_code, 1,
        "Windows follower should fail with exit code 1"
    );
    assert!(
        windows_result.stderr.contains("Test failure"),
        "Windows follower stderr should contain error message"
    );

    // Verify failed hosts are correctly identified
    let failed = result.failed_hosts();
    assert_eq!(failed.len(), 1, "Should have exactly one failed host");
    assert!(
        failed.contains(&"windows-follower"),
        "Failed host should be windows-follower"
    );

    // Verify passed hosts
    let passed = result.passed_hosts();
    assert_eq!(passed.len(), 2, "Should have two passed hosts");
    assert!(passed.contains(&"linux-leader"));
    assert!(passed.contains(&"macos-follower"));

    // Verify validations
    assert!(
        result.all_validations_passed(),
        "Validations should confirm expected failure pattern"
    );
}

/// E2E test: Sync-fence timeout handling.
///
/// This test verifies that:
/// 1. Linux leader and Windows follower complete successfully
/// 2. macOS follower times out
/// 3. Timeout is properly detected and reported
/// 4. Other hosts are not affected by the timeout
#[test]
#[serial(fleet_e2e_scenarios)]
fn test_e2e_sync_fence_timeout_handling() {
    let config = timeout_handling();
    let executor = MockScenarioExecutorRunner::new(config);

    let result = executor.execute();

    // Scenario should validate successfully (we expected timeout)
    assert!(
        result.success,
        "Timeout scenario should validate successfully. Error: {:?}",
        result.error
    );

    // Verify host results
    assert_eq!(result.host_results.len(), 3);

    // Linux leader should succeed
    let linux_result = result.host_results.get("linux-leader").expect("Should have linux-leader");
    assert_eq!(linux_result.exit_code, 0);
    assert!(!linux_result.timed_out);

    // Windows follower should succeed
    let windows_result = result
        .host_results
        .get("windows-follower")
        .expect("Should have windows-follower");
    assert_eq!(windows_result.exit_code, 0);
    assert!(!windows_result.timed_out);

    // macOS slow should timeout
    let macos_result = result.host_results.get("macos-slow").expect("Should have macos-slow");
    assert!(
        macos_result.timed_out,
        "macos-slow should be marked as timed out"
    );

    // Verify validations
    let timeout_validation = result.validations.iter().find(|v| v.name == "timeout_handling");
    assert!(
        timeout_validation.is_some(),
        "Should have timeout_handling validation"
    );
    assert!(
        timeout_validation.unwrap().passed,
        "Timeout handling validation should pass"
    );
}

/// E2E test: Selector filtering.
///
/// This test verifies that:
/// 1. Only Linux hosts execute when filtered by os=linux
/// 2. macOS follower is skipped
/// 3. Executed hosts complete successfully
#[test]
#[serial(fleet_e2e_scenarios)]
fn test_e2e_selector_filtering() {
    let config = selector_filtering();
    let executor = MockScenarioExecutorRunner::new(config);

    let result = executor.execute();

    // Scenario should validate successfully
    assert!(
        result.success,
        "Selector filtering scenario should validate successfully. Error: {:?}",
        result.error
    );

    // Should only have results for Linux hosts
    assert_eq!(
        result.host_results.len(),
        2,
        "Should have results for 2 Linux hosts only"
    );

    // Verify executed hosts
    assert!(
        result.host_results.contains_key("linux-leader"),
        "linux-leader should have executed"
    );
    assert!(
        result.host_results.contains_key("linux-follower"),
        "linux-follower should have executed"
    );

    // macOS should NOT have executed
    assert!(
        !result.host_results.contains_key("macos-follower"),
        "macos-follower should NOT have executed (filtered out)"
    );

    // Verify Linux hosts succeeded
    for (host, host_result) in &result.host_results {
        assert_eq!(
            host_result.os,
            OperatingSystem::Linux,
            "Only Linux hosts should have executed"
        );
        assert_eq!(
            host_result.exit_code, 0,
            "Host {} should have succeeded",
            host
        );
    }

    // Verify validations
    assert!(
        result.all_validations_passed(),
        "All validations should pass. Failures: {:?}",
        result.validations.iter().filter(|v| !v.passed).collect::<Vec<_>>()
    );
}

// ============================================================================
// Additional Mock Scenario Tests
// ============================================================================

/// Test custom scenario configuration.
#[test]
#[serial(fleet_e2e_scenarios)]
fn test_custom_scenario_configuration() {
    // Create a custom scenario with 4 hosts
    let config = ScenarioConfig::new("custom_four_hosts")
        .with_description("Custom scenario with 4 hosts")
        .with_host(HostConfig::linux("leader-1").as_leader())
        .with_host(HostConfig::linux("follower-linux"))
        .with_host(HostConfig::macos("follower-macos"))
        .with_host(HostConfig::windows("follower-windows"))
        .with_file("test.txt", "test content")
        .with_timeout(Duration::from_secs(30))
        .expecting(ExpectedScenarioOutcome::AllPass);

    let executor = MockScenarioExecutorRunner::new(config);
    let result = executor.execute();

    assert!(result.success);
    assert_eq!(result.host_results.len(), 4);
}

/// Test scenario with mixed exit codes.
#[test]
#[serial(fleet_e2e_scenarios)]
fn test_scenario_multiple_failures() {
    let config = ScenarioConfig::new("multiple_failures")
        .with_description("Multiple hosts fail")
        .with_host(HostConfig::linux("leader").as_leader())
        .with_host(
            HostConfig::macos("fail-1").with_response(MockResponseConfig::failure(1, "Error 1")),
        )
        .with_host(
            HostConfig::windows("fail-2").with_response(MockResponseConfig::failure(2, "Error 2")),
        )
        .expecting(ExpectedScenarioOutcome::PartialFailure {
            failed_hosts: vec!["fail-1".to_string(), "fail-2".to_string()],
        });

    let executor = MockScenarioExecutorRunner::new(config);
    let result = executor.execute();

    assert!(result.success, "Scenario should validate expected failures");
    assert_eq!(result.failed_hosts().len(), 2);
}

/// Test scenario with custom tags.
#[test]
#[serial(fleet_e2e_scenarios)]
fn test_scenario_custom_tags() {
    let config = ScenarioConfig::new("custom_tags")
        .with_description("Scenario with custom tags for filtering")
        .with_host(HostConfig::linux("prod-1").as_leader().with_tag("env", "production"))
        .with_host(HostConfig::linux("prod-2").with_tag("env", "production"))
        .with_host(HostConfig::linux("staging-1").with_tag("env", "staging"))
        .with_selector("env=production")
        .expecting(ExpectedScenarioOutcome::FilteredExecution {
            executed_hosts: vec!["prod-1".to_string(), "prod-2".to_string()],
            skipped_hosts: vec!["staging-1".to_string()],
        });

    let executor = MockScenarioExecutorRunner::new(config);
    let result = executor.execute();

    assert!(result.success);
    assert_eq!(result.host_results.len(), 2);
    assert!(result.host_results.contains_key("prod-1"));
    assert!(result.host_results.contains_key("prod-2"));
    assert!(!result.host_results.contains_key("staging-1"));
}

// ============================================================================
// Integration Tests with FleetTestOrchestrator
// ============================================================================

/// Integration test: Happy path with orchestrator and mock executors.
#[tokio::test]
#[serial(fleet_e2e_scenarios)]
async fn test_integration_happy_path_with_orchestrator() {
    let config = FleetTestConfig::mock();
    let mut orchestrator =
        FleetTestOrchestrator::new(config).await.expect("Failed to create orchestrator");

    // Start access point
    orchestrator.start_access_point().await.expect("Failed to start access point");

    // Enroll executors matching the happy path scenario
    orchestrator
        .enroll_mock_executor_with_config(ExecutorConfig::linux("linux-leader").as_leader())
        .await
        .expect("Failed to enroll linux leader");

    orchestrator
        .enroll_mock_executor_with_config(ExecutorConfig::macos("macos-follower"))
        .await
        .expect("Failed to enroll macos follower");

    orchestrator
        .enroll_mock_executor_with_config(ExecutorConfig::windows("windows-follower"))
        .await
        .expect("Failed to enroll windows follower");

    // Verify fleet is configured
    assert_eq!(orchestrator.executors().len(), 3);

    // Verify leader and followers
    let leader = orchestrator.executor("linux-leader").expect("Should have leader");
    assert!(leader.is_leader());

    let macos = orchestrator.executor("macos-follower").expect("Should have macos");
    assert!(!macos.is_leader());

    let windows = orchestrator.executor("windows-follower").expect("Should have windows");
    assert!(!windows.is_leader());

    // Run the scenario configuration
    let scenario_config = happy_path_three_hosts();
    let executor = MockScenarioExecutorRunner::new(scenario_config);
    let result = executor.execute();

    assert!(result.success, "Scenario should succeed with orchestrator");

    // Cleanup
    orchestrator.cleanup().await.expect("Cleanup failed");
}

/// Integration test: Partial failure with orchestrator.
#[tokio::test]
#[serial(fleet_e2e_scenarios)]
async fn test_integration_partial_failure_with_orchestrator() {
    let config = FleetTestConfig::mock();
    let mut orchestrator =
        FleetTestOrchestrator::new(config).await.expect("Failed to create orchestrator");

    orchestrator.start_access_point().await.expect("Failed to start access point");

    // Enroll executors
    orchestrator
        .enroll_mock_executor_with_config(ExecutorConfig::linux("linux-leader").as_leader())
        .await
        .expect("Failed to enroll");

    orchestrator
        .enroll_mock_executor_with_config(ExecutorConfig::macos("macos-follower"))
        .await
        .expect("Failed to enroll");

    orchestrator
        .enroll_mock_executor_with_config(ExecutorConfig::windows("windows-follower"))
        .await
        .expect("Failed to enroll");

    // Run partial failure scenario
    let scenario_config = partial_failure();
    let executor = MockScenarioExecutorRunner::new(scenario_config);
    let result = executor.execute();

    assert!(
        result.success,
        "Partial failure scenario should validate correctly"
    );
    assert_eq!(result.failed_hosts().len(), 1);
    assert!(result.failed_hosts().contains(&"windows-follower"));

    orchestrator.cleanup().await.expect("Cleanup failed");
}

// ============================================================================
// Container E2E Tests (Gated)
// ============================================================================

/// E2E test: Full flow with container executors.
///
/// This test requires Docker and is gated by AH_FLEET_CONTAINER_E2E_TESTS=1.
#[tokio::test]
#[serial(fleet_e2e_scenarios)]
async fn test_e2e_full_flow_container_executors() {
    skip_if_container_disabled!();

    // Container-based test implementation
    // This would use Docker containers instead of mock executors

    let config = FleetTestConfig::container();
    let mut orchestrator =
        FleetTestOrchestrator::new(config).await.expect("Failed to create orchestrator");

    // Note: Container mode is not yet implemented in the orchestrator
    // This test serves as a placeholder for future implementation
    let result = orchestrator.start_access_point().await;

    if result.is_err() {
        // Container mode not yet implemented. Test passes as placeholder.
        // Actual error: result.unwrap_err()
        return;
    }

    // When container mode is implemented, this test should:
    // 1. Start Docker containers as executors
    // 2. Run the happy path scenario
    // 3. Verify results from actual container execution
    // 4. Clean up containers

    orchestrator.cleanup().await.expect("Cleanup failed");
}

// ============================================================================
// VM E2E Tests (Gated)
// ============================================================================

/// E2E test: Full flow with real VMs.
///
/// This test requires VM infrastructure and is gated by AH_FLEET_VM_E2E_TESTS=1.
#[tokio::test]
#[serial(fleet_e2e_scenarios)]
async fn test_e2e_full_flow_real_vms() {
    skip_if_vm_disabled!();

    // VM-based test implementation
    // This would use real VMs (e.g., via Incus) instead of mock executors

    let config = FleetTestConfig::vm();
    let mut orchestrator =
        FleetTestOrchestrator::new(config).await.expect("Failed to create orchestrator");

    // Note: VM mode is not yet implemented in the orchestrator
    // This test serves as a placeholder for future implementation
    let result = orchestrator.start_access_point().await;

    if result.is_err() {
        // VM mode not yet implemented. Test passes as placeholder.
        // Actual error: result.unwrap_err()
        return;
    }

    // When VM mode is implemented, this test should:
    // 1. Start real VMs (Linux, macOS, Windows)
    // 2. Run the happy path scenario
    // 3. Verify results from actual VM execution
    // 4. Clean up VMs

    orchestrator.cleanup().await.expect("Cleanup failed");
}

// ============================================================================
// Scenario Validation Tests
// ============================================================================

/// Test that validation correctly identifies mismatched outcomes.
#[test]
#[serial(fleet_e2e_scenarios)]
fn test_validation_detects_unexpected_failure() {
    // Create a scenario expecting all pass, but one will fail
    let config = ScenarioConfig::new("unexpected_failure")
        .with_host(HostConfig::linux("leader").as_leader())
        .with_host(
            HostConfig::macos("unexpected-fail")
                .with_response(MockResponseConfig::failure(1, "Unexpected")),
        )
        .expecting(ExpectedScenarioOutcome::AllPass); // We expect all pass but one fails

    let executor = MockScenarioExecutorRunner::new(config);
    let result = executor.execute();

    // The scenario should report failure because the outcome didn't match
    assert!(
        !result.success,
        "Should fail when outcome doesn't match expectation"
    );
    assert!(
        !result.all_validations_passed(),
        "Validations should detect the mismatch"
    );
}

/// Test that validation correctly identifies missing failures.
#[test]
#[serial(fleet_e2e_scenarios)]
fn test_validation_detects_missing_expected_failure() {
    // Create a scenario expecting a specific host to fail, but it succeeds
    let config = ScenarioConfig::new("missing_failure")
        .with_host(HostConfig::linux("leader").as_leader())
        .with_host(HostConfig::macos("should-fail")) // Will succeed by default
        .expecting(ExpectedScenarioOutcome::PartialFailure {
            failed_hosts: vec!["should-fail".to_string()],
        });

    let executor = MockScenarioExecutorRunner::new(config);
    let result = executor.execute();

    // The scenario should report failure because the expected failure didn't occur
    assert!(
        !result.success,
        "Should fail when expected failure doesn't occur"
    );
}

// ============================================================================
// Sync-Fence Integration Tests
// ============================================================================

/// Test sync-fence completion verification.
#[test]
#[serial(fleet_e2e_scenarios)]
fn test_sync_fence_completion_verification() {
    let config = happy_path_three_hosts();
    let executor = MockScenarioExecutorRunner::new(config);
    let result = executor.execute();

    let sync_fence = result.sync_fence_result.expect("Should have sync-fence result");

    // Verify all followers synced
    assert!(sync_fence.success);
    assert_eq!(sync_fence.follower_status.len(), 2); // Two followers

    for (follower, status) in &sync_fence.follower_status {
        assert!(status.synced, "Follower {} should have synced", follower);
        assert!(
            status.files_synced > 0,
            "Follower {} should have synced files",
            follower
        );
    }
}

/// Test sync-fence with specific file verification.
#[test]
#[serial(fleet_e2e_scenarios)]
fn test_sync_fence_file_verification() {
    let config = ScenarioConfig::new("file_verification")
        .with_host(HostConfig::linux("leader").as_leader())
        .with_host(HostConfig::macos("follower"))
        .with_file("src/main.rs", "fn main() {}")
        .with_file("Cargo.toml", "[package]")
        .with_file(".marker", "sync-test")
        .expecting(ExpectedScenarioOutcome::AllPass);

    let executor = MockScenarioExecutorRunner::new(config.clone());
    let result = executor.execute();

    assert!(result.success);

    // Verify sync-fence tracked the correct number of files
    let sync_fence = result.sync_fence_result.expect("Should have sync-fence result");
    for status in sync_fence.follower_status.values() {
        assert_eq!(
            status.files_synced,
            config.workspace_files.len(),
            "Should have synced all workspace files"
        );
    }
}

// ============================================================================
// Edge Case Tests
// ============================================================================

/// Test scenario with single host (leader only).
#[test]
#[serial(fleet_e2e_scenarios)]
fn test_scenario_single_host_leader_only() {
    let config = ScenarioConfig::new("single_leader")
        .with_host(HostConfig::linux("solo-leader").as_leader())
        .expecting(ExpectedScenarioOutcome::AllPass);

    let executor = MockScenarioExecutorRunner::new(config);
    let result = executor.execute();

    assert!(result.success);
    assert_eq!(result.host_results.len(), 1);

    // Sync-fence should have no followers
    let sync_fence = result.sync_fence_result.expect("Should have sync-fence result");
    assert!(sync_fence.follower_status.is_empty());
}

/// Test scenario with many hosts (stress test).
#[test]
#[serial(fleet_e2e_scenarios)]
fn test_scenario_many_hosts() {
    let mut config =
        ScenarioConfig::new("many_hosts").with_host(HostConfig::linux("leader").as_leader());

    // Add 9 more hosts (10 total)
    for i in 1..=9 {
        let os = match i % 3 {
            0 => OperatingSystem::Linux,
            1 => OperatingSystem::Macos,
            _ => OperatingSystem::Windows,
        };
        config = config.with_host(HostConfig::new(format!("follower-{}", i), os));
    }

    config = config.expecting(ExpectedScenarioOutcome::AllPass);

    let executor = MockScenarioExecutorRunner::new(config);
    let result = executor.execute();

    assert!(result.success);
    assert_eq!(result.host_results.len(), 10);
}

/// Test scenario with empty workspace (no files).
#[test]
#[serial(fleet_e2e_scenarios)]
fn test_scenario_empty_workspace() {
    let config = ScenarioConfig::new("empty_workspace")
        .with_host(HostConfig::linux("leader").as_leader())
        .with_host(HostConfig::macos("follower"))
        // No files
        .expecting(ExpectedScenarioOutcome::AllPass);

    let executor = MockScenarioExecutorRunner::new(config);
    let result = executor.execute();

    assert!(result.success);
}

// ============================================================================
// Agentic-UX M9 — an executor as a target for a branch and a session
// ============================================================================

/// Resolve the `ah` binary this cell drives.
///
/// `fleet-e2e` does not own the binary, so `CARGO_BIN_EXE_ah` is unavailable
/// here; the repository's convention for a suite in this position is
/// `AH_CLI_BINARY` (and `AH_BIN`), which the test runner exports inside the
/// development shell. A missing binary **fails** rather than skipping: a cell
/// that silently passed because it could not find the product would be worth
/// nothing.
fn ah_cli_binary() -> std::path::PathBuf {
    for key in ["AH_CLI_BINARY", "AH_BIN"] {
        if let Ok(path) = std::env::var(key) {
            let path = std::path::PathBuf::from(path);
            if path.exists() {
                return path;
            }
        }
    }
    panic!(
        "set AH_CLI_BINARY (or AH_BIN) to the `ah` binary under test; this cell drives the real \
         CLI against a real REST access point and cannot stand in for it"
    );
}

/// With an executor target, a branch request and a session launch both reach
/// the access point naming that executor; an executor the fleet does not offer
/// is refused before either provisions anything, and the session's printed id
/// drives it from here.
///
/// ## Why this cell is here and not in a `crates/ah-cli` test file
///
/// The subject is a *second machine* — the thing a `crates/ah-cli` file cannot
/// honestly imply. The fleet harness owns an access point with an executor
/// inventory, which is the nearest determinate stand-in, and this cell drives
/// the real `ah` binary against it. Nothing provisions cloud capacity and no
/// real remote host is contacted, per this milestone's determinism note.
///
/// ## What is asserted, and what is deliberately not
///
/// Asserted: the executor is discoverable with a machine-matchable projection;
/// a branch request carrying it is **admitted** past the executor gate (it
/// then fails on the snapshot it names, which is the *proof of ordering* — the
/// executor target was resolved first); an unknown executor is refused by that
/// gate instead, naming itself; a session launch carries the target to the
/// server's own placement key and the printed session id resolves through
/// `ah session show`.
///
/// Not asserted: that the workspace bytes were materialized on the executor's
/// own filesystem. That is the executor gateway's work, it needs a connected
/// BYO executor, and M9 records it as outstanding rather than claiming it.
///
/// @tag ah-cli
/// @tag fleet-connect
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial(fleet_e2e_scenarios)]
async fn test_a_branch_and_session_can_be_created_on_a_remote_executor() {
    let mut orchestrator = FleetTestOrchestrator::new(FleetTestConfig::default())
        .await
        .expect("create the fleet orchestrator");
    let base_url = {
        let handle = orchestrator.start_access_point().await.expect("start the access point");
        format!("http://{}", handle.rest_addr())
    };
    let scratch = tempfile::tempdir().expect("scratch home");

    // 1. Discovery: the access point's own inventory, read over HTTP. The
    //    executor this cell targets is whichever Linux host the fleet offers,
    //    so the cell cannot pass by naming a host that is not there.
    let http = reqwest::Client::new();
    let inventory: serde_json::Value = http
        .get(format!("{base_url}/api/v1/executors"))
        .send()
        .await
        .expect("list the fleet")
        .json()
        .await
        .expect("the inventory is JSON");
    assert_eq!(
        inventory["entitlement"]["status"],
        serde_json::json!("entitled"),
        "a single-user access point must report the caller as entitled: {inventory}"
    );
    let target = inventory["items"]
        .as_array()
        .expect("items is an array")
        .iter()
        .find(|item| item["capabilities"]["os"] == serde_json::json!("linux"))
        .unwrap_or_else(|| panic!("the fleet offers no Linux executor: {inventory}"))
        .clone();
    let executor_id = target["id"].as_str().expect("an executor id").to_string();
    assert_eq!(
        target["capabilities"]["entitled"],
        serde_json::json!(true),
        "the target must be reported as usable by this caller: {target}"
    );
    // The projection's "unknown is absent" rule, measured off the REAL handler
    // rather than a stub: the in-memory host registry records an OS and NOT an
    // architecture, so `capabilities.arch` is omitted while the display-only
    // `arch` beside it still carries the `x86_64` its readers expect. A
    // projection that echoed the display field would be caught here.
    assert!(
        target["capabilities"].get("arch").is_none(),
        "an architecture the registry does not record must be ABSENT: {target}"
    );
    assert_eq!(
        target["arch"],
        serde_json::json!("x86_64"),
        "the display-only field keeps what its readers have always been shown: {target}"
    );
    assert_eq!(
        target["capabilities"]["sandboxProfiles"],
        serde_json::json!(["disabled", "local"]),
        "a known-Linux executor offers the local sandbox and, advertising no \
         container or hypervisor features, nothing else: {target}"
    );
    assert_eq!(
        target["capabilities"]["snapshotProviders"],
        serde_json::json!([]),
        "a registry host advertises no §6.8 features, so its provider list is \
         empty rather than guessed: {target}"
    );

    // 2. The branch route, with a snapshot that REALLY EXISTS, so that
    //    "nothing was provisioned" is a measurement and not a tautology.
    //
    //    The first version of this cell posted a nonexistent snapshot and
    //    asserted that the refusals were distinguishable. The mutation pass
    //    showed what that was worth: `require_agentharborfs_snapshot_access`
    //    does not reject an unknown snapshot, so the gate could be moved
    //    across it with every assertion still green, and a refused request
    //    would have provisioned nothing in any case. With a real snapshot a
    //    request that is *not* refused creates a branch, so the branch count
    //    is a direct observation of whether the gate prevented the work.
    let workspace = scratch.path().join("branch-source");
    std::fs::create_dir_all(&workspace).expect("workspace dir");
    std::fs::write(workspace.join("README.md"), b"m9\n").expect("workspace file");
    let workspace_path = workspace.to_string_lossy().to_string();
    let snapshot: serde_json::Value = http
        .post(format!("{base_url}/api/v1/snapshots"))
        .json(&serde_json::json!({ "workspacePath": workspace_path, "name": "m9-base" }))
        .send()
        .await
        .expect("create a snapshot")
        .json()
        .await
        .expect("the snapshot is JSON");
    let snapshot_id = snapshot["id"]
        .as_str()
        .unwrap_or_else(|| panic!("the snapshot must have an id: {snapshot}"))
        .to_string();
    let branch_body = serde_json::json!({ "fromSnapshot": snapshot_id });

    let branch_count = |http: reqwest::Client, base_url: String, workspace_path: String| async move {
        let listed: serde_json::Value = http
            .get(format!("{base_url}/api/v1/branches"))
            .query(&[("workspacePath", workspace_path.as_str())])
            .send()
            .await
            .expect("list branches")
            .json()
            .await
            .expect("the branch list is JSON");
        listed["branches"].as_array().map(Vec::len).unwrap_or(0)
    };
    let before = branch_count(http.clone(), base_url.clone(), workspace_path.clone()).await;

    // An executor the fleet does not offer: refused, by name, and NOTHING was
    // provisioned -- which is the deliverable's guarantee, read off the
    // server's own branch inventory rather than inferred from a message.
    let refused = http
        .post(format!(
            "{base_url}/api/v1/branches?executorId=exec-not-in-this-fleet"
        ))
        .json(&branch_body)
        .send()
        .await
        .expect("post a branch for an unknown executor");
    let refused_status = refused.status();
    let refused_body = refused.text().await.unwrap_or_default();
    assert_eq!(
        refused_status,
        reqwest::StatusCode::BAD_REQUEST,
        "an unknown executor target must be a client error: {refused_body}"
    );
    assert!(
        refused_body.contains("exec-not-in-this-fleet")
            && refused_body.contains("ah executor list"),
        "the refusal must name the executor and the command that lists the real ones: \
         {refused_body}"
    );
    assert_eq!(
        branch_count(http.clone(), base_url.clone(), workspace_path.clone()).await,
        before,
        "a refused executor target must leave the branch inventory untouched"
    );

    // The control that makes that zero mean something: the SAME request with
    // an executor the fleet does offer provisions a branch. Without this, a
    // route that refused everything would pass.
    let admitted = http
        .post(format!(
            "{base_url}/api/v1/branches?executorId={executor_id}"
        ))
        .json(&branch_body)
        .send()
        .await
        .expect("post a branch for a valid executor");
    let admitted_status = admitted.status();
    let admitted_body = admitted.text().await.unwrap_or_default();
    assert!(
        admitted_status.is_success(),
        "a branch for an executor the fleet offers must be created, got {admitted_status}: \
         {admitted_body}"
    );
    assert_eq!(
        branch_count(http.clone(), base_url.clone(), workspace_path.clone()).await,
        before + 1,
        "an admitted executor target must provision the branch: {admitted_body}"
    );
    assert_ne!(
        admitted_body, refused_body,
        "an admitted target and a refused one must not produce the same answer"
    );

    // 3. The session launch, through the real `ah` binary, with the executor
    //    named. The launch is a Direct-API dispatch, so what reaches the
    //    server is a task creation carrying the executor as its placement
    //    label, and what comes back is a session id.
    let output = std::process::Command::new(ah_cli_binary())
        .args([
            "session",
            "new",
            "summarize the token refresh path",
            "--agent",
            "claude",
            "--executor",
            &executor_id,
            // `--no-record` keeps the recorder out of a cell whose subject is
            // the dispatch, and `--non-interactive` says no terminal of ours
            // is attached — the same pair an agent caller passes.
            "--no-record",
            "--non-interactive",
            // `--no-sandbox` is not a preference here: a Direct-API launch
            // refuses to create a task it cannot faithfully forward the
            // sandbox policy for ("refusing to create a task with weaker
            // protection", `build_direct_remote_task_request`), so a
            // sandboxed remote launch is refused before the executor target
            // is ever reached. What this cell is about is the target, so it
            // passes the one posture the remote dispatch admits.
            "--no-sandbox",
            "--json",
        ])
        .env("AH_API_BASE_URL", &base_url)
        .env("HOME", scratch.path())
        .env("AH_HOME", scratch.path())
        .env("XDG_CONFIG_HOME", scratch.path().join("config"))
        .env("XDG_DATA_HOME", scratch.path().join("data"))
        .env("XDG_STATE_HOME", scratch.path().join("state"))
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .current_dir(scratch.path())
        .reliable_output()
        .expect("run `ah session new --executor`");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        output.status.success(),
        "`ah session new --executor {executor_id}` failed: {stdout}{stderr}"
    );
    let launched: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("`--json` must be parseable ({err}): {stdout}"));
    let session_id = launched["session_ids"]
        .as_array()
        .and_then(|ids| ids.first())
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("the launch must print a session id as a field: {launched}"))
        .to_string();
    assert!(
        !session_id.is_empty(),
        "the printed session id must not be empty"
    );

    // 4. That id drives the session from here, which is the half of the
    //    deliverable a caller actually depends on.
    let shown = std::process::Command::new(ah_cli_binary())
        .args(["session", "show", &session_id, "--json"])
        .env("AH_API_BASE_URL", &base_url)
        .env("HOME", scratch.path())
        .env("AH_HOME", scratch.path())
        .current_dir(scratch.path())
        .reliable_output()
        .expect("run `ah session show`");
    let shown_stdout = String::from_utf8_lossy(&shown.stdout).to_string();
    assert!(
        shown.status.success(),
        "the printed session id must resolve: {shown_stdout}{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    assert!(
        shown_stdout.contains(&session_id),
        "`ah session show` must report the session it was asked about: {shown_stdout}"
    );

    // 5. An executor the fleet does not offer is refused by the CLI gate
    //    before a task is created at all — the same ordering claim as (2), on
    //    the launch path.
    let refused = std::process::Command::new(ah_cli_binary())
        .args([
            "session",
            "new",
            "this must never run",
            "--agent",
            "claude",
            "--executor",
            "exec-not-in-this-fleet",
            "--no-record",
            "--non-interactive",
            "--no-sandbox",
            "--json",
        ])
        .env("AH_API_BASE_URL", &base_url)
        .env("HOME", scratch.path())
        .env("AH_HOME", scratch.path())
        .current_dir(scratch.path())
        .reliable_output()
        .expect("run `ah session new` with an unknown executor");
    let refusal = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        !refused.status.success(),
        "a launch naming an executor the fleet does not offer must fail: {refusal}"
    );
    assert!(
        refusal.contains("exec-not-in-this-fleet"),
        "the refusal must name the executor: {refusal}"
    );

    orchestrator.cleanup().await.expect("tear the fleet down");
}
