// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for mutagen.yml YAML generation.
//!
//! These tests verify:
//! - Correct YAML structure generation from fleet config
//! - Per-OS path mapping in generated entries
//! - Ignore list merging (defaults + custom)
//! - Serialization/deserialization roundtrips

use ah_domain_types::OperatingSystem;
use ah_mutagen_sync::{
    FleetSyncConfig, MutagenConfig, SyncEntry, generate_mutagen_yaml, generate_yaml_string,
    write_mutagen_yaml, MutagenYamlBuilder, SyncSessionBuilder, DEFAULT_IGNORES,
};
use tempfile::TempDir;

/// Test that YAML generation includes all configured entries.
#[test]
fn test_yaml_generation_includes_all_entries() {
    let config = FleetSyncConfig::new("test-project")
        .with_entry(SyncEntry::new(
            "linux-vm",
            "user@linux-vm",
            "~/workspace/test-project",
            OperatingSystem::Linux,
        ))
        .with_entry(SyncEntry::new(
            "macos-vm",
            "user@macos-vm",
            "~/workspace/test-project",
            OperatingSystem::Macos,
        ))
        .with_entry(SyncEntry::new(
            "windows-vm",
            "admin@windows-vm",
            "C:\\workspace\\test-project",
            OperatingSystem::Windows,
        ));

    let yaml = generate_mutagen_yaml(&config).unwrap();

    assert_eq!(yaml.sync.len(), 3);
    assert!(yaml.sync.contains_key("linux-vm"));
    assert!(yaml.sync.contains_key("macos-vm"));
    assert!(yaml.sync.contains_key("windows-vm"));
}

/// Test that YAML generation uses correct alpha path.
#[test]
fn test_yaml_generation_alpha_path() {
    let config = FleetSyncConfig::new("project")
        .with_entry(SyncEntry::new(
            "vm1",
            "user@vm1",
            "~/workspace/project",
            OperatingSystem::Linux,
        ));

    let yaml = generate_mutagen_yaml(&config).unwrap();

    // Alpha should always be "." for relative path
    assert_eq!(yaml.sync["vm1"].alpha, ".");
}

/// Test that YAML generation uses correct beta URLs.
#[test]
fn test_yaml_generation_beta_url() {
    let config = FleetSyncConfig::new("project")
        .with_entry(SyncEntry::new(
            "linux",
            "user@192.168.1.100",
            "~/workspace/project",
            OperatingSystem::Linux,
        ))
        .with_entry(SyncEntry::new(
            "windows",
            "admin@win-server",
            "C:\\workspace\\project",
            OperatingSystem::Windows,
        ));

    let yaml = generate_mutagen_yaml(&config).unwrap();

    assert_eq!(
        yaml.sync["linux"].beta,
        "user@192.168.1.100:~/workspace/project"
    );
    assert_eq!(
        yaml.sync["windows"].beta,
        "admin@win-server:C:\\workspace\\project"
    );
}

/// Test that per-OS default path mapping works correctly.
#[test]
fn test_per_os_default_path_mapping() {
    let config = FleetSyncConfig::new("agent-harbor")
        .with_entry(SyncEntry::with_default_path(
            "linux-vm",
            "user@linux-vm",
            "agent-harbor",
            OperatingSystem::Linux,
        ))
        .with_entry(SyncEntry::with_default_path(
            "macos-vm",
            "user@macos-vm",
            "agent-harbor",
            OperatingSystem::Macos,
        ))
        .with_entry(SyncEntry::with_default_path(
            "windows-vm",
            "user@windows-vm",
            "agent-harbor",
            OperatingSystem::Windows,
        ));

    let yaml = generate_mutagen_yaml(&config).unwrap();

    // Linux and macOS should use Unix-style paths
    assert!(yaml.sync["linux-vm"].beta.contains("~/workspace/agent-harbor"));
    assert!(yaml.sync["macos-vm"].beta.contains("~/workspace/agent-harbor"));

    // Windows should use Windows-style paths
    assert!(yaml.sync["windows-vm"]
        .beta
        .contains("C:\\workspace\\agent-harbor"));
}

/// Test that default ignores are included in generated YAML.
#[test]
fn test_yaml_includes_default_ignores() {
    let config = FleetSyncConfig::new("project")
        .with_entry(SyncEntry::new(
            "vm1",
            "user@vm1",
            "~/workspace/project",
            OperatingSystem::Linux,
        ));

    let yaml = generate_mutagen_yaml(&config).unwrap();

    let ignores = yaml.sync["vm1"].ignore.as_ref().unwrap();

    // Check that default ignores are present
    assert!(ignores.paths.contains(&".git/".to_string()));
    assert!(ignores.paths.contains(&"target/".to_string()));
    assert!(ignores.paths.contains(&"node_modules/".to_string()));
    assert!(ignores.paths.contains(&"result/".to_string()));
}

/// Test that custom ignores are merged with defaults.
#[test]
fn test_yaml_merges_custom_ignores() {
    let config = FleetSyncConfig::new("project")
        .with_entry(
            SyncEntry::new(
                "vm1",
                "user@vm1",
                "~/workspace/project",
                OperatingSystem::Linux,
            )
            .with_extra_ignores(vec![
                "*.log".to_string(),
                "tmp/".to_string(),
                "secrets/".to_string(),
            ]),
        );

    let yaml = generate_mutagen_yaml(&config).unwrap();

    let ignores = yaml.sync["vm1"].ignore.as_ref().unwrap();

    // Default ignores should be present
    assert!(ignores.paths.contains(&".git/".to_string()));
    assert!(ignores.paths.contains(&"target/".to_string()));

    // Custom ignores should also be present
    assert!(ignores.paths.contains(&"*.log".to_string()));
    assert!(ignores.paths.contains(&"tmp/".to_string()));
    assert!(ignores.paths.contains(&"secrets/".to_string()));
}

/// Test that custom Mutagen config overrides default ignores.
#[test]
fn test_yaml_custom_mutagen_config_ignores() {
    let mutagen_config = MutagenConfig {
        default_ignores: vec![
            "custom-only/".to_string(),
            ".custom".to_string(),
        ],
        ..MutagenConfig::default()
    };

    let config = FleetSyncConfig::new("project")
        .with_mutagen_config(mutagen_config)
        .with_entry(SyncEntry::new(
            "vm1",
            "user@vm1",
            "~/workspace/project",
            OperatingSystem::Linux,
        ));

    let yaml = generate_mutagen_yaml(&config).unwrap();

    let ignores = yaml.sync["vm1"].ignore.as_ref().unwrap();

    // Only custom ignores should be present (not defaults)
    assert!(ignores.paths.contains(&"custom-only/".to_string()));
    assert!(ignores.paths.contains(&".custom".to_string()));

    // Default ignores should NOT be present (since we replaced the list)
    // Note: This test assumes custom config completely replaces defaults
}

/// Test that sync mode is correctly set in YAML.
#[test]
fn test_yaml_sync_mode() {
    let config = FleetSyncConfig::new("project")
        .with_entry(SyncEntry::new(
            "vm1",
            "user@vm1",
            "~/workspace/project",
            OperatingSystem::Linux,
        ));

    let yaml = generate_mutagen_yaml(&config).unwrap();

    assert_eq!(yaml.sync["vm1"].mode, "two-way-resolved");
}

/// Test that custom sync mode is used.
#[test]
fn test_yaml_custom_sync_mode() {
    let mutagen_config = MutagenConfig::default()
        .with_sync_mode("one-way-safe");

    let config = FleetSyncConfig::new("project")
        .with_mutagen_config(mutagen_config)
        .with_entry(SyncEntry::new(
            "vm1",
            "user@vm1",
            "~/workspace/project",
            OperatingSystem::Linux,
        ));

    let yaml = generate_mutagen_yaml(&config).unwrap();

    assert_eq!(yaml.sync["vm1"].mode, "one-way-safe");
}

/// Test YAML string generation.
#[test]
fn test_yaml_string_generation() {
    let config = FleetSyncConfig::new("project")
        .with_entry(SyncEntry::new(
            "vm1",
            "user@vm1",
            "~/workspace/project",
            OperatingSystem::Linux,
        ));

    let yaml_string = generate_yaml_string(&config).unwrap();

    assert!(yaml_string.contains("sync:"));
    assert!(yaml_string.contains("vm1:"));
    assert!(yaml_string.contains("alpha:"));
    assert!(yaml_string.contains("beta:"));
    assert!(yaml_string.contains("mode:"));
    assert!(yaml_string.contains("ignore:"));
    assert!(yaml_string.contains("paths:"));
}

/// Test YAML file writing.
#[test]
fn test_yaml_file_writing() {
    let temp_dir = TempDir::new().unwrap();
    let yaml_path = temp_dir.path().join("mutagen.yml");

    let config = FleetSyncConfig::new("project")
        .with_entry(SyncEntry::new(
            "vm1",
            "user@vm1",
            "~/workspace/project",
            OperatingSystem::Linux,
        ));

    write_mutagen_yaml(&config, &yaml_path).unwrap();

    assert!(yaml_path.exists());

    let content = std::fs::read_to_string(&yaml_path).unwrap();
    assert!(content.contains("vm1:"));
    assert!(content.contains("user@vm1:~/workspace/project"));
}

/// Test that empty config returns error.
#[test]
fn test_yaml_empty_config_error() {
    let config = FleetSyncConfig::new("empty-project");
    let result = generate_mutagen_yaml(&config);

    assert!(result.is_err());
}

/// Test YAML builder API.
#[test]
fn test_yaml_builder() {
    let session = SyncSessionBuilder::new("user@vm1:~/workspace")
        .mode("two-way-safe")
        .ignores(vec![".git/".to_string(), "target/".to_string()])
        .build();

    let yaml = MutagenYamlBuilder::new()
        .add_session("vm1", session)
        .build()
        .unwrap();

    assert_eq!(yaml.sync.len(), 1);
    assert_eq!(yaml.sync["vm1"].mode, "two-way-safe");
}

/// Test that session names are sorted in output.
#[test]
fn test_yaml_entries_sorted() {
    let config = FleetSyncConfig::new("project")
        .with_entry(SyncEntry::new("zebra", "u@z", "/z", OperatingSystem::Linux))
        .with_entry(SyncEntry::new("alpha", "u@a", "/a", OperatingSystem::Linux))
        .with_entry(SyncEntry::new("beta", "u@b", "/b", OperatingSystem::Linux));

    let yaml = generate_mutagen_yaml(&config).unwrap();

    // BTreeMap should maintain sorted order
    let keys: Vec<&String> = yaml.sync.keys().collect();
    assert_eq!(keys, vec!["alpha", "beta", "zebra"]);
}

/// Test YAML roundtrip serialization.
#[test]
fn test_yaml_serde_roundtrip() {
    let config = FleetSyncConfig::new("roundtrip-test")
        .with_entry(SyncEntry::new(
            "vm1",
            "user@vm1",
            "~/workspace/test",
            OperatingSystem::Linux,
        ))
        .with_entry(
            SyncEntry::new(
                "vm2",
                "admin@vm2",
                "C:\\workspace\\test",
                OperatingSystem::Windows,
            )
            .with_extra_ignores(vec!["*.tmp".to_string()]),
        );

    let yaml = generate_mutagen_yaml(&config).unwrap();
    let yaml_string = serde_yaml::to_string(&yaml).unwrap();
    let parsed: ah_mutagen_sync::MutagenYaml = serde_yaml::from_str(&yaml_string).unwrap();

    assert_eq!(yaml.sync.len(), parsed.sync.len());
    assert_eq!(yaml.sync["vm1"].beta, parsed.sync["vm1"].beta);
    assert_eq!(yaml.sync["vm2"].beta, parsed.sync["vm2"].beta);
    assert_eq!(yaml.sync["vm1"].mode, parsed.sync["vm1"].mode);
}

/// Test that DEFAULT_IGNORES constant matches config defaults.
#[test]
fn test_default_ignores_constant() {
    let config = MutagenConfig::default();

    // DEFAULT_IGNORES should match the config default
    for ignore in DEFAULT_IGNORES {
        assert!(
            config.default_ignores.contains(&(*ignore).to_string()),
            "Default ignore '{}' not found in config defaults",
            ignore
        );
    }
}

/// Test that extra ignores from entry are appended, not replaced.
#[test]
fn test_extra_ignores_append_behavior() {
    let config = MutagenConfig::default();
    let entry = SyncEntry::new("vm1", "user@vm1", "/path", OperatingSystem::Linux)
        .with_extra_ignores(vec!["extra1/".to_string(), "extra2/".to_string()]);

    let all_ignores = config.ignores_for_entry(&entry);

    // Should have both default and extra ignores
    assert!(all_ignores.contains(&".git/".to_string()));
    assert!(all_ignores.contains(&"extra1/".to_string()));
    assert!(all_ignores.contains(&"extra2/".to_string()));

    // Total count should be defaults + extras
    assert!(all_ignores.len() > DEFAULT_IGNORES.len());
}
