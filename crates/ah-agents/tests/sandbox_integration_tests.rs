// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for sandbox enforcement in TerminalCommandExecutor.
//!
//! These tests verify that the TerminalCommandExecutor properly honors sandbox_config
//! and wraps commands for sandboxed execution on Linux.
//!
//! # Test Categories
//!
//! 1. **Unit tests for command building** (in terminal_executor.rs):
//!    - Verify command wrapping logic produces correct arguments
//!    - Test various sandbox configuration options
//!
//! 2. **Integration tests** (this file):
//!    - `test_sandboxed_terminal_network_isolation`: Verifies network isolation
//!    - `test_terminal_executor_sandbox_enforcement`: Verifies sandbox execution
//!
//! # Running These Tests
//!
//! Most tests run automatically with `just test-rust`. The E2E sandbox tests
//! run the `ah` binary built from this checkout (`built_ah`) and may require elevated privileges
//! for namespace operations. Run them with:
//!
//! ```bash
//! just test-rust-single test_sandboxed_terminal_network_isolation
//! ```

#[cfg(target_os = "linux")]
use ah_process_output::ReliableOutput;
#[cfg(unix)]
use std::time::Duration;

use ah_agents::terminal_executor::{TerminalCommandExecutor, TerminalExecConfig};
use ah_config_types::sandbox::stable_test_sandbox_config;
use tempfile::TempDir;
#[cfg(target_os = "linux")]
use tracing::info;

fn test_socket_tempdir() -> TempDir {
    #[cfg(unix)]
    {
        let temp_dir = tempfile::Builder::new()
            .prefix("ahsi-")
            .tempdir_in("/tmp")
            .expect("Failed to create short socket temp dir");
        let example_socket = temp_dir.path().join("00000000-0000-0000-0000-000000000000.sock");
        assert!(
            example_socket.to_string_lossy().len() < 100,
            "test socket path must fit Unix sun_path: {}",
            example_socket.display()
        );
        temp_dir
    }

    #[cfg(not(unix))]
    {
        TempDir::new().expect("Failed to create temp dir")
    }
}

/// The `ah` built from this checkout, which runs the sandbox
/// (`TerminalExecConfig::ah_binary`).
///
/// Not the first `ah` on `PATH`: in the dev shell that is the user's installed
/// build, ahead of `$CARGO_TARGET_DIR/debug`, so a result would describe that
/// build rather than the code under test. Panics, naming the build target, when
/// the binary has not been built.
#[cfg(target_os = "linux")]
fn built_ah() -> std::path::PathBuf {
    ah_test_paths::require_executable("ah")
}

/// Test that TerminalCommandExecutor correctly reports sandbox state.
#[tokio::test]
async fn test_terminal_executor_sandbox_state_reporting() {
    let temp_dir = test_socket_tempdir();
    let session_socket_dir = temp_dir.path().to_path_buf();

    // Without sandbox config
    let config_no_sandbox = TerminalExecConfig {
        session_socket_dir: session_socket_dir.clone(),
        sandbox_config: None,
        ..Default::default()
    };
    let executor_no_sandbox = TerminalCommandExecutor::new(config_no_sandbox);
    assert!(
        !executor_no_sandbox.is_sandboxed(),
        "Executor without sandbox_config should not be sandboxed"
    );
    assert!(
        executor_no_sandbox.sandbox_config().is_none(),
        "sandbox_config() should return None when not configured"
    );

    // With sandbox config
    let config_with_sandbox = TerminalExecConfig {
        session_socket_dir,
        sandbox_config: Some(stable_test_sandbox_config()),
        ..Default::default()
    };
    let executor_with_sandbox = TerminalCommandExecutor::new(config_with_sandbox);
    assert!(
        executor_with_sandbox.is_sandboxed(),
        "Executor with sandbox_config should be sandboxed"
    );
    assert!(
        executor_with_sandbox.sandbox_config().is_some(),
        "sandbox_config() should return Some when configured"
    );
}

/// Test backward compatibility: commands execute normally when sandbox_config is None.
/// Requires Unix PTY support (PassthroughRecorder uses Unix domain sockets and PTY).
#[cfg(unix)]
#[tokio::test]
async fn test_backward_compatibility_no_sandbox() {
    let temp_dir = test_socket_tempdir();
    let session_socket_dir = temp_dir.path().to_path_buf();

    let config = TerminalExecConfig {
        session_socket_dir: session_socket_dir.clone(),
        sandbox_config: None,
        session_socket_grace_period: Duration::from_millis(100),
        ..Default::default()
    };

    let mut executor = TerminalCommandExecutor::new(config);

    // Execute a simple command
    let result = executor
        .create_terminal("sh", &["-c".to_string(), "exit 0".to_string()], None, &[])
        .await;

    assert!(
        result.is_ok(),
        "Command should execute successfully without sandbox"
    );

    let (execution_id, _) = result.unwrap();

    // Wait for completion
    let mut attempts = 0;
    while executor.is_running(&execution_id).await && attempts < 50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        attempts += 1;
    }

    let exit_status = executor.get_exit_status(&execution_id).await;
    assert!(exit_status.is_some(), "Exit status should be captured");
    assert_eq!(
        exit_status.unwrap().code,
        Some(0),
        "Command should exit with code 0"
    );

    executor.release(&execution_id).await.expect("terminal cleanup must succeed");
}

/// Test sandbox configuration is properly passed through.
///
/// This test verifies that the sandbox configuration values are accessible
/// after creating the executor. The actual sandbox enforcement is tested
/// in the E2E tests below.
#[tokio::test]
async fn test_sandbox_config_passthrough() {
    let temp_dir = test_socket_tempdir();
    let session_socket_dir = temp_dir.path().to_path_buf();

    let mut sandbox_config = stable_test_sandbox_config();
    sandbox_config.allow_network = Some(true);
    sandbox_config.containers = Some(true);
    sandbox_config.vm = Some(true);
    sandbox_config.allow_kvm = Some(true);
    sandbox_config.rw_paths = vec!["/tmp/test".to_string()];
    sandbox_config.overlay_paths = vec!["/overlay".to_string()];
    sandbox_config.tmpfs_size = Some("512m".to_string());

    let config = TerminalExecConfig {
        session_socket_dir,
        sandbox_config: Some(sandbox_config.clone()),
        ..Default::default()
    };

    let executor = TerminalCommandExecutor::new(config);

    let cfg = executor.sandbox_config().expect("Should have sandbox config");
    assert!(cfg.effective_allow_network());
    assert!(cfg.effective_containers());
    assert!(cfg.effective_allow_kvm());
    assert_eq!(cfg.rw_paths, vec!["/tmp/test".to_string()]);
    assert_eq!(cfg.overlay_paths, vec!["/overlay".to_string()]);
    assert_eq!(cfg.tmpfs_size, Some("512m".to_string()));
}

// ============================================================================
// E2E Sandbox Enforcement Tests (Linux only, requires `ah` binary)
// ============================================================================
//
// These tests verify actual sandbox enforcement by running commands and
// checking that sandbox constraints are applied. They require:
// 1. The `ah` binary built from this checkout (see `built_ah`)
// 2. Linux with user namespace support
// 3. May need CAP_SYS_ADMIN for some operations
//
// Run with: just test-rust-single test_sandboxed_terminal_network_isolation

/// E2E test: Verify network isolation when allow_network is false.
///
/// This test creates a sandboxed terminal with network disabled and verifies
/// that network access is blocked. It attempts to ping a public DNS server
/// and expects the operation to fail due to network isolation.
///
/// # Requirements
/// - Linux with user namespace support
/// - The `ah` binary built from this checkout
/// - Network connectivity (to verify isolation works)
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_sandboxed_terminal_network_isolation() {
    /// The file, in the sandbox's read-write working directory, where the
    /// command records whether `wget` reached the network.
    const VERDICT: &str = "network-verdict";

    let ah_binary = built_ah();

    let temp_dir = test_socket_tempdir();
    let session_socket_dir = temp_dir.path().to_path_buf();

    // Create sandbox config with network DISABLED
    let mut sandbox_config = stable_test_sandbox_config();
    sandbox_config.allow_network = Some(false); // Network isolation enabled

    let config = TerminalExecConfig {
        session_socket_dir: session_socket_dir.clone(),
        sandbox_config: Some(sandbox_config),
        ah_binary: Some(ah_binary),
        session_socket_grace_period: Duration::from_millis(100),
        // Mounted read-write, so the command can leave its verdict there.
        default_cwd: Some(temp_dir.path().to_path_buf()),
        ..Default::default()
    };

    let mut executor = TerminalCommandExecutor::new(config);

    // Try to make a network request - this should fail due to isolation
    // Using wget because it has a quick timeout and clear exit codes
    let result = executor
        .create_terminal(
            "sh",
            &[
                "-c".to_string(),
                // Try to connect to 1.1.1.1 with a 2-second timeout; this should
                // fail quickly if the network is isolated. The command writes
                // what happened to a file in the read-write working directory:
                // a non-zero exit alone is also what `ah` refusing its command
                // line (2) or a sandbox that never ran the command gives, and
                // `ah sandbox` reports any failed command as 1.
                format!(
                    "cd {dir} || exit 9; \
                     command -v wget >/dev/null || {{ echo no-wget > {VERDICT}; exit 9; }}; \
                     if wget -q --spider --timeout=2 http://1.1.1.1/ 2>/dev/null; \
                     then echo reached > {VERDICT}; else echo refused > {VERDICT}; exit 7; fi",
                    dir = temp_dir.path().display()
                ),
            ],
            None,
            &[],
        )
        .await;

    // A start error is a spawn failure of an `ah` that `built_ah` found, not a
    // host without namespaces (that surfaces as the command's exit status), so
    // it fails the test rather than skipping it.
    let (execution_id, _) = result.expect("start the sandboxed terminal");

    // Wait for completion (with longer timeout for sandbox setup)
    let mut attempts = 0;
    while executor.is_running(&execution_id).await && attempts < 100 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        attempts += 1;
    }

    let exit_status = executor.get_exit_status(&execution_id).await;
    assert!(exit_status.is_some(), "Exit status should be captured");

    // Network request should FAIL (non-zero exit code) due to isolation
    let code = exit_status.unwrap().code;
    assert_ne!(
        code,
        Some(0),
        "Network request should fail when network is isolated. Exit code: {:?}",
        code
    );
    // ... and it failed because the request ran inside the sandbox and was
    // refused, not because the command never ran.
    let verdict = std::fs::read_to_string(temp_dir.path().join(VERDICT)).unwrap_or_default();
    assert_eq!(
        verdict.trim(),
        "refused",
        "the sandboxed command should run `wget` and have it fail (exit code {code:?})"
    );

    executor.release(&execution_id).await.expect("terminal cleanup must succeed");
}

/// E2E test: Verify commands execute successfully inside sandbox.
///
/// This test creates a sandboxed terminal and runs a simple command to verify
/// that the sandbox infrastructure works correctly.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_terminal_executor_sandbox_enforcement() {
    let ah_binary = built_ah();

    let temp_dir = test_socket_tempdir();
    let session_socket_dir = temp_dir.path().to_path_buf();

    let mut sandbox_config = stable_test_sandbox_config();
    sandbox_config.allow_network = Some(false);

    let config = TerminalExecConfig {
        session_socket_dir: session_socket_dir.clone(),
        sandbox_config: Some(sandbox_config),
        ah_binary: Some(ah_binary),
        session_socket_grace_period: Duration::from_millis(100),
        default_cwd: Some(temp_dir.path().to_path_buf()),
        ..Default::default()
    };

    let mut executor = TerminalCommandExecutor::new(config);

    // Run a simple command that should succeed
    let result = executor
        .create_terminal(
            "sh",
            &["-c".to_string(), "echo hello".to_string()],
            None,
            &[],
        )
        .await;

    // A start error fails the test (see test_sandboxed_terminal_network_isolation).
    let (execution_id, _) = result.expect("start the sandboxed terminal");

    // Wait for completion
    let mut attempts = 0;
    while executor.is_running(&execution_id).await && attempts < 100 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        attempts += 1;
    }

    let exit_status = executor.get_exit_status(&execution_id).await;
    assert!(exit_status.is_some(), "Exit status should be captured");
    assert_eq!(
        exit_status.unwrap().code,
        Some(0),
        "Simple command should succeed in sandbox"
    );

    executor.release(&execution_id).await.expect("terminal cleanup must succeed");
}

/// E2E test: Verify network access works when allow_network is true.
///
/// This is the counterpart to test_sandboxed_terminal_network_isolation.
/// It verifies that when allow_network is enabled, network requests succeed.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_sandboxed_terminal_with_network_enabled() {
    ci_skip_tracker::skip_in_ci_async!(
        "slirp4netns network forwarding requires capabilities not available in CI"
    );

    use std::process::Command;

    let ah_binary = built_ah();

    // slirp4netns provides the sandbox's network (`nix/devshell.nix` puts it on
    // PATH), so its absence is a broken environment, not a reason to skip.
    let which_slirp = Command::new("which").arg("slirp4netns").reliable_output();
    assert!(
        which_slirp.is_ok_and(|output| output.status.success()),
        "`slirp4netns` not found in PATH; the allow-network sandbox needs it"
    );

    let temp_dir = test_socket_tempdir();
    let session_socket_dir = temp_dir.path().to_path_buf();

    // Create sandbox config with network ENABLED
    let mut sandbox_config = stable_test_sandbox_config();
    sandbox_config.allow_network = Some(true); // Network access enabled via slirp4netns

    let config = TerminalExecConfig {
        session_socket_dir: session_socket_dir.clone(),
        sandbox_config: Some(sandbox_config),
        ah_binary: Some(ah_binary),
        session_socket_grace_period: Duration::from_millis(100),
        ..Default::default()
    };

    let mut executor = TerminalCommandExecutor::new(config);

    // Try to make a network request - this should succeed with allow_network=true
    let result = executor
        .create_terminal(
            "sh",
            &[
                "-c".to_string(),
                // Retry loop tolerant of slirp4netns startup latency
                "for i in 1 2 3; do wget -q --spider --timeout=5 http://1.1.1.1/ && exit 0; sleep 2; done; exit 1".to_string(),
            ],
            None,
            &[],
        )
        .await;

    // A start error fails the test (see test_sandboxed_terminal_network_isolation).
    let (execution_id, _) = result.expect("start the sandboxed terminal");

    // Wait for completion (longer timeout for network)
    let mut attempts = 0;
    while executor.is_running(&execution_id).await && attempts < 150 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        attempts += 1;
    }

    let exit_status = executor.get_exit_status(&execution_id).await;
    assert!(exit_status.is_some(), "Exit status should be captured");

    // Network request should SUCCEED when allow_network is true
    let code = exit_status.unwrap().code;
    assert_eq!(
        code,
        Some(0),
        "Network request should succeed when allow_network is enabled. Exit code: {:?}",
        code
    );

    executor.release(&execution_id).await.expect("terminal cleanup must succeed");
}

// ============================================================================
// KVM Device Access Control Tests (Linux only)
// ============================================================================
//
// These tests verify that KVM device access control configuration works correctly.
// The sandbox implementation consists of two layers:
//
// 1. **Configuration layer** (DeviceConfig): Defines which devices should be
//    allowed or denied. This is tested by `test_device_config_kvm_access_control`.
//
// 2. **Enforcement layer** (DeviceManager): Sets up the actual device access
//    restrictions in the sandbox namespace. Currently, the enforcement layer
//    configures which devices to make available but doesn't actively block
//    devices that exist on the host. Full device isolation requires additional
//    implementation (e.g., creating a minimal /dev with only allowed devices,
//    using seccomp to filter device access syscalls, or cgroup device controller).
//
// The integration tests below verify that:
// - When KVM access is enabled (allow_kvm=true), /dev/kvm is accessible
// - The sandbox config passthrough works correctly
//
// Run with: just test-rust-single test_sandbox_kvm_access_config_passthrough

/// Verifies that the SandboxConfig correctly tracks KVM access configuration.
///
/// This test verifies that the SandboxConfig API correctly tracks and reports
/// the `allow_kvm` setting. This is a configuration-level test that validates
/// the data flow from configuration to the executor.
///
/// # Note on Device Enforcement
/// The actual device access enforcement in the sandbox depends on the sandbox
/// implementation. Currently, the sandbox namespace shares the host's /dev
/// unless explicitly configured otherwise. The `DeviceManager` sets up device
/// configuration but does not create an isolated /dev with only allowed devices.
///
/// For complete KVM device isolation, the sandbox would need to:
/// 1. Create a minimal /dev with only allowed devices, or
/// 2. Use seccomp to filter device access syscalls, or
/// 3. Use cgroup device controllers to restrict device access
///
/// The unit test `test_device_config_kvm_access_control` validates the
/// configuration layer logic for determining which devices should be allowed.
///
/// @tag sandbox
/// @tag kvm
/// @tag integration
#[cfg(target_os = "linux")]
#[tokio::test]
async fn test_sandbox_kvm_config_passthrough() {
    let temp_dir = test_socket_tempdir();
    let session_socket_dir = temp_dir.path().to_path_buf();

    // Test 1: Verify configuration with KVM disabled (default)
    let mut sandbox_config_disabled = stable_test_sandbox_config();
    sandbox_config_disabled.allow_kvm = Some(false);
    sandbox_config_disabled.allow_network = Some(false);

    assert!(
        !sandbox_config_disabled.effective_allow_kvm(),
        "effective_allow_kvm() should return false when allow_kvm is Some(false)"
    );

    // Test 2: Verify configuration with KVM enabled
    let mut sandbox_config_enabled = stable_test_sandbox_config();
    sandbox_config_enabled.vm = Some(true);
    sandbox_config_enabled.allow_kvm = Some(true);
    sandbox_config_enabled.allow_network = Some(false);

    assert!(
        sandbox_config_enabled.effective_allow_kvm(),
        "effective_allow_kvm() should return true when allow_kvm is Some(true)"
    );

    // Test 3: Verify default configuration (None) defaults to disabled
    let mut sandbox_config_default = stable_test_sandbox_config();
    sandbox_config_default.allow_kvm = None;

    assert!(
        !sandbox_config_default.effective_allow_kvm(),
        "effective_allow_kvm() should return false when allow_kvm is None (default)"
    );

    // Test 4: Verify executor correctly captures the configuration
    let config = TerminalExecConfig {
        session_socket_dir: session_socket_dir.clone(),
        sandbox_config: Some(sandbox_config_enabled.clone()),
        session_socket_grace_period: Duration::from_millis(100),
        ..Default::default()
    };

    let executor = TerminalCommandExecutor::new(config);
    assert!(executor.is_sandboxed(), "Executor should be sandboxed");

    let cfg = executor.sandbox_config().expect("Should have sandbox config");
    assert!(
        cfg.effective_allow_kvm(),
        "Executor's sandbox config should have effective_allow_kvm() = true"
    );

    info!("KVM configuration passthrough test completed successfully");
}

/// Unit test for DeviceConfig KVM access control logic.
///
/// This test verifies the fundamental logic of `is_device_allowed()` for
/// KVM device access without requiring a sandbox environment.
///
/// @tag sandbox
/// @tag kvm
/// @tag unit
#[cfg(target_os = "linux")]
#[test]
fn test_device_config_kvm_access_control() {
    use sandbox_devices::DeviceConfig;

    // Test 1: Default config should deny /dev/kvm
    let default_config = DeviceConfig::default();
    assert!(
        !default_config.allow_kvm,
        "Default config should have allow_kvm = false"
    );
    assert!(
        !default_config.is_device_allowed("/dev/kvm"),
        "Default config should deny access to /dev/kvm"
    );

    // Test 2: Container config should deny /dev/kvm
    let container_config = DeviceConfig::for_containers();
    assert!(
        !container_config.allow_kvm,
        "Container config should have allow_kvm = false"
    );
    assert!(
        !container_config.is_device_allowed("/dev/kvm"),
        "Container config should deny access to /dev/kvm"
    );
    // Container config explicitly prohibits /dev/kvm
    assert!(
        container_config.prohibited_devices.contains(&"/dev/kvm".to_string()),
        "Container config should explicitly prohibit /dev/kvm"
    );

    // Test 3: VM config should allow /dev/kvm
    let vm_config = DeviceConfig::for_vms();
    assert!(
        vm_config.allow_kvm,
        "VM config should have allow_kvm = true"
    );
    assert!(
        vm_config.is_device_allowed("/dev/kvm"),
        "VM config should allow access to /dev/kvm"
    );
    assert!(
        vm_config.allowed_devices.contains(&"/dev/kvm".to_string()),
        "VM config should explicitly allow /dev/kvm"
    );

    // Test 4: Combined config should allow /dev/kvm
    let combined_config = DeviceConfig::for_containers_and_vms();
    assert!(
        combined_config.allow_kvm,
        "Combined config should have allow_kvm = true"
    );
    assert!(
        combined_config.is_device_allowed("/dev/kvm"),
        "Combined config should allow access to /dev/kvm"
    );

    // Test 5: get_allowed_devices() should include /dev/kvm for VM config
    let allowed = vm_config.get_allowed_devices();
    assert!(
        allowed.contains(&"/dev/kvm".to_string()),
        "VM config get_allowed_devices() should include /dev/kvm"
    );

    // Test 6: get_allowed_devices() should NOT include /dev/kvm for container config
    let container_allowed = container_config.get_allowed_devices();
    assert!(
        !container_allowed.contains(&"/dev/kvm".to_string()),
        "Container config get_allowed_devices() should NOT include /dev/kvm"
    );
}
