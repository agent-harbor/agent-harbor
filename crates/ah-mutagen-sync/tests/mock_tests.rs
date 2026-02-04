// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock tests for Mutagen CLI invocations.
//!
//! These tests verify that MutagenProject generates the correct CLI commands
//! for start, flush, status, and terminate operations. They use a mock
//! Mutagen binary to capture and verify command arguments.
//!
//! Since we can't easily mock the subprocess execution, these tests focus on:
//! - Configuration file generation
//! - Project structure validation
//! - Error handling for missing binaries
//! - Integration with FleetSyncConfig

use ah_domain_types::OperatingSystem;
use ah_mutagen_sync::{
    FleetSyncConfig, MutagenConfig, MutagenProject, MutagenProjectBuilder, MutagenSyncError,
    SyncEntry,
};
use std::path::PathBuf;
use tempfile::TempDir;

/// Test that MutagenProject::from_fleet_config generates mutagen.yml.
#[test]
fn test_project_creates_config_file() {
    let temp_dir = TempDir::new().unwrap();

    let config = FleetSyncConfig::new("test-project")
        .with_local_path(temp_dir.path())
        .with_entry(SyncEntry::new(
            "vm1",
            "user@vm1",
            "~/workspace/test-project",
            OperatingSystem::Linux,
        ));

    let project = MutagenProject::from_fleet_config(&config).unwrap();

    // Config file should exist
    assert!(project.config_path().exists());

    // Should be in the alpha directory
    assert_eq!(
        project.config_path(),
        temp_dir.path().join("mutagen.yml")
    );

    // Content should be valid YAML
    let content = std::fs::read_to_string(project.config_path()).unwrap();
    assert!(content.contains("vm1:"));
    assert!(content.contains("sync:"));
}

/// Test that MutagenProject::from_fleet_config fails without entries.
#[test]
fn test_project_fails_without_entries() {
    let config = FleetSyncConfig::new("empty-project");
    let result = MutagenProject::from_fleet_config(&config);

    assert!(matches!(result, Err(MutagenSyncError::NoSyncEntries)));
}

/// Test MutagenProject::from_existing_config with missing file.
#[test]
fn test_project_from_missing_config() {
    let result = MutagenProject::from_existing_config(
        "/nonexistent/path/mutagen.yml",
        "/some/path",
        MutagenConfig::default(),
    );

    assert!(matches!(result, Err(MutagenSyncError::ConfigNotFound { .. })));
}

/// Test MutagenProject::from_existing_config with existing file.
#[test]
fn test_project_from_existing_config() {
    let temp_dir = TempDir::new().unwrap();
    let config_path = temp_dir.path().join("mutagen.yml");

    // Create a dummy config file
    std::fs::write(
        &config_path,
        r#"
sync:
  vm1:
    alpha: "."
    beta: "user@vm1:~/workspace"
    mode: "two-way-resolved"
"#,
    )
    .unwrap();

    let project = MutagenProject::from_existing_config(
        &config_path,
        temp_dir.path(),
        MutagenConfig::default(),
    )
    .unwrap();

    assert_eq!(project.config_path(), config_path);
    assert_eq!(project.alpha_path(), temp_dir.path());
}

/// Test MutagenProjectBuilder creates correct project.
#[test]
fn test_project_builder() {
    let temp_dir = TempDir::new().unwrap();

    let project = MutagenProjectBuilder::new()
        .alpha_path(temp_dir.path())
        .project_name("builder-test")
        .add_entry(SyncEntry::new(
            "linux",
            "user@linux-host",
            "~/workspace/builder-test",
            OperatingSystem::Linux,
        ))
        .add_entry(SyncEntry::new(
            "macos",
            "user@macos-host",
            "~/workspace/builder-test",
            OperatingSystem::Macos,
        ))
        .mutagen_config(MutagenConfig::for_testing())
        .build()
        .unwrap();

    assert_eq!(project.entries().len(), 2);
    assert!(project.config_path().exists());
}

/// Test MutagenProjectBuilder fails without entries.
#[test]
fn test_project_builder_fails_without_entries() {
    let result = MutagenProjectBuilder::new().build();
    assert!(matches!(result, Err(MutagenSyncError::NoSyncEntries)));
}

/// Test MutagenProjectBuilder with custom config path.
#[test]
fn test_project_builder_custom_config_path() {
    let temp_dir = TempDir::new().unwrap();
    let custom_path = temp_dir.path().join("custom-mutagen.yml");

    let project = MutagenProjectBuilder::new()
        .alpha_path(temp_dir.path())
        .config_path(&custom_path)
        .add_entry(SyncEntry::new(
            "vm1",
            "user@vm1",
            "~/workspace",
            OperatingSystem::Linux,
        ))
        .build()
        .unwrap();

    assert_eq!(project.config_path(), custom_path);
    assert!(custom_path.exists());
}

/// Test that config contains all entries.
#[test]
fn test_config_contains_all_entries() {
    let temp_dir = TempDir::new().unwrap();

    let config = FleetSyncConfig::new("multi-entry")
        .with_local_path(temp_dir.path())
        .with_entry(SyncEntry::with_default_path(
            "linux",
            "u@linux",
            "multi-entry",
            OperatingSystem::Linux,
        ))
        .with_entry(SyncEntry::with_default_path(
            "macos",
            "u@macos",
            "multi-entry",
            OperatingSystem::Macos,
        ))
        .with_entry(SyncEntry::with_default_path(
            "windows",
            "u@windows",
            "multi-entry",
            OperatingSystem::Windows,
        ));

    let project = MutagenProject::from_fleet_config(&config).unwrap();
    let content = std::fs::read_to_string(project.config_path()).unwrap();

    assert!(content.contains("linux:"));
    assert!(content.contains("macos:"));
    assert!(content.contains("windows:"));
    assert!(content.contains("~/workspace/multi-entry"));
    assert!(content.contains("C:\\workspace\\multi-entry"));
}

/// Test that ignores are included in config.
#[test]
fn test_config_includes_ignores() {
    let temp_dir = TempDir::new().unwrap();

    let config = FleetSyncConfig::new("ignore-test")
        .with_local_path(temp_dir.path())
        .with_entry(
            SyncEntry::new(
                "vm1",
                "user@vm1",
                "~/workspace",
                OperatingSystem::Linux,
            )
            .with_extra_ignores(vec!["custom-ignore/".to_string()]),
        );

    let project = MutagenProject::from_fleet_config(&config).unwrap();
    let content = std::fs::read_to_string(project.config_path()).unwrap();

    // Default ignores
    assert!(content.contains(".git/"));
    assert!(content.contains("target/"));
    assert!(content.contains("node_modules/"));

    // Custom ignore
    assert!(content.contains("custom-ignore/"));
}

/// Test that sync mode is correctly set.
#[test]
fn test_config_sync_mode() {
    let temp_dir = TempDir::new().unwrap();

    // Default mode
    let config = FleetSyncConfig::new("mode-test")
        .with_local_path(temp_dir.path())
        .with_entry(SyncEntry::new(
            "vm1",
            "u@vm1",
            "~/workspace",
            OperatingSystem::Linux,
        ));

    let project = MutagenProject::from_fleet_config(&config).unwrap();
    let content = std::fs::read_to_string(project.config_path()).unwrap();

    assert!(content.contains("mode: two-way-resolved"));
}

/// Test that custom sync mode is used.
#[test]
fn test_config_custom_sync_mode() {
    let temp_dir = TempDir::new().unwrap();

    let mutagen_config = MutagenConfig::default()
        .with_sync_mode("one-way-safe");

    let config = FleetSyncConfig::new("custom-mode")
        .with_local_path(temp_dir.path())
        .with_mutagen_config(mutagen_config)
        .with_entry(SyncEntry::new(
            "vm1",
            "u@vm1",
            "~/workspace",
            OperatingSystem::Linux,
        ));

    let project = MutagenProject::from_fleet_config(&config).unwrap();
    let content = std::fs::read_to_string(project.config_path()).unwrap();

    assert!(content.contains("mode: one-way-safe"));
}

/// Test project accessors.
#[test]
fn test_project_accessors() {
    let temp_dir = TempDir::new().unwrap();

    let config = FleetSyncConfig::new("accessor-test")
        .with_local_path(temp_dir.path())
        .with_entry(SyncEntry::new(
            "vm1",
            "user@vm1",
            "~/workspace/accessor-test",
            OperatingSystem::Linux,
        ))
        .with_entry(SyncEntry::new(
            "vm2",
            "user@vm2",
            "~/workspace/accessor-test",
            OperatingSystem::Macos,
        ));

    let project = MutagenProject::from_fleet_config(&config).unwrap();

    assert_eq!(project.alpha_path(), temp_dir.path());
    assert_eq!(project.entries().len(), 2);
    assert_eq!(project.entries()[0].name, "vm1");
    assert_eq!(project.entries()[1].name, "vm2");
}

/// Test MutagenConfig::for_testing uses shorter timeouts.
#[test]
fn test_mutagen_config_for_testing() {
    let config = MutagenConfig::for_testing();

    assert_eq!(config.flush_timeout_secs, 10);
    assert!(!config.use_json_output);
}

/// Test MutagenConfig builders.
#[test]
fn test_mutagen_config_builders() {
    let config = MutagenConfig::default()
        .with_mutagen_path("/custom/mutagen")
        .with_sync_mode("one-way-replica")
        .with_flush_timeout_secs(300)
        .with_extra_ignores(vec!["custom/".to_string()]);

    assert_eq!(config.mutagen_path, PathBuf::from("/custom/mutagen"));
    assert_eq!(config.sync_mode, "one-way-replica");
    assert_eq!(config.flush_timeout_secs, 300);
    assert!(config.default_ignores.contains(&"custom/".to_string()));
}

/// Test MutagenConfig::flush_timeout returns Duration.
#[test]
fn test_mutagen_config_flush_timeout() {
    let config = MutagenConfig {
        flush_timeout_secs: 60,
        ..MutagenConfig::default()
    };

    assert_eq!(
        config.flush_timeout(),
        std::time::Duration::from_secs(60)
    );
}

/// Test FleetSyncConfig builders.
#[test]
fn test_fleet_sync_config_builders() {
    let temp_dir = TempDir::new().unwrap();

    let config = FleetSyncConfig::new("builder-test")
        .with_local_path(temp_dir.path())
        .with_mutagen_config(MutagenConfig::for_testing())
        .with_entry(SyncEntry::new(
            "vm1",
            "u@vm1",
            "/path",
            OperatingSystem::Linux,
        ));

    assert_eq!(config.project_name, "builder-test");
    assert_eq!(config.local_path, Some(temp_dir.path().to_path_buf()));
    assert_eq!(config.entries.len(), 1);
}

/// Test FleetSyncConfig::add_host helper.
#[test]
fn test_fleet_sync_config_add_host() {
    let mut config = FleetSyncConfig::new("host-test");

    config.add_host("linux", "user@linux-host", OperatingSystem::Linux);
    config.add_host("windows", "admin@windows-host", OperatingSystem::Windows);

    assert_eq!(config.entries.len(), 2);
    assert_eq!(config.entries[0].remote_path, "~/workspace/host-test");
    assert_eq!(config.entries[1].remote_path, "C:\\workspace\\host-test");
}

/// Test FleetSyncConfig::local_path_or_current.
#[test]
fn test_fleet_sync_config_local_path_or_current() {
    let config_without_path = FleetSyncConfig::new("test");
    assert_eq!(
        config_without_path.local_path_or_current(),
        PathBuf::from(".")
    );

    let temp_dir = TempDir::new().unwrap();
    let config_with_path = FleetSyncConfig::new("test")
        .with_local_path(temp_dir.path());
    assert_eq!(
        config_with_path.local_path_or_current(),
        temp_dir.path().to_path_buf()
    );
}

/// Test SyncEntry constructors and helpers.
#[test]
fn test_sync_entry_constructors() {
    let entry1 = SyncEntry::new(
        "test",
        "user@host.example.com",
        "~/workspace/project",
        OperatingSystem::Linux,
    );

    assert_eq!(entry1.name, "test");
    assert_eq!(entry1.host, "user@host.example.com");
    assert_eq!(entry1.remote_path, "~/workspace/project");
    assert_eq!(entry1.os, OperatingSystem::Linux);
    assert!(entry1.extra_ignores.is_empty());

    let entry2 = SyncEntry::with_default_path(
        "windows",
        "admin@win",
        "my-project",
        OperatingSystem::Windows,
    );

    assert_eq!(entry2.remote_path, "C:\\workspace\\my-project");
}

/// Test SyncEntry::beta_url.
#[test]
fn test_sync_entry_beta_url() {
    let entry = SyncEntry::new(
        "test",
        "user@192.168.1.100",
        "~/workspace/project",
        OperatingSystem::Linux,
    );

    assert_eq!(
        entry.beta_url(),
        "user@192.168.1.100:~/workspace/project"
    );
}

/// Test SyncEntry::with_extra_ignores.
#[test]
fn test_sync_entry_with_extra_ignores() {
    let entry = SyncEntry::new("test", "u@h", "/path", OperatingSystem::Linux)
        .with_extra_ignores(vec!["*.log".to_string(), "tmp/".to_string()]);

    assert_eq!(entry.extra_ignores.len(), 2);
    assert!(entry.extra_ignores.contains(&"*.log".to_string()));
    assert!(entry.extra_ignores.contains(&"tmp/".to_string()));
}

/// Test MutagenConfig::ignores_for_entry merges correctly.
#[test]
fn test_mutagen_config_ignores_for_entry() {
    let config = MutagenConfig::default();
    let entry = SyncEntry::new("test", "u@h", "/path", OperatingSystem::Linux)
        .with_extra_ignores(vec!["custom1/".to_string(), "custom2/".to_string()]);

    let ignores = config.ignores_for_entry(&entry);

    // Should contain defaults
    assert!(ignores.contains(&".git/".to_string()));
    assert!(ignores.contains(&"target/".to_string()));

    // Should contain custom
    assert!(ignores.contains(&"custom1/".to_string()));
    assert!(ignores.contains(&"custom2/".to_string()));
}

/// Test that error types have correct is_transient behavior.
#[test]
fn test_error_is_transient() {
    use std::time::Duration;

    assert!(MutagenSyncError::FlushTimeout(Duration::from_secs(60)).is_transient());
    assert!(MutagenSyncError::CommandTimeout(Duration::from_secs(30)).is_transient());
    assert!(MutagenSyncError::disconnected("vm1", "network error").is_transient());

    assert!(!MutagenSyncError::NoSyncEntries.is_transient());
    assert!(!MutagenSyncError::invalid_config("bad config").is_transient());
    assert!(!MutagenSyncError::ProjectNotRunning.is_transient());
}
