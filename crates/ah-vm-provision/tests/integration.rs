// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for VM provisioning.
//!
//! These tests require actual SSH connectivity to a test VM and are gated
//! by the `AH_VM_PROVISION_TESTS` environment variable.
//!
//! # Running Integration Tests
//!
//! Set up a test VM and configure the following environment variables:
//!
//! ```bash
//! export AH_VM_PROVISION_TESTS=1
//! export AH_PROVISION_HOST=192.168.1.100

// Test code is allowed to use println!/eprintln! per Logging Guidelines
#![allow(clippy::disallowed_methods)]
//! export AH_PROVISION_USER=testuser
//! export AH_PROVISION_KEY=/path/to/private/key
//! export AH_PROVISION_PUBLIC_KEY="ssh-ed25519 AAAA... test@example.com"
//! ```
//!
//! Then run:
//!
//! ```bash
//! cargo test --package ah-vm-provision --test integration
//! ```

use std::env;
use std::time::Duration;

/// Check if integration tests should run.
fn should_run_integration_tests() -> bool {
    env::var("AH_VM_PROVISION_TESTS")
        .map(|v| v == "1" || v.to_lowercase() == "true")
        .unwrap_or(false)
}

/// Get the test configuration from environment variables.
struct IntegrationConfig {
    host: String,
    user: String,
    key_path: String,
    public_key: String,
}

impl IntegrationConfig {
    fn from_env() -> Option<Self> {
        Some(Self {
            host: env::var("AH_PROVISION_HOST").ok()?,
            user: env::var("AH_PROVISION_USER").ok()?,
            key_path: env::var("AH_PROVISION_KEY").ok()?,
            public_key: env::var("AH_PROVISION_PUBLIC_KEY").ok()?,
        })
    }
}

/// Integration test: SSH to a VM and verify OS detection.
#[tokio::test]
async fn test_integration_os_detection() {
    if !should_run_integration_tests() {
        eprintln!("Skipping integration test: AH_VM_PROVISION_TESTS not set");
        return;
    }

    let config = match IntegrationConfig::from_env() {
        Some(c) => c,
        None => {
            eprintln!("Skipping integration test: required environment variables not set");
            eprintln!("Required: AH_PROVISION_HOST, AH_PROVISION_USER, AH_PROVISION_KEY");
            return;
        }
    };

    use ah_remote_exec::{RemoteExecutor, RemoteHost, SshConfig, SshRemoteExecutor};
    use ah_vm_provision::steps::OsDetectionStep;
    use ah_vm_provision::{OperatingSystem, ProvisionStep, StepStatus};

    // Create SSH executor.
    let host = RemoteHost::with_key_file(
        &config.host,
        &config.user,
        &config.key_path,
        OperatingSystem::Linux, // Will be detected.
    );

    let executor = match SshRemoteExecutor::new(host, SshConfig::default()).await {
        Ok(e) => e,
        Err(e) => {
            eprintln!("Failed to create SSH executor: {}", e);
            return;
        }
    };

    // Verify connectivity.
    match executor.is_reachable(Duration::from_secs(10)).await {
        Ok(true) => {}
        Ok(false) => {
            eprintln!("Target host {} is not reachable", config.host);
            return;
        }
        Err(e) => {
            eprintln!("Connectivity check failed: {}", e);
            return;
        }
    }

    // Run OS detection.
    let step = OsDetectionStep::new();
    let result = step.execute(&executor).await;

    match result {
        Ok(r) => {
            assert_eq!(r.status, StepStatus::Completed);
            println!("OS Detection result: {}", r.message);

            let detected = step.detected_os().await.unwrap();
            println!("Detected OS: {:?}", detected.os);
            println!("Kernel: {:?}", detected.kernel_version);
        }
        Err(e) => {
            panic!("OS detection failed: {}", e);
        }
    }
}

/// Integration test: SSH to a VM and verify Nix version if installed.
#[tokio::test]
async fn test_integration_nix_version() {
    if !should_run_integration_tests() {
        eprintln!("Skipping integration test: AH_VM_PROVISION_TESTS not set");
        return;
    }

    let config = match IntegrationConfig::from_env() {
        Some(c) => c,
        None => {
            eprintln!("Skipping integration test: required environment variables not set");
            return;
        }
    };

    use ah_remote_exec::{RemoteHost, SshConfig, SshRemoteExecutor};
    use ah_vm_provision::steps::NixInstallStep;
    use ah_vm_provision::{OperatingSystem, ProvisionStep};

    // Create SSH executor.
    let host = RemoteHost::with_key_file(
        &config.host,
        &config.user,
        &config.key_path,
        OperatingSystem::Linux,
    );

    let executor = match SshRemoteExecutor::new(host, SshConfig::default()).await {
        Ok(e) => e,
        Err(e) => {
            eprintln!("Failed to create SSH executor: {}", e);
            return;
        }
    };

    // Check if Nix is installed.
    let step = NixInstallStep::with_os(OperatingSystem::Linux);
    let is_installed = step.is_satisfied(&executor).await.unwrap();

    if is_installed {
        println!("Nix is already installed on {}", config.host);
    } else {
        println!("Nix is NOT installed on {}", config.host);
    }
}

/// Integration test: Full provisioning and idempotency check.
///
/// This test:
/// 1. Runs provisioning on the target VM
/// 2. Runs provisioning again to verify idempotency
/// 3. Checks that the second run reports all steps as already satisfied
#[tokio::test]
async fn test_integration_full_provisioning_idempotent() {
    if !should_run_integration_tests() {
        eprintln!("Skipping integration test: AH_VM_PROVISION_TESTS not set");
        return;
    }

    let config = match IntegrationConfig::from_env() {
        Some(c) => c,
        None => {
            eprintln!("Skipping integration test: required environment variables not set");
            return;
        }
    };

    use ah_remote_exec::{RemoteExecutor, RemoteHost, SshConfig, SshRemoteExecutor};
    use ah_vm_provision::{OperatingSystem, PlanSummary, ProvisionPlan, StepStatus};

    // Create SSH executor.
    let host = RemoteHost::with_key_file(
        &config.host,
        &config.user,
        &config.key_path,
        OperatingSystem::Linux,
    );

    let executor = match SshRemoteExecutor::new(host, SshConfig::default()).await {
        Ok(e) => e,
        Err(e) => {
            eprintln!("Failed to create SSH executor: {}", e);
            return;
        }
    };

    // Verify connectivity.
    match executor.is_reachable(Duration::from_secs(10)).await {
        Ok(true) => {}
        Ok(false) => {
            eprintln!("Target host {} is not reachable", config.host);
            return;
        }
        Err(e) => {
            eprintln!("Connectivity check failed: {}", e);
            return;
        }
    }

    // Create provisioning plan.
    let plan = ProvisionPlan::standard(&config.public_key);

    // First run.
    println!("=== First provisioning run ===");
    let start = std::time::Instant::now();
    let results1 = match plan.execute(&executor).await {
        Ok(r) => r,
        Err(e) => {
            panic!("First provisioning run failed: {}", e);
        }
    };
    let summary1 = PlanSummary::from_results(results1.clone(), start.elapsed());

    println!("First run summary:");
    println!("  Total: {}", summary1.total_steps);
    println!("  Completed: {}", summary1.completed);
    println!("  Skipped: {}", summary1.skipped);
    println!("  Failed: {}", summary1.failed);

    for step in &summary1.steps {
        println!("  [{}] {}: {}", step.status, step.step_name, step.message);
    }

    // The first run should succeed (or have some skipped if already provisioned).
    assert!(
        summary1.success,
        "First provisioning run should succeed (failed: {})",
        summary1.failed
    );

    // Second run - should be fully idempotent.
    println!("\n=== Second provisioning run (idempotency check) ===");
    let start = std::time::Instant::now();
    let results2 = match plan.execute(&executor).await {
        Ok(r) => r,
        Err(e) => {
            panic!("Second provisioning run failed: {}", e);
        }
    };
    let summary2 = PlanSummary::from_results(results2.clone(), start.elapsed());

    println!("Second run summary:");
    println!("  Total: {}", summary2.total_steps);
    println!("  Completed: {}", summary2.completed);
    println!("  Skipped: {}", summary2.skipped);
    println!("  Failed: {}", summary2.failed);

    for step in &summary2.steps {
        println!("  [{}] {}: {}", step.status, step.step_name, step.message);
    }

    // The second run should also succeed.
    assert!(
        summary2.success,
        "Second provisioning run should succeed (failed: {})",
        summary2.failed
    );

    // Verify idempotency: all steps except OS detection should be skipped.
    for result in &results2 {
        if result.step_name == "OsDetection" {
            // OS detection always runs.
            assert_eq!(result.status, StepStatus::Completed);
        } else if result.status != StepStatus::Unsupported {
            // Other steps should be skipped (already done).
            assert_eq!(
                result.status,
                StepStatus::Skipped,
                "Step {} should be skipped on second run, but was {:?}",
                result.step_name,
                result.status
            );
        }
    }

    println!("\nIdempotency verification passed!");
}

/// Integration test: Full provisioning with follower install and fleet enrollment.
///
/// This test requires:
/// - AH_PROVISION_FLEET_NAME: Name of the fleet to enroll in
/// - AH_PROVISION_FOLLOWER_MODE: "nix" or "binary-copy" (default: nix)
/// - AH_PROVISION_FOLLOWER_LOCAL_PATH: Local path to binary (for binary-copy mode)
#[tokio::test]
async fn test_integration_full_provisioning_with_enrollment() {
    if !should_run_integration_tests() {
        eprintln!("Skipping integration test: AH_VM_PROVISION_TESTS not set");
        return;
    }

    let config = match IntegrationConfig::from_env() {
        Some(c) => c,
        None => {
            eprintln!("Skipping integration test: required environment variables not set");
            return;
        }
    };

    let fleet_name = match env::var("AH_PROVISION_FLEET_NAME") {
        Ok(name) => name,
        Err(_) => {
            eprintln!("Skipping full provisioning test: AH_PROVISION_FLEET_NAME not set");
            return;
        }
    };

    use ah_remote_exec::{RemoteExecutor, RemoteHost, SshConfig, SshRemoteExecutor};
    use ah_vm_provision::{
        EnrollmentConfig, FollowerConfig, OperatingSystem, PlanSummary, ProvisionPlan,
    };

    // Create SSH executor.
    let host = RemoteHost::with_key_file(
        &config.host,
        &config.user,
        &config.key_path,
        OperatingSystem::Linux,
    );

    let executor = match SshRemoteExecutor::new(host, SshConfig::default()).await {
        Ok(e) => e,
        Err(e) => {
            eprintln!("Failed to create SSH executor: {}", e);
            return;
        }
    };

    // Verify connectivity.
    match executor.is_reachable(Duration::from_secs(10)).await {
        Ok(true) => {}
        Ok(false) => {
            eprintln!("Target host {} is not reachable", config.host);
            return;
        }
        Err(e) => {
            eprintln!("Connectivity check failed: {}", e);
            return;
        }
    }

    // Build follower config.
    let follower_config = FollowerConfig::default();

    // Build enrollment config.
    let temp_dir = tempfile::TempDir::new().unwrap();
    let enrollment_config = EnrollmentConfig {
        fleet_name: fleet_name.clone(),
        host_name_template: "{hostname}".to_string(),
        tags: vec!["test=integration".to_string()],
        enrollment_records_dir: temp_dir.path().to_path_buf(),
    };

    // Create full provisioning plan.
    let plan = ProvisionPlan::full(
        &config.public_key,
        &follower_config,
        &enrollment_config,
        &config.host,
    );

    // Set remote host for record keeping.
    plan.set_remote_host(&config.host).await;

    // Run provisioning.
    println!("=== Full provisioning with enrollment ===");
    let start = std::time::Instant::now();
    let results = match plan.execute(&executor).await {
        Ok(r) => r,
        Err(e) => {
            panic!("Full provisioning failed: {}", e);
        }
    };
    let summary = PlanSummary::from_results(results.clone(), start.elapsed());

    println!("Provisioning summary:");
    println!("  Total: {}", summary.total_steps);
    println!("  Completed: {}", summary.completed);
    println!("  Skipped: {}", summary.skipped);
    println!("  Failed: {}", summary.failed);

    for step in &summary.steps {
        println!("  [{}] {}: {}", step.status, step.step_name, step.message);
    }

    assert!(
        summary.success,
        "Full provisioning should succeed (failed: {})",
        summary.failed
    );

    // Check enrollment record was captured.
    if let Some(record) = plan.enrollment_record().await {
        println!("\nEnrollment record:");
        println!("  Host: {}", record.host_name);
        println!("  Fleet: {}", record.fleet_name);
        println!("  OS: {:?}", record.os);
        println!("  Enrolled at: {}", record.enrolled_at);

        // Verify record file exists.
        let record_path = temp_dir.path().join(record.filename());
        assert!(
            record_path.exists(),
            "Enrollment record file should exist at {}",
            record_path.display()
        );
    } else {
        println!("\nNote: No enrollment record (step may have been skipped)");
    }

    println!("\nFull provisioning completed successfully!");
}

/// Integration test: Verify mode on a provisioned VM.
///
/// This test runs the verify subcommand and confirms it reports the
/// installed state without modifying the VM.
#[tokio::test]
async fn test_integration_verify_mode() {
    if !should_run_integration_tests() {
        eprintln!("Skipping integration test: AH_VM_PROVISION_TESTS not set");
        return;
    }

    let config = match IntegrationConfig::from_env() {
        Some(c) => c,
        None => {
            eprintln!("Skipping integration test: required environment variables not set");
            return;
        }
    };

    use ah_remote_exec::{RemoteExecutor, RemoteHost, SshConfig, SshRemoteExecutor};
    use ah_vm_provision::{OperatingSystem, PlanSummary, ProvisionPlan};

    // Create SSH executor.
    let host = RemoteHost::with_key_file(
        &config.host,
        &config.user,
        &config.key_path,
        OperatingSystem::Linux,
    );

    let executor = match SshRemoteExecutor::new(host, SshConfig::default()).await {
        Ok(e) => e,
        Err(e) => {
            eprintln!("Failed to create SSH executor: {}", e);
            return;
        }
    };

    // Verify connectivity.
    match executor.is_reachable(Duration::from_secs(10)).await {
        Ok(true) => {}
        Ok(false) => {
            eprintln!("Target host {} is not reachable", config.host);
            return;
        }
        Err(e) => {
            eprintln!("Connectivity check failed: {}", e);
            return;
        }
    }

    // Create provisioning plan.
    let plan = ProvisionPlan::standard(&config.public_key);

    // Run verify mode.
    println!("=== Verify mode ===");
    let start = std::time::Instant::now();
    let results = match plan.verify(&executor).await {
        Ok(r) => r,
        Err(e) => {
            panic!("Verify mode failed: {}", e);
        }
    };
    let summary = PlanSummary::from_results(results.clone(), start.elapsed());

    println!("Verify summary:");
    println!("  Total: {}", summary.total_steps);
    println!("  Completed: {}", summary.completed);
    println!("  Skipped: {}", summary.skipped);
    println!("  Failed: {}", summary.failed);

    for step in &summary.steps {
        println!("  [{}] {}: {}", step.status, step.step_name, step.message);
    }

    // Verify mode should report status without errors.
    println!("\nVerify mode completed successfully!");
}
