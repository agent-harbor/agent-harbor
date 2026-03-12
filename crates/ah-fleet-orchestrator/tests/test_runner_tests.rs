// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit and mock tests for test runner functionality.
//!
//! These tests verify:
//! - Selector filtering (host, tag, all)
//! - Result aggregation logic
//! - Exit code computation (non-zero if any host fails)
//! - Summary table formatting

use std::time::Duration;

use ah_domain_types::OperatingSystem;
use ah_fleet_orchestrator::{
    FleetTestResult, HostTestResult, TableStyle, TestSelector, VmConfig, format_summary,
    format_table,
};
use chrono::Utc;

// =============================================================================
// Selector Filtering Tests
// =============================================================================

/// Create test VMs for selector tests.
fn create_test_vms() -> Vec<VmConfig> {
    vec![
        VmConfig::new(
            "linux-vm",
            "192.168.1.100",
            "user",
            OperatingSystem::Linux,
            "/ws",
        )
        .with_tag("os=linux")
        .with_tag("primary")
        .with_tag("tier=1"),
        VmConfig::new(
            "macos-vm",
            "192.168.1.101",
            "user",
            OperatingSystem::Macos,
            "/ws",
        )
        .with_tag("os=macos")
        .with_tag("secondary")
        .with_tag("tier=2"),
        VmConfig::new(
            "windows-vm",
            "192.168.1.102",
            "admin",
            OperatingSystem::Windows,
            "C:\\ws",
        )
        .with_tag("os=windows")
        .with_tag("secondary")
        .with_tag("tier=2"),
    ]
}

#[test]
fn test_selector_all_selects_all_vms() {
    let vms = create_test_vms();
    let selector = TestSelector::all();

    let selected = selector.select(&vms);
    assert_eq!(selected.len(), 3, "All VMs should be selected");

    let names: Vec<&str> = selected.iter().map(|v| v.name.as_str()).collect();
    assert!(names.contains(&"linux-vm"));
    assert!(names.contains(&"macos-vm"));
    assert!(names.contains(&"windows-vm"));
}

#[test]
fn test_selector_single_host() {
    let vms = create_test_vms();
    let selector = TestSelector::host("linux-vm");

    let selected = selector.select(&vms);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].name, "linux-vm");
}

#[test]
fn test_selector_multiple_hosts() {
    let vms = create_test_vms();
    let selector = TestSelector::hosts(vec!["linux-vm".to_string(), "macos-vm".to_string()]);

    let selected = selector.select(&vms);
    assert_eq!(selected.len(), 2);

    let names: Vec<&str> = selected.iter().map(|v| v.name.as_str()).collect();
    assert!(names.contains(&"linux-vm"));
    assert!(names.contains(&"macos-vm"));
    assert!(!names.contains(&"windows-vm"));
}

#[test]
fn test_selector_tag_os_linux() {
    let vms = create_test_vms();
    let selector = TestSelector::tag("os", "linux");

    let selected = selector.select(&vms);
    assert_eq!(selected.len(), 1, "Only linux-vm should match os=linux tag");
    assert_eq!(selected[0].name, "linux-vm");
}

#[test]
fn test_selector_tag_tier() {
    let vms = create_test_vms();
    let selector = TestSelector::tag("tier", "2");

    let selected = selector.select(&vms);
    assert_eq!(
        selected.len(),
        2,
        "macos-vm and windows-vm should match tier=2"
    );

    let names: Vec<&str> = selected.iter().map(|v| v.name.as_str()).collect();
    assert!(names.contains(&"macos-vm"));
    assert!(names.contains(&"windows-vm"));
}

#[test]
fn test_selector_simple_tag_without_key() {
    let vms = create_test_vms();
    // Test matching tags without "key=" prefix
    let selector = TestSelector {
        hosts: Vec::new(),
        tags: vec!["secondary".to_string()],
        all: false,
    };

    let selected = selector.select(&vms);
    assert_eq!(
        selected.len(),
        2,
        "macos-vm and windows-vm have 'secondary' tag"
    );

    let names: Vec<&str> = selected.iter().map(|v| v.name.as_str()).collect();
    assert!(names.contains(&"macos-vm"));
    assert!(names.contains(&"windows-vm"));
}

#[test]
fn test_selector_host_priority_over_tags() {
    let vms = create_test_vms();
    // When hosts are specified, tags should be ignored
    let selector = TestSelector {
        hosts: vec!["linux-vm".to_string()],
        tags: vec!["os=macos".to_string()], // This should be ignored
        all: false,
    };

    let selected = selector.select(&vms);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].name, "linux-vm");
}

#[test]
fn test_selector_tags_priority_over_all() {
    let vms = create_test_vms();
    // When tags are specified, all flag should be ignored
    let selector = TestSelector {
        hosts: Vec::new(),
        tags: vec!["primary".to_string()],
        all: true, // This should be ignored
    };

    let selected = selector.select(&vms);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].name, "linux-vm");
}

#[test]
fn test_selector_nonexistent_host_returns_empty() {
    let vms = create_test_vms();
    let selector = TestSelector::host("nonexistent-vm");

    let selected = selector.select(&vms);
    assert!(selected.is_empty());
}

#[test]
fn test_selector_nonexistent_tag_returns_empty() {
    let vms = create_test_vms();
    let selector = TestSelector::tag("os", "freebsd");

    let selected = selector.select(&vms);
    assert!(selected.is_empty());
}

#[test]
fn test_selector_empty_returns_nothing() {
    let vms = create_test_vms();
    let selector = TestSelector::default();

    let selected = selector.select(&vms);
    assert!(selected.is_empty());
}

// =============================================================================
// Result Aggregation Tests
// =============================================================================

#[test]
fn test_aggregate_all_pass() {
    let started = Utc::now();
    let mut result = FleetTestResult::new("cargo test", started);

    result.add_result(HostTestResult::new(
        "linux-vm",
        OperatingSystem::Linux,
        0,
        Duration::from_secs(45),
        started,
    ));

    result.add_result(HostTestResult::new(
        "macos-vm",
        OperatingSystem::Macos,
        0,
        Duration::from_secs(52),
        started,
    ));

    result.add_result(HostTestResult::new(
        "windows-vm",
        OperatingSystem::Windows,
        0,
        Duration::from_secs(38),
        started,
    ));

    result.finalize();

    assert!(result.is_success());
    assert_eq!(result.aggregate_exit_code, 0);
    assert_eq!(result.host_count, 3);
    assert_eq!(result.success_count, 3);
    assert_eq!(result.failure_count, 0);
    assert!(result.failed_hosts().is_empty());
}

#[test]
fn test_aggregate_one_fail() {
    let started = Utc::now();
    let mut result = FleetTestResult::new("cargo test", started);

    result.add_result(HostTestResult::new(
        "linux-vm",
        OperatingSystem::Linux,
        0,
        Duration::from_secs(45),
        started,
    ));

    result.add_result(HostTestResult::new(
        "macos-vm",
        OperatingSystem::Macos,
        1, // Failed
        Duration::from_secs(52),
        started,
    ));

    result.add_result(HostTestResult::new(
        "windows-vm",
        OperatingSystem::Windows,
        0,
        Duration::from_secs(38),
        started,
    ));

    result.finalize();

    assert!(!result.is_success());
    assert!(result.is_failure());
    assert_eq!(
        result.aggregate_exit_code, 1,
        "Aggregate should be non-zero when any host fails"
    );
    assert_eq!(result.host_count, 3);
    assert_eq!(result.success_count, 2);
    assert_eq!(result.failure_count, 1);
    assert_eq!(result.failed_hosts(), vec!["macos-vm"]);
}

#[test]
fn test_aggregate_all_fail() {
    let started = Utc::now();
    let mut result = FleetTestResult::new("cargo test", started);

    result.add_result(HostTestResult::new(
        "linux-vm",
        OperatingSystem::Linux,
        1,
        Duration::from_secs(45),
        started,
    ));

    result.add_result(HostTestResult::new(
        "macos-vm",
        OperatingSystem::Macos,
        2,
        Duration::from_secs(52),
        started,
    ));

    result.add_result(HostTestResult::new(
        "windows-vm",
        OperatingSystem::Windows,
        127,
        Duration::from_secs(38),
        started,
    ));

    result.finalize();

    assert!(!result.is_success());
    assert_eq!(result.aggregate_exit_code, 1);
    assert_eq!(result.host_count, 3);
    assert_eq!(result.success_count, 0);
    assert_eq!(result.failure_count, 3);
    assert_eq!(result.failed_hosts().len(), 3);
}

// =============================================================================
// Exit Code Computation Tests
// =============================================================================

#[test]
fn test_exit_code_zero_when_all_pass() {
    let started = Utc::now();
    let mut result = FleetTestResult::new("cargo test", started);

    result.add_result(HostTestResult::new(
        "vm1",
        OperatingSystem::Linux,
        0,
        Duration::from_secs(10),
        started,
    ));

    assert_eq!(result.aggregate_exit_code, 0);
}

#[test]
fn test_exit_code_one_when_any_fails() {
    let started = Utc::now();
    let mut result = FleetTestResult::new("cargo test", started);

    // Add passing result first
    result.add_result(HostTestResult::new(
        "vm1",
        OperatingSystem::Linux,
        0,
        Duration::from_secs(10),
        started,
    ));
    assert_eq!(result.aggregate_exit_code, 0);

    // Add failing result - exit code becomes 1
    result.add_result(HostTestResult::new(
        "vm2",
        OperatingSystem::Macos,
        42, // Any non-zero value
        Duration::from_secs(10),
        started,
    ));
    assert_eq!(result.aggregate_exit_code, 1);

    // Add another passing result - exit code stays 1
    result.add_result(HostTestResult::new(
        "vm3",
        OperatingSystem::Windows,
        0,
        Duration::from_secs(10),
        started,
    ));
    assert_eq!(
        result.aggregate_exit_code, 1,
        "Aggregate should remain 1 after first failure"
    );
}

#[test]
fn test_exit_code_with_execution_error() {
    let started = Utc::now();
    let mut result = FleetTestResult::new("cargo test", started);

    // Execution error counts as failure
    result.add_result(HostTestResult::execution_error(
        "vm1",
        OperatingSystem::Linux,
        "SSH connection failed",
        Duration::from_secs(30),
        started,
    ));

    assert_eq!(result.aggregate_exit_code, 1);
    assert!(!result.is_success());
    assert_eq!(result.failure_count, 1);
}

#[test]
fn test_host_result_is_success_is_failure() {
    let started = Utc::now();

    // Success case
    let pass_result = HostTestResult::new(
        "vm",
        OperatingSystem::Linux,
        0,
        Duration::from_secs(10),
        started,
    );
    assert!(pass_result.is_success());
    assert!(!pass_result.is_failure());

    // Failure case
    let fail_result = HostTestResult::new(
        "vm",
        OperatingSystem::Linux,
        1,
        Duration::from_secs(10),
        started,
    );
    assert!(!fail_result.is_success());
    assert!(fail_result.is_failure());

    // Execution error case
    let error_result = HostTestResult::execution_error(
        "vm",
        OperatingSystem::Linux,
        "error",
        Duration::from_secs(10),
        started,
    );
    assert!(!error_result.is_success());
    assert!(error_result.is_failure());
}

// =============================================================================
// Table Formatting Tests
// =============================================================================

#[test]
fn test_table_format_ascii() {
    let started = Utc::now();
    let mut result = FleetTestResult::new("cargo test", started);

    result.add_result(HostTestResult::new(
        "linux-vm",
        OperatingSystem::Linux,
        0,
        Duration::from_secs(45),
        started,
    ));

    result.add_result(HostTestResult::new(
        "windows-vm",
        OperatingSystem::Windows,
        1,
        Duration::from_secs(38),
        started,
    ));

    result.finalize();

    let table = format_table(&result, TableStyle::Ascii);

    // Verify table structure
    assert!(table.contains("Host"));
    assert!(table.contains("OS"));
    assert!(table.contains("Status"));
    assert!(table.contains("Duration"));

    // Verify host data
    assert!(table.contains("linux-vm"));
    assert!(table.contains("windows-vm"));
    assert!(table.contains("Linux"));
    assert!(table.contains("Windows"));
    assert!(table.contains("PASS"));
    assert!(table.contains("FAIL"));

    // Verify ASCII characters
    assert!(table.contains("+"));
    assert!(table.contains("-"));
    assert!(table.contains("|"));
}

#[test]
fn test_table_format_unicode() {
    let started = Utc::now();
    let mut result = FleetTestResult::new("cargo test", started);

    result.add_result(HostTestResult::new(
        "linux-vm",
        OperatingSystem::Linux,
        0,
        Duration::from_secs(45),
        started,
    ));

    result.finalize();

    let table = format_table(&result, TableStyle::Unicode);

    // Verify Unicode box-drawing characters
    assert!(table.contains("\u{256d}")); // rounded top-left
    assert!(table.contains("\u{2502}")); // vertical line
    assert!(table.contains("\u{2500}")); // horizontal line
}

#[test]
fn test_summary_format_all_pass() {
    let started = Utc::now();
    let mut result = FleetTestResult::new("cargo test", started);

    result.add_result(HostTestResult::new(
        "vm1",
        OperatingSystem::Linux,
        0,
        Duration::from_secs(10),
        started,
    ));

    result.add_result(HostTestResult::new(
        "vm2",
        OperatingSystem::Macos,
        0,
        Duration::from_secs(10),
        started,
    ));

    result.finalize();

    let summary = format_summary(&result);
    assert!(summary.contains("2 hosts passed"));
}

#[test]
fn test_summary_format_some_fail() {
    let started = Utc::now();
    let mut result = FleetTestResult::new("cargo test", started);

    result.add_result(HostTestResult::new(
        "vm1",
        OperatingSystem::Linux,
        0,
        Duration::from_secs(10),
        started,
    ));

    result.add_result(HostTestResult::new(
        "vm2",
        OperatingSystem::Macos,
        1,
        Duration::from_secs(10),
        started,
    ));

    result.finalize();

    let summary = format_summary(&result);
    assert!(summary.contains("2 hosts"));
    assert!(summary.contains("1 passed"));
    assert!(summary.contains("1 failed"));
}

// =============================================================================
// JSON Serialization Tests
// =============================================================================

#[test]
fn test_fleet_result_json_roundtrip() {
    let started = Utc::now();
    let mut result = FleetTestResult::new("cargo test", started);

    result.add_result(HostTestResult::new(
        "linux-vm",
        OperatingSystem::Linux,
        0,
        Duration::from_secs(45),
        started,
    ));

    result.add_result(HostTestResult::new(
        "macos-vm",
        OperatingSystem::Macos,
        1,
        Duration::from_secs(52),
        started,
    ));

    result.finalize();

    let json = result.to_json().expect("serialization should succeed");
    let parsed = FleetTestResult::from_json(&json).expect("deserialization should succeed");

    assert_eq!(parsed.command, result.command);
    assert_eq!(parsed.host_count, result.host_count);
    assert_eq!(parsed.success_count, result.success_count);
    assert_eq!(parsed.failure_count, result.failure_count);
    assert_eq!(parsed.aggregate_exit_code, result.aggregate_exit_code);
}

#[test]
fn test_json_contains_expected_fields() {
    let started = Utc::now();
    let mut result = FleetTestResult::new("cargo test", started);

    result.add_result(HostTestResult::new(
        "linux-vm",
        OperatingSystem::Linux,
        0,
        Duration::from_millis(45200),
        started,
    ));

    result.finalize();

    let json = result.to_json().expect("serialization should succeed");

    // Check required fields are present
    assert!(json.contains("\"aggregate-exit-code\""));
    assert!(json.contains("\"total-duration\""));
    assert!(json.contains("\"host-count\""));
    assert!(json.contains("\"success-count\""));
    assert!(json.contains("\"failure-count\""));
    assert!(json.contains("\"host-results\""));
    assert!(json.contains("\"command\""));
    assert!(json.contains("\"linux-vm\""));
}

// =============================================================================
// Selector Builder Tests
// =============================================================================

#[test]
fn test_selector_builder_with_host() {
    let selector = TestSelector::default().with_host("vm1").with_host("vm2");

    assert_eq!(selector.hosts.len(), 2);
    assert!(selector.hosts.contains(&"vm1".to_string()));
    assert!(selector.hosts.contains(&"vm2".to_string()));
}

#[test]
fn test_selector_builder_with_tag() {
    let selector = TestSelector::default().with_tag("os", "linux").with_tag("env", "test");

    assert_eq!(selector.tags.len(), 2);
    assert!(selector.tags.contains(&"os=linux".to_string()));
    assert!(selector.tags.contains(&"env=test".to_string()));
}

#[test]
fn test_selector_is_valid() {
    assert!(TestSelector::all().is_valid());
    assert!(TestSelector::host("vm").is_valid());
    assert!(TestSelector::tag("os", "linux").is_valid());
    assert!(!TestSelector::default().is_valid());
}

#[test]
fn test_selector_description() {
    assert_eq!(TestSelector::all().description(), "all VMs");
    assert_eq!(TestSelector::host("vm1").description(), "hosts: [vm1]");
    assert!(
        TestSelector::hosts(vec!["vm1".to_string(), "vm2".to_string()])
            .description()
            .contains("vm1, vm2")
    );
    assert_eq!(
        TestSelector::tag("os", "linux").description(),
        "tags: [os=linux]"
    );
    assert_eq!(TestSelector::default().description(), "none");
}

// =============================================================================
// Host Result Status String Tests
// =============================================================================

#[test]
fn test_host_result_status_string() {
    let started = Utc::now();

    let pass = HostTestResult::new("vm", OperatingSystem::Linux, 0, Duration::ZERO, started);
    assert_eq!(pass.status_string(), "PASS");

    let fail = HostTestResult::new("vm", OperatingSystem::Linux, 1, Duration::ZERO, started);
    assert_eq!(fail.status_string(), "FAIL");

    let error = HostTestResult::execution_error(
        "vm",
        OperatingSystem::Linux,
        "err",
        Duration::ZERO,
        started,
    );
    assert_eq!(error.status_string(), "ERROR");
}

#[test]
fn test_host_result_os_display() {
    let started = Utc::now();

    let linux = HostTestResult::new("vm", OperatingSystem::Linux, 0, Duration::ZERO, started);
    assert_eq!(linux.os_display(), "Linux");

    let macos = HostTestResult::new("vm", OperatingSystem::Macos, 0, Duration::ZERO, started);
    assert_eq!(macos.os_display(), "macOS");

    let windows = HostTestResult::new("vm", OperatingSystem::Windows, 0, Duration::ZERO, started);
    assert_eq!(windows.os_display(), "Windows");
}
