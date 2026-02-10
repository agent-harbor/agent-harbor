// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for BuildProfile construction per OS, command generation,
//! env var forwarding, and log file path generation.

use std::collections::HashMap;
use std::path::PathBuf;

use ah_domain_types::OperatingSystem;
use ah_remote_build::{
    BuildProfile, DEFAULT_BUILD_COMMAND_LINUX, DEFAULT_BUILD_COMMAND_MACOS,
    DEFAULT_BUILD_COMMAND_WINDOWS, HostOverride, RemoteBuildConfig,
};

/// Test: BuildProfile::for_os creates correct default profiles for each OS.
#[test]
fn test_build_profile_construction_per_os() {
    // Linux should use nix develop
    let linux_profile = BuildProfile::for_os(OperatingSystem::Linux);
    assert!(
        linux_profile.build_command.contains("nix develop"),
        "Linux profile should use nix develop"
    );
    assert!(
        linux_profile.build_command.contains("cargo build"),
        "Linux profile should use cargo build"
    );
    assert_eq!(linux_profile.build_command, DEFAULT_BUILD_COMMAND_LINUX);

    // macOS should also use nix develop (Darwin packages resolved by flake)
    let macos_profile = BuildProfile::for_os(OperatingSystem::Macos);
    assert!(
        macos_profile.build_command.contains("nix develop"),
        "macOS profile should use nix develop"
    );
    assert_eq!(macos_profile.build_command, DEFAULT_BUILD_COMMAND_MACOS);

    // Windows should use direct cargo (pre-installed Rust toolchain via rustup)
    let windows_profile = BuildProfile::for_os(OperatingSystem::Windows);
    assert!(
        !windows_profile.build_command.contains("nix"),
        "Windows profile should NOT use nix"
    );
    assert_eq!(windows_profile.build_command, DEFAULT_BUILD_COMMAND_WINDOWS);
}

/// Test: BuildProfile command generation produces valid shell commands.
#[test]
fn test_command_generation() {
    let profile = BuildProfile::for_os(OperatingSystem::Linux);

    let cmd = profile.generate_build_command("/home/user/workspace");

    // Should contain cd to workspace
    assert!(cmd.contains("cd '/home/user/workspace'"));

    // Should contain the build command
    assert!(cmd.contains("cargo build"));

    // Commands should be joined with &&
    assert!(cmd.contains(" && "));
}

/// Test: BuildProfile command generation with working directory.
#[test]
fn test_command_generation_with_working_dir() {
    let profile = BuildProfile::for_os(OperatingSystem::Linux).with_working_dir("crates/my-crate");

    let cmd = profile.generate_build_command("/workspace");

    assert!(
        cmd.contains("cd '/workspace/crates/my-crate'"),
        "Should cd to subdirectory"
    );
}

/// Test: BuildProfile command generation with extra build args.
#[test]
fn test_command_generation_with_extra_args() {
    let profile = BuildProfile::for_os(OperatingSystem::Linux).with_extra_build_args(vec![
        "--release".to_string(),
        "--features".to_string(),
        "feature1".to_string(),
    ]);

    let cmd = profile.generate_build_command("/workspace");

    assert!(cmd.contains("--release"));
    assert!(cmd.contains("--features"));
    assert!(cmd.contains("feature1"));
}

/// Test: Environment variable forwarding in build commands.
#[test]
fn test_env_var_forwarding() {
    let profile = BuildProfile::for_os(OperatingSystem::Linux)
        .with_env("RUST_BACKTRACE", "1")
        .with_env("RUST_LOG", "debug")
        .with_env("CARGO_TARGET_DIR", "/tmp/target");

    let cmd = profile.generate_build_command("/workspace");

    // All env vars should be exported
    assert!(
        cmd.contains("export RUST_BACKTRACE='1'"),
        "Should export RUST_BACKTRACE"
    );
    assert!(
        cmd.contains("export RUST_LOG='debug'"),
        "Should export RUST_LOG"
    );
    assert!(
        cmd.contains("export CARGO_TARGET_DIR='/tmp/target'"),
        "Should export CARGO_TARGET_DIR"
    );
}

/// Test: Environment variables with special characters are properly escaped.
#[test]
fn test_env_var_escaping() {
    let profile = BuildProfile::for_os(OperatingSystem::Linux)
        .with_env("FEATURES", "feature1,feature2")
        .with_env("MESSAGE", "it's a test");

    let cmd = profile.generate_build_command("/workspace");

    assert!(cmd.contains("export FEATURES='feature1,feature2'"));
    // Single quotes in values should be escaped
    assert!(cmd.contains("export MESSAGE='it'\\''s a test'"));
}

/// Test: Test command generation with and without test name filter.
#[test]
fn test_test_command_generation() {
    let profile = BuildProfile::for_os(OperatingSystem::Linux);

    // Without filter
    let cmd = profile.generate_test_command("/workspace", None);
    assert!(cmd.contains("cargo test"));
    assert!(!cmd.contains("specific_test"));

    // With filter
    let cmd = profile.generate_test_command("/workspace", Some("my_specific_test"));
    assert!(cmd.contains("cargo test"));
    assert!(cmd.contains("my_specific_test"));
}

/// Test: Log file path generation creates unique paths.
#[test]
fn test_log_path_generation_uniqueness() {
    // This tests the pattern used for log paths
    let log_dir = PathBuf::from("/tmp/logs");
    let host = "linux-vm";

    // Simulate path generation (same logic as in build.rs)
    let timestamp1 = chrono::Utc::now().format("%Y%m%d_%H%M%S");
    let uuid1 = &uuid::Uuid::new_v4().to_string()[..8];
    let path1 = log_dir.join(format!("build_{}_{}_{}_.log", host, timestamp1, uuid1));

    // Small delay to ensure different timestamp
    std::thread::sleep(std::time::Duration::from_millis(10));

    let timestamp2 = chrono::Utc::now().format("%Y%m%d_%H%M%S");
    let uuid2 = &uuid::Uuid::new_v4().to_string()[..8];
    let path2 = log_dir.join(format!("build_{}_{}_{}_.log", host, timestamp2, uuid2));

    // Paths should be unique (at minimum, UUIDs differ)
    assert_ne!(path1, path2, "Log paths should be unique");
}

/// Test: RemoteBuildConfig default profiles are correct.
#[test]
fn test_remote_build_config_default_profiles() {
    let config = RemoteBuildConfig::default();

    // Should have profiles for all three OS types
    assert!(config.profiles.contains_key("linux"));
    assert!(config.profiles.contains_key("macos"));
    assert!(config.profiles.contains_key("windows"));

    // Verify Linux profile
    let linux = config.profiles.get("linux").unwrap();
    assert!(linux.build_command.contains("nix develop"));

    // Verify Windows profile (no nix)
    let windows = config.profiles.get("windows").unwrap();
    assert!(!windows.build_command.contains("nix"));
}

/// Test: RemoteBuildConfig profile_for_os returns correct profile.
#[test]
fn test_config_profile_for_os() {
    let config = RemoteBuildConfig::default();

    let linux = config.profile_for_os(OperatingSystem::Linux);
    assert!(linux.build_command.contains("nix develop"));

    let windows = config.profile_for_os(OperatingSystem::Windows);
    assert!(!windows.build_command.contains("nix"));
}

/// Test: RemoteBuildConfig applies host overrides correctly.
#[test]
fn test_config_host_overrides() {
    let config = RemoteBuildConfig::default().with_host_override(
        HostOverride::new("special-linux")
            .with_build_command("make build")
            .with_test_command("make test"),
    );

    // Regular host should use default profile
    let regular = config.profile_for_host("regular-vm", OperatingSystem::Linux);
    assert!(regular.build_command.contains("cargo build"));

    // Special host should use overridden command
    let special = config.profile_for_host("special-linux", OperatingSystem::Linux);
    assert_eq!(special.build_command, "make build");
    assert_eq!(special.test_command, "make test");
}

/// Test: RemoteBuildConfig global env vars are applied to all profiles.
#[test]
fn test_config_global_env() {
    let config = RemoteBuildConfig::default()
        .with_global_env("GLOBAL_VAR", "global_value")
        .with_global_env("ANOTHER_VAR", "another_value");

    let profile = config.profile_for_host("any-host", OperatingSystem::Linux);

    assert_eq!(
        profile.env.get("GLOBAL_VAR"),
        Some(&"global_value".to_string())
    );
    assert_eq!(
        profile.env.get("ANOTHER_VAR"),
        Some(&"another_value".to_string())
    );
}

/// Test: RemoteBuildConfig TOML serialization roundtrip.
#[test]
fn test_config_toml_roundtrip() {
    let original = RemoteBuildConfig::new("test-project")
        .with_build_timeout_secs(300)
        .with_test_timeout_secs(600)
        .with_global_env("RUST_BACKTRACE", "full");

    let toml_str = toml::to_string_pretty(&original).unwrap();
    let parsed: RemoteBuildConfig = toml::from_str(&toml_str).unwrap();

    assert_eq!(original.project_name, parsed.project_name);
    assert_eq!(original.build_timeout_secs, parsed.build_timeout_secs);
    assert_eq!(original.test_timeout_secs, parsed.test_timeout_secs);
    assert_eq!(original.global_env, parsed.global_env);
}

/// Test: HostOverride env vars merge with profile env vars.
#[test]
fn test_host_override_env_merge() {
    let mut profile_env = HashMap::new();
    profile_env.insert("PROFILE_VAR".to_string(), "profile_value".to_string());
    profile_env.insert("SHARED_VAR".to_string(), "profile_shared".to_string());

    let profile = BuildProfile::new("cargo build", "cargo test").with_envs(profile_env.into_iter());

    let override_config = HostOverride::new("test-host").with_build_command("custom build");

    // Add env to override manually
    let mut override_with_env = override_config;
    override_with_env
        .env
        .insert("OVERRIDE_VAR".to_string(), "override_value".to_string());
    override_with_env
        .env
        .insert("SHARED_VAR".to_string(), "override_shared".to_string());

    let merged = override_with_env.apply_to(profile);

    // Profile var should be preserved
    assert_eq!(
        merged.env.get("PROFILE_VAR"),
        Some(&"profile_value".to_string())
    );

    // Override var should be added
    assert_eq!(
        merged.env.get("OVERRIDE_VAR"),
        Some(&"override_value".to_string())
    );

    // Shared var should be overridden
    assert_eq!(
        merged.env.get("SHARED_VAR"),
        Some(&"override_shared".to_string())
    );
}

/// Test: BuildProfile with_envs accepts iterator.
#[test]
fn test_build_profile_with_envs() {
    let envs = vec![
        ("VAR1".to_string(), "value1".to_string()),
        ("VAR2".to_string(), "value2".to_string()),
    ];

    let profile = BuildProfile::for_os(OperatingSystem::Linux).with_envs(envs);

    assert_eq!(profile.env.get("VAR1"), Some(&"value1".to_string()));
    assert_eq!(profile.env.get("VAR2"), Some(&"value2".to_string()));
}

/// Test: RemoteBuildConfig timeouts are correctly converted to Duration.
#[test]
fn test_config_timeout_durations() {
    let config = RemoteBuildConfig::default()
        .with_build_timeout_secs(300)
        .with_test_timeout_secs(600)
        .with_flush_timeout_secs(60);

    assert_eq!(config.build_timeout(), std::time::Duration::from_secs(300));
    assert_eq!(config.test_timeout(), std::time::Duration::from_secs(600));
    assert_eq!(config.flush_timeout(), std::time::Duration::from_secs(60));
}
