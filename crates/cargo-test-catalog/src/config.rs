// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration file support for cargo-test-catalog.
//!
//! This module provides functionality for loading and managing configuration from
//! a `test_catalog.toml` file. The configuration file allows users to customize
//! tool behavior without passing command-line flags.
//!
//! # Configuration File Location
//!
//! The tool looks for `test_catalog.toml` in the following order:
//! 1. Path specified via `--config` CLI flag
//! 2. Workspace root directory (alongside Cargo.toml)
//!
//! # Configuration Sections
//!
//! The configuration file supports four sections:
//!
//! - `[toolchain]` - Rust toolchain settings (e.g., nightly channel)
//! - `[paths]` - Directory and pattern settings for YAML test discovery
//! - `[defaults]` - Default values for command-line options
//! - `[taxonomy]` - Tag taxonomy settings for validation
//!
//! # Example Configuration
//!
//! ```toml
//! # test_catalog.toml
//!
//! [toolchain]
//! channel = "nightly-2024-01-01"
//!
//! [paths]
//! yaml_tests = "tests/catalog"
//! yaml_patterns = ["**/*.yml", "**/*.yaml"]
//!
//! [defaults]
//! warnings_as_errors = false
//! output_format = "table"
//! require_known_tags = true
//! require_tags = true
//!
//! [taxonomy]
//! tags = ["unit", "integration", "smoke", "slow", "database"]
//! ```

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Default configuration file name.
///
/// The tool looks for this file in the workspace root directory.
pub const CONFIG_FILE_NAME: &str = "test_catalog.toml";

/// Default directory for YAML test definitions relative to workspace root.
pub const DEFAULT_YAML_TESTS_DIR: &str = "tests/catalog";

/// Default glob patterns for discovering YAML test definition files.
pub const DEFAULT_YAML_PATTERNS: &[&str] = &["**/*.yml", "**/*.yaml"];

/// Root configuration structure for cargo-test-catalog.
///
/// This struct represents the complete configuration that can be specified
/// in a `test_catalog.toml` file. All fields are optional and have sensible
/// defaults if not specified.
///
/// # Serde Behavior
///
/// - Unknown fields in the TOML file will cause a parse error (`deny_unknown_fields`)
/// - All sections default to empty/default values if not present
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TestCatalogConfig {
    /// Toolchain configuration for rustdoc generation.
    #[serde(default)]
    pub toolchain: ToolchainConfig,

    /// Path configuration for YAML test discovery.
    #[serde(default)]
    pub paths: PathsConfig,

    /// Default settings for command-line options.
    #[serde(default)]
    pub defaults: DefaultsConfig,

    /// Taxonomy configuration for tag validation.
    #[serde(default)]
    pub taxonomy: TaxonomyConfig,
}

/// Toolchain configuration section.
///
/// Controls which Rust toolchain is used for generating rustdoc JSON.
/// This is particularly useful for ensuring reproducible builds by pinning
/// to a specific nightly version.
///
/// # Example
///
/// ```toml
/// [toolchain]
/// channel = "nightly-2024-01-01"
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ToolchainConfig {
    /// Rust toolchain channel to use for rustdoc generation.
    ///
    /// This corresponds to the `+<channel>` argument passed to cargo.
    /// Common values:
    /// - `"nightly"` - Use the latest nightly
    /// - `"nightly-2024-01-01"` - Use a specific nightly date
    ///
    /// If not specified, the tool will auto-detect an available nightly.
    pub channel: Option<String>,
}

/// Path configuration section.
///
/// Controls where YAML test definition files are discovered and which
/// patterns are used to find them.
///
/// # Example
///
/// ```toml
/// [paths]
/// yaml_tests = "tests/catalog"
/// yaml_patterns = ["**/*.yml", "**/*.yaml"]
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PathsConfig {
    /// Directory for YAML test discovery, relative to workspace root.
    ///
    /// Default: `"tests/catalog"`
    pub yaml_tests: Option<String>,

    /// Glob patterns for discovering YAML test definition files.
    ///
    /// Patterns are relative to the `yaml_tests` directory.
    /// Default: `["**/*.yml", "**/*.yaml"]`
    pub yaml_patterns: Option<Vec<String>>,
}

/// Default settings section.
///
/// Provides default values for command-line options. These defaults can
/// still be overridden by explicit command-line flags.
///
/// # Example
///
/// ```toml
/// [defaults]
/// warnings_as_errors = false
/// output_format = "table"
/// require_known_tags = true
/// require_tags = true
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DefaultsConfig {
    /// Default value for `--warnings-as-errors` in lint command.
    ///
    /// When set to `true`, lint warnings are treated as errors and cause
    /// a non-zero exit code.
    pub warnings_as_errors: Option<bool>,

    /// Default output format for list and export commands.
    ///
    /// Valid values depend on the command:
    /// - `list`: `"table"`, `"json"`, `"md"`
    /// - `export`: `"json"`
    pub output_format: Option<String>,

    /// Require all tags to be in the taxonomy list.
    ///
    /// When set to `true` and a `[taxonomy]` section is configured,
    /// lint rule R005 will fire for any tag not in the allowed list.
    pub require_known_tags: Option<bool>,

    /// Require at least one tag on every test.
    ///
    /// When set to `true`, lint rule R006 will fire for tests with no tags.
    pub require_tags: Option<bool>,
}

/// Taxonomy configuration section.
///
/// Controls the allowed tag vocabulary for test categorization. When a taxonomy
/// is configured, tests can be validated against the allowed tag list.
///
/// # Example
///
/// ```toml
/// [taxonomy]
/// tags = ["unit", "integration", "smoke", "slow", "database"]
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TaxonomyConfig {
    /// List of allowed tag slugs.
    ///
    /// When this list is non-empty and `require_known_tags` is `true` in
    /// `[defaults]`, the linter will validate that all tags are in this list.
    #[serde(default)]
    pub tags: Vec<String>,
}

impl TestCatalogConfig {
    /// Create a new empty configuration with all defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse configuration from a TOML string.
    ///
    /// # Arguments
    ///
    /// * `content` - TOML content to parse
    ///
    /// # Errors
    ///
    /// Returns an error if the TOML is malformed or contains unknown fields.
    pub fn from_toml(content: &str) -> Result<Self> {
        toml::from_str(content).context("Failed to parse test_catalog.toml configuration")
    }

    /// Serialize the configuration to a TOML string.
    ///
    /// # Errors
    ///
    /// Returns an error if serialization fails (unlikely for valid configs).
    pub fn to_toml(&self) -> Result<String> {
        toml::to_string_pretty(self).context("Failed to serialize configuration to TOML")
    }

    /// Get the effective YAML tests directory.
    ///
    /// Returns the configured directory or the default if not specified.
    pub fn yaml_tests_dir(&self) -> &str {
        self.paths.yaml_tests.as_deref().unwrap_or(DEFAULT_YAML_TESTS_DIR)
    }

    /// Get the effective YAML patterns.
    ///
    /// Returns the configured patterns or the defaults if not specified.
    pub fn yaml_patterns(&self) -> Vec<String> {
        self.paths
            .yaml_patterns
            .clone()
            .unwrap_or_else(|| DEFAULT_YAML_PATTERNS.iter().map(|s| (*s).to_string()).collect())
    }

    /// Get the effective output format.
    ///
    /// Returns the configured format or None if not specified (let command choose).
    pub fn output_format(&self) -> Option<&str> {
        self.defaults.output_format.as_deref()
    }

    /// Get the effective warnings_as_errors setting.
    ///
    /// Returns the configured value or the default (false) if not specified.
    pub fn warnings_as_errors(&self) -> bool {
        self.defaults.warnings_as_errors.unwrap_or(false)
    }

    /// Get the configured toolchain channel.
    ///
    /// Returns None if not specified (auto-detect nightly).
    pub fn toolchain_channel(&self) -> Option<&str> {
        self.toolchain.channel.as_deref()
    }

    /// Get the effective require_known_tags setting.
    ///
    /// Returns the configured value or the default (false) if not specified.
    pub fn require_known_tags(&self) -> bool {
        self.defaults.require_known_tags.unwrap_or(false)
    }

    /// Get the effective require_tags setting.
    ///
    /// Returns the configured value or the default (false) if not specified.
    pub fn require_tags(&self) -> bool {
        self.defaults.require_tags.unwrap_or(false)
    }

    /// Check if taxonomy validation is enabled.
    ///
    /// Returns `true` if taxonomy tags are configured and `require_known_tags` is `true`.
    pub fn has_taxonomy(&self) -> bool {
        !self.taxonomy.tags.is_empty()
    }

    /// Get the allowed tags from the taxonomy.
    ///
    /// Returns an empty slice if no taxonomy is configured.
    pub fn taxonomy_tags(&self) -> &[String] {
        &self.taxonomy.tags
    }
}

/// Find the configuration file in the workspace root.
///
/// Looks for `test_catalog.toml` in the specified workspace directory.
///
/// # Arguments
///
/// * `workspace` - Path to the workspace root directory
///
/// # Returns
///
/// `Some(PathBuf)` if the config file exists, `None` otherwise.
pub fn find_config_file(workspace: &Path) -> Option<PathBuf> {
    let config_path = workspace.join(CONFIG_FILE_NAME);
    if config_path.is_file() {
        Some(config_path)
    } else {
        None
    }
}

/// Load configuration from the workspace root or a specified path.
///
/// This function implements the configuration discovery logic:
/// 1. If `override_path` is provided, load from that path
/// 2. Otherwise, look for `test_catalog.toml` in the workspace root
/// 3. If no config file is found, return default configuration
///
/// # Arguments
///
/// * `workspace` - Path to the workspace root directory
/// * `override_path` - Optional path to override default config discovery
///
/// # Returns
///
/// The loaded configuration, or default configuration if no file is found.
///
/// # Errors
///
/// Returns an error if:
/// - The override path is specified but the file doesn't exist
/// - The config file exists but cannot be read
/// - The config file contains invalid TOML or unknown fields
pub fn load_config(workspace: &Path, override_path: Option<&Path>) -> Result<TestCatalogConfig> {
    let config_path = match override_path {
        Some(path) => {
            // User explicitly specified a config path - it must exist
            if !path.is_file() {
                anyhow::bail!(
                    "Configuration file not found: {}\n\
                    The path specified with --config does not exist or is not a file.",
                    path.display()
                );
            }
            path.to_path_buf()
        }
        None => {
            // Try to find config in workspace root
            match find_config_file(workspace) {
                Some(path) => path,
                None => {
                    // No config file found - return defaults
                    return Ok(TestCatalogConfig::default());
                }
            }
        }
    };

    // Read and parse the config file
    let content = std::fs::read_to_string(&config_path).with_context(|| {
        format!(
            "Failed to read configuration file: {}",
            config_path.display()
        )
    })?;

    let config = TestCatalogConfig::from_toml(&content).with_context(|| {
        format!(
            "Failed to parse configuration file: {}",
            config_path.display()
        )
    })?;

    Ok(config)
}

/// Result of loading configuration with metadata about the source.
///
/// This struct provides additional context about where the configuration
/// was loaded from, which can be useful for debugging and logging.
#[derive(Debug, Clone)]
pub struct LoadedConfig {
    /// The loaded configuration.
    pub config: TestCatalogConfig,
    /// The path from which the configuration was loaded, if any.
    ///
    /// `None` indicates default configuration was used.
    pub source: Option<PathBuf>,
}

/// Load configuration with metadata about the source.
///
/// Similar to `load_config`, but returns additional metadata about
/// where the configuration was loaded from.
///
/// # Arguments
///
/// * `workspace` - Path to the workspace root directory
/// * `override_path` - Optional path to override default config discovery
///
/// # Returns
///
/// A `LoadedConfig` containing the configuration and its source path.
pub fn load_config_with_source(
    workspace: &Path,
    override_path: Option<&Path>,
) -> Result<LoadedConfig> {
    let (config, source) = match override_path {
        Some(path) => {
            if !path.is_file() {
                anyhow::bail!(
                    "Configuration file not found: {}\n\
                    The path specified with --config does not exist or is not a file.",
                    path.display()
                );
            }
            let content = std::fs::read_to_string(path).with_context(|| {
                format!("Failed to read configuration file: {}", path.display())
            })?;
            let config = TestCatalogConfig::from_toml(&content).with_context(|| {
                format!("Failed to parse configuration file: {}", path.display())
            })?;
            (config, Some(path.to_path_buf()))
        }
        None => match find_config_file(workspace) {
            Some(path) => {
                let content = std::fs::read_to_string(&path).with_context(|| {
                    format!("Failed to read configuration file: {}", path.display())
                })?;
                let config = TestCatalogConfig::from_toml(&content).with_context(|| {
                    format!("Failed to parse configuration file: {}", path.display())
                })?;
                (config, Some(path))
            }
            None => (TestCatalogConfig::default(), None),
        },
    };

    Ok(LoadedConfig { config, source })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies TestCatalogConfig::default has all fields empty or None.
    #[test]
    fn test_default_config_is_empty() {
        let config = TestCatalogConfig::default();
        assert!(config.toolchain.channel.is_none());
        assert!(config.paths.yaml_tests.is_none());
        assert!(config.paths.yaml_patterns.is_none());
        assert!(config.defaults.warnings_as_errors.is_none());
        assert!(config.defaults.output_format.is_none());
        assert!(config.defaults.require_known_tags.is_none());
        assert!(config.defaults.require_tags.is_none());
        assert!(config.taxonomy.tags.is_empty());
    }

    /// Verifies parsing empty TOML returns default config.
    #[test]
    fn test_parse_empty_toml() {
        let config = TestCatalogConfig::from_toml("").unwrap();
        assert_eq!(config, TestCatalogConfig::default());
    }

    /// Verifies parsing minimal config with only toolchain.channel.
    #[test]
    fn test_parse_minimal_config() {
        let toml = r#"
[toolchain]
channel = "nightly"
"#;
        let config = TestCatalogConfig::from_toml(toml).unwrap();
        assert_eq!(config.toolchain.channel, Some("nightly".to_string()));
        assert!(config.paths.yaml_tests.is_none());
    }

    /// Verifies parsing full config with all sections.
    #[test]
    fn test_parse_full_config() {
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
        assert_eq!(
            config.toolchain.channel,
            Some("nightly-2024-01-01".to_string())
        );
        assert_eq!(config.paths.yaml_tests, Some("tests/catalog".to_string()));
        assert_eq!(
            config.paths.yaml_patterns,
            Some(vec!["**/*.yml".to_string(), "**/*.yaml".to_string()])
        );
        assert_eq!(config.defaults.warnings_as_errors, Some(false));
        assert_eq!(config.defaults.output_format, Some("table".to_string()));
    }

    /// Verifies unknown fields in config are rejected.
    #[test]
    fn test_unknown_field_rejected() {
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

    /// Verifies unknown sections in config are rejected.
    #[test]
    fn test_unknown_section_rejected() {
        let toml = r#"
[unknown_section]
key = "value"
"#;
        let result = TestCatalogConfig::from_toml(toml);
        assert!(result.is_err());
    }

    /// Verifies yaml_tests_dir defaults to tests/catalog.
    #[test]
    fn test_yaml_tests_dir_default() {
        let config = TestCatalogConfig::default();
        assert_eq!(config.yaml_tests_dir(), "tests/catalog");
    }

    /// Verifies yaml_tests_dir uses configured path.
    #[test]
    fn test_yaml_tests_dir_configured() {
        let mut config = TestCatalogConfig::default();
        config.paths.yaml_tests = Some("custom/path".to_string());
        assert_eq!(config.yaml_tests_dir(), "custom/path");
    }

    /// Verifies yaml_patterns defaults to yml and yaml extensions.
    #[test]
    fn test_yaml_patterns_default() {
        let config = TestCatalogConfig::default();
        let patterns = config.yaml_patterns();
        assert_eq!(patterns, vec!["**/*.yml", "**/*.yaml"]);
    }

    /// Verifies yaml_patterns uses configured patterns.
    #[test]
    fn test_yaml_patterns_configured() {
        let mut config = TestCatalogConfig::default();
        config.paths.yaml_patterns = Some(vec!["*.yml".to_string()]);
        let patterns = config.yaml_patterns();
        assert_eq!(patterns, vec!["*.yml"]);
    }

    /// Verifies warnings_as_errors defaults to false.
    #[test]
    fn test_warnings_as_errors_default() {
        let config = TestCatalogConfig::default();
        assert!(!config.warnings_as_errors());
    }

    /// Verifies warnings_as_errors uses configured value.
    #[test]
    fn test_warnings_as_errors_configured() {
        let mut config = TestCatalogConfig::default();
        config.defaults.warnings_as_errors = Some(true);
        assert!(config.warnings_as_errors());
    }

    /// Verifies toolchain_channel defaults to None.
    #[test]
    fn test_toolchain_channel_none_by_default() {
        let config = TestCatalogConfig::default();
        assert!(config.toolchain_channel().is_none());
    }

    /// Verifies toolchain_channel uses configured channel.
    #[test]
    fn test_toolchain_channel_configured() {
        let mut config = TestCatalogConfig::default();
        config.toolchain.channel = Some("nightly-2024-06-01".to_string());
        assert_eq!(config.toolchain_channel(), Some("nightly-2024-06-01"));
    }

    /// Verifies config serializes and deserializes correctly.
    #[test]
    fn test_to_toml_roundtrip() {
        let toml = r#"
[toolchain]
channel = "nightly-2024-01-01"

[paths]
yaml_tests = "tests/catalog"
yaml_patterns = ["**/*.yml", "**/*.yaml"]

[defaults]
warnings_as_errors = true
output_format = "json"
"#;
        let config = TestCatalogConfig::from_toml(toml).unwrap();
        let serialized = config.to_toml().unwrap();
        let reparsed = TestCatalogConfig::from_toml(&serialized).unwrap();
        assert_eq!(config, reparsed);
    }

    // =========================================================================
    // Taxonomy Configuration Tests
    // =========================================================================

    /// Verifies taxonomy tags are parsed from config.
    #[test]
    fn test_parse_taxonomy_config() {
        let toml = r#"
[taxonomy]
tags = ["unit", "integration", "smoke", "slow", "database"]
"#;
        let config = TestCatalogConfig::from_toml(toml).unwrap();
        assert_eq!(
            config.taxonomy.tags,
            vec!["unit", "integration", "smoke", "slow", "database"]
        );
    }

    /// Verifies empty taxonomy tags array is allowed.
    #[test]
    fn test_parse_taxonomy_empty_tags() {
        let toml = r#"
[taxonomy]
tags = []
"#;
        let config = TestCatalogConfig::from_toml(toml).unwrap();
        assert!(config.taxonomy.tags.is_empty());
    }

    /// Verifies has_taxonomy returns true when tags defined.
    #[test]
    fn test_has_taxonomy_with_tags() {
        let mut config = TestCatalogConfig::default();
        config.taxonomy.tags = vec!["unit".to_string(), "integration".to_string()];
        assert!(config.has_taxonomy());
    }

    /// Verifies has_taxonomy returns false when no tags defined.
    #[test]
    fn test_has_taxonomy_without_tags() {
        let config = TestCatalogConfig::default();
        assert!(!config.has_taxonomy());
    }

    /// Verifies taxonomy_tags returns configured tags.
    #[test]
    fn test_taxonomy_tags_accessor() {
        let mut config = TestCatalogConfig::default();
        config.taxonomy.tags = vec!["unit".to_string(), "smoke".to_string()];
        assert_eq!(config.taxonomy_tags(), &["unit", "smoke"]);
    }

    /// Verifies require_known_tags defaults to false.
    #[test]
    fn test_require_known_tags_default() {
        let config = TestCatalogConfig::default();
        assert!(!config.require_known_tags());
    }

    /// Verifies require_known_tags uses configured value.
    #[test]
    fn test_require_known_tags_configured() {
        let mut config = TestCatalogConfig::default();
        config.defaults.require_known_tags = Some(true);
        assert!(config.require_known_tags());
    }

    /// Verifies require_tags defaults to false.
    #[test]
    fn test_require_tags_default() {
        let config = TestCatalogConfig::default();
        assert!(!config.require_tags());
    }

    /// Verifies require_tags uses configured value.
    #[test]
    fn test_require_tags_configured() {
        let mut config = TestCatalogConfig::default();
        config.defaults.require_tags = Some(true);
        assert!(config.require_tags());
    }

    /// Verifies parsing full config with taxonomy section.
    #[test]
    fn test_parse_full_config_with_taxonomy() {
        let toml = r#"
[toolchain]
channel = "nightly-2024-01-01"

[paths]
yaml_tests = "tests/catalog"
yaml_patterns = ["**/*.yml"]

[defaults]
warnings_as_errors = true
output_format = "json"
require_known_tags = true
require_tags = true

[taxonomy]
tags = ["unit", "integration", "smoke"]
"#;
        let config = TestCatalogConfig::from_toml(toml).unwrap();

        assert_eq!(
            config.toolchain.channel,
            Some("nightly-2024-01-01".to_string())
        );
        assert_eq!(config.defaults.require_known_tags, Some(true));
        assert_eq!(config.defaults.require_tags, Some(true));
        assert_eq!(config.taxonomy.tags, vec!["unit", "integration", "smoke"]);
        assert!(config.require_known_tags());
        assert!(config.require_tags());
        assert!(config.has_taxonomy());
    }

    /// Verifies unknown fields in taxonomy section are rejected.
    #[test]
    fn test_taxonomy_unknown_field_rejected() {
        let toml = r#"
[taxonomy]
tags = ["unit"]
unknown_field = "value"
"#;
        let result = TestCatalogConfig::from_toml(toml);
        assert!(result.is_err());
    }

    /// Verifies config with taxonomy roundtrips through TOML serialization.
    #[test]
    fn test_to_toml_roundtrip_with_taxonomy() {
        let toml = r#"
[toolchain]
channel = "nightly-2024-01-01"

[defaults]
require_known_tags = true
require_tags = true

[taxonomy]
tags = ["unit", "integration", "smoke"]
"#;
        let config = TestCatalogConfig::from_toml(toml).unwrap();
        let serialized = config.to_toml().unwrap();
        let reparsed = TestCatalogConfig::from_toml(&serialized).unwrap();
        assert_eq!(config, reparsed);
    }
}
