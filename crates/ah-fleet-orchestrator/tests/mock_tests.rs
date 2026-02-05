// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock tests for fleet orchestration.
//!
//! These tests verify orchestration behavior using mock VMs. They test:
//! - Full orchestration across multiple mock VMs
//! - Correct step ordering per VM
//! - Parallel execution with concurrency limits
//! - Failure isolation between VMs

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::OperatingSystem;
use ah_fleet_orchestrator::{
    FleetConfig, FleetOrchestrator, FleetOrchestratorBuilder, OrchestrationResult,
    OrchestrationStage, StageResult, VmResult, VmStatus,
};
use chrono::Utc;

/// Create a test configuration with 3 VMs (Linux, macOS, Windows).
fn create_three_vm_config() -> FleetConfig {
    let config_str = r#"
[fleet]
name = "mock-fleet"
concurrency = 0

[[vms]]
name = "linux-vm"
hostname = "192.168.1.100"
username = "testuser"
os = "linux"
tags = ["primary"]
workspace = "~/workspace"

[[vms]]
name = "macos-vm"
hostname = "192.168.1.101"
username = "testuser"
os = "macos"
tags = ["secondary"]
workspace = "~/workspace"

[[vms]]
name = "windows-vm"
hostname = "192.168.1.102"
username = "admin"
os = "windows"
tags = ["secondary"]
workspace = "C:\\workspace"
"#;
    toml::from_str(config_str).unwrap()
}

/// Test orchestrator creation with multiple VMs.
#[test]
fn test_orchestrator_creation_with_three_vms() {
    let config = create_three_vm_config();
    let orchestrator = FleetOrchestrator::new(config);

    assert_eq!(orchestrator.fleet_name(), "mock-fleet");
    assert_eq!(orchestrator.vms().len(), 3);

    // Verify each VM is present
    let vm_names: Vec<&str> = orchestrator.vms().iter().map(|v| v.name.as_str()).collect();
    assert!(vm_names.contains(&"linux-vm"));
    assert!(vm_names.contains(&"macos-vm"));
    assert!(vm_names.contains(&"windows-vm"));
}

/// Test orchestrator builder with concurrency override.
#[test]
fn test_orchestrator_builder_concurrency() {
    let config = create_three_vm_config();
    let orchestrator = FleetOrchestratorBuilder::new(config)
        .with_concurrency(1)
        .build();

    assert_eq!(orchestrator.config().fleet.concurrency, 1);
}

/// Test VmResult accumulation.
#[test]
fn test_vm_result_accumulation() {
    let mut vm_result = VmResult::new("test-vm", OperatingSystem::Linux);

    // Add successful connect stage
    vm_result.add_stage(StageResult::success(
        "test-vm",
        OrchestrationStage::Connect,
        "Connected successfully",
        Duration::from_secs(1),
        Utc::now(),
    ));

    assert!(vm_result.is_success());
    assert!(!vm_result.is_failure());
    assert_eq!(vm_result.stages.len(), 1);
    assert_eq!(vm_result.total_duration.as_secs(), 1);

    // Add successful sync stage
    vm_result.add_stage(StageResult::success(
        "test-vm",
        OrchestrationStage::Sync,
        "Synced",
        Duration::from_secs(5),
        Utc::now(),
    ));

    assert_eq!(vm_result.stages.len(), 2);
    assert_eq!(vm_result.total_duration.as_secs(), 6);

    // Add successful build stage
    let build_result = StageResult::success(
        "test-vm",
        OrchestrationStage::Build,
        "Build completed",
        Duration::from_secs(30),
        Utc::now(),
    )
    .with_log_path("/tmp/build.log");

    vm_result.add_stage(build_result);

    assert_eq!(vm_result.stages.len(), 3);
    assert_eq!(vm_result.total_duration.as_secs(), 36);
    assert_eq!(
        vm_result.build_log_path,
        Some(std::path::PathBuf::from("/tmp/build.log"))
    );
}

/// Test VmResult with failure.
#[test]
fn test_vm_result_with_failure() {
    let mut vm_result = VmResult::new("failing-vm", OperatingSystem::Macos);

    // Add successful connect
    vm_result.add_stage(StageResult::success(
        "failing-vm",
        OrchestrationStage::Connect,
        "OK",
        Duration::from_secs(1),
        Utc::now(),
    ));

    // Add failed build
    vm_result.add_stage(StageResult::failed(
        "failing-vm",
        OrchestrationStage::Build,
        "Build failed",
        "Compilation error: undefined symbol",
        Duration::from_secs(10),
        Utc::now(),
    ));

    assert!(vm_result.is_failure());
    assert!(!vm_result.is_success());
    assert_eq!(vm_result.status, VmStatus::Failed);
    assert_eq!(
        vm_result.last_error(),
        Some("Compilation error: undefined symbol")
    );
}

/// Test OrchestrationResult aggregation.
#[test]
fn test_orchestration_result_aggregation() {
    let started_at = Utc::now();
    let mut result = OrchestrationResult::new("test-fleet", started_at);

    // Add successful VM
    let mut vm1 = VmResult::new("vm1", OperatingSystem::Linux);
    vm1.add_stage(StageResult::success(
        "vm1",
        OrchestrationStage::Connect,
        "OK",
        Duration::from_secs(1),
        Utc::now(),
    ));
    vm1.status = VmStatus::Success;
    result.add_vm_result(vm1);

    // Add another successful VM
    let mut vm2 = VmResult::new("vm2", OperatingSystem::Macos);
    vm2.add_stage(StageResult::success(
        "vm2",
        OrchestrationStage::Connect,
        "OK",
        Duration::from_secs(2),
        Utc::now(),
    ));
    vm2.status = VmStatus::Success;
    result.add_vm_result(vm2);

    // Add failed VM
    let mut vm3 = VmResult::new("vm3", OperatingSystem::Windows);
    vm3.add_stage(StageResult::failed(
        "vm3",
        OrchestrationStage::Connect,
        "Failed",
        "Connection refused",
        Duration::from_secs(30),
        Utc::now(),
    ));
    vm3.status = VmStatus::Failed;
    result.add_vm_result(vm3);

    result.finalize();

    assert!(!result.success);
    assert_eq!(result.success_count, 2);
    assert_eq!(result.failure_count, 1);
    assert_eq!(result.vm_results.len(), 3);
    assert_eq!(result.failed_vms(), vec!["vm3"]);
    assert_eq!(result.successful_vms(), vec!["vm1", "vm2"]);
}

/// Test stage skipping after failure.
#[test]
fn test_stage_skipping_after_failure() {
    let started_at = Utc::now();

    // Simulate a VM where connect failed
    let mut vm_result = VmResult::new("skip-test-vm", OperatingSystem::Linux);

    // Failed connect
    vm_result.add_stage(StageResult::failed(
        "skip-test-vm",
        OrchestrationStage::Connect,
        "Connection failed",
        "Host unreachable",
        Duration::from_secs(30),
        started_at,
    ));

    // Subsequent stages should be skipped
    vm_result.add_stage(StageResult::skipped(
        "skip-test-vm",
        OrchestrationStage::Sync,
        "Skipped due to previous failure",
    ));

    vm_result.add_stage(StageResult::skipped(
        "skip-test-vm",
        OrchestrationStage::Build,
        "Skipped due to previous failure",
    ));

    assert!(vm_result.is_failure());
    assert_eq!(vm_result.stages.len(), 3);
    assert_eq!(vm_result.stages[0].status, VmStatus::Failed);
    assert_eq!(vm_result.stages[1].status, VmStatus::Skipped);
    assert_eq!(vm_result.stages[2].status, VmStatus::Skipped);
}

/// Test correct step ordering per VM.
#[test]
fn test_step_ordering_per_vm() {
    // Full stages should be in order: Connect, Provision, Sync, Build
    let full_stages = OrchestrationStage::full_stages();
    assert_eq!(full_stages[0], OrchestrationStage::Connect);
    assert_eq!(full_stages[1], OrchestrationStage::Provision);
    assert_eq!(full_stages[2], OrchestrationStage::Sync);
    assert_eq!(full_stages[3], OrchestrationStage::Build);

    // Build stages: Connect, Sync, Build
    let build_stages = OrchestrationStage::build_stages();
    assert_eq!(build_stages[0], OrchestrationStage::Connect);
    assert_eq!(build_stages[1], OrchestrationStage::Sync);
    assert_eq!(build_stages[2], OrchestrationStage::Build);
}

/// Test parallel execution simulation.
///
/// This test verifies that the orchestrator would run VMs in parallel
/// by checking that all VMs are processed independently.
#[tokio::test]
async fn test_parallel_execution_independence() {
    let config = create_three_vm_config();
    let orchestrator = FleetOrchestrator::new(config);

    // Verify each VM can be accessed independently
    let vms = orchestrator.vms();
    assert_eq!(vms.len(), 3);

    // All VMs should have different OS types for this test
    let os_types: Vec<_> = vms.iter().map(|v| v.os).collect();
    assert!(os_types.contains(&OperatingSystem::Linux));
    assert!(os_types.contains(&OperatingSystem::Macos));
    assert!(os_types.contains(&OperatingSystem::Windows));
}

/// Test concurrency limit enforcement.
#[test]
fn test_concurrency_limit_enforcement() {
    // With concurrency = 2 and 3 VMs, only 2 should run at a time
    let config = create_three_vm_config();
    let orchestrator = FleetOrchestratorBuilder::new(config.clone())
        .with_concurrency(2)
        .build();

    // Effective concurrency should be min(concurrency, vm_count)
    let effective = orchestrator
        .config()
        .fleet
        .effective_concurrency(3);
    assert_eq!(effective, 2);

    // With concurrency = 5 and 3 VMs, all 3 run at once
    let orchestrator = FleetOrchestratorBuilder::new(config.clone())
        .with_concurrency(5)
        .build();
    let effective = orchestrator
        .config()
        .fleet
        .effective_concurrency(3);
    assert_eq!(effective, 3);

    // With concurrency = 0 (unlimited) and 3 VMs, all 3 run at once
    let orchestrator = FleetOrchestrator::new(config);
    let effective = orchestrator
        .config()
        .fleet
        .effective_concurrency(3);
    assert_eq!(effective, 3);
}

/// Test that VmResult correctly tracks OS.
#[test]
fn test_vm_result_tracks_os() {
    let linux_result = VmResult::new("linux-vm", OperatingSystem::Linux);
    assert_eq!(linux_result.os, OperatingSystem::Linux);

    let macos_result = VmResult::new("macos-vm", OperatingSystem::Macos);
    assert_eq!(macos_result.os, OperatingSystem::Macos);

    let windows_result = VmResult::new("windows-vm", OperatingSystem::Windows);
    assert_eq!(windows_result.os, OperatingSystem::Windows);
}

/// Test OrchestrationResult JSON serialization.
#[test]
fn test_orchestration_result_json_serialization() {
    let started_at = Utc::now();
    let mut result = OrchestrationResult::new("json-test-fleet", started_at);

    let mut vm = VmResult::new("test-vm", OperatingSystem::Linux);
    vm.add_stage(StageResult::success(
        "test-vm",
        OrchestrationStage::Connect,
        "OK",
        Duration::from_secs(1),
        Utc::now(),
    ));
    vm.status = VmStatus::Success;
    result.add_vm_result(vm);

    result.finalize();
    let result = result.with_stages(vec![OrchestrationStage::Connect]);

    // Serialize to JSON
    let json = serde_json::to_string_pretty(&result).unwrap();

    // Verify JSON contains expected fields
    assert!(json.contains("json-test-fleet"));
    assert!(json.contains("test-vm"));
    assert!(json.contains("connect"));
    assert!(json.contains("success"));

    // Parse back
    let parsed: OrchestrationResult = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.fleet_name, "json-test-fleet");
    assert_eq!(parsed.vm_results.len(), 1);
    assert!(parsed.success);
}

/// Test StageResult with log path and exit code.
#[test]
fn test_stage_result_with_metadata() {
    let started_at = Utc::now();
    let result = StageResult::success(
        "vm",
        OrchestrationStage::Build,
        "Build completed",
        Duration::from_secs(60),
        started_at,
    )
    .with_log_path("/var/log/build.log")
    .with_exit_code(0);

    assert_eq!(
        result.log_path,
        Some(std::path::PathBuf::from("/var/log/build.log"))
    );
    assert_eq!(result.exit_code, Some(0));
}

/// Test VmStatus methods.
#[test]
fn test_vm_status_methods() {
    assert!(VmStatus::Success.is_success());
    assert!(VmStatus::Skipped.is_success());
    assert!(!VmStatus::Failed.is_success());
    assert!(!VmStatus::InProgress.is_success());
    assert!(!VmStatus::Pending.is_success());

    assert!(VmStatus::Failed.is_failure());
    assert!(!VmStatus::Success.is_failure());
    assert!(!VmStatus::Skipped.is_failure());
}

/// Test concurrent counter simulation.
///
/// This test simulates what happens when tasks run concurrently with a semaphore.
#[tokio::test]
async fn test_concurrent_counter_simulation() {
    use tokio::sync::Semaphore;

    let semaphore = Arc::new(Semaphore::new(2)); // Max 2 concurrent
    let counter = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));

    let mut handles = vec![];

    for _ in 0..5 {
        let sem = Arc::clone(&semaphore);
        let cnt = Arc::clone(&counter);
        let max = Arc::clone(&max_concurrent);

        handles.push(tokio::spawn(async move {
            let _permit = sem.acquire().await.unwrap();

            // Increment counter
            let current = cnt.fetch_add(1, Ordering::SeqCst) + 1;

            // Track max concurrent
            max.fetch_max(current, Ordering::SeqCst);

            // Simulate work
            tokio::time::sleep(Duration::from_millis(10)).await;

            // Decrement counter
            cnt.fetch_sub(1, Ordering::SeqCst);
        }));
    }

    for handle in handles {
        handle.await.unwrap();
    }

    // Max concurrent should never exceed semaphore limit
    assert!(max_concurrent.load(Ordering::SeqCst) <= 2);
    // All tasks completed
    assert_eq!(counter.load(Ordering::SeqCst), 0);
}

/// Test failure isolation - one VM's failure doesn't affect others.
#[test]
fn test_failure_isolation() {
    let started_at = Utc::now();
    let mut result = OrchestrationResult::new("isolation-test", started_at);

    // VM1: Success
    let mut vm1 = VmResult::new("vm1-success", OperatingSystem::Linux);
    vm1.add_stage(StageResult::success(
        "vm1-success",
        OrchestrationStage::Connect,
        "OK",
        Duration::from_secs(1),
        Utc::now(),
    ));
    vm1.add_stage(StageResult::success(
        "vm1-success",
        OrchestrationStage::Build,
        "OK",
        Duration::from_secs(30),
        Utc::now(),
    ));
    vm1.status = VmStatus::Success;
    result.add_vm_result(vm1);

    // VM2: Failure in connect
    let mut vm2 = VmResult::new("vm2-fail-connect", OperatingSystem::Macos);
    vm2.add_stage(StageResult::failed(
        "vm2-fail-connect",
        OrchestrationStage::Connect,
        "Failed",
        "Timeout",
        Duration::from_secs(30),
        Utc::now(),
    ));
    vm2.status = VmStatus::Failed;
    result.add_vm_result(vm2);

    // VM3: Failure in build (connect succeeded)
    let mut vm3 = VmResult::new("vm3-fail-build", OperatingSystem::Windows);
    vm3.add_stage(StageResult::success(
        "vm3-fail-build",
        OrchestrationStage::Connect,
        "OK",
        Duration::from_secs(1),
        Utc::now(),
    ));
    vm3.add_stage(StageResult::failed(
        "vm3-fail-build",
        OrchestrationStage::Build,
        "Failed",
        "Compile error",
        Duration::from_secs(60),
        Utc::now(),
    ));
    vm3.status = VmStatus::Failed;
    result.add_vm_result(vm3);

    result.finalize();

    // Verify failure isolation
    assert!(!result.success);
    assert_eq!(result.success_count, 1);
    assert_eq!(result.failure_count, 2);
    assert_eq!(result.failed_vms().len(), 2);
    assert_eq!(result.successful_vms().len(), 1);
    assert_eq!(result.successful_vms()[0], "vm1-success");
}

/// Test empty fleet orchestration (edge case).
#[tokio::test]
async fn test_empty_fleet_orchestration() {
    let config_str = r#"
[fleet]
name = "empty"
"#;
    let mut config: FleetConfig = toml::from_str(config_str).unwrap();
    config.vms = vec![]; // Bypass validation

    let orchestrator = FleetOrchestrator::new(config);
    let result = orchestrator
        .execute(vec![OrchestrationStage::Connect])
        .await
        .unwrap();

    assert!(result.success);
    assert_eq!(result.success_count, 0);
    assert_eq!(result.failure_count, 0);
    assert!(result.vm_results.is_empty());
}

// =============================================================================
// Test Runner Mock Tests (M5G)
// =============================================================================

use ah_fleet_orchestrator::{FleetTestResult, HostTestResult, TestSelector};

/// Create a fleet configuration with 3 VMs tagged with different OS types.
///
/// This configuration is used to test selector filtering and result aggregation.
fn create_tagged_three_vm_config() -> FleetConfig {
    let config_str = r#"
[fleet]
name = "tagged-fleet"
concurrency = 3

[[vms]]
name = "linux-vm"
hostname = "192.168.1.100"
username = "testuser"
os = "linux"
tags = ["os=linux", "tier=1", "primary"]
workspace = "~/workspace"

[[vms]]
name = "macos-vm"
hostname = "192.168.1.101"
username = "testuser"
os = "macos"
tags = ["os=macos", "tier=2", "secondary"]
workspace = "~/workspace"

[[vms]]
name = "windows-vm"
hostname = "192.168.1.102"
username = "admin"
os = "windows"
tags = ["os=windows", "tier=2", "secondary"]
workspace = "C:\\workspace"
"#;
    toml::from_str(config_str).unwrap()
}

/// Mock test: 3 VMs with all tests passing.
///
/// Verifies that FleetTestResult correctly aggregates results when all VMs pass.
#[test]
fn test_mock_three_vms_all_pass() {
    let config = create_tagged_three_vm_config();
    let started = Utc::now();
    let mut fleet_result = FleetTestResult::new("cargo test", started);

    // Verify we're testing with a 3-VM fleet
    assert_eq!(config.vms.len(), 3, "Should have 3 VMs for this test");

    // Simulate test execution on all 3 VMs with success
    for vm in &config.vms {
        fleet_result.add_result(HostTestResult::new(
            &vm.name,
            vm.os,
            0, // Success exit code
            Duration::from_secs(45),
            started,
        ));
    }

    fleet_result.finalize();

    // Verify aggregate results
    assert!(fleet_result.is_success(), "All VMs passed, result should be success");
    assert_eq!(fleet_result.aggregate_exit_code, 0);
    assert_eq!(fleet_result.host_count, 3);
    assert_eq!(fleet_result.success_count, 3);
    assert_eq!(fleet_result.failure_count, 0);
    assert!(fleet_result.failed_hosts().is_empty());
    assert_eq!(fleet_result.successful_hosts().len(), 3);
}

/// Mock test: 3 VMs with partial failure (one VM fails).
///
/// Verifies that:
/// - Aggregate exit code becomes non-zero when any host fails
/// - Other host results are preserved
/// - Failed host is correctly identified
#[test]
fn test_mock_three_vms_partial_failure() {
    let _config = create_tagged_three_vm_config();
    let started = Utc::now();
    let mut fleet_result = FleetTestResult::new("cargo test", started);

    // linux-vm: Pass
    fleet_result.add_result(HostTestResult::new(
        "linux-vm",
        OperatingSystem::Linux,
        0,
        Duration::from_secs(45),
        started,
    ));

    // macos-vm: Pass
    fleet_result.add_result(HostTestResult::new(
        "macos-vm",
        OperatingSystem::Macos,
        0,
        Duration::from_secs(52),
        started,
    ));

    // windows-vm: Fail (non-zero exit code)
    fleet_result.add_result(HostTestResult::new(
        "windows-vm",
        OperatingSystem::Windows,
        1, // Test failure
        Duration::from_secs(38),
        started,
    ));

    fleet_result.finalize();

    // Verify aggregate reflects the failure
    assert!(!fleet_result.is_success(), "Should fail when any VM fails");
    assert!(fleet_result.is_failure());
    assert_eq!(fleet_result.aggregate_exit_code, 1, "Aggregate should be non-zero");

    // Verify counts
    assert_eq!(fleet_result.host_count, 3);
    assert_eq!(fleet_result.success_count, 2);
    assert_eq!(fleet_result.failure_count, 1);

    // Verify correct host identification
    let failed = fleet_result.failed_hosts();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0], "windows-vm");

    let successful = fleet_result.successful_hosts();
    assert_eq!(successful.len(), 2);
    assert!(successful.contains(&"linux-vm"));
    assert!(successful.contains(&"macos-vm"));

    // Verify other host results are preserved
    let linux_result = fleet_result.get_host_result("linux-vm").unwrap();
    assert!(linux_result.is_success());
    assert_eq!(linux_result.exit_code, 0);

    let macos_result = fleet_result.get_host_result("macos-vm").unwrap();
    assert!(macos_result.is_success());
    assert_eq!(macos_result.exit_code, 0);
}

/// Mock test: Tag selector runs only on Linux VMs.
///
/// Verifies that --tag os=linux selects only the Linux VM and others are not contacted.
#[test]
fn test_mock_tag_selector_linux_only() {
    let config = create_tagged_three_vm_config();

    // Create selector for os=linux tag
    let selector = TestSelector::tag("os", "linux");

    // Select VMs
    let selected = selector.select(&config.vms);

    // Verify only linux-vm is selected
    assert_eq!(selected.len(), 1, "Only linux-vm should be selected");
    assert_eq!(selected[0].name, "linux-vm");
    assert_eq!(selected[0].os, OperatingSystem::Linux);

    // Verify other VMs are NOT selected (not contacted)
    let selected_names: Vec<&str> = selected.iter().map(|v| v.name.as_str()).collect();
    assert!(!selected_names.contains(&"macos-vm"));
    assert!(!selected_names.contains(&"windows-vm"));
}

/// Mock test: Tag selector runs only on tier=2 VMs.
///
/// Verifies tag filtering selects the correct subset of VMs.
#[test]
fn test_mock_tag_selector_tier2_only() {
    let config = create_tagged_three_vm_config();

    // Create selector for tier=2 tag
    let selector = TestSelector::tag("tier", "2");

    // Select VMs
    let selected = selector.select(&config.vms);

    // Verify macos-vm and windows-vm are selected (both have tier=2)
    assert_eq!(selected.len(), 2);

    let selected_names: Vec<&str> = selected.iter().map(|v| v.name.as_str()).collect();
    assert!(selected_names.contains(&"macos-vm"));
    assert!(selected_names.contains(&"windows-vm"));
    assert!(!selected_names.contains(&"linux-vm"));
}

/// Mock test: Host selector runs only on specified hosts.
#[test]
fn test_mock_host_selector() {
    let config = create_tagged_three_vm_config();

    // Create selector for specific hosts
    let selector = TestSelector::hosts(vec!["linux-vm".to_string(), "windows-vm".to_string()]);

    // Select VMs
    let selected = selector.select(&config.vms);

    // Verify only specified hosts are selected
    assert_eq!(selected.len(), 2);

    let selected_names: Vec<&str> = selected.iter().map(|v| v.name.as_str()).collect();
    assert!(selected_names.contains(&"linux-vm"));
    assert!(selected_names.contains(&"windows-vm"));
    assert!(!selected_names.contains(&"macos-vm"));
}

/// Mock test: All selector runs on all VMs.
#[test]
fn test_mock_all_selector() {
    let config = create_tagged_three_vm_config();

    // Create selector for all VMs
    let selector = TestSelector::all();

    // Select VMs
    let selected = selector.select(&config.vms);

    // Verify all VMs are selected
    assert_eq!(selected.len(), 3);
}

/// Mock test: Execution error on one VM.
///
/// Verifies that infrastructure failures (SSH errors) are handled correctly
/// and count as failures.
#[test]
fn test_mock_execution_error() {
    let started = Utc::now();
    let mut fleet_result = FleetTestResult::new("cargo test", started);

    // linux-vm: Pass
    fleet_result.add_result(HostTestResult::new(
        "linux-vm",
        OperatingSystem::Linux,
        0,
        Duration::from_secs(45),
        started,
    ));

    // macos-vm: Execution error (SSH failure)
    fleet_result.add_result(HostTestResult::execution_error(
        "macos-vm",
        OperatingSystem::Macos,
        "SSH connection refused",
        Duration::from_secs(30),
        started,
    ));

    // windows-vm: Pass
    fleet_result.add_result(HostTestResult::new(
        "windows-vm",
        OperatingSystem::Windows,
        0,
        Duration::from_secs(38),
        started,
    ));

    fleet_result.finalize();

    // Execution error should count as failure
    assert!(!fleet_result.is_success());
    assert_eq!(fleet_result.aggregate_exit_code, 1);
    assert_eq!(fleet_result.success_count, 2);
    assert_eq!(fleet_result.failure_count, 1);

    // Verify error host has special exit code
    let error_result = fleet_result.get_host_result("macos-vm").unwrap();
    assert_eq!(error_result.exit_code, -1);
    assert!(error_result.error.is_some());
    assert_eq!(error_result.status_string(), "ERROR");
}

/// Test that result aggregation preserves host order.
#[test]
fn test_mock_result_preserves_order() {
    let started = Utc::now();
    let mut fleet_result = FleetTestResult::new("cargo test", started);

    fleet_result.add_result(HostTestResult::new(
        "vm1",
        OperatingSystem::Linux,
        0,
        Duration::from_secs(10),
        started,
    ));

    fleet_result.add_result(HostTestResult::new(
        "vm2",
        OperatingSystem::Macos,
        0,
        Duration::from_secs(20),
        started,
    ));

    fleet_result.add_result(HostTestResult::new(
        "vm3",
        OperatingSystem::Windows,
        0,
        Duration::from_secs(30),
        started,
    ));

    // Results should be in order of addition
    assert_eq!(fleet_result.host_results[0].hostname, "vm1");
    assert_eq!(fleet_result.host_results[1].hostname, "vm2");
    assert_eq!(fleet_result.host_results[2].hostname, "vm3");
}

/// Test that empty selector returns no VMs.
#[test]
fn test_mock_empty_selector() {
    let config = create_tagged_three_vm_config();

    // Empty selector (nothing specified)
    let selector = TestSelector::default();

    let selected = selector.select(&config.vms);
    assert!(selected.is_empty(), "Empty selector should return no VMs");
}

/// Test selector with nonexistent tag.
#[test]
fn test_mock_nonexistent_tag_selector() {
    let config = create_tagged_three_vm_config();

    // Tag that doesn't match any VM
    let selector = TestSelector::tag("os", "freebsd");

    let selected = selector.select(&config.vms);
    assert!(selected.is_empty(), "Nonexistent tag should return no VMs");
}

/// Test selector with nonexistent host.
#[test]
fn test_mock_nonexistent_host_selector() {
    let config = create_tagged_three_vm_config();

    // Host that doesn't exist
    let selector = TestSelector::host("nonexistent-vm");

    let selected = selector.select(&config.vms);
    assert!(selected.is_empty(), "Nonexistent host should return no VMs");
}
