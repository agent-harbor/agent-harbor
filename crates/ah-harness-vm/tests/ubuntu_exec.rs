// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test for M5 — Rust Harness Executes Commands via SSH.
//!
//! This test verifies that the VMInstance::exec() method correctly:
//! - Executes arbitrary commands on a running VM
//! - Returns stdout on success
//! - Reports command failures with exit codes
//! - Handles timeouts appropriately
//!
//! # Test Flow
//!
//! 1. Start Ubuntu VM (reuses M4 infrastructure)
//! 2. Wait for SSH availability
//! 3. Execute various commands to test different scenarios:
//!    - Successful command with output (uname -a)
//!    - Simple echo command
//!    - Command that fails (false)
//!    - Command that times out (sleep)
//! 4. Stop VM cleanly
//!
//! # References
//!
//! - Status file: specs/Public/VM-Recipes-for-Multi-OS-Testing.status.md
//! - M5 acceptance criteria: exec() method with timeout handling and error reporting

#[cfg(target_os = "linux")]
use ah_harness_vm::{VMConfig, VMError, VMInstance};
#[cfg(target_os = "linux")]
use std::fs::{self, OpenOptions};
#[cfg(target_os = "linux")]
use std::io::{Write, stderr};
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::time::Duration;
#[cfg(target_os = "linux")]
use tracing::info;
#[cfg(target_os = "linux")]
use tracing_subscriber::{EnvFilter, Layer, fmt, layer::SubscriberExt, util::SubscriberInitExt};

/// Create a unique log file for this test run.
///
/// The log file is stored in the tests/logs directory with a timestamp to
/// ensure uniqueness across multiple test runs.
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

/// Initialize tracing to write to both log file and console.
///
/// - File: DEBUG level with all details (for post-mortem analysis)
/// - Console: INFO level with progress updates (for timeout debugging)
#[cfg(target_os = "linux")]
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

/// Reserve a local TCP port for SSH forwarding.
///
/// This binds to port 0 to let the OS select a free port and keeps the listener
/// open. `test_ubuntu_exec` passes the reserved port to QEMU first so the VM
/// start path must detect the host-forward conflict and retry with a new port.
#[cfg(target_os = "linux")]
fn reserve_available_port() -> (u16, std::net::TcpListener) {
    let listener =
        std::net::TcpListener::bind("0.0.0.0:0").expect("Failed to reserve an available TCP port");
    let port = listener
        .local_addr()
        .map(|addr| addr.port())
        .expect("Failed to allocate an available TCP port");
    (port, listener)
}

/// Ensures the log file path is printed on test failure.
///
/// This guard prints the log file path and size when the test panics, keeping
/// failure output minimal while still pointing to the detailed logs.
#[cfg(target_os = "linux")]
struct TestLogGuard {
    log_file: PathBuf,
    test_name: String,
}

#[cfg(target_os = "linux")]
impl TestLogGuard {
    fn new(test_name: &str, log_file: PathBuf) -> Self {
        Self {
            log_file,
            test_name: test_name.to_string(),
        }
    }
}

#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")] // VM tests require KVM which is only available on Linux
#[allow(clippy::disallowed_methods)] // Allow eprintln! for test progress visibility (see Logging-Guidelines.md)
async fn test_ubuntu_exec() {
    // Create unique log file for this test run.
    let log_file = create_test_log("ubuntu_exec");

    // Always print to console (bypasses tracing, ensures visibility)
    eprintln!(
        "[test_ubuntu_exec] Starting test, log file: {}",
        log_file.display()
    );

    init_logging(&log_file);
    let _log_guard = TestLogGuard::new("ubuntu_exec", log_file.clone());

    info!("========================================");
    info!("Starting M5 Integration Test: Ubuntu VM Command Execution");
    info!("Log file: {}", log_file.display());
    info!("========================================");

    // Create VM configuration.
    // We use the same configuration pattern as ubuntu_lifecycle test.
    let (ssh_port, reserved_ssh_port) = reserve_available_port();
    eprintln!(
        "[test_ubuntu_exec] Reserved initial SSH port {} to force QEMU host-forward retry",
        ssh_port
    );
    info!(
        "Reserved initial SSH port {} to force QEMU host-forward retry",
        ssh_port
    );
    let config = VMConfig {
        name: "test-ubuntu-exec".to_string(),
        vm_package: "ubuntu-2404-vm".to_string(),
        ssh_port,
        ssh_username: "agent".to_string(),
        // The SSH key is in the result directory created by the VM build.
        ssh_key_path: PathBuf::from("result-test-ubuntu-exec/ssh-key/id_ed25519"),
    };

    info!("Creating VM instance: {}", config.name);

    // Step 1: Create the VM instance.
    // This triggers the Nix build of the VM package if needed.
    eprintln!("[test_ubuntu_exec] Creating VM instance (may trigger Nix build)...");
    info!("Creating VM instance (this may trigger a Nix build)");
    let mut vm = VMInstance::new(config).expect("Failed to create VM instance");
    eprintln!("[test_ubuntu_exec] VM instance created");
    info!("VM instance created successfully");

    // Step 2: Start the VM.
    eprintln!("[test_ubuntu_exec] Starting VM (QEMU will daemonize)...");
    info!("Starting VM (QEMU will daemonize)");
    vm.start().await.expect("Failed to start VM");
    assert_ne!(
        vm.ssh_port(),
        ssh_port,
        "VM start should retry with a new SSH port when the initial host-forward port is reserved"
    );
    drop(reserved_ssh_port);
    eprintln!("[test_ubuntu_exec] VM started, waiting for SSH...");
    info!("VM started successfully");

    // Step 3: Wait for SSH to become available.
    // A 4-minute timeout: under full-workspace test load the host's cores are
    // saturated by the rest of the suite, so the guest's vCPUs are starved and
    // kernel boot + cloud-init take well over 2 minutes. The vm-tests nextest
    // group (max-threads=1, extended slow-timeout) is the real ceiling.
    eprintln!(
        "[test_ubuntu_exec] Waiting for SSH on port {} (timeout: 240s)",
        vm.ssh_port()
    );
    info!(
        "Waiting for SSH on port {} (timeout: 240 seconds)",
        vm.ssh_port()
    );
    vm.wait_for_ssh(Duration::from_secs(240))
        .await
        .expect("Failed to connect via SSH");
    eprintln!("[test_ubuntu_exec] SSH connection established");
    info!("SSH connection established, VM is ready for command execution");

    // Step 4: Test successful command execution (uname -a).
    // This verifies that:
    // - exec() can run commands successfully
    // - stdout is captured and returned
    // - The output contains expected Linux kernel information
    eprintln!("[test_ubuntu_exec] Running test 1: uname -a");
    info!("Test 1: Executing 'uname -a'");
    let uname_output = vm
        .exec("uname -a", Duration::from_secs(10))
        .await
        .expect("Failed to execute uname -a");

    info!("uname -a output: {}", uname_output.trim());
    assert!(
        uname_output.contains("Linux"),
        "uname -a output should contain 'Linux': {}",
        uname_output
    );
    eprintln!("[test_ubuntu_exec] Test 1 passed");
    info!("✓ Test 1 passed: uname -a executed successfully");

    // Step 5: Test simple echo command.
    // This verifies that:
    // - Simple commands work correctly
    // - Output is returned exactly as printed (including newline)
    eprintln!("[test_ubuntu_exec] Running test 2: echo hello");
    info!("Test 2: Executing 'echo hello'");
    let echo_output = vm
        .exec("echo hello", Duration::from_secs(10))
        .await
        .expect("Failed to execute echo hello");

    info!("echo hello output: {:?}", echo_output);
    assert_eq!(
        echo_output, "hello\n",
        "echo hello output should be exactly 'hello\\n'"
    );
    eprintln!("[test_ubuntu_exec] Test 2 passed");
    info!("✓ Test 2 passed: echo hello executed successfully");

    // Step 6: Test command failure (false).
    // This verifies that:
    // - exec() correctly reports non-zero exit codes
    // - The error type is CommandFailed
    eprintln!("[test_ubuntu_exec] Running test 3: false (should fail)");
    info!("Test 3: Executing 'false' (should fail)");
    let false_result = vm.exec("false", Duration::from_secs(10)).await;

    match false_result {
        Err(VMError::CommandFailed { exit_code, stderr }) => {
            eprintln!(
                "[test_ubuntu_exec] Test 3 passed (exit code: {})",
                exit_code
            );
            info!(
                "✓ Test 3 passed: false command failed as expected (exit code: {}, stderr: {:?})",
                exit_code, stderr
            );
            assert_ne!(exit_code, 0, "false command should have non-zero exit code");
        }
        Ok(output) => {
            panic!(
                "false command should have failed but succeeded with output: {:?}",
                output
            );
        }
        Err(e) => {
            panic!("false command failed with unexpected error type: {}", e);
        }
    }

    // Step 7: Test command timeout (sleep 999).
    // This verifies that:
    // - exec() respects the timeout parameter
    // - Long-running commands are terminated
    // - The error type is CommandTimeout
    eprintln!("[test_ubuntu_exec] Running test 4: sleep 999 with 1s timeout");
    info!("Test 4: Executing 'sleep 999' with 1s timeout (should timeout)");
    let sleep_result = vm.exec("sleep 999", Duration::from_secs(1)).await;

    match sleep_result {
        Err(VMError::CommandTimeout(duration)) => {
            eprintln!(
                "[test_ubuntu_exec] Test 4 passed (timeout after {:?})",
                duration
            );
            info!(
                "✓ Test 4 passed: sleep 999 timed out as expected after {:?}",
                duration
            );
        }
        Ok(output) => {
            panic!(
                "sleep 999 should have timed out but succeeded with output: {:?}",
                output
            );
        }
        Err(e) => {
            panic!("sleep 999 failed with unexpected error type: {}", e);
        }
    }

    // Step 8: Stop the VM.
    eprintln!("[test_ubuntu_exec] All tests passed, stopping VM...");
    info!("Stopping VM");
    vm.stop().await.expect("Failed to stop VM");
    eprintln!("[test_ubuntu_exec] VM stopped successfully");
    info!("VM stopped successfully");

    // Step 9: Cleanup - remove the result symlink.
    info!("Cleaning up result symlink");
    let result_link = PathBuf::from("result-test-ubuntu-exec");
    if result_link.exists() {
        fs::remove_file(&result_link).expect("Failed to remove result symlink");
    }

    info!("========================================");
    info!("M5 Integration Test PASSED");
    info!("All command execution scenarios verified:");
    info!("  ✓ uname -a → Success with Linux output");
    info!("  ✓ echo hello → Success with exact output");
    info!("  ✓ false → CommandFailed error");
    info!("  ✓ sleep 999 → CommandTimeout error");
    info!("========================================");

    // Print minimal output on success (as per CLAUDE.md guidelines).
    let log_size = fs::metadata(&log_file).map(|m| m.len()).unwrap_or(0);
    let mut stderr = stderr().lock();
    writeln!(
        stderr,
        "ubuntu_exec test passed. Log: {}, size: {} bytes",
        log_file.display(),
        log_size
    )
    .ok();
}
