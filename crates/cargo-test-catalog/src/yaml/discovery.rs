// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! YAML test discovery for external test definitions.
//!
//! This module provides functionality to discover and parse YAML test definition files
//! from a directory tree. It supports:
//!
//! - Default discovery path: `tests/catalog/**/*.yml` and `tests/catalog/**/*.yaml`
//! - Custom paths via CLI configuration
//! - Recursive glob matching for nested directories
//! - Deterministic ordering by sorting tests by ID
//! - Discovery statistics (files found, tests parsed)
//! - Global ID uniqueness validation across all discovered files
//!
//! # Example
//!
//! ```no_run
//! use std::path::PathBuf;
//! use cargo_test_catalog::yaml::discovery::{DiscoveryConfig, discover_yaml_tests};
//!
//! // Use default configuration
//! let config = DiscoveryConfig::default_for_project(PathBuf::from("./my-project"));
//! let result = discover_yaml_tests(&config)?;
//!
//! println!("Found {} YAML files", result.files_found);
//! println!("Parsed {} tests", result.tests_parsed);
//!
//! for test in &result.tests {
//!     println!("  - {}: {}", test.id, test.description);
//! }
//! # Ok::<(), cargo_test_catalog::yaml::YamlValidationError>(())
//! ```

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use glob::glob;

use super::{ExternalTestDefinition, YamlValidationError, parse_yaml_file};

/// Default glob patterns for discovering YAML test files.
///
/// These patterns are applied relative to the search root (typically `tests/catalog/`):
/// - `**/*.yml` - Matches any `.yml` file in any subdirectory
/// - `**/*.yaml` - Matches any `.yaml` file in any subdirectory
pub const DEFAULT_YAML_PATTERNS: &[&str] = &["**/*.yml", "**/*.yaml"];

/// Default subdirectory under project root for YAML test files.
///
/// YAML test definition files are expected to be located in `tests/catalog/`
/// relative to the project root. This follows Rust conventions where test
/// fixtures and configuration live under the `tests/` directory.
pub const DEFAULT_YAML_SUBDIR: &str = "tests/catalog";

/// Configuration for YAML test discovery.
///
/// This struct specifies where to search for YAML test files and what glob
/// patterns to use. It supports both default conventions and custom paths
/// for flexibility.
///
/// # Default Behavior
///
/// By default, discovery searches for `*.yml` and `*.yaml` files recursively
/// under `{project_root}/tests/catalog/`.
///
/// # Custom Paths
///
/// For projects with non-standard layouts, custom search roots and glob patterns
/// can be specified.
///
/// # Example
///
/// ```rust
/// use std::path::PathBuf;
/// use cargo_test_catalog::yaml::discovery::DiscoveryConfig;
///
/// // Default configuration for a project
/// let default_config = DiscoveryConfig::default_for_project(PathBuf::from("./my-project"));
///
/// // Custom configuration
/// let custom_config = DiscoveryConfig {
///     search_root: PathBuf::from("./custom/test-definitions"),
///     patterns: vec!["**/*.test.yml".to_string()],
/// };
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveryConfig {
    /// Root directory for YAML file search.
    ///
    /// Glob patterns are applied relative to this directory.
    /// For default configuration, this is `{project_root}/tests/catalog`.
    pub search_root: PathBuf,

    /// Glob patterns for YAML files.
    ///
    /// Default patterns: `["**/*.yml", "**/*.yaml"]`
    ///
    /// Patterns are applied relative to `search_root`. Common patterns include:
    /// - `**/*.yml` - All `.yml` files in any subdirectory
    /// - `*.yaml` - Only `.yaml` files in the root (no recursion)
    /// - `**/smoke-*.yml` - All smoke test files
    pub patterns: Vec<String>,
}

impl DiscoveryConfig {
    /// Create a default configuration for a project.
    ///
    /// Uses the conventional `tests/catalog/` subdirectory and default patterns.
    ///
    /// # Arguments
    ///
    /// * `project_root` - The root directory of the project.
    ///
    /// # Example
    ///
    /// ```rust
    /// use std::path::PathBuf;
    /// use cargo_test_catalog::yaml::discovery::DiscoveryConfig;
    ///
    /// let config = DiscoveryConfig::default_for_project(PathBuf::from("./my-project"));
    /// assert!(config.search_root.ends_with("tests/catalog"));
    /// assert_eq!(config.patterns, vec!["**/*.yml", "**/*.yaml"]);
    /// ```
    pub fn default_for_project(project_root: PathBuf) -> Self {
        Self {
            search_root: project_root.join(DEFAULT_YAML_SUBDIR),
            patterns: DEFAULT_YAML_PATTERNS.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// Create a configuration with a custom search root and default patterns.
    ///
    /// # Arguments
    ///
    /// * `search_root` - Custom directory to search for YAML files.
    ///
    /// # Example
    ///
    /// ```rust
    /// use std::path::PathBuf;
    /// use cargo_test_catalog::yaml::discovery::DiscoveryConfig;
    ///
    /// let config = DiscoveryConfig::with_search_root(PathBuf::from("./custom/tests"));
    /// assert_eq!(config.patterns, vec!["**/*.yml", "**/*.yaml"]);
    /// ```
    pub fn with_search_root(search_root: PathBuf) -> Self {
        Self {
            search_root,
            patterns: DEFAULT_YAML_PATTERNS.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// Create a configuration with custom search root and patterns.
    ///
    /// # Arguments
    ///
    /// * `search_root` - Directory to search for YAML files.
    /// * `patterns` - Glob patterns to match files.
    ///
    /// # Example
    ///
    /// ```rust
    /// use std::path::PathBuf;
    /// use cargo_test_catalog::yaml::discovery::DiscoveryConfig;
    ///
    /// let config = DiscoveryConfig::with_custom_patterns(
    ///     PathBuf::from("./tests"),
    ///     vec!["integration/**/*.yml".to_string()],
    /// );
    /// ```
    pub fn with_custom_patterns(search_root: PathBuf, patterns: Vec<String>) -> Self {
        Self {
            search_root,
            patterns,
        }
    }
}

/// Result of YAML test discovery.
///
/// Contains all discovered and validated tests along with statistics about
/// the discovery process. Tests are sorted by ID for deterministic ordering.
///
/// # Statistics
///
/// The result includes:
/// - `files_found` - Total YAML files matching the glob patterns
/// - `tests_parsed` - Total tests successfully parsed from all files
/// - `warnings` - Any non-fatal issues encountered during parsing
///
/// # Test Sources
///
/// The `test_sources` map tracks which file each test came from. This is
/// useful for error reporting and debugging when tests fail validation.
#[derive(Debug, Clone)]
pub struct DiscoveryResult {
    /// All discovered and parsed tests, sorted by ID.
    ///
    /// Tests are sorted alphabetically by their `id` field for deterministic
    /// ordering, ensuring consistent behavior across runs and platforms.
    pub tests: Vec<ExternalTestDefinition>,

    /// Number of YAML files found matching the glob patterns.
    ///
    /// This count includes all files that matched, even those that may have
    /// contained no tests or had parse errors.
    pub files_found: usize,

    /// Number of tests successfully parsed.
    ///
    /// This equals `tests.len()` after successful discovery.
    pub tests_parsed: usize,

    /// Any warnings encountered during parsing.
    ///
    /// Warnings are non-fatal issues like invalid tag formats that don't
    /// prevent the test from being included in the catalog.
    pub warnings: Vec<String>,

    /// Source file for each test (for error reporting).
    ///
    /// Maps test ID to the file path where it was defined. Useful for
    /// reporting duplicate ID errors with context about both locations.
    pub test_sources: HashMap<String, PathBuf>,
}

impl DiscoveryResult {
    /// Create an empty discovery result.
    fn new() -> Self {
        Self {
            tests: Vec::new(),
            files_found: 0,
            tests_parsed: 0,
            warnings: Vec::new(),
            test_sources: HashMap::new(),
        }
    }

    /// Get statistics summary as a formatted string.
    ///
    /// # Example Output
    ///
    /// ```text
    /// Discovered 12 tests from 3 files (2 warnings)
    /// ```
    pub fn summary(&self) -> String {
        let warning_suffix = if self.warnings.is_empty() {
            String::new()
        } else {
            format!(
                " ({} warning{})",
                self.warnings.len(),
                if self.warnings.len() == 1 { "" } else { "s" }
            )
        };

        format!(
            "Discovered {} test{} from {} file{}{}",
            self.tests_parsed,
            if self.tests_parsed == 1 { "" } else { "s" },
            self.files_found,
            if self.files_found == 1 { "" } else { "s" },
            warning_suffix
        )
    }
}

/// Discover YAML test files and parse them.
///
/// This function:
/// 1. Expands glob patterns relative to the search root
/// 2. Parses each discovered YAML file
/// 3. Validates global ID uniqueness across all files
/// 4. Sorts tests by ID for deterministic ordering
/// 5. Returns statistics about the discovery process
///
/// # Arguments
///
/// * `config` - Discovery configuration specifying where to search.
///
/// # Returns
///
/// A `Result` containing the discovery result or an error if:
/// - Glob pattern expansion fails
/// - A YAML file fails to parse
/// - Duplicate test IDs are found across files
///
/// # Errors
///
/// Returns `YamlValidationError` for:
/// - Invalid glob patterns
/// - YAML parse failures
/// - Duplicate test IDs across different files
///
/// # Example
///
/// ```no_run
/// use std::path::PathBuf;
/// use cargo_test_catalog::yaml::discovery::{DiscoveryConfig, discover_yaml_tests};
///
/// let config = DiscoveryConfig::default_for_project(PathBuf::from("."));
/// let result = discover_yaml_tests(&config)?;
///
/// println!("{}", result.summary());
/// # Ok::<(), cargo_test_catalog::yaml::YamlValidationError>(())
/// ```
pub fn discover_yaml_tests(
    config: &DiscoveryConfig,
) -> Result<DiscoveryResult, YamlValidationError> {
    let mut result = DiscoveryResult::new();

    // If the search root doesn't exist, return empty result (not an error)
    // This allows projects without YAML tests to work correctly
    if !config.search_root.exists() {
        return Ok(result);
    }

    // Collect all matching files across all patterns
    let mut yaml_files: Vec<PathBuf> = Vec::new();

    for pattern in &config.patterns {
        // Construct the full glob pattern by joining search root with pattern
        let full_pattern = config.search_root.join(pattern);
        let pattern_str = full_pattern.to_string_lossy();

        // Expand the glob pattern
        let entries = glob(&pattern_str).map_err(|e| YamlValidationError {
            message: format!("invalid glob pattern '{}': {}", pattern, e),
            context: Some("glob".to_string()),
        })?;

        // Collect matching paths, handling any I/O errors
        for entry in entries {
            match entry {
                Ok(path) => {
                    if path.is_file() && !yaml_files.contains(&path) {
                        yaml_files.push(path);
                    }
                }
                Err(e) => {
                    result.warnings.push(format!(
                        "Failed to access file matching pattern '{}': {}",
                        pattern, e
                    ));
                }
            }
        }
    }

    // Sort files for deterministic processing order
    yaml_files.sort();

    result.files_found = yaml_files.len();

    // Parse each YAML file
    for yaml_path in &yaml_files {
        match parse_yaml_file(yaml_path) {
            Ok(parse_result) => {
                // Add any warnings from this file
                for warning in &parse_result.warnings {
                    result.warnings.push(format!("{}: {}", yaml_path.display(), warning));
                }

                // Add tests from this file, checking for global ID uniqueness
                for test in parse_result.file.tests {
                    // Check if this ID was already seen in a different file
                    if let Some(existing_path) = result.test_sources.get(&test.id) {
                        return Err(YamlValidationError {
                            message: format!(
                                "duplicate test id '{}' found in multiple files:\n  - {}\n  - {}",
                                test.id,
                                existing_path.display(),
                                yaml_path.display()
                            ),
                            context: Some(format!("tests[{}].id", test.id)),
                        });
                    }

                    result.test_sources.insert(test.id.clone(), yaml_path.clone());
                    result.tests.push(test);
                }
            }
            Err(e) => {
                return Err(YamlValidationError {
                    message: format!("failed to parse YAML file: {}", e.message),
                    context: Some(yaml_path.display().to_string()),
                });
            }
        }
    }

    // Sort tests by ID for deterministic ordering
    result.tests.sort_by(|a, b| a.id.cmp(&b.id));

    // Update statistics
    result.tests_parsed = result.tests.len();

    Ok(result)
}

/// Discover YAML tests from a single file.
///
/// This is a convenience function for parsing a single YAML file with full
/// validation. It's useful when you know the exact file path rather than
/// needing glob discovery.
///
/// # Arguments
///
/// * `path` - Path to the YAML file.
///
/// # Returns
///
/// A vector of test definitions sorted by ID, or an error if parsing fails.
///
/// # Example
///
/// ```no_run
/// use std::path::Path;
/// use cargo_test_catalog::yaml::discovery::discover_yaml_tests_from_file;
///
/// let tests = discover_yaml_tests_from_file(Path::new("./tests/catalog/smoke.yml"))?;
/// for test in &tests {
///     println!("{}: {}", test.id, test.description);
/// }
/// # Ok::<(), cargo_test_catalog::yaml::YamlValidationError>(())
/// ```
pub fn discover_yaml_tests_from_file(
    path: &Path,
) -> Result<Vec<ExternalTestDefinition>, YamlValidationError> {
    let parse_result = parse_yaml_file(path)?;

    let mut tests = parse_result.file.tests;

    // Merge default_env into each test's env.
    // Per-test env values take precedence over default_env values.
    if !parse_result.file.default_env.is_empty() {
        for test in &mut tests {
            for (key, value) in &parse_result.file.default_env {
                test.env.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
    }

    tests.sort_by(|a, b| a.id.cmp(&b.id));

    Ok(tests)
}

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // DiscoveryConfig tests
    // =========================================================================

    /// Verifies default_for_project sets tests/catalog path.
    #[test]
    fn test_discovery_config_default_for_project() {
        let config = DiscoveryConfig::default_for_project(PathBuf::from("/home/user/project"));

        assert_eq!(
            config.search_root,
            PathBuf::from("/home/user/project/tests/catalog")
        );
        assert_eq!(config.patterns, vec!["**/*.yml", "**/*.yaml"]);
    }

    /// Verifies with_search_root uses default patterns.
    #[test]
    fn test_discovery_config_with_search_root() {
        let config = DiscoveryConfig::with_search_root(PathBuf::from("/custom/path"));

        assert_eq!(config.search_root, PathBuf::from("/custom/path"));
        assert_eq!(config.patterns, vec!["**/*.yml", "**/*.yaml"]);
    }

    /// Verifies with_custom_patterns uses provided patterns.
    #[test]
    fn test_discovery_config_with_custom_patterns() {
        let config = DiscoveryConfig::with_custom_patterns(
            PathBuf::from("/custom/path"),
            vec!["smoke/*.yml".to_string()],
        );

        assert_eq!(config.search_root, PathBuf::from("/custom/path"));
        assert_eq!(config.patterns, vec!["smoke/*.yml"]);
    }

    // =========================================================================
    // DiscoveryResult tests
    // =========================================================================

    /// Verifies singular form for one test/file.
    #[test]
    fn test_discovery_result_summary_singular() {
        let mut result = DiscoveryResult::new();
        result.files_found = 1;
        result.tests_parsed = 1;

        assert_eq!(result.summary(), "Discovered 1 test from 1 file");
    }

    /// Verifies plural form for multiple tests/files.
    #[test]
    fn test_discovery_result_summary_plural() {
        let mut result = DiscoveryResult::new();
        result.files_found = 3;
        result.tests_parsed = 12;

        assert_eq!(result.summary(), "Discovered 12 tests from 3 files");
    }

    /// Verifies warnings count in summary.
    #[test]
    fn test_discovery_result_summary_with_warnings() {
        let mut result = DiscoveryResult::new();
        result.files_found = 2;
        result.tests_parsed = 5;
        result.warnings.push("warning 1".to_string());
        result.warnings.push("warning 2".to_string());

        assert_eq!(
            result.summary(),
            "Discovered 5 tests from 2 files (2 warnings)"
        );
    }

    /// Verifies singular warning in summary.
    #[test]
    fn test_discovery_result_summary_single_warning() {
        let mut result = DiscoveryResult::new();
        result.files_found = 1;
        result.tests_parsed = 1;
        result.warnings.push("warning".to_string());

        assert_eq!(
            result.summary(),
            "Discovered 1 test from 1 file (1 warning)"
        );
    }

    // =========================================================================
    // discover_yaml_tests tests
    // =========================================================================

    /// Verifies nonexistent directory returns empty result.
    #[test]
    fn test_discover_nonexistent_directory_returns_empty() {
        let config = DiscoveryConfig::with_search_root(PathBuf::from(
            "/nonexistent/path/that/definitely/does/not/exist",
        ));

        let result = discover_yaml_tests(&config).expect("should succeed with empty result");

        assert_eq!(result.files_found, 0);
        assert_eq!(result.tests_parsed, 0);
        assert!(result.tests.is_empty());
    }

    // =========================================================================
    // default_env merging tests
    // =========================================================================

    /// Verifies that default_env is merged into each test's env.
    #[test]
    fn test_default_env_merged_into_tests() {
        use std::io::Write;
        use tempfile::TempDir;

        let temp = TempDir::new().unwrap();
        let yaml_path = temp.path().join("test.yml");

        let yaml_content = r#"
schema_version: 1
default_env:
  GLOBAL_VAR: "global_value"
  OVERRIDE_VAR: "default"
tests:
  - id: test_no_env
    description: Test without env
    command: echo
  - id: test_with_env
    description: Test with env
    command: echo
    env:
      LOCAL_VAR: "local_value"
      OVERRIDE_VAR: "overridden"
"#;

        std::fs::File::create(&yaml_path)
            .unwrap()
            .write_all(yaml_content.as_bytes())
            .unwrap();

        let tests = discover_yaml_tests_from_file(&yaml_path).unwrap();

        assert_eq!(tests.len(), 2);

        // Test without env should have default_env values
        let test_no_env = tests.iter().find(|t| t.id == "test_no_env").unwrap();
        assert_eq!(
            test_no_env.env.get("GLOBAL_VAR"),
            Some(&"global_value".to_string())
        );
        assert_eq!(
            test_no_env.env.get("OVERRIDE_VAR"),
            Some(&"default".to_string())
        );

        // Test with env should have both default_env and local env, with local taking precedence
        let test_with_env = tests.iter().find(|t| t.id == "test_with_env").unwrap();
        assert_eq!(
            test_with_env.env.get("GLOBAL_VAR"),
            Some(&"global_value".to_string())
        );
        assert_eq!(
            test_with_env.env.get("LOCAL_VAR"),
            Some(&"local_value".to_string())
        );
        // Per-test env should override default_env
        assert_eq!(
            test_with_env.env.get("OVERRIDE_VAR"),
            Some(&"overridden".to_string())
        );
    }

    /// Verifies that empty default_env does not affect tests.
    #[test]
    fn test_empty_default_env_no_effect() {
        use std::io::Write;
        use tempfile::TempDir;

        let temp = TempDir::new().unwrap();
        let yaml_path = temp.path().join("test.yml");

        let yaml_content = r#"
schema_version: 1
tests:
  - id: test_only
    description: Test without default_env
    command: echo
    env:
      MY_VAR: "value"
"#;

        std::fs::File::create(&yaml_path)
            .unwrap()
            .write_all(yaml_content.as_bytes())
            .unwrap();

        let tests = discover_yaml_tests_from_file(&yaml_path).unwrap();

        assert_eq!(tests.len(), 1);
        let test = &tests[0];
        assert_eq!(test.env.len(), 1);
        assert_eq!(test.env.get("MY_VAR"), Some(&"value".to_string()));
    }
}
