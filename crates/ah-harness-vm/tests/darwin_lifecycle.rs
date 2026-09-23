// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "macos")]

//! Integration test for Darwin (macOS) VM lifecycle management.
//!
//! This test verifies that we can:
//! 1. Create a Darwin VM instance from a pre-built macOS VM directory
//! 2. Start the VM and wait for it to boot
//! 3. Verify SSH connectivity with password authentication
//! 4. Run a health check using sw_vers
//! 5. Stop the VM cleanly via SSH shutdown
//!
//! # Test Environment Requirements
//!
//! - KVM must be available (for VM acceleration)
//! - A pre-built macOS VM must exist (from makeDarwinVM / M14)
//! - `sshpass` must be installed for password-based SSH
//! - The VM directory must be specified via `DARWIN_VM_DIR` environment variable
//!
//! # Running the Test
//!
//! This test is marked with `#[ignore]` by default because it requires a pre-built
//! macOS VM which is not available in CI. To run it locally:
//!
//! ```bash
//! # Build a macOS VM first (requires manual OOBE automation)
//! nix build .#macos-ventura-vm
//!
//! # Run the test with the VM directory
//! DARWIN_VM_DIR=/nix/store/...-macos-ventura-vm cargo test darwin_lifecycle -- --ignored
//! ```
//!
//! # References
//!
//! - VM-Recipes-for-Multi-OS-Testing.status.md: M16 milestone specification
//! - AGENTS.md: Test writing guidelines and log management

use ah_harness_vm::darwin::{DEFAULT_BOOT_TIMEOUT_SECS, DarwinVMConfig, DarwinVMInstance};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{Write, stderr};
use std::path::PathBuf;
use std::time::Duration;
use tracing::{Level, info};
use tracing_subscriber::FmtSubscriber;

/// Create a unique log file for this test run.
///
/// The log file is stored in the tests/logs directory with a timestamp to
/// ensure uniqueness across multiple test runs.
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

/// Initialize tracing to write to the log file.
fn init_logging(log_file: &PathBuf) {
    // Create a file appender for the log.
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_file)
        .expect("Failed to open log file");

    // Create a tracing subscriber that writes to the file.
    let subscriber = FmtSubscriber::builder()
        .with_max_level(Level::DEBUG)
        .with_writer(move || file.try_clone().expect("Failed to clone log file handle"))
        .with_ansi(false) // Disable ANSI colors in log file
        .finish();

    tracing::subscriber::set_global_default(subscriber).expect("Failed to set tracing subscriber");
}

/// Pick an available local TCP port for SSH forwarding.
///
/// This binds to port 0 to let the OS select a free port, then releases it
/// immediately. While there's a small race window, it avoids hard-coded ports
/// that can collide when tests run in parallel.
fn pick_available_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .expect("Failed to allocate an available TCP port")
}

/// Main test: Darwin (macOS) VM lifecycle (start, wait for SSH, health check, stop).
///
/// This test implements the M16 milestone verification:
///
/// 1. DarwinVMInstance::new() with pre-built VM directory
/// 2. instance.start() -> VM boots with OpenCore
/// 3. wait_for_ssh() with 180s timeout (macOS is slower)
/// 4. health_check() -> sw_vers returns macOS version info
/// 5. instance.stop() -> Graceful shutdown via SSH
///
/// # Success Criteria
///
/// - VM starts successfully with macOS-specific QEMU arguments
/// - SSH connection is established using password authentication
/// - Health check returns valid macOS version information
/// - VM stops cleanly via SSH shutdown
///
/// # Test Output
///
/// On success: Prints minimal output with log file path
/// On failure: Test framework prints log file path and error details
#[tokio::test]
#[ignore = "Requires pre-built macOS VM. Set DARWIN_VM_DIR env var and run with --ignored"]
async fn darwin_lifecycle() {
    // Create unique log file for this test run.
    let log_file = create_test_log("darwin_lifecycle");
    init_logging(&log_file);

    info!("========================================");
    info!("Starting darwin_lifecycle test");
    info!("Log file: {}", log_file.display());
    info!("========================================");

    // Get VM directory from environment variable.
    let vm_dir = env::var("DARWIN_VM_DIR").expect(
        "DARWIN_VM_DIR environment variable must be set to the path of a pre-built macOS VM",
    );
    let vm_dir = PathBuf::from(vm_dir);

    info!("VM directory: {}", vm_dir.display());

    // Verify the VM directory exists.
    assert!(
        vm_dir.exists(),
        "VM directory does not exist: {}",
        vm_dir.display()
    );

    // Step 1: Create VM configuration for Darwin VM.
    // We use dynamic port allocation to avoid conflicts with other tests.
    info!("Creating Darwin VM configuration");
    let ssh_port = pick_available_port();
    let config = DarwinVMConfig::new("test-darwin-lifecycle", &vm_dir)
        .with_ssh_port(ssh_port)
        .with_credentials("admin", "admin");

    info!("SSH port: {}", ssh_port);
    info!("VNC port: {}", config.vnc_port());

    // Step 2: Create Darwin VM instance.
    info!("Creating Darwin VM instance");
    let mut vm = DarwinVMInstance::new(config).expect("Failed to create Darwin VM instance");
    info!("Darwin VM instance created successfully");

    // Step 3: Start the VM.
    // This launches QEMU with macOS-specific arguments (OpenCore, Apple SMC, etc.).
    info!("Starting Darwin VM (this may take a few seconds)");
    vm.start().await.expect("Failed to start Darwin VM");
    info!("Darwin VM started successfully");

    // Step 4: Wait for SSH to become available.
    // macOS boots significantly slower than Linux, so we use a longer timeout.
    let boot_timeout = Duration::from_secs(DEFAULT_BOOT_TIMEOUT_SECS);
    info!(
        "Waiting for SSH on port {} (timeout: {:?})",
        ssh_port, boot_timeout
    );
    vm.wait_for_ssh(boot_timeout).await.expect("Failed to connect via SSH");
    info!("SSH connection established, Darwin VM is ready");

    // Step 5: Run health check using sw_vers.
    // This verifies that macOS is fully booted and responsive.
    info!("Running health check (sw_vers)");
    let health = vm.health_check(Duration::from_secs(30)).await.expect("Health check failed");

    info!("Health check passed: {}", health);
    assert!(
        !health.product_name.is_empty(),
        "Product name should not be empty"
    );
    assert!(
        !health.product_version.is_empty(),
        "Product version should not be empty"
    );
    assert!(
        health.product_name.contains("macOS") || health.product_name.contains("Mac OS"),
        "Product name should contain 'macOS' or 'Mac OS': {}",
        health.product_name
    );

    // Step 6: Stop the VM cleanly.
    // This attempts graceful shutdown via SSH before using SIGTERM.
    info!("Stopping Darwin VM");
    vm.stop().await.expect("Failed to stop Darwin VM");
    info!("Darwin VM stopped successfully");

    // Step 7: Verify VM is no longer running.
    assert!(!vm.is_running(), "VM should not be running after stop");

    info!("========================================");
    info!("darwin_lifecycle test PASSED");
    info!("Health check results:");
    info!("  Product Name: {}", health.product_name);
    info!("  Product Version: {}", health.product_version);
    info!("  Build Version: {}", health.build_version);
    info!("========================================");

    // Print minimal output on success (as per AGENTS.md guidelines).
    let log_size = fs::metadata(&log_file).map(|metadata| metadata.len()).unwrap_or(0);
    let mut stderr = stderr().lock();
    if let Err(err) = writeln!(
        stderr,
        "darwin_lifecycle test passed. Log: {}, size: {} bytes",
        log_file.display(),
        log_size
    ) {
        info!("Failed to write success message to stderr: {err}");
    }
}

/// Test that verifies DarwinVMConfig can be created with various configurations.
#[test]
fn test_darwin_vm_config_variations() {
    // Test default configuration
    let default_config = DarwinVMConfig::new("test-vm", "/path/to/vm");
    assert_eq!(default_config.name, "test-vm");
    assert_eq!(default_config.vm_dir, PathBuf::from("/path/to/vm"));
    assert_eq!(default_config.ssh_port, 2225);
    assert_eq!(default_config.vnc_display, 1);
    assert_eq!(default_config.vnc_port(), 5901);
    assert_eq!(default_config.ssh_username, "admin");
    assert_eq!(default_config.ssh_password, "admin");

    // Test custom configuration
    let custom_config = DarwinVMConfig::new("custom-vm", "/custom/path")
        .with_ssh_port(2230)
        .with_vnc_display(5)
        .with_credentials("testuser", "testpass")
        .with_memory_mb(8192)
        .with_cpu_cores(4);

    assert_eq!(custom_config.name, "custom-vm");
    assert_eq!(custom_config.vm_dir, PathBuf::from("/custom/path"));
    assert_eq!(custom_config.ssh_port, 2230);
    assert_eq!(custom_config.vnc_display, 5);
    assert_eq!(custom_config.vnc_port(), 5905);
    assert_eq!(custom_config.ssh_username, "testuser");
    assert_eq!(custom_config.ssh_password, "testpass");
    assert_eq!(custom_config.memory_mb, 8192);
    assert_eq!(custom_config.cpu_cores, 4);
}

/// Test configuration validation with missing VM directory.
#[test]
fn test_darwin_vm_config_validation_missing_dir() {
    // Use a UUID-based path to ensure it doesn't exist
    let nonexistent_path = format!(
        "/tmp/ah-vm-test-nonexistent-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let config = DarwinVMConfig::new("test", &nonexistent_path);
    let result = config.validate();

    assert!(result.is_err(), "Should fail with missing VM directory");
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("VM directory not found"),
        "Error should mention missing directory: {}",
        error
    );
}

/// Test that vm instance creation fails with invalid directory.
#[test]
fn test_darwin_vm_instance_invalid_dir() {
    let config = DarwinVMConfig::new("test", "/nonexistent/path");
    let result = DarwinVMInstance::new(config);

    assert!(
        result.is_err(),
        "Should fail to create instance with invalid directory"
    );
}
