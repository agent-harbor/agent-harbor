// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test for Windows VM lifecycle management.
//!
//! This test verifies that we can:
//! 1. Create a Windows VM instance from a pre-built Windows VM directory
//! 2. Start the VM and wait for it to boot
//! 3. Verify SSH connectivity with password authentication
//! 4. Verify VirtIO drivers are properly loaded
//! 5. Run a health check to get Windows version information
//! 6. Stop the VM cleanly via SSH shutdown
//!
//! # Test Environment Requirements
//!
//! - KVM must be available (for VM acceleration)
//! - A pre-built Windows VM must exist (from makeWindowsVM / M9)
//! - `sshpass` must be installed for password-based SSH
//! - The VM directory must be specified via `WINDOWS_VM_DIR` environment variable
//!
//! # VirtIO Driver Verification
//!
//! This test verifies that the essential VirtIO drivers are loaded:
//! - **viostor**: Block storage driver (required for disk access)
//! - **netkvm**: Network adapter driver (required for network access)
//!
//! # Running the Test
//!
//! This test is marked with `#[ignore]` by default because it requires a pre-built
//! Windows VM which requires a licensed Windows ISO. To run it locally:
//!
//! ```bash
//! # Build a Windows VM first (requires Windows ISO and manual installation)
//! nix build .#windows-11-vm
//!
//! # Run the test with the VM directory
//! WINDOWS_VM_DIR=/nix/store/...-windows-11-vm cargo test windows_lifecycle -- --ignored
//! ```
//!
//! # References
//!
//! - VM-Recipes-for-Multi-OS-Testing.status.md: M10 milestone specification
//! - AGENTS.md: Test writing guidelines and log management
//! - Fedora VirtIO drivers: https://fedorapeople.org/groups/virt/virtio-win/

use ah_harness_vm::windows::{DEFAULT_BOOT_TIMEOUT_SECS, WindowsVMConfig, WindowsVMInstance};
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

/// Main test: Windows VM lifecycle (start, wait for SSH, VirtIO check, health check, stop).
///
/// This test implements the M10 milestone verification:
///
/// 1. WindowsVMInstance::new() with pre-built VM directory
/// 2. instance.start() -> VM boots with UEFI and VirtIO
/// 3. wait_for_ssh() with 300s timeout (Windows boots slower)
/// 4. verify_virtio_drivers() -> Checks VirtIO drivers are loaded
/// 5. health_check() -> Gets Windows version info
/// 6. instance.stop() -> Graceful shutdown via SSH
///
/// # Success Criteria
///
/// - VM starts successfully with VirtIO devices
/// - SSH connection is established using password authentication
/// - VirtIO drivers (viostor, netkvm) are verified as loaded
/// - Health check returns valid Windows version information
/// - VM stops cleanly via SSH shutdown
///
/// # Test Output
///
/// On success: Prints minimal output with log file path
/// On failure: Test framework prints log file path and error details
#[tokio::test]
#[ignore = "Requires pre-built Windows VM. Set WINDOWS_VM_DIR env var and run with --ignored"]
async fn windows_lifecycle() {
    // Create unique log file for this test run.
    let log_file = create_test_log("windows_lifecycle");
    init_logging(&log_file);

    info!("========================================");
    info!("Starting windows_lifecycle test");
    info!("Log file: {}", log_file.display());
    info!("========================================");

    // Get VM directory from environment variable.
    let vm_dir = env::var("WINDOWS_VM_DIR").expect(
        "WINDOWS_VM_DIR environment variable must be set to the path of a pre-built Windows VM",
    );
    let vm_dir = PathBuf::from(vm_dir);

    info!("VM directory: {}", vm_dir.display());

    // Verify the VM directory exists.
    assert!(
        vm_dir.exists(),
        "VM directory does not exist: {}",
        vm_dir.display()
    );

    // Step 1: Create VM configuration for Windows VM.
    // We use dynamic port allocation to avoid conflicts with other tests.
    info!("Creating Windows VM configuration");
    let ssh_port = pick_available_port();
    let config = WindowsVMConfig::new("test-windows-lifecycle", &vm_dir)
        .with_ssh_port(ssh_port)
        .with_credentials("admin", "admin");

    info!("SSH port: {}", ssh_port);
    info!("VNC port: {}", config.vnc_port());

    // Step 2: Create Windows VM instance.
    info!("Creating Windows VM instance");
    let mut vm = WindowsVMInstance::new(config).expect("Failed to create Windows VM instance");
    info!("Windows VM instance created successfully");

    // Step 3: Start the VM.
    // This launches QEMU with Windows-specific arguments (UEFI, VirtIO devices).
    info!("Starting Windows VM (this may take a few seconds)");
    vm.start().await.expect("Failed to start Windows VM");
    info!("Windows VM started successfully");

    // Step 4: Wait for SSH to become available.
    // Windows boots significantly slower than Linux, so we use a longer timeout.
    let boot_timeout = Duration::from_secs(DEFAULT_BOOT_TIMEOUT_SECS);
    info!(
        "Waiting for SSH on port {} (timeout: {:?})",
        ssh_port, boot_timeout
    );
    vm.wait_for_ssh(boot_timeout).await.expect("Failed to connect via SSH");
    info!("SSH connection established, Windows VM is ready");

    // Step 5: Verify VirtIO drivers are loaded.
    // This is the key verification for M10 - ensuring VirtIO integration works.
    info!("Verifying VirtIO drivers");
    let driver_check = vm
        .verify_virtio_drivers(Duration::from_secs(60))
        .await
        .expect("VirtIO driver verification failed");

    info!("VirtIO driver check result: {}", driver_check.summary);
    info!("Found {} driver(s):", driver_check.drivers.len());
    for driver in &driver_check.drivers {
        info!(
            "  - {} ({}): {} [{}]",
            driver.name, driver.device, driver.version, driver.status
        );
    }

    // Verify essential drivers are present.
    assert!(
        driver_check.success,
        "VirtIO driver verification failed: missing essential drivers: {:?}",
        driver_check.missing_essential
    );

    // Verify no essential drivers are missing.
    assert!(
        driver_check.missing_essential.is_empty(),
        "Missing essential VirtIO drivers: {:?}",
        driver_check.missing_essential
    );

    info!("VirtIO driver verification PASSED");

    // Step 6: Run health check to get Windows version info.
    // This verifies that Windows is fully booted and responsive.
    info!("Running health check");
    let health = vm.health_check(Duration::from_secs(30)).await.expect("Health check failed");

    info!("Health check passed: {}", health);
    assert!(!health.os_name.is_empty(), "OS name should not be empty");
    assert!(!health.version.is_empty(), "Version should not be empty");
    assert!(
        !health.build_number.is_empty(),
        "Build number should not be empty"
    );
    assert!(
        health.os_name.contains("Windows"),
        "OS name should contain 'Windows': {}",
        health.os_name
    );

    // Step 7: Stop the VM cleanly.
    // This attempts graceful shutdown via SSH before using SIGTERM.
    info!("Stopping Windows VM");
    vm.stop().await.expect("Failed to stop Windows VM");
    info!("Windows VM stopped successfully");

    // Step 8: Verify VM is no longer running.
    assert!(!vm.is_running(), "VM should not be running after stop");

    info!("========================================");
    info!("windows_lifecycle test PASSED");
    info!("VirtIO Driver Results:");
    info!("  Essential drivers loaded: {}", driver_check.success);
    info!("  Drivers found: {}", driver_check.drivers.len());
    if !driver_check.missing_optional.is_empty() {
        info!(
            "  Optional drivers not found: {:?}",
            driver_check.missing_optional
        );
    }
    info!("Health check results:");
    info!("  OS Name: {}", health.os_name);
    info!("  Version: {}", health.version);
    info!("  Build Number: {}", health.build_number);
    info!("  Computer Name: {}", health.computer_name);
    info!("  Memory (MB): {}", health.total_memory_mb);
    info!("========================================");

    // Print minimal output on success (as per AGENTS.md guidelines).
    let log_size = fs::metadata(&log_file).map(|metadata| metadata.len()).unwrap_or(0);
    let mut stderr = stderr().lock();
    if let Err(err) = writeln!(
        stderr,
        "windows_lifecycle test passed. Log: {}, size: {} bytes",
        log_file.display(),
        log_size
    ) {
        info!("Failed to write success message to stderr: {err}");
    }
}

/// Test that verifies WindowsVMConfig can be created with various configurations.
#[test]
fn test_windows_vm_config_variations() {
    // Test default configuration.
    let default_config = WindowsVMConfig::new("test-vm", "/path/to/vm");
    assert_eq!(default_config.name, "test-vm");
    assert_eq!(default_config.vm_dir, PathBuf::from("/path/to/vm"));
    assert_eq!(default_config.ssh_port, 2223);
    assert_eq!(default_config.vnc_display, 2);
    assert_eq!(default_config.vnc_port(), 5902);
    assert_eq!(default_config.ssh_username, "admin");
    assert_eq!(default_config.ssh_password, "admin");

    // Test custom configuration.
    let custom_config = WindowsVMConfig::new("custom-vm", "/custom/path")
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
fn test_windows_vm_config_validation_missing_dir() {
    // Use a UUID-based path to ensure it doesn't exist.
    let nonexistent_path = format!(
        "/tmp/ah-vm-test-nonexistent-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let config = WindowsVMConfig::new("test", &nonexistent_path);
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
fn test_windows_vm_instance_invalid_dir() {
    let config = WindowsVMConfig::new("test", "/nonexistent/path");
    let result = WindowsVMInstance::new(config);

    assert!(
        result.is_err(),
        "Should fail to create instance with invalid directory"
    );
}

/// Test VirtIO driver check result deserialization.
#[test]
fn test_virtio_driver_check_parsing() {
    use ah_harness_vm::windows::VirtIODriverCheck;

    // Test successful driver check result.
    let json = r#"{
        "success": true,
        "drivers": [
            {"name": "viostor", "device": "Red Hat VirtIO SCSI controller", "version": "100.90.104.22900", "status": "Running"},
            {"name": "netkvm", "device": "Red Hat VirtIO Ethernet Adapter", "version": "100.90.104.22900", "status": "Running"}
        ],
        "missing_essential": [],
        "missing_optional": ["balloon", "vioserial", "qxldod"],
        "summary": "All essential VirtIO drivers loaded. Found 2 driver(s)."
    }"#;

    let check: VirtIODriverCheck = serde_json::from_str(json).expect("Failed to parse JSON");

    assert!(check.success);
    assert_eq!(check.drivers.len(), 2);
    assert_eq!(check.drivers[0].name, "viostor");
    assert_eq!(check.drivers[0].status, "Running");
    assert_eq!(check.drivers[1].name, "netkvm");
    assert!(check.missing_essential.is_empty());
    assert_eq!(check.missing_optional.len(), 3);
    assert!(check.summary.contains("All essential"));

    // Test failed driver check result (missing essential driver).
    let json_fail = r#"{
        "success": false,
        "drivers": [
            {"name": "netkvm", "device": "Red Hat VirtIO Ethernet Adapter", "version": "100.90.104.22900", "status": "Running"}
        ],
        "missing_essential": ["viostor"],
        "missing_optional": ["balloon", "vioserial"],
        "summary": "MISSING essential drivers: viostor"
    }"#;

    let check_fail: VirtIODriverCheck =
        serde_json::from_str(json_fail).expect("Failed to parse JSON");

    assert!(!check_fail.success);
    assert_eq!(check_fail.drivers.len(), 1);
    assert_eq!(check_fail.missing_essential.len(), 1);
    assert_eq!(check_fail.missing_essential[0], "viostor");
    assert!(check_fail.summary.contains("MISSING"));
}

/// Test Windows health check result deserialization.
#[test]
fn test_windows_health_check_parsing() {
    use ah_harness_vm::windows::WindowsHealthCheck;

    let json = r#"{
        "os_name": "Microsoft Windows 11 Pro",
        "version": "10.0.22631",
        "build_number": "22631",
        "computer_name": "WIN-TESTVM",
        "total_memory_mb": 4096
    }"#;

    let health: WindowsHealthCheck = serde_json::from_str(json).expect("Failed to parse JSON");

    assert_eq!(health.os_name, "Microsoft Windows 11 Pro");
    assert_eq!(health.version, "10.0.22631");
    assert_eq!(health.build_number, "22631");
    assert_eq!(health.computer_name, "WIN-TESTVM");
    assert_eq!(health.total_memory_mb, 4096);

    // Test Display implementation.
    let display = format!("{}", health);
    assert!(display.contains("Windows 11 Pro"));
    assert!(display.contains("22631"));
    assert!(display.contains("WIN-TESTVM"));
}
