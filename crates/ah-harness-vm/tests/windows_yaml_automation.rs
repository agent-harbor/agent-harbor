// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Simplified Windows YAML automation validation tests.
//!
//! These tests verify basic YAML validity and structure after the format
//! conversion to native YAML (commit e506b8ee). The detailed struct-based
//! tests have been replaced with simpler validation.
//!
//! The actual YAML automation is handled by yaml-automation-runner from
//! nixos-modules, which has its own validation.

use std::fs;
use std::path::PathBuf;

/// Get path to Windows YAML config
fn get_windows_yaml_path() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .join("../../nix/vm-recipes/configs/windows/unattended-windows11.yml")
}

#[test]
fn test_windows_yaml_is_valid() {
    let yaml_path = get_windows_yaml_path();
    assert!(
        yaml_path.exists(),
        "Windows YAML config not found at {}",
        yaml_path.display()
    );

    let yaml_content = fs::read_to_string(&yaml_path)
        .expect("Failed to read Windows YAML config");

    // Parse as generic YAML value (not strict struct)
    let yaml_value: serde_yaml::Value = serde_yaml::from_str(&yaml_content)
        .expect("Failed to parse Windows YAML as valid YAML");

    // Basic structure checks
    assert!(yaml_value.get("boot_wait").is_some(), "Missing boot_wait");
    assert!(yaml_value.get("boot_commands").is_some(), "Missing boot_commands");
    assert!(yaml_value.get("health_check").is_some(), "Missing health_check");
    assert!(yaml_value.get("additional_checks").is_some(), "Missing additional_checks");
}

#[test]
fn test_health_check_structure() {
    let yaml_path = get_windows_yaml_path();
    let yaml_content = fs::read_to_string(&yaml_path).unwrap();
    let yaml_value: serde_yaml::Value = serde_yaml::from_str(&yaml_content).unwrap();

    let health_check = yaml_value.get("health_check").expect("Missing health_check");
    
    // Check required fields
    assert!(health_check.get("type").is_some(), "Missing health_check.type");
    assert!(health_check.get("host").is_some(), "Missing health_check.host");
    assert!(health_check.get("port").is_some(), "Missing health_check.port");
    assert!(health_check.get("user").is_some(), "Missing health_check.user");
    assert!(health_check.get("command").is_some(), "Missing health_check.command");
}

#[test]
fn test_additional_checks_exist() {
    let yaml_path = get_windows_yaml_path();
    let yaml_content = fs::read_to_string(&yaml_path).unwrap();
    let yaml_value: serde_yaml::Value = serde_yaml::from_str(&yaml_content).unwrap();

    let additional_checks = yaml_value
        .get("additional_checks")
        .and_then(|v| v.as_sequence())
        .expect("additional_checks should be a sequence");

    assert!(!additional_checks.is_empty(), "additional_checks should not be empty");
    
    // Check that checks have required fields
    for check in additional_checks {
        assert!(check.get("name").is_some(), "Check missing name");
        assert!(check.get("command").is_some(), "Check missing command");
        assert!(check.get("expected_pattern").is_some(), "Check missing expected_pattern");
    }
}
