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

use ah_harness_vm::{VMConfig, VMError, VMInstance};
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
        .with_ansi(false)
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

/// Ensures the log file path is printed on test failure.
///
/// This guard prints the log file path and size when the test panics, keeping
/// failure output minimal while still pointing to the detailed logs.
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
async fn test_ubuntu_exec() {
    // Create unique log file for this test run.
    let log_file = create_test_log("ubuntu_exec");
    init_logging(&log_file);
    let _log_guard = TestLogGuard::new("ubuntu_exec", log_file.clone());

    info!("========================================");
    info!("Starting M5 Integration Test: Ubuntu VM Command Execution");
    info!("Log file: {}", log_file.display());
    info!("========================================");

    // Create VM configuration.
    // We use the same configuration pattern as ubuntu_lifecycle test.
    let ssh_port = pick_available_port();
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
    info!("Creating VM instance (this may trigger a Nix build)");
    let mut vm = VMInstance::new(config).expect("Failed to create VM instance");
    info!("VM instance created successfully");

    // Step 2: Start the VM.
    info!("Starting VM (QEMU will daemonize)");
    vm.start().await.expect("Failed to start VM");
    info!("VM started successfully");

    // Step 3: Wait for SSH to become available.
    // We use a 2-minute timeout which should be sufficient for cloud-init to complete.
    info!(
        "Waiting for SSH on port {} (timeout: 120 seconds)",
        ssh_port
    );
    vm.wait_for_ssh(Duration::from_secs(120))
        .await
        .expect("Failed to connect via SSH");
    info!("SSH connection established, VM is ready for command execution");

    // Step 4: Test successful command execution (uname -a).
    // This verifies that:
    // - exec() can run commands successfully
    // - stdout is captured and returned
    // - The output contains expected Linux kernel information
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
    info!("✓ Test 1 passed: uname -a executed successfully");

    // Step 5: Test simple echo command.
    // This verifies that:
    // - Simple commands work correctly
    // - Output is returned exactly as printed (including newline)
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
    info!("✓ Test 2 passed: echo hello executed successfully");

    // Step 6: Test command failure (false).
    // This verifies that:
    // - exec() correctly reports non-zero exit codes
    // - The error type is CommandFailed
    info!("Test 3: Executing 'false' (should fail)");
    let false_result = vm.exec("false", Duration::from_secs(10)).await;

    match false_result {
        Err(VMError::CommandFailed { exit_code, stderr }) => {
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
    info!("Test 4: Executing 'sleep 999' with 1s timeout (should timeout)");
    let sleep_result = vm.exec("sleep 999", Duration::from_secs(1)).await;

    match sleep_result {
        Err(VMError::CommandTimeout(duration)) => {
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
    info!("Stopping VM");
    vm.stop().await.expect("Failed to stop VM");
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
