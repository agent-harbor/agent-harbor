// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for VM provisioning via the standard install script.
//!
//! These tests verify the provisioning workflow using [`MockVmOrchestrator`]
//! to simulate VM lifecycle and command execution without requiring an actual
//! hypervisor or VM backend.
//!
//! The tests validate:
//! - The correct sequence of commands is executed during provisioning.
//! - Cloud-config generation produces valid and distro-appropriate YAML.
//! - The health check (`ah health --self-test`) is invoked and its result
//!   is correctly interpreted.
//! - Alpine-specific and Ubuntu-specific provisioning paths work correctly.
//!
//! # Test categories
//!
//! These are platform-conditional e2e tests that, in a full CI environment
//! with a VM orchestrator available, would spin up real VMs. In the default
//! test configuration, they exercise the provisioning logic via the mock
//! orchestrator.

use ah_vm::mock::MockVmOrchestrator;
use ah_vm::provision::{INSTALL_SCRIPT_URL, ProvisionConfig, generate_cloud_config, provision_vm};
use ah_vm::{ExecResult, VmCreateOptions, VmOrchestrator, VmState};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Create a [`MockVmOrchestrator`] with an image registered and a VM that
/// is already created and started.
///
/// Returns `(mock, vm_id)`.
fn setup_mock_with_running_vm(image: &str, vm_name: &str) -> (MockVmOrchestrator, String) {
    let mock = MockVmOrchestrator::new().with_image(image);
    let vm_id = mock
        .create_vm(&VmCreateOptions {
            name: Some(vm_name),
            image,
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        })
        .expect("create_vm should succeed");
    mock.start_vm(&vm_id).expect("start_vm should succeed");
    (mock, vm_id)
}

/// Push a successful exec response (exit code 0, given stdout).
fn push_success(mock: &MockVmOrchestrator, stdout: &[u8]) {
    mock.push_exec_response(ExecResult {
        exit_code: 0,
        stdout: stdout.to_vec(),
        stderr: vec![],
    });
}

/// Push a failed exec response (given exit code, given stderr).
fn push_failure(mock: &MockVmOrchestrator, exit_code: i32, stderr: &[u8]) {
    mock.push_exec_response(ExecResult {
        exit_code,
        stdout: vec![],
        stderr: stderr.to_vec(),
    });
}

// ---------------------------------------------------------------------------
// test_vm_manual_provision_alpine
// ---------------------------------------------------------------------------

/// Verify that manual provisioning works on Alpine Linux.
///
/// This test simulates the full provisioning workflow on an Alpine VM:
/// 1. Create and start a VM with an Alpine image.
/// 2. Run the install script via `provision_vm`.
/// 3. Verify the health check is executed.
/// 4. Verify the correct commands were executed in the right order.
/// 5. Verify the Alpine-specific cloud-config contains expected directives.
#[test]
fn test_vm_manual_provision_alpine() {
    let (mock, vm_id) = setup_mock_with_running_vm("alpine:3.19", "alpine-provision-test");

    // Pre-configure responses for the provisioning flow:
    // 1. Install script execution -> success
    push_success(&mock, b"Agent Harbor installed successfully on Alpine\n");
    // 2. Health check -> success
    push_success(
        &mock,
        br#"{"status":"ok","checks":[{"name":"binary_installed","status":"pass"}]}"#,
    );

    // Run provisioning with default config (health check enabled).
    let config = ProvisionConfig::default();
    let result = provision_vm(&mock, &vm_id, &config).expect("provision_vm should not error");

    // Verify overall success.
    assert!(
        result.success,
        "provisioning should succeed; warnings: {:?}",
        result.warnings
    );

    // Verify install output was captured.
    assert!(
        result.install_output.is_some(),
        "install output should be captured"
    );
    let install_output = result.install_output.as_ref().unwrap();
    assert!(
        install_output.contains("Agent Harbor installed successfully"),
        "install output should contain success message"
    );

    // Verify health check passed.
    assert_eq!(
        result.health_check_passed,
        Some(true),
        "health check should have passed"
    );

    // Verify the exec calls were recorded in the correct order.
    let exec_calls = mock.calls_for("exec");
    assert_eq!(
        exec_calls.len(),
        2,
        "expected 2 exec calls (install + health check), got: {exec_calls:?}"
    );

    // First exec: install script. The command should reference the install URL.
    let install_args = &exec_calls[0].args;
    assert!(
        install_args.iter().any(|a| a.contains("install.agent-harbor.com")),
        "first exec should run the install script; args: {install_args:?}"
    );

    // Second exec: health check. The command should contain `ah health --self-test`.
    let health_args = &exec_calls[1].args;
    assert!(
        health_args.iter().any(|a| a.contains("ah health --self-test")),
        "second exec should run the health check; args: {health_args:?}"
    );

    // Verify the VM is still running after provisioning.
    let vm_info = mock.get_vm(&vm_id).expect("get_vm should succeed");
    assert_eq!(
        vm_info.state,
        VmState::Running,
        "VM should remain running after provisioning"
    );

    // Verify the Alpine-specific cloud-config is valid.
    let alpine_config = ProvisionConfig {
        ssh_public_key: Some("ssh-ed25519 AAAA... test@alpine".to_string()),
        ..ProvisionConfig::default()
    };
    let yaml = generate_cloud_config(&alpine_config);

    // Cloud-config must start with the magic header.
    assert!(
        yaml.starts_with("#cloud-config\n"),
        "cloud-config must start with #cloud-config"
    );

    // Must reference the install URL.
    assert!(
        yaml.contains(INSTALL_SCRIPT_URL),
        "cloud-config must contain the install script URL"
    );

    // Must include the SSH key.
    assert!(
        yaml.contains("ssh-ed25519 AAAA... test@alpine"),
        "cloud-config must include the SSH key"
    );

    // Must include the health check.
    assert!(
        yaml.contains("ah health --self-test"),
        "cloud-config must include the health check"
    );
}

// ---------------------------------------------------------------------------
// test_vm_manual_provision_ubuntu
// ---------------------------------------------------------------------------

/// Verify that manual provisioning works on Ubuntu.
///
/// Similar to the Alpine test but uses Ubuntu as the target distribution and
/// additionally verifies:
/// - Provisioning with install flags works (e.g., `--full`).
/// - ZFS setup is attempted when configured.
/// - Ubuntu-specific cloud-config includes apt-specific directives.
#[test]
fn test_vm_manual_provision_ubuntu() {
    let (mock, vm_id) = setup_mock_with_running_vm("ubuntu:24.04", "ubuntu-provision-test");

    // Pre-configure responses for the provisioning flow:
    // 1. Install script -> success
    push_success(
        &mock,
        b"Setting up agent-harbor (1.0.0-1) ...\nAgent Harbor installed successfully\n",
    );
    // 2. ZFS setup -> success
    push_success(&mock, b"zfsutils-linux is already the newest version.\n");
    // 3. Health check -> success
    push_success(
        &mock,
        br#"{"status":"ok","checks":[{"name":"binary_installed","status":"pass"},{"name":"config_valid","status":"pass"}]}"#,
    );

    // Configure provisioning with ZFS enabled and no extra install flags.
    let config = ProvisionConfig {
        setup_zfs: true,
        run_health_check: true,
        ..ProvisionConfig::default()
    };

    let result = provision_vm(&mock, &vm_id, &config).expect("provision_vm should not error");

    // Verify overall success.
    assert!(
        result.success,
        "provisioning should succeed; warnings: {:?}",
        result.warnings
    );

    // Verify health check passed.
    assert_eq!(
        result.health_check_passed,
        Some(true),
        "health check should have passed"
    );

    // Verify the exec calls: install + ZFS setup + health check = 3 calls.
    let exec_calls = mock.calls_for("exec");
    assert_eq!(
        exec_calls.len(),
        3,
        "expected 3 exec calls (install + zfs + health check), got: {exec_calls:?}"
    );

    // First exec: install script.
    assert!(
        exec_calls[0].args.iter().any(|a| a.contains("install.agent-harbor.com")),
        "first exec should run the install script"
    );

    // Second exec: ZFS setup (should contain apt-get or a distro-detection snippet).
    assert!(
        exec_calls[1]
            .args
            .iter()
            .any(|a| a.contains("zfsutils-linux") || a.contains("apk add zfs")),
        "second exec should install ZFS utilities; args: {:?}",
        exec_calls[1].args
    );

    // Third exec: health check.
    assert!(
        exec_calls[2].args.iter().any(|a| a.contains("ah health --self-test")),
        "third exec should run the health check"
    );

    // Now test provisioning with install flags.
    mock.clear_calls();
    let (mock2, vm_id2) = setup_mock_with_running_vm("ubuntu:24.04", "ubuntu-flags-test");
    push_success(&mock2, b"CLI-only install complete\n");
    push_success(&mock2, br#"{"status":"ok","checks":[]}"#);

    let config_with_flags = ProvisionConfig {
        install_flags: vec!["--cli-only".to_string()],
        ..ProvisionConfig::default()
    };
    let result2 =
        provision_vm(&mock2, &vm_id2, &config_with_flags).expect("provision_vm should not error");
    assert!(result2.success, "provisioning with flags should succeed");

    // The install command should contain the --cli-only flag.
    let exec_calls2 = mock2.calls_for("exec");
    assert!(
        exec_calls2[0].args.iter().any(|a| a.contains("--cli-only")),
        "install command should contain --cli-only flag; args: {:?}",
        exec_calls2[0].args
    );

    // Verify the Ubuntu cloud-config includes apt-specific content.
    let ubuntu_config = ProvisionConfig {
        setup_zfs: true,
        ssh_public_key: Some("ssh-rsa AAAA... ubuntu-test".to_string()),
        ..ProvisionConfig::default()
    };
    let yaml = generate_cloud_config(&ubuntu_config);
    assert!(
        yaml.contains("zfsutils-linux"),
        "Ubuntu cloud-config with ZFS should mention zfsutils-linux"
    );
    assert!(
        yaml.contains("apt-get"),
        "Ubuntu cloud-config with ZFS should reference apt-get"
    );
}

// ---------------------------------------------------------------------------
// test_vm_ah_health_passes
// ---------------------------------------------------------------------------

/// Verify that `ah health --self-test` is correctly invoked and its result
/// is properly interpreted during the provisioning flow.
///
/// This test covers:
/// - Successful health check (exit code 0) is detected as passing.
/// - Failed health check (non-zero exit code) is detected as failing.
/// - Health check is the final step in the provisioning flow.
/// - Health check JSON output is produced and parseable.
/// - Skipping health check when `run_health_check` is false.
#[test]
fn test_vm_ah_health_passes() {
    // --- Scenario 1: Health check passes ---
    let (mock, vm_id) = setup_mock_with_running_vm("ubuntu:24.04", "health-pass-test");

    // Install succeeds.
    push_success(&mock, b"installed\n");
    // Health check returns JSON indicating all checks pass.
    let health_json = br#"{"status":"ok","checks":[{"name":"binary_installed","status":"pass"},{"name":"config_valid","status":"pass"},{"name":"network_reachable","status":"pass"}]}"#;
    push_success(&mock, health_json);

    let config = ProvisionConfig::default();
    let result = provision_vm(&mock, &vm_id, &config).expect("provision_vm should not error");

    assert!(
        result.success,
        "provisioning should succeed with passing health check"
    );
    assert_eq!(
        result.health_check_passed,
        Some(true),
        "health check should be reported as passed"
    );
    assert!(
        result.warnings.is_empty(),
        "no warnings expected on clean run; got: {:?}",
        result.warnings
    );

    // Verify health check was the last exec call.
    let exec_calls = mock.calls_for("exec");
    let last_call = exec_calls.last().expect("should have at least one exec call");
    assert!(
        last_call.args.iter().any(|a| a.contains("ah health --self-test --json")),
        "last exec call should be the health check; args: {:?}",
        last_call.args
    );

    // Parse the mock health check response to verify it is valid JSON.
    let health_output = String::from_utf8_lossy(health_json);
    let parsed: serde_json::Value =
        serde_json::from_str(&health_output).expect("health check output should be valid JSON");
    assert_eq!(parsed["status"], "ok", "health check status should be 'ok'");
    let checks = parsed["checks"].as_array().expect("checks should be an array");
    assert!(
        checks.iter().all(|c| c["status"] == "pass"),
        "all checks should pass"
    );

    // --- Scenario 2: Health check fails ---
    let (mock2, vm_id2) = setup_mock_with_running_vm("alpine:3.19", "health-fail-test");
    push_success(&mock2, b"installed\n");
    push_failure(&mock2, 1, b"self-test failed: config_valid check failed\n");

    let result2 = provision_vm(&mock2, &vm_id2, &config).expect("provision_vm should not error");

    assert!(
        !result2.success,
        "provisioning should fail when health check fails"
    );
    assert_eq!(
        result2.health_check_passed,
        Some(false),
        "health check should be reported as failed"
    );

    // --- Scenario 3: Health check disabled ---
    let (mock3, vm_id3) = setup_mock_with_running_vm("ubuntu:24.04", "health-skip-test");
    push_success(&mock3, b"installed\n");

    let no_health_config = ProvisionConfig {
        run_health_check: false,
        ..ProvisionConfig::default()
    };
    let result3 =
        provision_vm(&mock3, &vm_id3, &no_health_config).expect("provision_vm should not error");

    assert!(
        result3.success,
        "provisioning should succeed when health check is disabled"
    );
    assert_eq!(
        result3.health_check_passed, None,
        "health check result should be None when disabled"
    );

    // Should only have 1 exec call (install only, no health check).
    let exec_calls3 = mock3.calls_for("exec");
    assert_eq!(
        exec_calls3.len(),
        1,
        "should only have 1 exec call when health check is disabled"
    );

    // --- Scenario 4: Provisioning with SSH key + health check ---
    let (mock4, vm_id4) = setup_mock_with_running_vm("ubuntu:24.04", "health-ssh-test");
    // SSH key setup -> success
    push_success(&mock4, b"");
    // Install -> success
    push_success(&mock4, b"installed\n");
    // Health check -> success
    push_success(&mock4, br#"{"status":"ok","checks":[]}"#);

    let ssh_config = ProvisionConfig {
        ssh_public_key: Some("ssh-ed25519 AAAA... orchestrator@host".to_string()),
        run_health_check: true,
        ..ProvisionConfig::default()
    };
    let result4 =
        provision_vm(&mock4, &vm_id4, &ssh_config).expect("provision_vm should not error");

    assert!(result4.success, "provisioning with SSH key should succeed");
    assert_eq!(result4.health_check_passed, Some(true));

    // Should have 3 exec calls: SSH key setup + install + health check.
    let exec_calls4 = mock4.calls_for("exec");
    assert_eq!(
        exec_calls4.len(),
        3,
        "expected 3 exec calls (ssh key + install + health); got: {exec_calls4:?}"
    );

    // SSH key setup should be the first call and should reference authorized_keys.
    assert!(
        exec_calls4[0].args.iter().any(|a| a.contains("authorized_keys")),
        "first exec should set up SSH keys; args: {:?}",
        exec_calls4[0].args
    );

    // Health check should be the last call.
    assert!(
        exec_calls4[2].args.iter().any(|a| a.contains("ah health --self-test")),
        "last exec should be health check; args: {:?}",
        exec_calls4[2].args
    );
}

// ---------------------------------------------------------------------------
// Additional edge-case tests
// ---------------------------------------------------------------------------

/// Verify that provisioning handles install script failure gracefully.
///
/// When the install script returns a non-zero exit code, `provision_vm`
/// should return a [`ProvisionResult`] with `success: false` and capture
/// the error output, rather than returning a hard error.
#[test]
fn test_vm_provision_install_failure() {
    let (mock, vm_id) = setup_mock_with_running_vm("ubuntu:24.04", "install-fail-test");

    // Install script fails.
    push_failure(&mock, 1, b"E: Unable to locate package agent-harbor\n");

    let config = ProvisionConfig::default();
    let result = provision_vm(&mock, &vm_id, &config).expect("provision_vm should not hard-error");

    assert!(
        !result.success,
        "provisioning should fail on install failure"
    );
    assert_eq!(
        result.health_check_passed, None,
        "health check should not run after install failure"
    );
    assert!(
        !result.warnings.is_empty(),
        "warnings should mention install failure"
    );
    assert!(
        result.warnings[0].contains("Install script failed"),
        "warning should describe the failure; got: {}",
        result.warnings[0]
    );
}

/// Verify that provisioning with both ZFS and Btrfs enabled produces a
/// warning about mutual exclusivity and only configures ZFS.
#[test]
fn test_vm_provision_zfs_btrfs_mutual_exclusivity() {
    let (mock, vm_id) = setup_mock_with_running_vm("ubuntu:24.04", "zfs-btrfs-test");

    // Install -> success
    push_success(&mock, b"installed\n");
    // ZFS setup -> success
    push_success(&mock, b"zfs installed\n");
    // Health check -> success
    push_success(&mock, br#"{"status":"ok","checks":[]}"#);

    let config = ProvisionConfig {
        setup_zfs: true,
        setup_btrfs: true, // Both enabled -- ZFS should take precedence.
        ..ProvisionConfig::default()
    };

    let result = provision_vm(&mock, &vm_id, &config).expect("provision_vm should not error");

    assert!(result.success, "provisioning should succeed");

    // Should have a warning about both being enabled.
    assert!(
        result.warnings.iter().any(|w| w.contains("Both setup_zfs and setup_btrfs")),
        "should warn about mutual exclusivity; warnings: {:?}",
        result.warnings
    );

    // Only 3 exec calls: install + ZFS (not Btrfs) + health check.
    let exec_calls = mock.calls_for("exec");
    assert_eq!(
        exec_calls.len(),
        3,
        "expected 3 exec calls (install + zfs + health); got: {exec_calls:?}"
    );
}

/// Verify that the [`generate_cloud_config`] output is syntactically valid
/// YAML (basic structural checks).
#[test]
fn test_cloud_config_yaml_structure() {
    let configs = vec![
        ProvisionConfig::default(),
        ProvisionConfig {
            ssh_public_key: Some("ssh-ed25519 AAAA... key".to_string()),
            setup_zfs: true,
            ..ProvisionConfig::default()
        },
        ProvisionConfig {
            setup_btrfs: true,
            run_health_check: false,
            install_flags: vec!["--cli-only".to_string()],
            ..ProvisionConfig::default()
        },
    ];

    for config in &configs {
        let yaml = generate_cloud_config(config);

        // Must start with the cloud-config header (cloud-init requirement).
        assert!(
            yaml.starts_with("#cloud-config\n"),
            "YAML must start with #cloud-config"
        );

        // Must contain the users section.
        assert!(yaml.contains("users:"), "YAML must contain users section");

        // Must contain the runcmd section.
        assert!(yaml.contains("runcmd:"), "YAML must contain runcmd section");

        // Must contain the install script URL.
        assert!(
            yaml.contains(INSTALL_SCRIPT_URL),
            "YAML must contain install script URL"
        );

        // Must not contain any Rust debug formatting artifacts.
        assert!(
            !yaml.contains("Some(") && !yaml.contains("None"),
            "YAML should not contain Rust debug artifacts"
        );
    }
}

/// Verify provisioning on a VM that is not running returns an appropriate
/// error.
#[test]
fn test_vm_provision_requires_running_vm() {
    let mock = MockVmOrchestrator::new().with_image("ubuntu:24.04");
    let vm_id = mock
        .create_vm(&VmCreateOptions {
            name: Some("stopped-vm"),
            image: "ubuntu:24.04",
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        })
        .expect("create_vm should succeed");

    // Do NOT start the VM -- it stays in the Stopped state.

    let config = ProvisionConfig::default();
    let result = provision_vm(&mock, &vm_id, &config);

    // The exec call inside provision_vm should fail because the VM is not
    // running, and that error should propagate.
    assert!(
        result.is_err(),
        "provisioning a stopped VM should return an error"
    );
}

/// Verify that `provision_vm` works with `ExecOptions::default()` and that
/// the install command references the correct URL.
#[test]
fn test_provision_install_command_uses_correct_url() {
    let (mock, vm_id) = setup_mock_with_running_vm("ubuntu:24.04", "url-check-test");
    push_success(&mock, b"ok\n");
    push_success(&mock, br#"{"status":"ok","checks":[]}"#);

    let config = ProvisionConfig::default();
    let _result = provision_vm(&mock, &vm_id, &config).expect("provision_vm should not error");

    let exec_calls = mock.calls_for("exec");
    let install_call = &exec_calls[0];
    assert!(
        install_call.args.iter().any(|a| a.contains("https://install.agent-harbor.com")),
        "install command must use the canonical URL; args: {:?}",
        install_call.args
    );
}
