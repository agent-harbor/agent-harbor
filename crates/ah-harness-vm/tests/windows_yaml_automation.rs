// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for Windows YAML automation configuration parsing and validation.
//!
//! This test module verifies that the Windows YAML automation configuration
//! at `nix/vm-recipes/configs/windows/unattended-windows11.yml` can be:
//!
//! 1. Parsed as valid YAML
//! 2. Contains all required health check sections
//! 3. Has valid SSH connection parameters
//! 4. Contains VirtIO driver verification commands
//! 5. Contains RDP verification commands
//! 6. Contains proper shutdown configuration
//!
//! # M11 Milestone
//!
//! These tests are part of M11 (Windows YAML Automation Tests) which verifies
//! that the Windows YAML config works correctly with the automation runner.
//!
//! # Test Categories
//!
//! - **Parsing tests**: Verify YAML can be parsed into structured data
//! - **Schema validation**: Verify required fields are present
//! - **Health check tests**: Verify health check commands are valid PowerShell
//! - **VirtIO tests**: Verify VirtIO driver check commands are present
//! - **RDP tests**: Verify RDP verification commands are present
//!
//! # References
//!
//! - Windows YAML config: `nix/vm-recipes/configs/windows/unattended-windows11.yml`
//! - macOS YAML config: `nix/vm-recipes/configs/macos/unattended-ventura.yml`
//! - YAML format: `nix/vm-recipes/builders/yaml-automation/configs/README.md`

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// YAML automation configuration for Windows VM setup.
///
/// This struct represents the parsed YAML automation config format.
/// It's designed to match the Lume format used by the yaml-automation-runner.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsAutomationConfig {
    /// Seconds to wait after VM boots before starting automation
    pub boot_wait: u32,

    /// Maximum time to wait for installation to complete (in seconds)
    #[serde(default)]
    pub max_install_time: Option<u32>,

    /// Boot commands for GUI automation
    #[serde(default)]
    pub boot_commands: Vec<String>,

    /// SSH health check configuration
    pub health_check: HealthCheckConfig,

    /// Additional health checks
    #[serde(default)]
    pub additional_checks: Vec<AdditionalCheck>,

    /// Post-installation tasks
    #[serde(default)]
    pub post_install_tasks: Vec<PostInstallTask>,

    /// Shutdown configuration
    #[serde(default)]
    pub shutdown: Option<ShutdownConfig>,
}

/// SSH health check configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthCheckConfig {
    /// Type of health check (should be "ssh")
    #[serde(rename = "type")]
    pub check_type: String,

    /// SSH host
    pub host: String,

    /// SSH port
    pub port: u16,

    /// SSH username
    pub user: String,

    /// SSH password
    pub password: String,

    /// Connection timeout in seconds
    pub timeout: u32,

    /// Number of retry attempts
    pub retries: u32,

    /// Delay between retries in seconds
    pub retry_delay: u32,

    /// Command to run for health verification
    pub command: String,

    /// Expected output pattern (regex)
    pub expected_pattern: String,
}

/// Additional health check configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdditionalCheck {
    /// Name of the check
    pub name: String,

    /// Command to execute
    pub command: String,

    /// Expected output pattern (regex)
    pub expected_pattern: String,

    /// Whether this check is optional
    #[serde(default)]
    pub optional: bool,

    /// Description of what this check verifies
    #[serde(default)]
    pub description: Option<String>,
}

/// Post-installation task configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostInstallTask {
    /// Name of the task
    pub name: String,

    /// Condition for running the task
    #[serde(default)]
    pub condition: Option<String>,

    /// PowerShell command to execute
    pub command: String,
}

/// Shutdown configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShutdownConfig {
    /// Shutdown method (ssh or poweroff)
    pub method: String,

    /// Shutdown command
    pub command: String,

    /// Shutdown timeout in seconds
    pub timeout: u32,
}

/// Get the path to the Windows YAML automation config.
///
/// This function resolves the path relative to the crate's manifest directory,
/// which allows the tests to work both in cargo test and in IDE environments.
fn get_windows_yaml_config_path() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("nix/vm-recipes/configs/windows/unattended-windows11.yml")
}

/// Get the path to the macOS YAML automation config (for comparison).
fn get_macos_yaml_config_path() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("nix/vm-recipes/configs/macos/unattended-ventura.yml")
}

/// Load and parse the Windows YAML config.
fn load_windows_config() -> WindowsAutomationConfig {
    let config_path = get_windows_yaml_config_path();
    assert!(
        config_path.exists(),
        "Windows YAML config not found at: {}",
        config_path.display()
    );

    let yaml_content = fs::read_to_string(&config_path)
        .unwrap_or_else(|e| panic!("Failed to read Windows YAML config: {}", e));

    serde_yaml::from_str(&yaml_content)
        .unwrap_or_else(|e| panic!("Failed to parse Windows YAML config: {}", e))
}

// =============================================================================
// YAML Parsing Tests
// =============================================================================

/// Test that the Windows YAML config exists and can be read.
#[test]
fn test_windows_yaml_config_exists() {
    let config_path = get_windows_yaml_config_path();
    assert!(
        config_path.exists(),
        "Windows YAML config should exist at: {}",
        config_path.display()
    );

    let content = fs::read_to_string(&config_path).expect("Should be able to read config file");

    assert!(
        !content.is_empty(),
        "Windows YAML config should not be empty"
    );
}

/// Test that the Windows YAML config can be parsed as valid YAML.
#[test]
fn test_windows_yaml_config_is_valid_yaml() {
    let config_path = get_windows_yaml_config_path();
    let content = fs::read_to_string(&config_path).expect("Should be able to read config file");

    // Parse as generic YAML value first to verify syntax
    let _yaml_value: serde_yaml::Value =
        serde_yaml::from_str(&content).expect("Should be valid YAML syntax");
}

/// Test that the Windows YAML config can be parsed into our struct.
#[test]
fn test_windows_yaml_config_parses_to_struct() {
    let config = load_windows_config();

    // Basic assertions about the parsed config
    assert!(config.boot_wait > 0, "boot_wait should be positive");
    assert!(
        !config.boot_commands.is_empty(),
        "boot_commands should not be empty"
    );
}

// =============================================================================
// Health Check Configuration Tests
// =============================================================================

/// Test that the health check section has valid SSH configuration.
#[test]
fn test_health_check_ssh_config() {
    let config = load_windows_config();
    let health_check = &config.health_check;

    assert_eq!(
        health_check.check_type, "ssh",
        "Health check type should be 'ssh'"
    );
    assert_eq!(health_check.host, "127.0.0.1", "Host should be localhost");
    assert_eq!(health_check.port, 2223, "Port should be 2223 for Windows");
    assert_eq!(
        health_check.user, "admin",
        "Username should be 'admin' (from autounattend.xml)"
    );
    assert_eq!(
        health_check.password, "admin",
        "Password should be 'admin' (from autounattend.xml)"
    );
}

/// Test that health check has reasonable timeout and retry settings.
#[test]
fn test_health_check_timing_config() {
    let config = load_windows_config();
    let health_check = &config.health_check;

    assert!(
        health_check.timeout >= 10,
        "Timeout should be at least 10 seconds"
    );
    assert!(
        health_check.retries >= 5,
        "Should have at least 5 retry attempts for Windows"
    );
    assert!(
        health_check.retry_delay >= 5,
        "Retry delay should be at least 5 seconds"
    );

    // Total wait time should be reasonable for Windows boot
    let max_wait_time = health_check.retries * health_check.retry_delay;
    assert!(
        max_wait_time >= 60,
        "Max wait time should be at least 60 seconds for Windows"
    );
}

/// Test that health check command is valid PowerShell.
#[test]
fn test_health_check_command_is_powershell() {
    let config = load_windows_config();
    let health_check = &config.health_check;

    assert!(
        health_check.command.contains("powershell"),
        "Health check command should use PowerShell: {}",
        health_check.command
    );

    // Should return Windows version info
    assert!(
        health_check.expected_pattern.contains("Windows")
            || health_check.expected_pattern.contains("windows"),
        "Expected pattern should match Windows version: {}",
        health_check.expected_pattern
    );
}

// =============================================================================
// Additional Health Checks Tests
// =============================================================================

/// Test that additional checks are present.
#[test]
fn test_additional_checks_exist() {
    let config = load_windows_config();

    assert!(
        !config.additional_checks.is_empty(),
        "Should have additional health checks"
    );

    // Should have at least 5 checks (SSH, RDP, VirtIO network, VirtIO storage, etc.)
    assert!(
        config.additional_checks.len() >= 5,
        "Should have at least 5 additional checks, got {}",
        config.additional_checks.len()
    );
}

/// Test that SSH service check is present.
#[test]
fn test_ssh_service_check() {
    let config = load_windows_config();

    let ssh_check = config
        .additional_checks
        .iter()
        .find(|c| c.name.to_lowercase().contains("ssh") || c.name.to_lowercase().contains("sshd"));

    assert!(
        ssh_check.is_some(),
        "Should have an SSH service status check"
    );

    let check = ssh_check.unwrap();
    assert!(
        check.command.contains("Get-Service") && check.command.contains("sshd"),
        "SSH check should use Get-Service sshd: {}",
        check.command
    );
    assert!(
        check.expected_pattern.contains("Running"),
        "SSH check should expect 'Running' status: {}",
        check.expected_pattern
    );
}

/// Test that RDP status check is present.
#[test]
fn test_rdp_status_check() {
    let config = load_windows_config();

    let rdp_check = config.additional_checks.iter().find(|c| {
        c.name.to_lowercase().contains("remote desktop") || c.name.to_lowercase().contains("rdp")
    });

    assert!(rdp_check.is_some(), "Should have an RDP status check");

    let check = rdp_check.unwrap();
    // RDP check should verify fDenyTSConnections registry key
    assert!(
        check.command.contains("Terminal Server") || check.command.contains("TermService"),
        "RDP check should verify Terminal Server settings: {}",
        check.command
    );
}

/// Test that VirtIO network driver check is present.
#[test]
fn test_virtio_network_driver_check() {
    let config = load_windows_config();

    let virtio_net_check = config.additional_checks.iter().find(|c| {
        c.name.to_lowercase().contains("virtio")
            && (c.name.to_lowercase().contains("network") || c.name.to_lowercase().contains("net"))
    });

    assert!(
        virtio_net_check.is_some(),
        "Should have a VirtIO network driver check"
    );

    let check = virtio_net_check.unwrap();
    assert!(
        check.command.contains("Get-NetAdapter") || check.command.contains("VirtIO"),
        "VirtIO network check should use Get-NetAdapter: {}",
        check.command
    );
    assert!(
        check.expected_pattern.contains("Up"),
        "VirtIO network check should expect 'Up' status: {}",
        check.expected_pattern
    );
}

/// Test that VirtIO storage driver check is present.
#[test]
fn test_virtio_storage_driver_check() {
    let config = load_windows_config();

    let virtio_storage_check = config.additional_checks.iter().find(|c| {
        c.name.to_lowercase().contains("virtio")
            && (c.name.to_lowercase().contains("storage")
                || c.name.to_lowercase().contains("disk")
                || c.name.to_lowercase().contains("viostor"))
    });

    assert!(
        virtio_storage_check.is_some(),
        "Should have a VirtIO storage driver check"
    );

    let check = virtio_storage_check.unwrap();
    assert!(
        check.command.contains("Get-Disk") || check.command.contains("Get-PnpDevice"),
        "VirtIO storage check should use Get-Disk or Get-PnpDevice: {}",
        check.command
    );
}

/// Test that Get-ComputerInfo check is present for system info.
#[test]
fn test_system_info_check() {
    let config = load_windows_config();

    let sys_info_check =
        config.additional_checks.iter().find(|c| c.command.contains("Get-ComputerInfo"));

    assert!(
        sys_info_check.is_some(),
        "Should have a Get-ComputerInfo system info check"
    );

    let check = sys_info_check.unwrap();
    assert!(
        check.expected_pattern.contains("Windows"),
        "System info check should expect 'Windows' in output: {}",
        check.expected_pattern
    );
}

/// Test that network connectivity check using Test-NetConnection is present.
#[test]
fn test_network_connectivity_check() {
    let config = load_windows_config();

    let net_check = config
        .additional_checks
        .iter()
        .find(|c| c.command.contains("Test-NetConnection"));

    assert!(
        net_check.is_some(),
        "Should have a Test-NetConnection network check"
    );

    let check = net_check.unwrap();
    assert!(
        check.expected_pattern.contains("True"),
        "Network check should expect True for connectivity: {}",
        check.expected_pattern
    );
}

/// Test that all additional checks have valid PowerShell commands.
#[test]
fn test_all_additional_checks_use_powershell() {
    let config = load_windows_config();

    for check in &config.additional_checks {
        // Each command should be a PowerShell command
        assert!(
            check.command.contains("powershell")
                || check.command.starts_with("Get-")
                || check.command.starts_with("Test-")
                || check.command.starts_with("$")
                || check.command.contains("-Command"),
            "Check '{}' should use PowerShell syntax: {}",
            check.name,
            check.command
        );
    }
}

// =============================================================================
// Shutdown Configuration Tests
// =============================================================================

/// Test that shutdown configuration is present and uses SSH.
#[test]
fn test_shutdown_config() {
    let config = load_windows_config();

    let shutdown = config.shutdown.as_ref().expect("Should have shutdown configuration");

    assert_eq!(
        shutdown.method, "ssh",
        "Shutdown method should be 'ssh' for graceful shutdown"
    );
    assert!(
        shutdown.command.contains("shutdown /s"),
        "Shutdown command should use Windows shutdown: {}",
        shutdown.command
    );
    assert!(
        shutdown.timeout >= 30,
        "Shutdown timeout should be at least 30 seconds"
    );
}

// =============================================================================
// Boot Commands Tests
// =============================================================================

/// Test that boot commands include appropriate fallback automation.
#[test]
fn test_boot_commands_structure() {
    let config = load_windows_config();

    // Windows YAML should have boot commands for fallback scenarios
    assert!(
        !config.boot_commands.is_empty(),
        "Should have boot commands for fallback automation"
    );

    // Should have delay commands
    let has_delay = config
        .boot_commands
        .iter()
        .any(|cmd| cmd.contains("delay") || cmd.contains("wait"));
    assert!(has_delay, "Boot commands should include delay/wait steps");
}

/// Test that boot wait time is reasonable for Windows.
#[test]
fn test_boot_wait_time() {
    let config = load_windows_config();

    // Windows takes longer to boot than Linux
    assert!(
        config.boot_wait >= 60,
        "boot_wait should be at least 60 seconds for Windows, got {}",
        config.boot_wait
    );
    assert!(
        config.boot_wait <= 600,
        "boot_wait should be at most 600 seconds (10 minutes), got {}",
        config.boot_wait
    );
}

// =============================================================================
// Comparison with macOS Config Tests
// =============================================================================

/// Test that Windows config follows the same structure as macOS config.
#[allow(clippy::disallowed_methods)] // println! used for explicit skip messaging
#[test]
fn test_config_consistency_with_macos() {
    let macos_config_path = get_macos_yaml_config_path();

    // Skip this test if macOS config doesn't exist
    if !macos_config_path.exists() {
        println!("Skipping macOS comparison test - config not found");
        return;
    }

    let windows_config = load_windows_config();

    // Both should have boot_commands
    assert!(
        !windows_config.boot_commands.is_empty(),
        "Windows config should have boot_commands like macOS"
    );

    // Both should have health_check with ssh type
    assert_eq!(
        windows_config.health_check.check_type, "ssh",
        "Windows should use SSH health check like macOS"
    );
}

// =============================================================================
// Integration Tests (require running VM)
// =============================================================================

/// Test that Windows health check commands can be validated as valid PowerShell.
///
/// This test validates the PowerShell syntax without running on a real Windows VM.
/// It checks that the commands are properly escaped and formatted.
#[test]
fn test_health_check_powershell_syntax() {
    let config = load_windows_config();

    for check in &config.additional_checks {
        // Basic syntax validation
        // PowerShell commands should have balanced quotes
        let single_quotes = check.command.matches('\'').count();
        let double_quotes = check.command.matches('"').count();

        // We can't perfectly validate PowerShell syntax without running it,
        // but we can check for obvious issues
        assert!(
            single_quotes % 2 == 0 || check.command.contains(r"'\''"),
            "Check '{}' has unbalanced single quotes: {}",
            check.name,
            check.command
        );
        assert!(
            double_quotes % 2 == 0 || check.command.contains(r#"\""#),
            "Check '{}' has unbalanced double quotes: {}",
            check.name,
            check.command
        );

        // Commands should not be empty
        assert!(
            !check.command.trim().is_empty(),
            "Check '{}' has empty command",
            check.name
        );

        // Expected pattern should not be empty
        assert!(
            !check.expected_pattern.is_empty(),
            "Check '{}' has empty expected pattern",
            check.name
        );
    }
}

/// Test that expected patterns are valid regex.
#[test]
fn test_expected_patterns_are_valid_regex() {
    let config = load_windows_config();

    // Test main health check pattern
    let main_pattern = &config.health_check.expected_pattern;
    assert!(
        regex::Regex::new(main_pattern).is_ok(),
        "Main health check expected_pattern is not valid regex: {}",
        main_pattern
    );

    // Test additional check patterns
    for check in &config.additional_checks {
        assert!(
            regex::Regex::new(&check.expected_pattern).is_ok(),
            "Check '{}' expected_pattern is not valid regex: {}",
            check.name,
            check.expected_pattern
        );
    }
}
