// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for configuration file support.
//!
//! Tests the configuration loading, discovery, and parsing functionality
//! of the cargo-test-catalog tool.

use std::fs;

use cargo_test_catalog::config::{
    self, CONFIG_FILE_NAME, DEFAULT_YAML_PATTERNS, DEFAULT_YAML_TESTS_DIR, DefaultsConfig,
    PathsConfig, TaxonomyConfig, TestCatalogConfig, ToolchainConfig,
};
use tempfile::TempDir;

// ============================================================================
// Parsing Tests
// ============================================================================

/// Test that parsing an empty TOML string returns default configuration.
#[test]
fn test_config_parsing_empty() {
    let config = TestCatalogConfig::from_toml("").unwrap();
    assert_eq!(config, TestCatalogConfig::default());
}

/// Test parsing a minimal configuration with only the toolchain section.
#[test]
fn test_config_parsing_minimal() {
    let toml = r#"
[toolchain]
channel = "nightly"
"#;
    let config = TestCatalogConfig::from_toml(toml).unwrap();

    assert_eq!(config.toolchain.channel, Some("nightly".to_string()));
    assert!(config.paths.yaml_tests.is_none());
    assert!(config.paths.yaml_patterns.is_none());
    assert!(config.defaults.warnings_as_errors.is_none());
    assert!(config.defaults.output_format.is_none());
}

/// Test parsing a complete configuration with all sections populated.
#[test]
fn test_config_parsing_full() {
    let toml = r#"
[toolchain]
channel = "nightly-2024-01-01"

[paths]
yaml_tests = "tests/catalog"
yaml_patterns = ["**/*.yml", "**/*.yaml"]

[defaults]
warnings_as_errors = false
output_format = "table"
"#;
    let config = TestCatalogConfig::from_toml(toml).unwrap();

    // Verify toolchain section
    assert_eq!(
        config.toolchain.channel,
        Some("nightly-2024-01-01".to_string())
    );

    // Verify paths section
    assert_eq!(config.paths.yaml_tests, Some("tests/catalog".to_string()));
    assert_eq!(
        config.paths.yaml_patterns,
        Some(vec!["**/*.yml".to_string(), "**/*.yaml".to_string()])
    );

    // Verify defaults section
    assert_eq!(config.defaults.warnings_as_errors, Some(false));
    assert_eq!(config.defaults.output_format, Some("table".to_string()));
}

/// Test that unknown fields in the toolchain section are rejected.
#[test]
fn test_config_rejects_unknown_toolchain_field() {
    let toml = r#"
[toolchain]
channel = "nightly"
unknown_field = "value"
"#;
    let result = TestCatalogConfig::from_toml(toml);
    assert!(result.is_err());

    // The error message should indicate the problem - check the full error chain
    let err = result.unwrap_err();
    let full_err = format!("{:?}", err);
    // toml crate returns "unknown field `unknown_field`" in the error chain
    assert!(
        full_err.contains("unknown field") || full_err.contains("unknown_field"),
        "Expected unknown field error in: {}",
        full_err
    );
}

/// Test that unknown fields in the paths section are rejected.
#[test]
fn test_config_rejects_unknown_paths_field() {
    let toml = r#"
[paths]
yaml_tests = "tests/catalog"
unknown_path = "/some/path"
"#;
    let result = TestCatalogConfig::from_toml(toml);
    assert!(result.is_err());
}

/// Test that unknown fields in the defaults section are rejected.
#[test]
fn test_config_rejects_unknown_defaults_field() {
    let toml = r#"
[defaults]
warnings_as_errors = true
unknown_default = "value"
"#;
    let result = TestCatalogConfig::from_toml(toml);
    assert!(result.is_err());
}

/// Test that unknown top-level sections are rejected.
#[test]
fn test_config_rejects_unknown_section() {
    let toml = r#"
[unknown_section]
key = "value"
"#;
    let result = TestCatalogConfig::from_toml(toml);
    assert!(result.is_err());
}

/// Test that invalid TOML syntax is rejected.
#[test]
fn test_config_rejects_invalid_toml() {
    let toml = "this is not valid [toml";
    let result = TestCatalogConfig::from_toml(toml);
    assert!(result.is_err());
}

/// Test that type mismatches are rejected (e.g., string where bool expected).
#[test]
fn test_config_rejects_type_mismatch() {
    let toml = r#"
[defaults]
warnings_as_errors = "not a boolean"
"#;
    let result = TestCatalogConfig::from_toml(toml);
    assert!(result.is_err());
}

/// Test parsing only the paths section.
#[test]
fn test_config_parsing_paths_only() {
    let toml = r#"
[paths]
yaml_tests = "custom/tests"
yaml_patterns = ["*.yml"]
"#;
    let config = TestCatalogConfig::from_toml(toml).unwrap();

    assert_eq!(config.paths.yaml_tests, Some("custom/tests".to_string()));
    assert_eq!(config.paths.yaml_patterns, Some(vec!["*.yml".to_string()]));
    assert!(config.toolchain.channel.is_none());
}

/// Test parsing only the defaults section.
#[test]
fn test_config_parsing_defaults_only() {
    let toml = r#"
[defaults]
warnings_as_errors = true
output_format = "json"
"#;
    let config = TestCatalogConfig::from_toml(toml).unwrap();

    assert_eq!(config.defaults.warnings_as_errors, Some(true));
    assert_eq!(config.defaults.output_format, Some("json".to_string()));
    assert!(config.toolchain.channel.is_none());
}

// ============================================================================
// Helper Methods Tests
// ============================================================================

/// Test that yaml_tests_dir returns the default when not configured.
#[test]
fn test_yaml_tests_dir_default() {
    let config = TestCatalogConfig::default();
    assert_eq!(config.yaml_tests_dir(), DEFAULT_YAML_TESTS_DIR);
}

/// Test that yaml_tests_dir returns the configured value.
#[test]
fn test_yaml_tests_dir_configured() {
    let mut config = TestCatalogConfig::default();
    config.paths.yaml_tests = Some("custom/path".to_string());
    assert_eq!(config.yaml_tests_dir(), "custom/path");
}

/// Test that yaml_patterns returns the default patterns when not configured.
#[test]
fn test_yaml_patterns_default() {
    let config = TestCatalogConfig::default();
    let patterns = config.yaml_patterns();
    let expected: Vec<String> = DEFAULT_YAML_PATTERNS.iter().map(|s| s.to_string()).collect();
    assert_eq!(patterns, expected);
}

/// Test that yaml_patterns returns the configured patterns.
#[test]
fn test_yaml_patterns_configured() {
    let mut config = TestCatalogConfig::default();
    config.paths.yaml_patterns = Some(vec!["*.yml".to_string(), "custom/*.yaml".to_string()]);

    let patterns = config.yaml_patterns();
    assert_eq!(patterns, vec!["*.yml", "custom/*.yaml"]);
}

/// Test that warnings_as_errors returns false by default.
#[test]
fn test_warnings_as_errors_default() {
    let config = TestCatalogConfig::default();
    assert!(!config.warnings_as_errors());
}

/// Test that warnings_as_errors returns the configured value.
#[test]
fn test_warnings_as_errors_configured_true() {
    let mut config = TestCatalogConfig::default();
    config.defaults.warnings_as_errors = Some(true);
    assert!(config.warnings_as_errors());
}

/// Test that warnings_as_errors returns the configured value when false.
#[test]
fn test_warnings_as_errors_configured_false() {
    let mut config = TestCatalogConfig::default();
    config.defaults.warnings_as_errors = Some(false);
    assert!(!config.warnings_as_errors());
}

/// Test that output_format returns None by default.
#[test]
fn test_output_format_default() {
    let config = TestCatalogConfig::default();
    assert!(config.output_format().is_none());
}

/// Test that output_format returns the configured value.
#[test]
fn test_output_format_configured() {
    let mut config = TestCatalogConfig::default();
    config.defaults.output_format = Some("json".to_string());
    assert_eq!(config.output_format(), Some("json"));
}

/// Test that toolchain_channel returns None by default.
#[test]
fn test_toolchain_channel_default() {
    let config = TestCatalogConfig::default();
    assert!(config.toolchain_channel().is_none());
}

/// Test that toolchain_channel returns the configured value.
#[test]
fn test_toolchain_channel_configured() {
    let mut config = TestCatalogConfig::default();
    config.toolchain.channel = Some("nightly-2024-06-15".to_string());
    assert_eq!(config.toolchain_channel(), Some("nightly-2024-06-15"));
}

// ============================================================================
// Serialization Tests
// ============================================================================

/// Test that a configuration can be serialized to TOML.
#[test]
fn test_config_to_toml() {
    let config = TestCatalogConfig {
        toolchain: ToolchainConfig {
            channel: Some("nightly".to_string()),
        },
        paths: PathsConfig {
            yaml_tests: Some("tests".to_string()),
            yaml_patterns: None,
        },
        defaults: DefaultsConfig {
            warnings_as_errors: Some(true),
            output_format: Some("json".to_string()),
            require_known_tags: None,
            require_tags: None,
        },
        taxonomy: TaxonomyConfig::default(),
    };

    let toml = config.to_toml().unwrap();

    // Verify the TOML contains expected content
    assert!(toml.contains("channel = \"nightly\""));
    assert!(toml.contains("yaml_tests = \"tests\""));
    assert!(toml.contains("warnings_as_errors = true"));
    assert!(toml.contains("output_format = \"json\""));
}

/// Test that a configuration survives a roundtrip through TOML.
#[test]
fn test_config_toml_roundtrip() {
    let original = TestCatalogConfig {
        toolchain: ToolchainConfig {
            channel: Some("nightly-2024-01-01".to_string()),
        },
        paths: PathsConfig {
            yaml_tests: Some("tests/catalog".to_string()),
            yaml_patterns: Some(vec!["**/*.yml".to_string(), "**/*.yaml".to_string()]),
        },
        defaults: DefaultsConfig {
            warnings_as_errors: Some(true),
            output_format: Some("json".to_string()),
            require_known_tags: None,
            require_tags: None,
        },
        taxonomy: TaxonomyConfig::default(),
    };

    let toml = original.to_toml().unwrap();
    let reparsed = TestCatalogConfig::from_toml(&toml).unwrap();

    assert_eq!(original, reparsed);
}

// ============================================================================
// Config Discovery Tests
// ============================================================================

/// Test that find_config_file returns Some when config exists.
#[test]
fn test_config_discovery_finds_file() {
    let temp_dir = TempDir::new().unwrap();
    let config_path = temp_dir.path().join(CONFIG_FILE_NAME);

    fs::write(&config_path, "[toolchain]\nchannel = \"nightly\"").unwrap();

    let found = config::find_config_file(temp_dir.path());
    assert!(found.is_some());
    assert_eq!(found.unwrap(), config_path);
}

/// Test that find_config_file returns None when config doesn't exist.
#[test]
fn test_config_discovery_no_file() {
    let temp_dir = TempDir::new().unwrap();

    let found = config::find_config_file(temp_dir.path());
    assert!(found.is_none());
}

/// Test that find_config_file returns None for directories (not files).
#[test]
fn test_config_discovery_ignores_directory() {
    let temp_dir = TempDir::new().unwrap();
    let config_dir = temp_dir.path().join(CONFIG_FILE_NAME);

    // Create a directory with the config file name
    fs::create_dir(&config_dir).unwrap();

    let found = config::find_config_file(temp_dir.path());
    assert!(found.is_none());
}

// ============================================================================
// Config Loading Tests
// ============================================================================

/// Test that load_config loads from workspace root.
#[test]
fn test_config_load_from_workspace() {
    let temp_dir = TempDir::new().unwrap();
    let config_path = temp_dir.path().join(CONFIG_FILE_NAME);

    let config_content = r#"
[toolchain]
channel = "nightly-2024-03-15"

[defaults]
output_format = "json"
"#;
    fs::write(&config_path, config_content).unwrap();

    let loaded = config::load_config(temp_dir.path(), None).unwrap();

    assert_eq!(
        loaded.toolchain.channel,
        Some("nightly-2024-03-15".to_string())
    );
    assert_eq!(loaded.defaults.output_format, Some("json".to_string()));
}

/// Test that load_config returns defaults when no config file exists.
#[test]
fn test_config_load_returns_defaults_when_missing() {
    let temp_dir = TempDir::new().unwrap();

    let loaded = config::load_config(temp_dir.path(), None).unwrap();

    assert_eq!(loaded, TestCatalogConfig::default());
}

/// Test that load_config with override path loads from that path.
#[test]
fn test_config_override_path() {
    let temp_dir = TempDir::new().unwrap();

    // Create config in a non-standard location
    let custom_config = temp_dir.path().join("custom_config.toml");
    let config_content = r#"
[toolchain]
channel = "nightly-custom"
"#;
    fs::write(&custom_config, config_content).unwrap();

    let loaded = config::load_config(temp_dir.path(), Some(&custom_config)).unwrap();

    assert_eq!(loaded.toolchain.channel, Some("nightly-custom".to_string()));
}

/// Test that load_config with invalid override path returns error.
#[test]
fn test_config_override_path_not_found() {
    let temp_dir = TempDir::new().unwrap();
    let nonexistent = temp_dir.path().join("nonexistent.toml");

    let result = config::load_config(temp_dir.path(), Some(&nonexistent));

    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("not found") || err.contains("does not exist"),
        "Expected path not found error: {}",
        err
    );
}

/// Test that load_config fails on invalid TOML content.
#[test]
fn test_config_load_invalid_toml() {
    let temp_dir = TempDir::new().unwrap();
    let config_path = temp_dir.path().join(CONFIG_FILE_NAME);

    fs::write(&config_path, "this is not valid TOML [").unwrap();

    let result = config::load_config(temp_dir.path(), None);
    assert!(result.is_err());
}

/// Test that load_config fails on unknown fields.
#[test]
fn test_config_load_unknown_field() {
    let temp_dir = TempDir::new().unwrap();
    let config_path = temp_dir.path().join(CONFIG_FILE_NAME);

    let config_content = r#"
[toolchain]
channel = "nightly"
unsupported = true
"#;
    fs::write(&config_path, config_content).unwrap();

    let result = config::load_config(temp_dir.path(), None);
    assert!(result.is_err());
}

// ============================================================================
// Load Config With Source Tests
// ============================================================================

/// Test that load_config_with_source includes the source path.
#[test]
fn test_config_load_with_source_includes_path() {
    let temp_dir = TempDir::new().unwrap();
    let config_path = temp_dir.path().join(CONFIG_FILE_NAME);

    fs::write(&config_path, "[toolchain]\nchannel = \"nightly\"").unwrap();

    let loaded = config::load_config_with_source(temp_dir.path(), None).unwrap();

    assert!(loaded.source.is_some());
    assert_eq!(loaded.source.unwrap(), config_path);
    assert_eq!(loaded.config.toolchain.channel, Some("nightly".to_string()));
}

/// Test that load_config_with_source returns None source for defaults.
#[test]
fn test_config_load_with_source_no_file() {
    let temp_dir = TempDir::new().unwrap();

    let loaded = config::load_config_with_source(temp_dir.path(), None).unwrap();

    assert!(loaded.source.is_none());
    assert_eq!(loaded.config, TestCatalogConfig::default());
}

/// Test that load_config_with_source with override includes override path.
#[test]
fn test_config_load_with_source_override() {
    let temp_dir = TempDir::new().unwrap();
    let custom_path = temp_dir.path().join("my_config.toml");

    fs::write(&custom_path, "[defaults]\noutput_format = \"md\"").unwrap();

    let loaded = config::load_config_with_source(temp_dir.path(), Some(&custom_path)).unwrap();

    assert!(loaded.source.is_some());
    assert_eq!(loaded.source.unwrap(), custom_path);
    assert_eq!(loaded.config.defaults.output_format, Some("md".to_string()));
}

// ============================================================================
// Defaults Applied Tests
// ============================================================================

/// Test that partial config applies defaults correctly.
#[test]
fn test_config_defaults_applied() {
    let toml = r#"
[toolchain]
channel = "nightly"
"#;
    let config = TestCatalogConfig::from_toml(toml).unwrap();

    // Explicit value
    assert_eq!(config.toolchain_channel(), Some("nightly"));

    // Defaults should be applied
    assert_eq!(config.yaml_tests_dir(), DEFAULT_YAML_TESTS_DIR);
    assert_eq!(
        config.yaml_patterns(),
        DEFAULT_YAML_PATTERNS.iter().map(|s| s.to_string()).collect::<Vec<_>>()
    );
    assert!(!config.warnings_as_errors());
    assert!(config.output_format().is_none());
}

/// Test that empty arrays and strings are handled correctly.
#[test]
fn test_config_empty_arrays() {
    let toml = r#"
[paths]
yaml_patterns = []
"#;
    let config = TestCatalogConfig::from_toml(toml).unwrap();

    // Empty array is an explicit value, not None
    assert_eq!(config.paths.yaml_patterns, Some(vec![]));

    // yaml_patterns() helper should return the empty vector
    assert_eq!(config.yaml_patterns(), Vec::<String>::new());
}

// ============================================================================
// Edge Cases
// ============================================================================

/// Test that comments are ignored in TOML.
#[test]
fn test_config_with_comments() {
    let toml = r#"
# This is a comment
[toolchain]
# Another comment
channel = "nightly" # Inline comment

[paths]
# yaml_tests is optional
"#;
    let config = TestCatalogConfig::from_toml(toml).unwrap();
    assert_eq!(config.toolchain.channel, Some("nightly".to_string()));
}

/// Test that whitespace variations are handled.
#[test]
fn test_config_whitespace_variations() {
    let toml = r#"

[toolchain]

channel="nightly"

[paths]
yaml_tests =   "tests/catalog"


"#;
    let config = TestCatalogConfig::from_toml(toml).unwrap();
    assert_eq!(config.toolchain.channel, Some("nightly".to_string()));
    assert_eq!(config.paths.yaml_tests, Some("tests/catalog".to_string()));
}

/// Test config with special characters in strings.
#[test]
fn test_config_special_characters() {
    let toml = r#"
[paths]
yaml_tests = "tests/catalog with spaces"
yaml_patterns = ["**/test-*.yml", "tests/[0-9]*.yaml"]
"#;
    let config = TestCatalogConfig::from_toml(toml).unwrap();
    assert_eq!(
        config.paths.yaml_tests,
        Some("tests/catalog with spaces".to_string())
    );
    assert_eq!(
        config.paths.yaml_patterns,
        Some(vec![
            "**/test-*.yml".to_string(),
            "tests/[0-9]*.yaml".to_string()
        ])
    );
}

/// Test that the config file name constant is correct.
#[test]
fn test_config_file_name_constant() {
    assert_eq!(CONFIG_FILE_NAME, "test_catalog.toml");
}
