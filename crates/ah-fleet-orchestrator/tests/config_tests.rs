// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration parsing and validation tests.
//!
//! These tests verify that FleetConfig and VmConfig can be correctly parsed
//! from TOML and that validation catches invalid configurations.

use ah_domain_types::OperatingSystem;
use ah_fleet_orchestrator::{
    DEFAULT_BUILD_TIMEOUT_SECS, DEFAULT_CONCURRENCY, DEFAULT_CONNECT_TIMEOUT_SECS, FleetConfig,
    FleetSettings, OrchestrationStage, OrchestratorError, VmConfig,
};
use std::io::Write;
use tempfile::NamedTempFile;

/// Test parsing a complete fleet configuration.
#[test]
fn test_parse_complete_config() {
    let config_str = r#"
[fleet]
name = "complete-fleet"
concurrency = 4
connect-timeout-secs = 60
provision-timeout-secs = 900
sync-timeout-secs = 180
build-timeout-secs = 1200

[[vms]]
name = "linux-primary"
hostname = "192.168.8.75"
username = "zahary"
port = 22
os = "linux"
tags = ["primary", "build-node"]
workspace = "~/workspace/project"

[[vms]]
name = "macos-arm"
hostname = "10.211.55.5"
username = "zahary"
os = "macos"
tags = ["secondary", "arm64"]
workspace = "~/workspace/project"

[[vms]]
name = "windows-x64"
hostname = "10.211.55.4"
username = "admin"
os = "windows"
tags = ["secondary"]
workspace = "C:\\workspace\\project"

[build]
project-name = "my-project"
log-dir = "logs/builds"
skip-flush = false
"#;

    let config: FleetConfig = toml::from_str(config_str).unwrap();
    config.validate().unwrap();

    assert_eq!(config.fleet.name, "complete-fleet");
    assert_eq!(config.fleet.concurrency, 4);
    assert_eq!(config.fleet.connect_timeout_secs, 60);
    assert_eq!(config.fleet.provision_timeout_secs, 900);
    assert_eq!(config.fleet.sync_timeout_secs, 180);
    assert_eq!(config.fleet.build_timeout_secs, 1200);

    assert_eq!(config.vms.len(), 3);

    // Verify Linux VM
    let linux = &config.vms[0];
    assert_eq!(linux.name, "linux-primary");
    assert_eq!(linux.hostname, "192.168.8.75");
    assert_eq!(linux.username, "zahary");
    assert_eq!(linux.port, 22);
    assert_eq!(linux.os, OperatingSystem::Linux);
    assert_eq!(linux.tags, vec!["primary", "build-node"]);
    assert_eq!(linux.workspace, "~/workspace/project");

    // Verify macOS VM
    let macos = &config.vms[1];
    assert_eq!(macos.os, OperatingSystem::Macos);
    assert!(macos.has_tag("arm64"));

    // Verify Windows VM
    let windows = &config.vms[2];
    assert_eq!(windows.os, OperatingSystem::Windows);
    assert_eq!(windows.workspace, "C:\\workspace\\project");

    // Verify build settings
    let build = config.build.as_ref().unwrap();
    assert_eq!(build.project_name, Some("my-project".to_string()));
}

/// Test parsing a minimal valid configuration.
#[test]
fn test_parse_minimal_config() {
    let config_str = r#"
[fleet]
name = "minimal"

[[vms]]
name = "single-vm"
hostname = "localhost"
username = "user"
os = "linux"
workspace = "/workspace"
"#;

    let config: FleetConfig = toml::from_str(config_str).unwrap();
    config.validate().unwrap();

    // Verify defaults are applied
    assert_eq!(config.fleet.concurrency, DEFAULT_CONCURRENCY);
    assert_eq!(
        config.fleet.connect_timeout_secs,
        DEFAULT_CONNECT_TIMEOUT_SECS
    );
    assert_eq!(config.fleet.build_timeout_secs, DEFAULT_BUILD_TIMEOUT_SECS);
}

/// Test that empty fleet validation fails.
#[test]
fn test_validation_empty_fleet() {
    let config_str = r#"
[fleet]
name = "empty"
"#;

    let config: FleetConfig = toml::from_str(config_str).unwrap();
    let result = config.validate();

    assert!(result.is_err());
    assert!(matches!(result.unwrap_err(), OrchestratorError::EmptyFleet));
}

/// Test that duplicate VM names are rejected.
#[test]
fn test_validation_duplicate_vm_names() {
    let config_str = r#"
[fleet]
name = "duplicates"

[[vms]]
name = "duplicate-name"
hostname = "host1"
username = "user"
os = "linux"
workspace = "/ws1"

[[vms]]
name = "duplicate-name"
hostname = "host2"
username = "user"
os = "linux"
workspace = "/ws2"
"#;

    let config: FleetConfig = toml::from_str(config_str).unwrap();
    let result = config.validate();

    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(matches!(
        err,
        OrchestratorError::ConfigValidationFailed { .. }
    ));
    assert!(err.to_string().contains("Duplicate VM name"));
}

/// Test that empty VM name is rejected.
#[test]
fn test_validation_empty_vm_name() {
    let config_str = r#"
[fleet]
name = "test"

[[vms]]
name = ""
hostname = "host"
username = "user"
os = "linux"
workspace = "/ws"
"#;

    let config: FleetConfig = toml::from_str(config_str).unwrap();
    let result = config.validate();

    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("empty"));
}

/// Test that empty hostname is rejected.
#[test]
fn test_validation_empty_hostname() {
    let config_str = r#"
[fleet]
name = "test"

[[vms]]
name = "vm1"
hostname = ""
username = "user"
os = "linux"
workspace = "/ws"
"#;

    let config: FleetConfig = toml::from_str(config_str).unwrap();
    let result = config.validate();

    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("hostname"));
}

/// Test loading configuration from a file.
#[test]
fn test_load_from_file() {
    let config_str = r#"
[fleet]
name = "file-test"

[[vms]]
name = "vm1"
hostname = "192.168.1.1"
username = "user"
os = "linux"
workspace = "/workspace"
"#;

    let mut file = NamedTempFile::new().unwrap();
    file.write_all(config_str.as_bytes()).unwrap();

    let config = FleetConfig::from_file(file.path()).unwrap();
    assert_eq!(config.fleet.name, "file-test");
    assert_eq!(config.vms.len(), 1);
}

/// Test error handling for non-existent file.
#[test]
fn test_load_nonexistent_file() {
    let result = FleetConfig::from_file(std::path::Path::new("/nonexistent/path/fleet.toml"));
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        OrchestratorError::ConfigLoadFailed { .. }
    ));
}

/// Test error handling for invalid TOML.
#[test]
fn test_load_invalid_toml() {
    let invalid_toml = "this is not valid toml [[[";

    let mut file = NamedTempFile::new().unwrap();
    file.write_all(invalid_toml.as_bytes()).unwrap();

    let result = FleetConfig::from_file(file.path());
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        OrchestratorError::ConfigLoadFailed { .. }
    ));
}

/// Test VmConfig builder methods.
#[test]
fn test_vm_config_builder() {
    let vm = VmConfig::new(
        "builder-vm",
        "10.0.0.1",
        "admin",
        OperatingSystem::Macos,
        "/ws",
    )
    .with_port(2222)
    .with_tag("primary")
    .with_tag("fast");

    assert_eq!(vm.name, "builder-vm");
    assert_eq!(vm.hostname, "10.0.0.1");
    assert_eq!(vm.username, "admin");
    assert_eq!(vm.port, 2222);
    assert_eq!(vm.os, OperatingSystem::Macos);
    assert!(vm.has_tag("primary"));
    assert!(vm.has_tag("fast"));
    assert!(!vm.has_tag("secondary"));
}

/// Test connection string generation.
#[test]
fn test_vm_connection_string() {
    let vm = VmConfig::new(
        "test",
        "example.com",
        "testuser",
        OperatingSystem::Linux,
        "/ws",
    );
    assert_eq!(vm.connection_string(), "testuser@example.com");
}

/// Test FleetSettings effective concurrency calculation.
#[test]
fn test_effective_concurrency() {
    // Unlimited (0) should return vm_count
    let settings = FleetSettings {
        concurrency: 0,
        ..Default::default()
    };
    assert_eq!(settings.effective_concurrency(5), 5);
    assert_eq!(settings.effective_concurrency(10), 10);

    // Limited should cap at the limit
    let settings = FleetSettings {
        concurrency: 3,
        ..Default::default()
    };
    assert_eq!(settings.effective_concurrency(5), 3);
    assert_eq!(settings.effective_concurrency(2), 2);
}

/// Test timeout Duration conversions.
#[test]
fn test_timeout_durations() {
    let settings = FleetSettings {
        connect_timeout_secs: 30,
        provision_timeout_secs: 600,
        sync_timeout_secs: 120,
        build_timeout_secs: 900,
        ..Default::default()
    };

    assert_eq!(settings.connect_timeout().as_secs(), 30);
    assert_eq!(settings.provision_timeout().as_secs(), 600);
    assert_eq!(settings.sync_timeout().as_secs(), 120);
    assert_eq!(settings.build_timeout().as_secs(), 900);
}

/// Test VMs filtering by tags.
#[test]
fn test_vms_with_tags() {
    let config_str = r#"
[fleet]
name = "tagged"

[[vms]]
name = "vm1"
hostname = "h1"
username = "u"
os = "linux"
tags = ["primary", "fast"]
workspace = "/ws"

[[vms]]
name = "vm2"
hostname = "h2"
username = "u"
os = "linux"
tags = ["secondary"]
workspace = "/ws"

[[vms]]
name = "vm3"
hostname = "h3"
username = "u"
os = "linux"
tags = ["primary", "slow"]
workspace = "/ws"
"#;

    let config: FleetConfig = toml::from_str(config_str).unwrap();

    let primary_vms = config.vms_with_tags(&["primary".to_string()]);
    assert_eq!(primary_vms.len(), 2);
    assert!(primary_vms.iter().all(|vm| vm.has_tag("primary")));

    let fast_vms = config.vms_with_tags(&["fast".to_string()]);
    assert_eq!(fast_vms.len(), 1);
    assert_eq!(fast_vms[0].name, "vm1");

    // Empty tags returns all VMs
    let all_vms = config.vms_with_tags(&[]);
    assert_eq!(all_vms.len(), 3);
}

/// Test VMs filtering by OS.
#[test]
fn test_vms_with_os() {
    let config_str = r#"
[fleet]
name = "multi-os"

[[vms]]
name = "linux1"
hostname = "h1"
username = "u"
os = "linux"
workspace = "/ws"

[[vms]]
name = "linux2"
hostname = "h2"
username = "u"
os = "linux"
workspace = "/ws"

[[vms]]
name = "macos1"
hostname = "h3"
username = "u"
os = "macos"
workspace = "/ws"

[[vms]]
name = "windows1"
hostname = "h4"
username = "u"
os = "windows"
workspace = "C:\\ws"
"#;

    let config: FleetConfig = toml::from_str(config_str).unwrap();

    let linux_vms = config.vms_with_os(OperatingSystem::Linux);
    assert_eq!(linux_vms.len(), 2);

    let macos_vms = config.vms_with_os(OperatingSystem::Macos);
    assert_eq!(macos_vms.len(), 1);

    let windows_vms = config.vms_with_os(OperatingSystem::Windows);
    assert_eq!(windows_vms.len(), 1);
}

/// Test getting VM by name.
#[test]
fn test_vm_by_name() {
    let config_str = r#"
[fleet]
name = "test"

[[vms]]
name = "alpha"
hostname = "h1"
username = "u"
os = "linux"
workspace = "/ws"

[[vms]]
name = "beta"
hostname = "h2"
username = "u"
os = "macos"
workspace = "/ws"
"#;

    let config: FleetConfig = toml::from_str(config_str).unwrap();

    let alpha = config.vm_by_name("alpha");
    assert!(alpha.is_some());
    assert_eq!(alpha.unwrap().os, OperatingSystem::Linux);

    let beta = config.vm_by_name("beta");
    assert!(beta.is_some());

    let missing = config.vm_by_name("gamma");
    assert!(missing.is_none());
}

/// Test OrchestrationStage serialization.
#[test]
fn test_stage_serialization() {
    let stages = vec![
        OrchestrationStage::Connect,
        OrchestrationStage::Provision,
        OrchestrationStage::Sync,
        OrchestrationStage::Build,
    ];

    for stage in stages {
        let json = serde_json::to_string(&stage).unwrap();
        let parsed: OrchestrationStage = serde_json::from_str(&json).unwrap();
        assert_eq!(stage, parsed);
    }
}

/// Test stage sets for different operations.
#[test]
fn test_stage_sets() {
    // Full stages include all stages (now includes Enroll)
    let full = OrchestrationStage::full_stages();
    assert_eq!(full.len(), 5);
    assert!(full.contains(&OrchestrationStage::Connect));
    assert!(full.contains(&OrchestrationStage::Provision));
    assert!(full.contains(&OrchestrationStage::Enroll));
    assert!(full.contains(&OrchestrationStage::Sync));
    assert!(full.contains(&OrchestrationStage::Build));

    // Setup stages: connect + provision + enroll
    let setup = OrchestrationStage::setup_stages();
    assert_eq!(setup.len(), 3);
    assert!(setup.contains(&OrchestrationStage::Connect));
    assert!(setup.contains(&OrchestrationStage::Provision));
    assert!(setup.contains(&OrchestrationStage::Enroll));

    // Build stages: connect + sync + build
    let build = OrchestrationStage::build_stages();
    assert_eq!(build.len(), 3);
    assert!(build.contains(&OrchestrationStage::Connect));
    assert!(build.contains(&OrchestrationStage::Sync));
    assert!(build.contains(&OrchestrationStage::Build));

    // Verify stages: connect only
    let verify = OrchestrationStage::verify_stages();
    assert_eq!(verify.len(), 1);
    assert!(verify.contains(&OrchestrationStage::Connect));
}

/// Verify that all example TOML configs in `examples/` parse and validate correctly.
#[test]
fn verify_example_configs_valid() {
    // Locate the workspace root (two levels up from the test binary's manifest dir).
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().and_then(|p| p.parent()).expect("workspace root");

    let examples = [
        "examples/fleet-cross-platform.toml",
        "examples/fleet-two-linux-vms.toml",
    ];

    for example in &examples {
        let path = workspace_root.join(example);
        let contents = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {example}: {e}"));

        let config: FleetConfig =
            toml::from_str(&contents).unwrap_or_else(|e| panic!("{example} failed to parse: {e}"));

        config.validate().unwrap_or_else(|e| panic!("{example} failed validation: {e}"));

        // Assert key fields are non-empty.
        assert!(
            !config.fleet.name.is_empty(),
            "{example}: fleet name should not be empty"
        );
        assert!(
            !config.vms.is_empty(),
            "{example}: VM list should not be empty"
        );
        for vm in &config.vms {
            assert!(
                !vm.hostname.is_empty(),
                "{example}: VM '{}' hostname should not be empty",
                vm.name
            );
        }
    }
}

/// Test configuration TOML roundtrip.
#[test]
fn test_config_serde_roundtrip() {
    let config_str = r#"
[fleet]
name = "roundtrip-test"
concurrency = 2
connect-timeout-secs = 45

[[vms]]
name = "vm1"
hostname = "host1.example.com"
username = "admin"
port = 2222
os = "macos"
tags = ["primary", "test"]
workspace = "~/projects/test"
"#;

    let config: FleetConfig = toml::from_str(config_str).unwrap();
    let serialized = toml::to_string_pretty(&config).unwrap();
    let reparsed: FleetConfig = toml::from_str(&serialized).unwrap();

    assert_eq!(config.fleet.name, reparsed.fleet.name);
    assert_eq!(config.fleet.concurrency, reparsed.fleet.concurrency);
    assert_eq!(config.vms.len(), reparsed.vms.len());
    assert_eq!(config.vms[0].name, reparsed.vms[0].name);
    assert_eq!(config.vms[0].port, reparsed.vms[0].port);
    assert_eq!(config.vms[0].tags, reparsed.vms[0].tags);
}
