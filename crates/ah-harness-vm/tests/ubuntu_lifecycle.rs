// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test for Ubuntu VM lifecycle management.
//!
//! This test verifies that we can:
//! 1. Create a VM instance from the ubuntu-2404-vm Nix package
//! 2. Start the VM and wait for it to boot
//! 3. Verify SSH connectivity (confirming the VM is ready)
//! 4. Stop the VM cleanly
//! 5. Verify no orphan QEMU processes remain
//!
//! The test follows the CLAUDE.md guidelines:
//! - Creates a unique log file for full output capture
//! - Prints minimal output on success (just log file path)
//! - On failure, test framework will print the log path
//!
//! # Test Environment Requirements
//!
//! - KVM must be available (for VM acceleration)
//! - Nix must be installed and flakes enabled
//! - The ubuntu-2404-vm package must be buildable
//! - A free local TCP port must be available for SSH forwarding
//!
//! # References
//!
//! - VM-Recipes-for-Multi-OS-Testing.status.md: M4 milestone specification
//! - CLAUDE.md: Test writing guidelines and log management

use ah_harness_vm::VMConfig;
#[cfg(target_os = "linux")]
use ah_harness_vm::VMInstance;
#[cfg(target_os = "linux")]
use std::fs::{self, OpenOptions};
#[cfg(target_os = "linux")]
use std::io::{Write, stderr};
#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::time::Duration;
#[cfg(target_os = "linux")]
use tracing::{Level, info};
#[cfg(target_os = "linux")]
use tracing_subscriber::FmtSubscriber;

/// Create a unique log file for this test run.
///
/// The log file is stored in the tests/logs directory with a timestamp to
/// ensure uniqueness across multiple test runs. This allows parallel test
/// execution without log file conflicts.
///
/// # Returns
///
/// The path to the created log file.
#[cfg(target_os = "linux")]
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

/// Initialize tracing to write to both console and log file.
///
/// This sets up a subscriber that writes structured logs to the specified file
/// while also printing to stderr for real-time monitoring during test execution.
#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
fn pick_available_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|addr| addr.port())
        .expect("Failed to allocate an available TCP port")
}

/// Verify that no orphan QEMU processes are running for this VM.
///
/// This function looks for qemu-system-x86_64 processes whose command lines
/// reference the VM's result path, avoiding false positives from other VMs
/// running in parallel.
#[cfg(target_os = "linux")]
async fn has_qemu_processes(vm_result_path: &Path) -> bool {
    let canonical_path =
        std::fs::canonicalize(vm_result_path).unwrap_or_else(|_| vm_result_path.to_path_buf());
    let vm_path_str = canonical_path.to_string_lossy();

    let output = tokio::process::Command::new("ps").args(["-eo", "pid,args"]).output().await;

    match output {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            stdout.lines().skip(1).any(|line| {
                line.contains("qemu-system-x86_64") && line.contains(vm_path_str.as_ref())
            })
        }
        _ => false,
    }
}

/// Main test: Ubuntu VM lifecycle (start, wait for SSH, stop).
///
/// This test implements the M4 milestone verification from the status file:
///
/// 1. VMInstance::new(ubuntu-2404-vm config)
/// 2. instance.start() → VM boots
/// 3. Wait for SSH (polls port 2224)
/// 4. instance.stop() → QEMU terminates
/// 5. Verify no orphan processes
///
/// # Success Criteria
///
/// - VM starts successfully
/// - SSH connection is established (confirming VM is ready)
/// - VM stops cleanly
/// - No orphan QEMU processes remain
///
/// # Test Output
///
/// On success: Prints minimal output with log file path
/// On failure: Test framework prints log file path and error details
#[tokio::test]
#[cfg(target_os = "linux")] // VM tests require KVM which is only available on Linux
#[allow(clippy::disallowed_methods)] // Need minimal print output per CLAUDE.md
async fn ubuntu_lifecycle() {
    // Create unique log file for this test run.
    let log_file = create_test_log("ubuntu_lifecycle");
    init_logging(&log_file);

    info!("========================================");
    info!("Starting ubuntu_lifecycle test");
    info!("Log file: {}", log_file.display());
    info!("========================================");

    // Step 1: Create VM configuration for ubuntu-2404-vm.
    // The configuration specifies:
    // - VM package name (must match flake.nix)
    // - SSH port (dynamically selected to avoid conflicts)
    // - SSH username (agent, created by cloud-init)
    // - SSH key path (generated by the VM build)
    info!("Creating VM configuration");
    let ssh_port = pick_available_port();
    let config = VMConfig {
        name: "test-ubuntu-lifecycle".to_string(),
        vm_package: "ubuntu-2404-vm".to_string(),
        ssh_port,
        ssh_username: "agent".to_string(),
        // The SSH key is in the result directory created by the VM build.
        // We use a relative path since the test runs from the workspace root.
        ssh_key_path: PathBuf::from("result-test-ubuntu-lifecycle/ssh-key/id_ed25519"),
    };

    // Step 2: Create VM instance (builds the Nix package if needed).
    // This step may take several minutes on first run, but subsequent runs
    // will use the Nix cache and complete in seconds.
    info!("Creating VM instance (this may trigger a Nix build)");
    let mut vm = VMInstance::new(config).expect("Failed to create VM instance");
    info!("VM instance created successfully");

    // Step 3: Start the VM.
    // This launches QEMU with the -daemonize flag, causing it to run in the background.
    // The start() method waits for QEMU to daemonize and locates the VM process.
    info!("Starting VM (QEMU will daemonize)");
    vm.start().await.expect("Failed to start VM");
    info!("VM started successfully");

    // Step 4: Wait for SSH to become available.
    // This polls the selected SSH port until:
    // - TCP connection succeeds
    // - SSH handshake completes
    // - A test command executes successfully
    //
    // Timeout is 240 seconds, sufficient even under full-workspace load (the
    // host cores are saturated by the rest of the suite, starving the guest's
    // vCPUs) for:
    // - QEMU initialization
    // - Linux kernel boot
    // - Cloud-init first-boot setup
    // - SSH service startup
    // The vm-tests nextest group (max-threads=1, extended slow-timeout) bounds
    // the overall test.
    info!(
        "Waiting for SSH on port {} (timeout: 240 seconds)",
        ssh_port
    );
    vm.wait_for_ssh(Duration::from_secs(240))
        .await
        .expect("Failed to connect via SSH");
    info!("SSH connection established, VM is ready");

    // Step 5: Stop the VM cleanly.
    // This sends SIGTERM to the QEMU process and waits for it to exit.
    // If the process doesn't exit within 10 seconds, SIGKILL is sent.
    info!("Stopping VM");
    vm.stop().await.expect("Failed to stop VM");
    info!("VM stopped successfully");

    // Step 6: Verify no orphan processes remain.
    // This is critical to ensure clean shutdown and prevent resource leaks
    // in test environments.
    info!("Verifying no orphan QEMU processes");
    let result_link = PathBuf::from("result-test-ubuntu-lifecycle");
    let has_orphans = has_qemu_processes(&result_link).await;
    assert!(!has_orphans, "Orphan QEMU processes detected after VM stop");
    info!("No orphan processes detected");

    // Step 7: Cleanup - remove the result symlink.
    // This prevents accumulation of result-* symlinks in the workspace.
    info!("Cleaning up result symlink");
    if result_link.exists() {
        fs::remove_file(&result_link).expect("Failed to remove result symlink");
    }

    info!("========================================");
    info!("ubuntu_lifecycle test PASSED");
    info!("========================================");

    // Print minimal output on success (as per CLAUDE.md guidelines).
    // The log file contains the full detailed output for debugging if needed.
    let log_size = fs::metadata(&log_file).map(|metadata| metadata.len()).unwrap_or(0);
    let mut stderr = stderr().lock();
    if let Err(err) = writeln!(
        stderr,
        "ubuntu_lifecycle test passed. Log: {}, size: {} bytes",
        log_file.display(),
        log_size
    ) {
        info!("Failed to write success message to stderr: {err}");
    }
}

/// Test that verifies VMConfig can be created with various configurations.
///
/// This is a simple unit test to ensure the configuration structure is correct
/// and can be instantiated with different values.
#[test]
fn test_vm_config_variations() {
    // Test Ubuntu configuration
    let ubuntu_config = VMConfig {
        name: "ubuntu-test".to_string(),
        vm_package: "ubuntu-2404-vm".to_string(),
        ssh_port: 2224,
        ssh_username: "agent".to_string(),
        ssh_key_path: PathBuf::from("/path/to/key"),
    };
    assert_eq!(ubuntu_config.ssh_port, 2224);

    // Test with different port
    let custom_port_config = VMConfig {
        name: "custom-port-test".to_string(),
        vm_package: "ubuntu-2404-vm".to_string(),
        ssh_port: 2225,
        ssh_username: "agent".to_string(),
        ssh_key_path: PathBuf::from("/path/to/key"),
    };
    assert_eq!(custom_port_config.ssh_port, 2225);

    // Configurations are independent
    assert_ne!(ubuntu_config.ssh_port, custom_port_config.ssh_port);
}
