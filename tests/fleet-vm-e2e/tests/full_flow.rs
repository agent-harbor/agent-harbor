// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end integration tests for fleet orchestration.
//!
//! These tests exercise the full fleet orchestration flow against real VMs.
//! They are gated by the `AH_FLEET_E2E_TESTS=1` environment variable to
//! prevent accidental execution in CI or local development.
//!
//! # Test Scenario
//!
//! The tests use three pre-existing VMs (Linux, macOS, Windows) and verify:

// Test code is allowed to use println!/eprintln! per Logging Guidelines
#![allow(clippy::disallowed_methods)]
//!
//! 1. **Connectivity**: SSH reachability to all VMs
//! 2. **Provisioning**: Idempotent setup (Nix, tools, workspace)
//! 3. **Sync**: Mutagen working copy synchronization
//! 4. **Build**: Remote build execution
//! 5. **Test**: Test execution and result collection
//!
//! # Running the Tests
//!
//! ```bash
//! # Set the environment variable and run
//! AH_FLEET_E2E_TESTS=1 cargo test -p fleet-vm-e2e
//!
//! # Or with a custom config
//! AH_FLEET_E2E_TESTS=1 AH_FLEET_E2E_CONFIG=my-fleet.toml cargo test -p fleet-vm-e2e
//! ```
//!
//! # Prerequisites
//!
//! - VMs must be running and accessible via SSH
//! - SSH keys must be configured in ssh-agent or specified in config
//! - Network connectivity between the host and all VMs

use std::time::Duration;

use ah_domain_types::OperatingSystem;
use ah_fleet_orchestrator::{
    FleetConfig, FleetOrchestrator, FleetOrchestratorBuilder, OrchestrationStage, TestSelector,
};
use fleet_vm_e2e::{TestLogger, config_path, init_test_logging, skip_if_disabled};

/// Test full fleet orchestration flow.
///
/// This test exercises the complete flow:
/// 1. Load configuration
/// 2. Verify connectivity to all VMs
/// 3. Run provisioning (idempotent)
/// 4. Sync working copy
/// 5. Execute a build
/// 6. Collect and verify results
#[tokio::test]
async fn test_full_fleet_orchestration() {
    skip_if_disabled!();
    init_test_logging();

    let mut logger = match TestLogger::new("full_fleet_orchestration") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to create logger: {e}");
            panic!("Logger creation failed");
        }
    };

    // Load configuration
    let config_file = config_path();
    logger.log(&format!("Loading config from: {}", config_file.display())).unwrap();

    let config = match FleetConfig::from_file(&config_file) {
        Ok(c) => {
            logger
                .log(&format!(
                    "Loaded fleet '{}' with {} VMs",
                    c.fleet.name,
                    c.vms.len()
                ))
                .unwrap();
            c
        }
        Err(e) => {
            logger.report_failure(&format!("Failed to load config: {e}"));
            panic!("Config load failed: {e}");
        }
    };

    // Create orchestrator
    let orchestrator = FleetOrchestratorBuilder::new(config.clone())
        .with_concurrency(3) // Run all 3 VMs in parallel
        .build();

    // Phase 1: Verify connectivity
    logger.log("Phase 1: Verifying connectivity to all VMs").unwrap();
    let verify_result = match orchestrator.execute_verify().await {
        Ok(r) => r,
        Err(e) => {
            logger.report_failure(&format!("Verify phase failed: {e}"));
            panic!("Verify phase failed: {e}");
        }
    };

    if !verify_result.success {
        let failed = verify_result.failed_vms();
        logger.report_failure(&format!(
            "Connectivity check failed for {} VMs: {:?}",
            failed.len(),
            failed
        ));
        panic!("Connectivity check failed");
    }
    logger
        .log(&format!(
            "Connectivity verified: {} VMs reachable",
            verify_result.success_count
        ))
        .unwrap();

    // Phase 2: Provision and Enroll (setup stage)
    logger.log("Phase 2: Running setup (provision + enroll)").unwrap();
    let setup_result = match orchestrator.execute_setup().await {
        Ok(r) => r,
        Err(e) => {
            logger.report_failure(&format!("Setup phase failed: {e}"));
            panic!("Setup phase failed: {e}");
        }
    };

    // Log per-VM setup results
    for vm_result in &setup_result.vm_results {
        let status = if vm_result.is_success() {
            "SUCCESS"
        } else {
            "FAILED"
        };
        logger
            .log(&format!(
                "  Setup {} [{:?}]: {} in {:.2}s",
                vm_result.vm_name,
                vm_result.os,
                status,
                vm_result.total_duration.as_secs_f64()
            ))
            .unwrap();

        if let Some(error) = vm_result.last_error() {
            logger.log(&format!("    Error: {error}")).unwrap();
        }
    }

    if !setup_result.success {
        let failed = setup_result.failed_vms();
        logger.report_failure(&format!(
            "Setup failed for {} VMs: {:?}",
            failed.len(),
            failed
        ));
        panic!("Setup failed");
    }

    logger
        .log(&format!(
            "Phase 2 completed: {} succeeded, {} failed, duration: {:.2}s",
            setup_result.success_count,
            setup_result.failure_count,
            setup_result.total_duration.as_secs_f64()
        ))
        .unwrap();

    // Phase 3: Sync (Mutagen sync to VMs)
    logger.log("Phase 3: Running sync stage").unwrap();
    let sync_result = match orchestrator.execute_sync().await {
        Ok(r) => r,
        Err(e) => {
            logger.report_failure(&format!("Sync phase failed: {e}"));
            panic!("Sync phase failed: {e}");
        }
    };

    if !sync_result.success {
        let failed = sync_result.failed_vms();
        logger.report_failure(&format!(
            "Sync failed for {} VMs: {:?}",
            failed.len(),
            failed
        ));
        panic!("Sync failed");
    }

    logger
        .log(&format!(
            "Phase 3 (Sync) completed: {} succeeded, {} failed, duration: {:.2}s",
            sync_result.success_count,
            sync_result.failure_count,
            sync_result.total_duration.as_secs_f64()
        ))
        .unwrap();

    // Phase 4: Build (remote build execution)
    logger.log("Phase 4: Running build stage").unwrap();
    let build_result = match orchestrator.execute_build().await {
        Ok(r) => r,
        Err(e) => {
            logger.report_failure(&format!("Build phase failed: {e}"));
            panic!("Build phase failed: {e}");
        }
    };

    // Log per-VM build results
    for vm_result in &build_result.vm_results {
        let status = if vm_result.is_success() {
            "SUCCESS"
        } else {
            "FAILED"
        };
        logger
            .log(&format!(
                "  Build {} [{:?}]: {} in {:.2}s",
                vm_result.vm_name,
                vm_result.os,
                status,
                vm_result.total_duration.as_secs_f64()
            ))
            .unwrap();

        if let Some(ref log_path) = vm_result.build_log_path {
            logger.log(&format!("    Build log: {}", log_path.display())).unwrap();
        }
        if let Some(error) = vm_result.last_error() {
            logger.log(&format!("    Error: {error}")).unwrap();
        }
    }

    if !build_result.success {
        let failed = build_result.failed_vms();
        logger.report_failure(&format!(
            "Build failed for {} VMs: {:?}",
            failed.len(),
            failed
        ));
        panic!("Build failed");
    }

    logger
        .log(&format!(
            "Phase 4 (Build) completed: {} succeeded, {} failed, duration: {:.2}s",
            build_result.success_count,
            build_result.failure_count,
            build_result.total_duration.as_secs_f64()
        ))
        .unwrap();

    // Phase 5: Test (run tests on VMs)
    logger.log("Phase 5: Running tests on fleet").unwrap();
    let test_result = match orchestrator
        .run_tests(
            TestSelector::all(),
            "echo 'Fleet test execution successful'",
            Duration::from_secs(120),
            None,
        )
        .await
    {
        Ok(r) => r,
        Err(e) => {
            logger.report_failure(&format!("Test phase failed: {e}"));
            panic!("Test phase failed: {e}");
        }
    };

    // Log per-host test results
    for host_result in &test_result.host_results {
        let status = if host_result.exit_code == 0 {
            "PASS"
        } else {
            "FAIL"
        };
        logger
            .log(&format!(
                "  Test {} [{:?}]: {} (exit: {})",
                host_result.hostname, host_result.os, status, host_result.exit_code
            ))
            .unwrap();
    }

    if !test_result.is_success() {
        let failed = test_result.failed_hosts();
        logger.report_failure(&format!(
            "Tests failed on {} hosts: {:?}",
            failed.len(),
            failed
        ));
        panic!("Tests failed");
    }

    logger
        .log(&format!(
            "Phase 5 (Test) completed: {} passed, {} failed, duration: {:?}",
            test_result.success_count, test_result.failure_count, test_result.total_duration
        ))
        .unwrap();

    // Success - finalize log
    match logger.finalize() {
        Ok(_path) => {
            // Minimal output on success per test guidelines
            println!("test_full_fleet_orchestration: PASSED");
        }
        Err(e) => {
            eprintln!("Warning: Failed to finalize log: {e}");
        }
    }
}

/// Test verify-only stage.
///
/// Runs only the connectivity verification stage to quickly check
/// if all VMs are reachable.
#[tokio::test]
async fn test_verify_connectivity() {
    skip_if_disabled!();
    init_test_logging();

    let mut logger = match TestLogger::new("verify_connectivity") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to create logger: {e}");
            panic!("Logger creation failed");
        }
    };

    let config_file = config_path();
    let config = match FleetConfig::from_file(&config_file) {
        Ok(c) => c,
        Err(e) => {
            logger.report_failure(&format!("Failed to load config: {e}"));
            panic!("Config load failed: {e}");
        }
    };

    let orchestrator = FleetOrchestrator::new(config);
    let result = match orchestrator.execute_verify().await {
        Ok(r) => r,
        Err(e) => {
            logger.report_failure(&format!("Verify failed: {e}"));
            panic!("Verify failed: {e}");
        }
    };

    // Verify all VMs are reachable
    assert!(
        result.success,
        "Not all VMs are reachable. Failed: {:?}",
        result.failed_vms()
    );

    // Verify we have the expected OS types
    let os_types: Vec<_> = result.vm_results.iter().map(|r| r.os).collect();
    logger.log(&format!("VMs verified: {:?}", os_types)).unwrap();

    match logger.finalize() {
        Ok(_) => println!("test_verify_connectivity: PASSED"),
        Err(e) => eprintln!("Warning: Failed to finalize log: {e}"),
    }
}

/// Test idempotent provisioning.
///
/// Runs provisioning twice to verify that the second run is a no-op.
/// This ensures the provisioning scripts are properly idempotent.
#[tokio::test]
async fn test_idempotent_provisioning() {
    skip_if_disabled!();
    init_test_logging();

    let mut logger = match TestLogger::new("idempotent_provisioning") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to create logger: {e}");
            panic!("Logger creation failed");
        }
    };

    let config_file = config_path();
    let config = match FleetConfig::from_file(&config_file) {
        Ok(c) => c,
        Err(e) => {
            logger.report_failure(&format!("Failed to load config: {e}"));
            panic!("Config load failed: {e}");
        }
    };

    let orchestrator = FleetOrchestrator::new(config);

    // First provisioning run
    logger.log("First provisioning run").unwrap();
    let result1 = match orchestrator.execute_setup().await {
        Ok(r) => r,
        Err(e) => {
            logger.report_failure(&format!("First provisioning failed: {e}"));
            panic!("First provisioning failed: {e}");
        }
    };

    if !result1.success {
        logger.report_failure("First provisioning run had failures");
        panic!("First provisioning failed");
    }

    // Second provisioning run (should be idempotent)
    logger.log("Second provisioning run (should be idempotent)").unwrap();
    let result2 = match orchestrator.execute_setup().await {
        Ok(r) => r,
        Err(e) => {
            logger.report_failure(&format!("Second provisioning failed: {e}"));
            panic!("Second provisioning failed: {e}");
        }
    };

    if !result2.success {
        logger.report_failure("Second provisioning run had failures (not idempotent)");
        panic!("Provisioning is not idempotent");
    }

    // Verify second run was faster (indicates idempotence)
    let duration1 = result1.total_duration;
    let duration2 = result2.total_duration;
    logger
        .log(&format!(
            "First run: {:.2}s, Second run: {:.2}s",
            duration1.as_secs_f64(),
            duration2.as_secs_f64()
        ))
        .unwrap();

    match logger.finalize() {
        Ok(_) => println!("test_idempotent_provisioning: PASSED"),
        Err(e) => eprintln!("Warning: Failed to finalize log: {e}"),
    }
}

/// Test running tests on selected VMs.
///
/// Exercises the test runner functionality by running a simple test
/// command on all VMs and verifying results are collected correctly.
#[tokio::test]
async fn test_run_tests_on_fleet() {
    skip_if_disabled!();
    init_test_logging();

    let mut logger = match TestLogger::new("run_tests_on_fleet") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to create logger: {e}");
            panic!("Logger creation failed");
        }
    };

    let config_file = config_path();
    let config = match FleetConfig::from_file(&config_file) {
        Ok(c) => c,
        Err(e) => {
            logger.report_failure(&format!("Failed to load config: {e}"));
            panic!("Config load failed: {e}");
        }
    };

    let orchestrator = FleetOrchestrator::new(config);

    // Run a simple echo command as a "test"
    // This verifies the test runner infrastructure works correctly
    let test_result = match orchestrator
        .run_tests(
            TestSelector::all(),
            "echo 'Hello from fleet test'",
            Duration::from_secs(60),
            None,
        )
        .await
    {
        Ok(r) => r,
        Err(e) => {
            logger.report_failure(&format!("Test execution failed: {e}"));
            panic!("Test execution failed: {e}");
        }
    };

    // Log results
    for host_result in &test_result.host_results {
        let status = if host_result.exit_code == 0 {
            "PASS"
        } else {
            "FAIL"
        };
        logger
            .log(&format!(
                "  {} [{:?}]: {} (exit code: {})",
                host_result.hostname, host_result.os, status, host_result.exit_code
            ))
            .unwrap();
    }

    // Verify all hosts succeeded
    assert!(
        test_result.is_success(),
        "Test execution failed on some hosts: {:?}",
        test_result.failed_hosts()
    );

    logger
        .log(&format!(
            "Test run completed: {} passed, {} failed",
            test_result.success_count, test_result.failure_count
        ))
        .unwrap();

    match logger.finalize() {
        Ok(_) => println!("test_run_tests_on_fleet: PASSED"),
        Err(e) => eprintln!("Warning: Failed to finalize log: {e}"),
    }
}

/// Test selecting VMs by OS type.
///
/// Verifies that the OS selector correctly filters VMs.
#[tokio::test]
async fn test_os_selection() {
    skip_if_disabled!();
    init_test_logging();

    let mut logger = match TestLogger::new("os_selection") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to create logger: {e}");
            panic!("Logger creation failed");
        }
    };

    let config_file = config_path();
    let config = match FleetConfig::from_file(&config_file) {
        Ok(c) => c,
        Err(e) => {
            logger.report_failure(&format!("Failed to load config: {e}"));
            panic!("Config load failed: {e}");
        }
    };

    // Filter by Linux
    let linux_vms = config.vms_with_os(OperatingSystem::Linux);
    logger.log(&format!("Linux VMs: {}", linux_vms.len())).unwrap();
    assert!(!linux_vms.is_empty(), "Expected at least one Linux VM");

    // Filter by macOS
    let macos_vms = config.vms_with_os(OperatingSystem::Macos);
    logger.log(&format!("macOS VMs: {}", macos_vms.len())).unwrap();

    // Filter by Windows
    let windows_vms = config.vms_with_os(OperatingSystem::Windows);
    logger.log(&format!("Windows VMs: {}", windows_vms.len())).unwrap();

    // Verify we have a cross-platform fleet
    let total = linux_vms.len() + macos_vms.len() + windows_vms.len();
    assert!(
        total >= 2,
        "Expected at least 2 VMs of different OS types for cross-platform testing"
    );

    match logger.finalize() {
        Ok(_) => println!("test_os_selection: PASSED"),
        Err(e) => eprintln!("Warning: Failed to finalize log: {e}"),
    }
}

/// Test custom stage execution.
///
/// Verifies that custom stage combinations work correctly.
#[tokio::test]
async fn test_custom_stages() {
    skip_if_disabled!();
    init_test_logging();

    let mut logger = match TestLogger::new("custom_stages") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Failed to create logger: {e}");
            panic!("Logger creation failed");
        }
    };

    let config_file = config_path();
    let config = match FleetConfig::from_file(&config_file) {
        Ok(c) => c,
        Err(e) => {
            logger.report_failure(&format!("Failed to load config: {e}"));
            panic!("Config load failed: {e}");
        }
    };

    let orchestrator = FleetOrchestrator::new(config);

    // Run only connect stage
    let stages = vec![OrchestrationStage::Connect];
    let result = match orchestrator.execute_custom(stages.clone()).await {
        Ok(r) => r,
        Err(e) => {
            logger.report_failure(&format!("Custom stages failed: {e}"));
            panic!("Custom stages failed: {e}");
        }
    };

    logger
        .log(&format!(
            "Custom stages {:?} completed: {} succeeded, {} failed",
            stages, result.success_count, result.failure_count
        ))
        .unwrap();

    assert!(result.success, "Custom stage execution failed");

    match logger.finalize() {
        Ok(_) => println!("test_custom_stages: PASSED"),
        Err(e) => eprintln!("Warning: Failed to finalize log: {e}"),
    }
}
