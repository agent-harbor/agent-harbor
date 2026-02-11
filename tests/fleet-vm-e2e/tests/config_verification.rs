// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration verification tests.
//!
//! These tests verify that all example TOML configuration files parse
//! successfully using the fleet orchestrator library code. This is a
//! verification requirement from the M5H specification.
//!
//! Unlike the full E2E tests, these tests do NOT require the
//! `AH_FLEET_E2E_TESTS` environment variable and run as part of the
//! regular test suite.

// Test code is allowed to use println!/eprintln! per Logging Guidelines
#![allow(clippy::disallowed_methods)]

use std::path::PathBuf;

use ah_domain_types::OperatingSystem;
use ah_fleet_orchestrator::FleetConfig;

/// Get the workspace root directory.
fn workspace_root() -> PathBuf {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));

    // tests/fleet-vm-e2e is 2 levels deep from the workspace root
    manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("../.."))
}

/// Test that the cross-platform example configuration parses successfully.
///
/// This verifies that `examples/fleet-cross-platform.toml` is a valid
/// fleet configuration file that can be loaded by the library.
#[test]
fn test_parse_fleet_cross_platform_config() {
    let config_path = workspace_root().join("examples/fleet-cross-platform.toml");

    // Verify the file exists
    assert!(
        config_path.exists(),
        "Example config file not found at: {}",
        config_path.display()
    );

    // Parse the configuration
    let config = FleetConfig::from_file(&config_path)
        .unwrap_or_else(|e| panic!("Failed to parse {}: {}", config_path.display(), e));

    // Verify expected structure
    // Note: Windows VM is deferred due to Mutagen agent installation issues over
    // Windows OpenSSH. See examples/fleet-cross-platform.toml for details.
    assert_eq!(config.fleet.name, "cross-platform-fleet");
    assert_eq!(
        config.vms.len(),
        2,
        "Expected 2 VMs (Linux, macOS) - Windows is deferred"
    );

    // Verify each VM has the expected OS
    let linux_vms: Vec<_> = config.vms.iter().filter(|v| v.os == OperatingSystem::Linux).collect();
    let macos_vms: Vec<_> = config.vms.iter().filter(|v| v.os == OperatingSystem::Macos).collect();

    assert_eq!(linux_vms.len(), 1, "Expected 1 Linux VM");
    assert_eq!(macos_vms.len(), 1, "Expected 1 macOS VM");

    // Verify all VMs have required fields
    for vm in &config.vms {
        assert!(!vm.name.is_empty(), "VM name should not be empty");
        assert!(!vm.hostname.is_empty(), "VM hostname should not be empty");
        assert!(!vm.username.is_empty(), "VM username should not be empty");
        assert!(!vm.workspace.is_empty(), "VM workspace should not be empty");
    }

    // Verify build settings are present
    assert!(config.build.is_some(), "Build settings should be present");

    // Verify sync settings are present
    assert!(config.sync.is_some(), "Sync settings should be present");

    println!("fleet-cross-platform.toml: PASSED");
}

/// Test that the two Linux VMs example configuration parses successfully.
///
/// This verifies that `examples/fleet-two-linux-vms.toml` is a valid
/// fleet configuration file that can be loaded by the library.
#[test]
fn test_parse_fleet_two_linux_vms_config() {
    let config_path = workspace_root().join("examples/fleet-two-linux-vms.toml");

    // Verify the file exists
    assert!(
        config_path.exists(),
        "Example config file not found at: {}",
        config_path.display()
    );

    // Parse the configuration
    let config = FleetConfig::from_file(&config_path)
        .unwrap_or_else(|e| panic!("Failed to parse {}: {}", config_path.display(), e));

    // Verify expected structure
    assert_eq!(config.fleet.name, "linux-fleet");
    assert_eq!(config.vms.len(), 2, "Expected 2 VMs");

    // Verify all VMs are Linux
    for vm in &config.vms {
        assert_eq!(
            vm.os,
            OperatingSystem::Linux,
            "All VMs in linux-fleet should be Linux"
        );
    }

    // Verify VMs have distinct names
    let names: Vec<_> = config.vms.iter().map(|v| &v.name).collect();
    assert_eq!(names.len(), 2);
    assert_ne!(names[0], names[1], "VMs should have distinct names");

    // Verify tags are present
    let primary_vms = config.vms_with_tags(&["primary".to_string()]);
    let secondary_vms = config.vms_with_tags(&["secondary".to_string()]);

    assert_eq!(primary_vms.len(), 1, "Expected 1 VM with 'primary' tag");
    assert_eq!(secondary_vms.len(), 1, "Expected 1 VM with 'secondary' tag");

    println!("fleet-two-linux-vms.toml: PASSED");
}

/// Test that example configurations can be serialized and reparsed.
///
/// This verifies round-trip serialization works correctly, which is
/// important for programmatic configuration generation.
#[test]
fn test_config_roundtrip() {
    let config_path = workspace_root().join("examples/fleet-cross-platform.toml");
    let original = FleetConfig::from_file(&config_path).expect("Failed to parse original config");

    // Serialize to TOML string
    let serialized = toml::to_string_pretty(&original).expect("Failed to serialize config");

    // Parse the serialized string (using a dummy path for error messages)
    let reparsed = FleetConfig::from_str(&serialized, &config_path)
        .expect("Failed to reparse serialized config");

    // Verify key fields match
    assert_eq!(original.fleet.name, reparsed.fleet.name);
    assert_eq!(original.fleet.concurrency, reparsed.fleet.concurrency);
    assert_eq!(original.vms.len(), reparsed.vms.len());

    for (orig_vm, new_vm) in original.vms.iter().zip(reparsed.vms.iter()) {
        assert_eq!(orig_vm.name, new_vm.name);
        assert_eq!(orig_vm.hostname, new_vm.hostname);
        assert_eq!(orig_vm.os, new_vm.os);
    }

    println!("config_roundtrip: PASSED");
}

/// Test that invalid configurations are rejected.
///
/// This verifies the validation logic catches common configuration errors.
#[test]
fn test_invalid_configs_rejected() {
    // Empty fleet (no VMs)
    let empty_fleet = r#"
[fleet]
name = "empty"
"#;
    let result = FleetConfig::from_str(empty_fleet, std::path::Path::new("test"));
    assert!(result.is_err(), "Empty fleet should be rejected");

    // Duplicate VM names
    let duplicate_names = r#"
[fleet]
name = "test"

[[vms]]
name = "same-name"
hostname = "host1"
username = "user"
os = "linux"
workspace = "/ws"

[[vms]]
name = "same-name"
hostname = "host2"
username = "user"
os = "linux"
workspace = "/ws"
"#;
    let result = FleetConfig::from_str(duplicate_names, std::path::Path::new("test"));
    assert!(result.is_err(), "Duplicate VM names should be rejected");

    // Empty hostname
    let empty_hostname = r#"
[fleet]
name = "test"

[[vms]]
name = "vm1"
hostname = ""
username = "user"
os = "linux"
workspace = "/ws"
"#;
    let result = FleetConfig::from_str(empty_hostname, std::path::Path::new("test"));
    assert!(result.is_err(), "Empty hostname should be rejected");

    println!("invalid_configs_rejected: PASSED");
}

/// Test that all example configs in the examples directory can be parsed.
///
/// This is a catch-all test that verifies any `.toml` file in the examples
/// directory is a valid fleet configuration.
#[test]
fn test_all_example_configs_parse() {
    let examples_dir = workspace_root().join("examples");

    if !examples_dir.exists() {
        panic!(
            "Examples directory not found at: {}",
            examples_dir.display()
        );
    }

    let mut found_configs = 0;

    for entry in std::fs::read_dir(&examples_dir).expect("Failed to read examples directory") {
        let entry = entry.expect("Failed to read directory entry");
        let path = entry.path();

        if path.extension().map(|e| e == "toml").unwrap_or(false) {
            // Only parse fleet-*.toml files (skip other TOML files that might be added)
            let file_name = path.file_name().unwrap().to_string_lossy();
            if file_name.starts_with("fleet-") {
                found_configs += 1;

                let config = FleetConfig::from_file(&path)
                    .unwrap_or_else(|e| panic!("Failed to parse {}: {}", path.display(), e));

                // Basic validation
                assert!(
                    !config.fleet.name.is_empty(),
                    "Fleet name should not be empty"
                );
                assert!(!config.vms.is_empty(), "Fleet should have at least one VM");

                println!("  Parsed: {} ({} VMs)", file_name, config.vms.len());
            }
        }
    }

    assert!(
        found_configs >= 2,
        "Expected at least 2 example configs, found {}",
        found_configs
    );
    println!(
        "all_example_configs_parse: PASSED ({} configs)",
        found_configs
    );
}
