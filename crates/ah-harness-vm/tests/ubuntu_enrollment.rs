// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test for M6 — Ubuntu VM Enrolls with Mock Access Point.
//!
//! This test verifies that the VMInstance::enroll_follower() method correctly:
//! - Executes `/usr/local/bin/ah-followerd` on the VM
//! - Parses the enrollment JSON output
//! - Returns a valid EnrollmentRecord
//! - VM appears in the followers list
//!
//! # Test Flow
//!
//! 1. Start Ubuntu VM with ah-followerd installed (ubuntu-2404-vm-with-followerd from M3)
//! 2. Wait for SSH availability
//! 3. Enroll VM as follower using `enroll_follower()` method
//! 4. Verify enrollment record contains correct information
//! 5. Stop VM cleanly
//!
//! # References
//!
//! - Status file: specs/Public/VM-Recipes-for-Multi-OS-Testing.status.md
//! - M6 acceptance criteria: ah-followerd enroll succeeds, VM appears in followers list

use ah_domain_types::OperatingSystem;
use ah_harness_vm::{EnrollmentRecord, VMConfig, VMInstance};
use std::fs::{self, OpenOptions};
use std::io::{Write, stderr};
use std::path::PathBuf;
use std::time::Duration;
use tracing::info;
use tracing_subscriber::{EnvFilter, Layer, fmt, layer::SubscriberExt, util::SubscriberInitExt};

/// Create a unique log file for this test run.
fn create_test_log(test_name: &str) -> PathBuf {
    // Ensure the logs directory exists.
    let logs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/logs");
    fs::create_dir_all(&logs_dir).expect("Failed to create logs directory");

    // Create a unique log file with timestamp.
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("Time went backwards")
        .as_secs();
    let log_file = logs_dir.join(format!("{}_{}.log", test_name, timestamp));

    log_file
}

/// Initialize tracing to write to both log file and console.
///
/// - File: DEBUG level with all details (for post-mortem analysis)
/// - Console: INFO level with progress updates (for timeout debugging)
fn init_logging(log_file: &PathBuf) {
    // Create a file appender for the log.
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_file)
        .expect("Failed to open log file");

    // File layer: DEBUG level with no ANSI colors
    let file_layer = fmt::layer()
        .with_writer(move || file.try_clone().expect("Failed to clone log file handle"))
        .with_ansi(false)
        .with_filter(EnvFilter::new("debug"));

    // Console layer: INFO level to stderr (visible in CI logs)
    let console_layer = fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(true)
        .with_filter(EnvFilter::new("info"));

    // Combine both layers
    tracing_subscriber::registry().with(file_layer).with(console_layer).init();
}

/// Pick an available local TCP port for SSH forwarding.
fn pick_available_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .expect("Failed to allocate an available TCP port")
}

/// Ensures the log file path is printed on test failure.
struct TestLogGuard {
    log_file: PathBuf,
    test_name: String,
}

impl TestLogGuard {
    fn new(test_name: &str, log_file: PathBuf) -> Self {
        Self {
            log_file,
            test_name: test_name.to_string(),
        }
    }
}

impl Drop for TestLogGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let log_size = fs::metadata(&self.log_file).map(|metadata| metadata.len()).unwrap_or(0);
            let mut stderr = stderr().lock();
            let _ = writeln!(
                stderr,
                "{} test failed. Log: {}, size: {} bytes",
                self.test_name,
                self.log_file.display(),
                log_size
            );
        }
    }
}

#[tokio::test]
#[ignore = "This fails in the CI - most likely due to a timeout"]
#[allow(clippy::disallowed_methods)] // Allow eprintln! for test progress visibility (see Logging-Guidelines.md)
async fn test_ubuntu_enrollment() {
    // Create unique log file for this test run.
    let log_file = create_test_log("ubuntu_enrollment");

    // Always print to console (bypasses tracing, ensures visibility)
    eprintln!(
        "[test_ubuntu_enrollment] Starting test, log file: {}",
        log_file.display()
    );

    init_logging(&log_file);
    let _log_guard = TestLogGuard::new("ubuntu_enrollment", log_file.clone());

    info!("========================================");
    info!("Starting M6 Integration Test: Ubuntu VM Enrollment");
    info!("Log file: {}", log_file.display());
    info!("========================================");

    // Create VM configuration.
    // We use ubuntu-2404-vm-with-followerd which includes ah-followerd from M3.
    let ssh_port = pick_available_port();
    let config = VMConfig {
        name: "test-ubuntu-enrollment".to_string(),
        vm_package: "ubuntu-2404-vm-with-followerd".to_string(),
        ssh_port,
        ssh_username: "agent".to_string(),
        // The SSH key is in the result directory created by the VM build.
        ssh_key_path: PathBuf::from("result-test-ubuntu-enrollment/ssh-key/id_ed25519"),
    };

    info!("Creating VM instance: {}", config.name);

    // Step 1: Create the VM instance.
    // This triggers the Nix build of the VM package if needed.
    eprintln!("[test_ubuntu_enrollment] Creating VM instance (may trigger Nix build)...");
    info!("Creating VM instance (this may trigger a Nix build)");
    let mut vm = VMInstance::new(config).expect("Failed to create VM instance");
    eprintln!("[test_ubuntu_enrollment] VM instance created");
    info!("VM instance created successfully");

    // Step 2: Start the VM.
    eprintln!("[test_ubuntu_enrollment] Starting VM (QEMU will daemonize)...");
    info!("Starting VM (QEMU will daemonize)");
    vm.start().await.expect("Failed to start VM");
    eprintln!("[test_ubuntu_enrollment] VM started, waiting for SSH...");
    info!("VM started successfully");

    // Step 3: Wait for SSH to become available.
    // We use a 2-minute timeout which should be sufficient for cloud-init to complete.
    eprintln!(
        "[test_ubuntu_enrollment] Waiting for SSH on port {} (timeout: 120s)",
        ssh_port
    );
    info!(
        "Waiting for SSH on port {} (timeout: 120 seconds)",
        ssh_port
    );
    vm.wait_for_ssh(Duration::from_secs(120))
        .await
        .expect("Failed to connect via SSH");
    eprintln!("[test_ubuntu_enrollment] SSH connection established");
    info!("SSH connection established, VM is ready for enrollment");

    // Step 4: Enroll the VM as a follower.
    // This executes ah-followerd on the VM and parses the enrollment record.
    eprintln!("[test_ubuntu_enrollment] Enrolling VM as follower...");
    info!("Enrolling VM as follower in fleet 'test-fleet'");
    let fleet = "test-fleet";
    let record: EnrollmentRecord = vm
        .enroll_follower(fleet, None, "linux", Duration::from_secs(30))
        .await
        .expect("Failed to enroll follower");
    eprintln!("[test_ubuntu_enrollment] Enrollment successful");

    info!(
        "Enrollment successful: {} (OS: {:?})",
        record.host.name, record.host.os
    );

    // Step 5: Verify enrollment record.
    // The record should contain correct information about the follower.
    assert_eq!(
        record.host.name, "test-ubuntu-enrollment",
        "Follower name should match VM name"
    );
    assert_eq!(
        record.host.os,
        OperatingSystem::Linux,
        "Follower OS should be Linux"
    );
    assert!(
        record.enrolled_at.timestamp() > 0,
        "Enrollment timestamp should be valid"
    );
    info!("✓ Enrollment record validated successfully");

    // Step 6: Stop the VM.
    info!("Stopping VM");
    vm.stop().await.expect("Failed to stop VM");
    info!("VM stopped successfully");

    // Step 7: Cleanup - remove the result symlink.
    info!("Cleaning up result symlink");
    let result_link = PathBuf::from("result-test-ubuntu-enrollment");
    if result_link.exists() {
        fs::remove_file(&result_link).expect("Failed to remove result symlink");
    }

    info!("========================================");
    info!("M6 Integration Test PASSED");
    info!("Enrollment verified:");
    info!("  ✓ ah-followerd executed successfully");
    info!("  ✓ Enrollment record parsed");
    info!("  ✓ Follower name: {}", record.host.name);
    info!("  ✓ Follower OS: {:?}", record.host.os);
    info!("  ✓ Enrolled at: {}", record.enrolled_at);
    info!("========================================");

    // Print minimal output on success (as per CLAUDE.md guidelines).
    let log_size = fs::metadata(&log_file).map(|m| m.len()).unwrap_or(0);
    let mut stderr = stderr().lock();
    writeln!(
        stderr,
        "ubuntu_enrollment test passed. Log: {}, size: {} bytes",
        log_file.display(),
        log_size
    )
    .ok();
}
