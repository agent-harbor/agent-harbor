// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! YAML schema types for external test definitions.
//!
//! This module provides types for parsing external test definitions from YAML files.
//! External tests are tests that are not discovered through source parsing, but are defined
//! in YAML files alongside the codebase. This allows teams to define integration tests,
//! end-to-end tests, or any command-based tests in a declarative format.
//!
//! # Schema Version
//!
//! The current schema version is 1. Files must specify `schema_version: 1` at the root.
//! Future schema versions may add new fields while maintaining backward compatibility.
//!
//! # YAML File Structure
//!
//! ```yaml
//! schema_version: 1
//! tests:
//!   - id: db_migration
//!     description: Verify database migrations run successfully
//!     command: ./scripts/test-migration.sh
//!     tags:
//!       - database
//!       - slow
//!     timeout: 5m
//!
//!   - id: api_smoke
//!     description: Basic API health check
//!     command: curl
//!     args: ["-f", "http://localhost:8080/health"]
//!     expected_exit: 0
//! ```
//!
//! # Required Fields
//!
//! - `id` - Unique identifier for the test (used in catalog ID as `ext/<id>`)
//! - `description` - Human-readable description of what the test verifies
//! - `command` - The command to execute
//!
//! # Optional Fields
//!
//! - `name` - Display name (defaults to id)
//! - `args` - Command arguments as a list of strings
//! - `tags` - Classification tags (must follow slug format)
//! - `cwd` - Working directory for command execution
//! - `env` - Environment variables as key-value pairs
//! - `timeout` - Timeout duration (e.g., "30s", "5m", "1h30m")
//! - `expected_exit` - Expected exit code (defaults to 0)
//! - `owner` - Test owner (team or individual)
//! - `ticket` - Associated ticket/issue ID
//! - `platform` - Platform requirements (e.g., "linux", "macos", "windows")
//! - `requires` - List of requirements (e.g., ["docker", "postgres"])
//! - `serial_group` - Group name for tests that cannot run in parallel
//! - `exclusive` - If true, test runs alone (no other tests in parallel)
//! - `max_parallel` - Maximum parallel instances of this test
//!
//! # ID Format
//!
//! External test IDs in the catalog follow the format: `ext/<id>`
//!
//! This distinguishes them from source-discovered tests which use the format:
//! `{package}/{target_kind}:{target_name}::{path}`
//!
//! # Timeout Format
//!
//! Timeouts support human-readable duration strings:
//! - Seconds: "30s", "120s"
//! - Minutes: "5m", "10m"
//! - Hours: "1h", "2h"
//! - Combined: "1h30m", "2h15m30s"
//!
//! # Example Usage
//!
//! ```rust
//! use cargo_test_catalog::yaml::{ExternalTestFile, parse_yaml_file};
//!
//! let yaml = r#"
//! schema_version: 1
//! tests:
//!   - id: smoke_test
//!     description: Basic smoke test
//!     command: ./test.sh
//!     timeout: 30s
//! "#;
//!
//! let file: ExternalTestFile = serde_yaml::from_str(yaml).unwrap();
//! assert_eq!(file.schema_version, 1);
//! assert_eq!(file.tests.len(), 1);
//! assert_eq!(file.tests[0].id, "smoke_test");
//! ```

pub mod discovery;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::directives::validate_tag_slug;

// Re-export key discovery types for convenience
pub use discovery::{
    DEFAULT_YAML_PATTERNS, DEFAULT_YAML_SUBDIR, DiscoveryConfig, DiscoveryResult,
    discover_yaml_tests, discover_yaml_tests_from_file,
};

/// Current schema version for external test YAML files.
///
/// This version is checked during parsing to ensure compatibility.
/// Files with a different schema version will fail validation.
pub const YAML_SCHEMA_VERSION: u32 = 1;

/// Root structure of a YAML test file.
///
/// This struct represents the top-level structure of an external test definition file.
/// It contains the schema version and a list of test definitions.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::yaml::ExternalTestFile;
///
/// let yaml = r#"
/// schema_version: 1
/// tests:
///   - id: my_test
///     description: A simple test
///     command: echo
///     args: ["hello"]
/// "#;
///
/// let file: ExternalTestFile = serde_yaml::from_str(yaml).unwrap();
/// assert_eq!(file.schema_version, 1);
/// assert_eq!(file.tests.len(), 1);
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ExternalTestFile {
    /// Schema version for forward compatibility.
    ///
    /// Must be 1 for the current schema. Files with a different version
    /// will fail validation during parsing.
    pub schema_version: u32,

    /// Default environment variables for all tests in this file.
    ///
    /// These variables are merged with each test's individual `env` settings.
    /// Per-test `env` values take precedence over `default_env` values.
    ///
    /// Example: `{"AH_ENABLE_AGENTHARBORFS_PROVIDER": "1"}`
    #[serde(default)]
    pub default_env: HashMap<String, String>,

    /// List of test definitions in this file.
    ///
    /// Each test definition specifies a command to run and its metadata.
    pub tests: Vec<ExternalTestDefinition>,
}

/// External test definition from YAML files.
///
/// This struct represents a single test definition that specifies a command to execute
/// along with its metadata. External tests are typically used for integration tests,
/// end-to-end tests, or any tests that run external scripts or commands.
///
/// # Required Fields
///
/// - `id` - Unique identifier (used in catalog as `ext/<id>`)
/// - `description` - Human-readable description of what the test verifies
/// - `command` - The command to execute
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::yaml::ExternalTestDefinition;
///
/// let yaml = r#"
/// id: api_health
/// description: Check API health endpoint
/// command: curl
/// args: ["-f", "http://localhost:8080/health"]
/// timeout: 30s
/// expected_exit: 0
/// tags:
///   - api
///   - smoke
/// "#;
///
/// let test: ExternalTestDefinition = serde_yaml::from_str(yaml).unwrap();
/// assert_eq!(test.id, "api_health");
/// assert_eq!(test.command, "curl");
/// assert_eq!(test.args, vec!["-f", "http://localhost:8080/health"]);
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ExternalTestDefinition {
    /// Unique identifier for this test.
    ///
    /// This ID is used to construct the catalog ID as `ext/<id>`.
    /// It should be unique within the test catalog and follow a consistent
    /// naming convention (e.g., snake_case).
    ///
    /// Example: `"db_migration"`, `"api_smoke"`
    pub id: String,

    /// Human-readable description of what this test verifies.
    ///
    /// This description is displayed in test reports and helps developers
    /// understand the purpose of the test.
    ///
    /// Example: `"Verify database migrations run successfully"`
    pub description: String,

    /// The command to execute.
    ///
    /// This can be a path to a script, a binary name in PATH, or a full command.
    /// Arguments should be specified separately in the `args` field.
    ///
    /// Example: `"./scripts/test-migration.sh"`, `"curl"`, `"cargo"`
    pub command: String,

    /// Display name for the test.
    ///
    /// If not specified, defaults to the `id` field.
    /// This name is used in test reports and UI displays.
    #[serde(default)]
    pub name: Option<String>,

    /// Command arguments.
    ///
    /// Arguments are passed to the command in order.
    /// Each argument is a separate string element.
    ///
    /// Example: `["-f", "http://localhost:8080/health"]`
    #[serde(default)]
    pub args: Vec<String>,

    /// Classification tags.
    ///
    /// Tags are used for filtering and categorizing tests.
    /// They must follow the slug format (lowercase letters, digits,
    /// underscores, hyphens; max 32 chars).
    ///
    /// Example: `["smoke", "database", "slow"]`
    #[serde(default)]
    pub tags: Vec<String>,

    /// Working directory for command execution.
    ///
    /// If specified, the command will be executed with this as the
    /// current working directory. Relative paths are resolved from
    /// the location of the YAML file.
    ///
    /// Example: `"./tests/integration"`
    #[serde(default)]
    pub cwd: Option<String>,

    /// Environment variables for command execution.
    ///
    /// These variables are set in addition to the inherited environment.
    /// They can override existing variables.
    ///
    /// Example: `{"DATABASE_URL": "postgres://localhost/test"}`
    #[serde(default)]
    pub env: HashMap<String, String>,

    /// Timeout duration for the test.
    ///
    /// Supports human-readable duration strings:
    /// - Seconds: "30s", "120s"
    /// - Minutes: "5m", "10m"
    /// - Hours: "1h", "2h"
    /// - Combined: "1h30m", "2h15m30s"
    ///
    /// If not specified, a default timeout may be applied by the test runner.
    ///
    /// Example: `"5m"`, `"1h30m"`
    #[serde(default)]
    pub timeout: Option<String>,

    /// Expected exit code.
    ///
    /// The test passes if the command exits with this code.
    /// If not specified, defaults to 0 (success).
    ///
    /// Example: `0` (success), `1` (failure expected)
    #[serde(default)]
    pub expected_exit: Option<i32>,

    /// Test owner (team or individual).
    ///
    /// Identifies who is responsible for maintaining this test.
    /// Useful for routing test failures to the right team.
    ///
    /// Example: `"platform-team"`, `"john.doe"`
    #[serde(default)]
    pub owner: Option<String>,

    /// Associated ticket/issue ID.
    ///
    /// Links the test to a tracking ticket or issue.
    /// Can be a JIRA ticket, GitHub issue, or any other reference.
    ///
    /// Example: `"JIRA-1234"`, `"GH-567"`
    #[serde(default)]
    pub ticket: Option<String>,

    /// Platform requirements.
    ///
    /// Specifies which platforms this test can run on.
    /// If not specified, the test is assumed to run on all platforms.
    /// The external harness marks tests as ignored when the platform
    /// does not match the current operating system.
    ///
    /// Common values: `"linux"`, `"macos"`, `"windows"`, `"unix"` (Linux + macOS)
    #[serde(default)]
    pub platform: Option<String>,

    /// List of requirements for this test.
    ///
    /// Specifies external dependencies or conditions that must be met
    /// before the test can run. The test runner can use these to skip
    /// tests when requirements are not available.
    ///
    /// Example: `["docker", "postgres", "redis"]`
    #[serde(default)]
    pub requires: Vec<String>,

    // === CI Skip Control ===
    /// Reason to skip this test in CI environments.
    ///
    /// When set and the `CI` environment variable is present, the test is
    /// skipped instead of executed. The reason string is recorded via the
    /// `ci-skip-tracker` crate so it appears in the PR skipped-tests report.
    ///
    /// Use this for tests that require infrastructure not available in CI
    /// (e.g., FUSE daemons, privileged namespaces, external services).
    ///
    /// Example: `"AgentHarborFS FUSE daemon not available in CI"`
    #[serde(default)]
    pub skip_in_ci: Option<String>,

    // === Concurrency Control Fields ===
    /// Serial group name for tests that cannot run in parallel.
    ///
    /// Tests in the same serial group will run sequentially, not in parallel.
    /// This is useful for tests that share resources and would conflict.
    ///
    /// Example: `"database"` - all database tests run one at a time
    #[serde(default)]
    pub serial_group: Option<String>,

    /// If true, this test runs exclusively (no other tests in parallel).
    ///
    /// When a test is marked exclusive, the test runner will ensure no
    /// other tests run at the same time. This is a stronger constraint
    /// than serial_group.
    ///
    /// Default: false
    #[serde(default)]
    pub exclusive: bool,

    /// Maximum parallel instances of this test.
    ///
    /// If set, limits how many instances of this specific test can run
    /// in parallel. This is useful for tests that consume significant
    /// resources (memory, CPU, network ports).
    ///
    /// Example: `1` - only one instance at a time
    #[serde(default)]
    pub max_parallel: Option<u32>,
}

/// Error type for YAML parsing and validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YamlValidationError {
    /// Error message describing the validation failure.
    pub message: String,
    /// Optional context (e.g., test ID or field name).
    pub context: Option<String>,
}

impl std::fmt::Display for YamlValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(ctx) = &self.context {
            write!(f, "{}: {}", ctx, self.message)
        } else {
            write!(f, "{}", self.message)
        }
    }
}

impl std::error::Error for YamlValidationError {}

/// Result of parsing and validating a YAML test file.
#[derive(Debug, Clone)]
pub struct YamlParseResult {
    /// The parsed test file (if parsing succeeded).
    pub file: ExternalTestFile,
    /// Validation warnings (non-fatal issues).
    pub warnings: Vec<YamlValidationError>,
}

/// Parse a YAML test file from a string.
///
/// This function parses the YAML content and validates:
/// - Schema version is 1
/// - Required fields are present
/// - Test IDs are unique within the file
/// - Timeout formats are valid
/// - Tag slugs follow the validation rules (warnings only)
///
/// # Arguments
///
/// * `content` - The YAML content to parse.
///
/// # Returns
///
/// A `Result` containing the parsed file and any warnings, or an error
/// if parsing or validation failed.
///
/// # Errors
///
/// Returns an error if:
/// - YAML parsing fails (with line number information when available from serde_yaml)
/// - Schema version is not 1
/// - Required fields (id, description, command) are empty
/// - Duplicate test IDs are found within the file
/// - Timeout format is invalid (e.g., "30x", "invalid", missing unit)
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::yaml::parse_yaml_content;
///
/// let yaml = r#"
/// schema_version: 1
/// tests:
///   - id: smoke_test
///     description: Basic smoke test
///     command: ./test.sh
/// "#;
///
/// let result = parse_yaml_content(yaml).unwrap();
/// assert_eq!(result.file.tests.len(), 1);
/// assert!(result.warnings.is_empty());
/// ```
///
/// # Example with Duplicate ID Error
///
/// ```rust
/// use cargo_test_catalog::yaml::parse_yaml_content;
///
/// let yaml = r#"
/// schema_version: 1
/// tests:
///   - id: test_one
///     description: First test
///     command: echo 1
///   - id: test_one
///     description: Duplicate test
///     command: echo 2
/// "#;
///
/// let result = parse_yaml_content(yaml);
/// assert!(result.is_err());
/// let err = result.unwrap_err();
/// assert!(err.message.contains("duplicate"));
/// ```
pub fn parse_yaml_content(content: &str) -> Result<YamlParseResult, YamlValidationError> {
    // Parse the YAML content
    let file: ExternalTestFile =
        serde_yaml::from_str(content).map_err(|e| YamlValidationError {
            message: format!("YAML parse error: {}", e),
            context: None,
        })?;

    // Validate schema version
    if file.schema_version != YAML_SCHEMA_VERSION {
        return Err(YamlValidationError {
            message: format!(
                "unsupported schema version {} (expected {})",
                file.schema_version, YAML_SCHEMA_VERSION
            ),
            context: Some("schema_version".to_string()),
        });
    }

    // Validate each test definition
    let mut warnings = Vec::new();
    let mut seen_ids: HashSet<&str> = HashSet::new();

    for (index, test) in file.tests.iter().enumerate() {
        // Validate test ID is not empty
        if test.id.is_empty() {
            return Err(YamlValidationError {
                message: "test id cannot be empty".to_string(),
                context: Some("id".to_string()),
            });
        }

        // Validate test ID is not whitespace-only
        if test.id.trim().is_empty() {
            return Err(YamlValidationError {
                message: "test id cannot be whitespace-only".to_string(),
                context: Some(format!("tests[{}].id", index)),
            });
        }

        // Check for duplicate IDs
        if !seen_ids.insert(&test.id) {
            return Err(YamlValidationError {
                message: format!(
                    "duplicate test id '{}' found; each test must have a unique id within the file",
                    test.id
                ),
                context: Some(format!("tests[{}].id", index)),
            });
        }

        // Validate description is not empty
        if test.description.is_empty() {
            return Err(YamlValidationError {
                message: "test description cannot be empty".to_string(),
                context: Some(format!("tests[{}].description", test.id)),
            });
        }

        // Validate command is not empty
        if test.command.is_empty() {
            return Err(YamlValidationError {
                message: "command cannot be empty".to_string(),
                context: Some(format!("tests[{}].command", test.id)),
            });
        }

        // Validate tag slugs (warnings, not errors)
        for tag in &test.tags {
            if let Err(e) = validate_tag_slug(tag) {
                warnings.push(YamlValidationError {
                    message: format!("invalid tag '{}': {}", tag, e),
                    context: Some(format!("tests[{}].tags", test.id)),
                });
            }
        }

        // Validate timeout format (errors, not warnings - M17 requirement)
        // Invalid timeout formats should produce errors because they indicate
        // a configuration mistake that would cause test execution to fail or
        // behave unexpectedly.
        if let Some(timeout) = &test.timeout {
            if let Err(e) = parse_timeout_duration(timeout) {
                return Err(YamlValidationError {
                    message: format!("invalid timeout '{}': {}", timeout, e),
                    context: Some(format!("tests[{}].timeout", test.id)),
                });
            }
        }
    }

    Ok(YamlParseResult { file, warnings })
}

/// Parse a YAML test file from a file path.
///
/// This is a convenience function that reads the file content and calls
/// [`parse_yaml_content`].
///
/// # Arguments
///
/// * `path` - Path to the YAML file.
///
/// # Returns
///
/// A `Result` containing the parsed file and any warnings, or an error
/// if the file could not be read or parsed.
///
/// # Example
///
/// ```no_run
/// use std::path::Path;
/// use cargo_test_catalog::yaml::parse_yaml_file;
///
/// let result = parse_yaml_file(Path::new("tests.yaml")).unwrap();
/// println!("Found {} tests", result.file.tests.len());
/// ```
pub fn parse_yaml_file(path: &Path) -> Result<YamlParseResult, YamlValidationError> {
    let content = std::fs::read_to_string(path).map_err(|e| YamlValidationError {
        message: format!("failed to read file: {}", e),
        context: Some(path.display().to_string()),
    })?;

    parse_yaml_content(&content)
}

/// Parse a human-readable timeout duration string into a `Duration`.
///
/// Supports the following formats:
/// - Seconds: "30s", "120s"
/// - Minutes: "5m", "10m"
/// - Hours: "1h", "2h"
/// - Combined: "1h30m", "2h15m30s", "5m30s"
///
/// # Arguments
///
/// * `s` - The timeout string to parse.
///
/// # Returns
///
/// A `Result` containing the parsed `Duration`, or an error message if
/// the format is invalid.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::yaml::parse_timeout_duration;
/// use std::time::Duration;
///
/// assert_eq!(parse_timeout_duration("30s").unwrap(), Duration::from_secs(30));
/// assert_eq!(parse_timeout_duration("5m").unwrap(), Duration::from_secs(300));
/// assert_eq!(parse_timeout_duration("1h").unwrap(), Duration::from_secs(3600));
/// assert_eq!(parse_timeout_duration("1h30m").unwrap(), Duration::from_secs(5400));
/// assert_eq!(parse_timeout_duration("2h15m30s").unwrap(), Duration::from_secs(8130));
/// ```
pub fn parse_timeout_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();

    if s.is_empty() {
        return Err("timeout string is empty".to_string());
    }

    let mut total_secs: u64 = 0;
    let mut current_num = String::new();

    for c in s.chars() {
        if c.is_ascii_digit() {
            current_num.push(c);
        } else {
            // Parse the accumulated number
            if current_num.is_empty() {
                return Err(format!("expected number before '{}'", c));
            }

            let num: u64 =
                current_num.parse().map_err(|_| format!("invalid number: {}", current_num))?;
            current_num.clear();

            // Apply the unit
            match c {
                'h' => total_secs += num * 3600,
                'm' => total_secs += num * 60,
                's' => total_secs += num,
                _ => return Err(format!("unknown time unit: '{}'", c)),
            }
        }
    }

    // Check for trailing number without unit
    if !current_num.is_empty() {
        return Err(format!(
            "number '{}' missing time unit (use h, m, or s)",
            current_num
        ));
    }

    if total_secs == 0 {
        return Err("timeout must be greater than zero".to_string());
    }

    Ok(Duration::from_secs(total_secs))
}

/// Generate a catalog ID for an external test.
///
/// External test IDs follow the format: `ext/<id>`
///
/// # Arguments
///
/// * `test_id` - The test's unique identifier from the YAML definition.
///
/// # Returns
///
/// The full catalog ID string.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::yaml::generate_external_test_id;
///
/// assert_eq!(generate_external_test_id("db_migration"), "ext/db_migration");
/// assert_eq!(generate_external_test_id("api_smoke"), "ext/api_smoke");
/// ```
pub fn generate_external_test_id(test_id: &str) -> String {
    format!("ext/{}", test_id)
}

impl ExternalTestDefinition {
    /// Get the display name for this test.
    ///
    /// Returns the `name` field if set, otherwise returns the `id`.
    ///
    /// # Example
    ///
    /// ```rust
    /// use cargo_test_catalog::yaml::ExternalTestDefinition;
    ///
    /// let test = ExternalTestDefinition {
    ///     id: "db_test".to_string(),
    ///     description: "Test database".to_string(),
    ///     command: "./test.sh".to_string(),
    ///     name: Some("Database Integration Test".to_string()),
    ///     ..Default::default()
    /// };
    ///
    /// assert_eq!(test.display_name(), "Database Integration Test");
    /// ```
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }

    /// Get the expected exit code, defaulting to 0.
    ///
    /// # Example
    ///
    /// ```rust
    /// use cargo_test_catalog::yaml::ExternalTestDefinition;
    ///
    /// let test = ExternalTestDefinition {
    ///     id: "test".to_string(),
    ///     description: "Test".to_string(),
    ///     command: "echo".to_string(),
    ///     expected_exit: None,
    ///     ..Default::default()
    /// };
    ///
    /// assert_eq!(test.expected_exit_code(), 0);
    /// ```
    pub fn expected_exit_code(&self) -> i32 {
        self.expected_exit.unwrap_or(0)
    }

    /// Parse the timeout into a `Duration`.
    ///
    /// Returns `None` if no timeout is set, or if the timeout format is invalid.
    ///
    /// # Example
    ///
    /// ```rust
    /// use cargo_test_catalog::yaml::ExternalTestDefinition;
    /// use std::time::Duration;
    ///
    /// let test = ExternalTestDefinition {
    ///     id: "test".to_string(),
    ///     description: "Test".to_string(),
    ///     command: "echo".to_string(),
    ///     timeout: Some("5m".to_string()),
    ///     ..Default::default()
    /// };
    ///
    /// assert_eq!(test.timeout_duration(), Some(Duration::from_secs(300)));
    /// ```
    pub fn timeout_duration(&self) -> Option<Duration> {
        self.timeout.as_ref().and_then(|t| parse_timeout_duration(t).ok())
    }

    /// Generate the catalog ID for this test.
    ///
    /// # Example
    ///
    /// ```rust
    /// use cargo_test_catalog::yaml::ExternalTestDefinition;
    ///
    /// let test = ExternalTestDefinition {
    ///     id: "api_smoke".to_string(),
    ///     description: "Smoke test".to_string(),
    ///     command: "./test.sh".to_string(),
    ///     ..Default::default()
    /// };
    ///
    /// assert_eq!(test.catalog_id(), "ext/api_smoke");
    /// ```
    pub fn catalog_id(&self) -> String {
        generate_external_test_id(&self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // parse_timeout_duration tests
    // =========================================================================

    /// Verifies seconds timeout parsing.
    #[test]
    fn test_timeout_seconds() {
        assert_eq!(
            parse_timeout_duration("30s").unwrap(),
            Duration::from_secs(30)
        );
        assert_eq!(
            parse_timeout_duration("120s").unwrap(),
            Duration::from_secs(120)
        );
        assert_eq!(
            parse_timeout_duration("1s").unwrap(),
            Duration::from_secs(1)
        );
    }

    /// Verifies minutes timeout parsing.
    #[test]
    fn test_timeout_minutes() {
        assert_eq!(
            parse_timeout_duration("5m").unwrap(),
            Duration::from_secs(300)
        );
        assert_eq!(
            parse_timeout_duration("10m").unwrap(),
            Duration::from_secs(600)
        );
        assert_eq!(
            parse_timeout_duration("1m").unwrap(),
            Duration::from_secs(60)
        );
    }

    /// Verifies hours timeout parsing.
    #[test]
    fn test_timeout_hours() {
        assert_eq!(
            parse_timeout_duration("1h").unwrap(),
            Duration::from_secs(3600)
        );
        assert_eq!(
            parse_timeout_duration("2h").unwrap(),
            Duration::from_secs(7200)
        );
    }

    /// Verifies combined timeout format parsing.
    #[test]
    fn test_timeout_combined() {
        assert_eq!(
            parse_timeout_duration("1h30m").unwrap(),
            Duration::from_secs(5400)
        );
        assert_eq!(
            parse_timeout_duration("2h15m30s").unwrap(),
            Duration::from_secs(8130)
        );
        assert_eq!(
            parse_timeout_duration("5m30s").unwrap(),
            Duration::from_secs(330)
        );
    }

    /// Verifies whitespace is trimmed from timeout.
    #[test]
    fn test_timeout_whitespace() {
        assert_eq!(
            parse_timeout_duration(" 30s ").unwrap(),
            Duration::from_secs(30)
        );
    }

    /// Verifies invalid timeout formats return errors.
    #[test]
    fn test_timeout_invalid() {
        assert!(parse_timeout_duration("").is_err());
        assert!(parse_timeout_duration("30").is_err()); // missing unit
        assert!(parse_timeout_duration("abc").is_err()); // not a number
        assert!(parse_timeout_duration("30x").is_err()); // unknown unit
        assert!(parse_timeout_duration("0s").is_err()); // zero duration
    }

    // =========================================================================
    // ExternalTestDefinition tests
    // =========================================================================

    /// Verifies display_name prefers name over id.
    #[test]
    fn test_external_test_display_name_with_name() {
        let test = ExternalTestDefinition {
            id: "test_id".to_string(),
            name: Some("Display Name".to_string()),
            ..Default::default()
        };
        assert_eq!(test.display_name(), "Display Name");
    }

    /// Verifies display_name falls back to id.
    #[test]
    fn test_external_test_display_name_without_name() {
        let test = ExternalTestDefinition {
            id: "test_id".to_string(),
            name: None,
            ..Default::default()
        };
        assert_eq!(test.display_name(), "test_id");
    }

    /// Verifies expected_exit_code defaults to zero.
    #[test]
    fn test_external_test_expected_exit_code_default() {
        let test = ExternalTestDefinition {
            expected_exit: None,
            ..Default::default()
        };
        assert_eq!(test.expected_exit_code(), 0);
    }

    /// Verifies expected_exit_code returns custom value.
    #[test]
    fn test_external_test_expected_exit_code_custom() {
        let test = ExternalTestDefinition {
            expected_exit: Some(1),
            ..Default::default()
        };
        assert_eq!(test.expected_exit_code(), 1);
    }

    /// Verifies timeout_duration parses timeout string.
    #[test]
    fn test_external_test_timeout_duration() {
        let test = ExternalTestDefinition {
            timeout: Some("5m".to_string()),
            ..Default::default()
        };
        assert_eq!(test.timeout_duration(), Some(Duration::from_secs(300)));
    }

    /// Verifies timeout_duration returns None when no timeout.
    #[test]
    fn test_external_test_timeout_duration_none() {
        let test = ExternalTestDefinition {
            timeout: None,
            ..Default::default()
        };
        assert_eq!(test.timeout_duration(), None);
    }

    /// Verifies catalog_id adds ext/ prefix.
    #[test]
    fn test_external_test_catalog_id() {
        let test = ExternalTestDefinition {
            id: "api_smoke".to_string(),
            ..Default::default()
        };
        assert_eq!(test.catalog_id(), "ext/api_smoke");
    }

    // =========================================================================
    // generate_external_test_id tests
    // =========================================================================

    /// Verifies generate_external_test_id adds ext/ prefix.
    #[test]
    fn test_generate_external_test_id() {
        assert_eq!(
            generate_external_test_id("db_migration"),
            "ext/db_migration"
        );
        assert_eq!(generate_external_test_id("api_smoke"), "ext/api_smoke");
        assert_eq!(generate_external_test_id("my-test-123"), "ext/my-test-123");
    }
}
