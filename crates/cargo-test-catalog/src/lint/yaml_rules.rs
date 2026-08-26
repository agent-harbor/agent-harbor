// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lint rules for YAML test definitions.
//!
//! This module provides lint rules specific to external test definitions loaded from YAML files.
//! These rules complement the source-based rules in [`super::rules`] by validating YAML-specific
//! aspects such as command availability, timeout formats, and cross-file uniqueness.
//!
//! # Available Rules
//!
//! | ID   | Description                                      | Severity |
//! |------|--------------------------------------------------|----------|
//! | Y001 | YAML test has empty or missing description       | Error    |
//! | Y002 | YAML test has invalid tag slug format            | Error    |
//! | Y003 | YAML test has duplicate tags                     | Warning  |
//! | Y004 | YAML test command executable not found           | Warning  |
//! | Y005 | YAML test has invalid timeout format             | Error    |
//! | Y006 | Duplicate test ID across YAML files              | Error    |
//!
//! # Usage
//!
//! ```rust
//! use cargo_test_catalog::lint::yaml_rules::{lint_yaml_tests, default_yaml_rules};
//! use cargo_test_catalog::yaml::ExternalTestDefinition;
//! use std::collections::HashMap;
//! use std::path::PathBuf;
//!
//! // Create some test definitions
//! let tests = vec![
//!     ExternalTestDefinition {
//!         id: "my_test".to_string(),
//!         description: "A test".to_string(),
//!         command: "echo".to_string(),
//!         ..Default::default()
//!     },
//! ];
//!
//! // Track which file each test came from
//! let mut sources = HashMap::new();
//! sources.insert("my_test".to_string(), PathBuf::from("tests/catalog/smoke.yml"));
//!
//! // Run linting
//! let result = lint_yaml_tests(&tests, &sources);
//! println!("{}", result.summary());
//! ```
//!
//! # Rule Details
//!
//! ## Y001: Missing Description
//!
//! Every YAML test definition must have a non-empty description. The description
//! helps developers understand what the test verifies and is displayed in test reports.
//!
//! ## Y002: Invalid Slug Format
//!
//! Tag slugs must follow the same validation rules as source-discovered tests:
//! - Start with a lowercase letter or digit
//! - Contain only lowercase letters, digits, underscores, or hyphens
//! - Maximum 32 characters
//!
//! ## Y003: Duplicate Tags
//!
//! Each tag should appear only once per test. Duplicate tags indicate potential
//! copy-paste errors or confusion about tag usage.
//!
//! ## Y004: Command Not Found
//!
//! The command specified in a YAML test should be available in PATH or be a valid
//! file path. This is a warning (not an error) since commands might be installed
//! on CI but not locally.
//!
//! ## Y005: Invalid Timeout Format
//!
//! Timeout strings must follow the human-readable duration format:
//! - Seconds: "30s", "120s"
//! - Minutes: "5m", "10m"
//! - Hours: "1h", "2h"
//! - Combined: "1h30m", "2h15m30s"
//!
//! ## Y006: Duplicate ID
//!
//! Test IDs must be unique across all YAML files. This rule requires the lint
//! function to have access to all tests and their source files for cross-file
//! validation.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::lint::rules::InvalidSlugRule;
use crate::lint::{LintDiagnostic, LintResult, LintSeverity};
use crate::yaml::{ExternalTestDefinition, parse_timeout_duration};

// =============================================================================
// Y001: Missing Description Rule
// =============================================================================

/// Rule Y001: YAML test has empty or missing description.
///
/// This rule ensures that all YAML test definitions have a meaningful description.
/// The description is essential for understanding what the test verifies.
///
/// # Fires When
///
/// - `test.description` is empty or contains only whitespace
///
/// # Severity
///
/// Error - missing description is considered a significant issue.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::yaml_rules::YamlMissingDescriptionRule;
/// use cargo_test_catalog::yaml::ExternalTestDefinition;
///
/// let rule = YamlMissingDescriptionRule;
///
/// // Test with empty description will fire
/// let test = ExternalTestDefinition {
///     id: "test_no_desc".to_string(),
///     description: "".to_string(),
///     command: "echo".to_string(),
///     ..Default::default()
/// };
///
/// let diagnostic = rule.check(&test, None);
/// assert!(diagnostic.is_some());
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct YamlMissingDescriptionRule;

impl YamlMissingDescriptionRule {
    /// Create a new instance of YamlMissingDescriptionRule.
    pub fn new() -> Self {
        Self
    }

    /// Rule ID for this lint rule.
    pub const ID: &'static str = "Y001";

    /// Description for this lint rule.
    pub const DESCRIPTION: &'static str = "YAML test has empty or missing description";

    /// Check a single YAML test for missing description.
    ///
    /// # Arguments
    ///
    /// * `test` - The test definition to check.
    /// * `source_file` - Optional path to the source YAML file.
    ///
    /// # Returns
    ///
    /// `Some(LintDiagnostic)` if the description is missing, `None` otherwise.
    pub fn check(
        &self,
        test: &ExternalTestDefinition,
        source_file: Option<&PathBuf>,
    ) -> Option<LintDiagnostic> {
        if test.description.trim().is_empty() {
            Some(LintDiagnostic::with_location(
                Self::ID,
                Self::DESCRIPTION,
                LintSeverity::Error,
                source_file.map(|p| p.display().to_string()),
                None,
                &test.catalog_id(),
            ))
        } else {
            None
        }
    }
}

// =============================================================================
// Y002: Invalid Slug Rule
// =============================================================================

/// Rule Y002: YAML test has invalid tag slug format.
///
/// This rule ensures that all tag slugs in YAML test definitions follow valid
/// formatting rules. It reuses the validation logic from [`InvalidSlugRule`].
///
/// # Fires When
///
/// For each tag in `test.tags` that does not match the pattern
/// `^[a-z0-9][a-z0-9_-]{0,31}$`.
///
/// # Severity
///
/// Error - invalid slugs can cause issues with tag-based filtering.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::yaml_rules::YamlInvalidSlugRule;
/// use cargo_test_catalog::yaml::ExternalTestDefinition;
///
/// let rule = YamlInvalidSlugRule;
///
/// // Test with invalid tag will fire
/// let test = ExternalTestDefinition {
///     id: "test_invalid_tag".to_string(),
///     description: "Test".to_string(),
///     command: "echo".to_string(),
///     tags: vec!["InvalidTag".to_string()],
///     ..Default::default()
/// };
///
/// let diagnostics = rule.check(&test, None);
/// assert_eq!(diagnostics.len(), 1);
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct YamlInvalidSlugRule;

impl YamlInvalidSlugRule {
    /// Create a new instance of YamlInvalidSlugRule.
    pub fn new() -> Self {
        Self
    }

    /// Rule ID for this lint rule.
    pub const ID: &'static str = "Y002";

    /// Description for this lint rule.
    pub const DESCRIPTION: &'static str = "YAML test has invalid tag slug format";

    /// Check a single YAML test for invalid tag slugs.
    ///
    /// # Arguments
    ///
    /// * `test` - The test definition to check.
    /// * `source_file` - Optional path to the source YAML file.
    ///
    /// # Returns
    ///
    /// A vector of diagnostics for each invalid tag.
    pub fn check(
        &self,
        test: &ExternalTestDefinition,
        source_file: Option<&PathBuf>,
    ) -> Vec<LintDiagnostic> {
        test.tags
            .iter()
            .filter(|tag| !InvalidSlugRule::is_valid_slug(tag))
            .map(|tag| {
                LintDiagnostic::with_location(
                    Self::ID,
                    &format!("Invalid tag slug: '{}'", tag),
                    LintSeverity::Error,
                    source_file.map(|p| p.display().to_string()),
                    None,
                    &test.catalog_id(),
                )
            })
            .collect()
    }
}

// =============================================================================
// Y003: Duplicate Tags Rule
// =============================================================================

/// Rule Y003: YAML test has duplicate tags.
///
/// This rule ensures that each tag appears only once per test definition.
/// Duplicate tags indicate potential copy-paste errors.
///
/// # Fires When
///
/// The same tag appears more than once in `test.tags`.
///
/// # Severity
///
/// Warning - duplicate tags don't prevent functionality but indicate issues.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::yaml_rules::YamlDuplicateTagsRule;
/// use cargo_test_catalog::yaml::ExternalTestDefinition;
///
/// let rule = YamlDuplicateTagsRule;
///
/// // Test with duplicate tag will fire
/// let test = ExternalTestDefinition {
///     id: "test_dup_tags".to_string(),
///     description: "Test".to_string(),
///     command: "echo".to_string(),
///     tags: vec!["slow".to_string(), "slow".to_string()],
///     ..Default::default()
/// };
///
/// let diagnostics = rule.check(&test, None);
/// assert_eq!(diagnostics.len(), 1);
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct YamlDuplicateTagsRule;

impl YamlDuplicateTagsRule {
    /// Create a new instance of YamlDuplicateTagsRule.
    pub fn new() -> Self {
        Self
    }

    /// Rule ID for this lint rule.
    pub const ID: &'static str = "Y003";

    /// Description for this lint rule.
    pub const DESCRIPTION: &'static str = "YAML test has duplicate tags";

    /// Find duplicate tags in a list of tags.
    ///
    /// Returns a sorted vector of tags that appear more than once.
    pub fn find_duplicates(tags: &[String]) -> Vec<&str> {
        let mut seen = HashSet::new();
        let mut duplicates = HashSet::new();

        for tag in tags {
            if !seen.insert(tag.as_str()) {
                duplicates.insert(tag.as_str());
            }
        }

        let mut result: Vec<_> = duplicates.into_iter().collect();
        result.sort();
        result
    }

    /// Check a single YAML test for duplicate tags.
    ///
    /// # Arguments
    ///
    /// * `test` - The test definition to check.
    /// * `source_file` - Optional path to the source YAML file.
    ///
    /// # Returns
    ///
    /// A vector of diagnostics for each duplicate tag.
    pub fn check(
        &self,
        test: &ExternalTestDefinition,
        source_file: Option<&PathBuf>,
    ) -> Vec<LintDiagnostic> {
        Self::find_duplicates(&test.tags)
            .into_iter()
            .map(|tag| {
                LintDiagnostic::with_location(
                    Self::ID,
                    &format!("Duplicate tag: '{}'", tag),
                    LintSeverity::Warning,
                    source_file.map(|p| p.display().to_string()),
                    None,
                    &test.catalog_id(),
                )
            })
            .collect()
    }
}

// =============================================================================
// Y004: Command Not Found Rule
// =============================================================================

/// Rule Y004: YAML test command executable not found.
///
/// This rule checks if the command specified in a YAML test definition is
/// available on the system. It's useful for catching typos in command names.
///
/// # Fires When
///
/// - The command is not found in PATH (for simple command names)
/// - The command file path does not exist (for path-based commands)
///
/// # Severity
///
/// Warning - the command might be installed on CI but not locally.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::yaml_rules::YamlCommandNotFoundRule;
/// use cargo_test_catalog::yaml::ExternalTestDefinition;
///
/// let rule = YamlCommandNotFoundRule;
///
/// // Test with non-existent command will fire
/// let test = ExternalTestDefinition {
///     id: "test_bad_cmd".to_string(),
///     description: "Test".to_string(),
///     command: "nonexistent_command_xyz123".to_string(),
///     ..Default::default()
/// };
///
/// let diagnostic = rule.check(&test, None);
/// assert!(diagnostic.is_some());
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct YamlCommandNotFoundRule;

impl YamlCommandNotFoundRule {
    /// Create a new instance of YamlCommandNotFoundRule.
    pub fn new() -> Self {
        Self
    }

    /// Rule ID for this lint rule.
    pub const ID: &'static str = "Y004";

    /// Description for this lint rule.
    pub const DESCRIPTION: &'static str = "YAML test command executable not found";

    /// Check if a command exists in PATH or as a file path.
    ///
    /// # Arguments
    ///
    /// * `command` - The command to check.
    ///
    /// # Returns
    ///
    /// `true` if the command exists, `false` otherwise.
    pub fn command_exists(command: &str) -> bool {
        // If the command contains a path separator, treat it as a file path
        if command.contains('/') || command.contains('\\') {
            // Check if the file exists
            std::path::Path::new(command).exists()
        } else {
            // Search `$PATH` ourselves. The old comment here claimed the `which`
            // crate "may not be available"; it is — it is a workspace dependency
            // used by more than a dozen crates. The real reason to keep this
            // hand-rolled walk is that this is a LINT rule: it must answer
            // "would this command resolve?" for a catalog entry without
            // executing anything, and it deliberately reports a bare name that
            // exists but is not executable as missing.
            Self::which_command(command)
        }
    }

    /// Check if a command exists in PATH by searching PATH directories directly.
    ///
    /// Does not shell out to the `which(1)` / `where.exe` *programs*, which are
    /// not present in every environment (e.g. a minimal Nix shell). It is
    /// Windows-aware: a bare `foo` is also tried as `foo.exe`, `.cmd`, `.bat`
    /// and `.com` below (a fixed list rather than `%PATHEXT%`, which is
    /// sufficient for the executables a test catalog names).
    fn which_command(command: &str) -> bool {
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(command);
                if candidate.is_file() {
                    // On Unix, also check if it's executable
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if let Ok(metadata) = candidate.metadata() {
                            if metadata.permissions().mode() & 0o111 != 0 {
                                return true;
                            }
                        }
                    }
                    #[cfg(not(unix))]
                    {
                        return true;
                    }
                }
                // On Windows, also check with common extensions
                #[cfg(windows)]
                {
                    for ext in &[".exe", ".cmd", ".bat", ".com"] {
                        let with_ext = dir.join(format!("{}{}", command, ext));
                        if with_ext.is_file() {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// Check a single YAML test for command availability.
    ///
    /// # Arguments
    ///
    /// * `test` - The test definition to check.
    /// * `source_file` - Optional path to the source YAML file.
    ///
    /// # Returns
    ///
    /// `Some(LintDiagnostic)` if the command is not found, `None` otherwise.
    pub fn check(
        &self,
        test: &ExternalTestDefinition,
        source_file: Option<&PathBuf>,
    ) -> Option<LintDiagnostic> {
        if !Self::command_exists(&test.command) {
            Some(LintDiagnostic::with_location(
                Self::ID,
                &format!("Command '{}' not found in PATH", test.command),
                LintSeverity::Warning,
                source_file.map(|p| p.display().to_string()),
                None,
                &test.catalog_id(),
            ))
        } else {
            None
        }
    }
}

// =============================================================================
// Y005: Invalid Timeout Rule
// =============================================================================

/// Rule Y005: YAML test has invalid timeout format.
///
/// This rule validates that timeout strings follow the expected format:
/// - Seconds: "30s", "120s"
/// - Minutes: "5m", "10m"
/// - Hours: "1h", "2h"
/// - Combined: "1h30m", "2h15m30s"
///
/// # Fires When
///
/// - `test.timeout` is present AND
/// - The timeout string does not parse correctly
///
/// # Severity
///
/// Error - invalid timeout format is a configuration mistake.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::yaml_rules::YamlInvalidTimeoutRule;
/// use cargo_test_catalog::yaml::ExternalTestDefinition;
///
/// let rule = YamlInvalidTimeoutRule;
///
/// // Test with invalid timeout will fire
/// let test = ExternalTestDefinition {
///     id: "test_bad_timeout".to_string(),
///     description: "Test".to_string(),
///     command: "echo".to_string(),
///     timeout: Some("30x".to_string()),
///     ..Default::default()
/// };
///
/// let diagnostic = rule.check(&test, None);
/// assert!(diagnostic.is_some());
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct YamlInvalidTimeoutRule;

impl YamlInvalidTimeoutRule {
    /// Create a new instance of YamlInvalidTimeoutRule.
    pub fn new() -> Self {
        Self
    }

    /// Rule ID for this lint rule.
    pub const ID: &'static str = "Y005";

    /// Description for this lint rule.
    pub const DESCRIPTION: &'static str = "YAML test has invalid timeout format";

    /// Check a single YAML test for invalid timeout format.
    ///
    /// # Arguments
    ///
    /// * `test` - The test definition to check.
    /// * `source_file` - Optional path to the source YAML file.
    ///
    /// # Returns
    ///
    /// `Some(LintDiagnostic)` if the timeout format is invalid, `None` otherwise.
    pub fn check(
        &self,
        test: &ExternalTestDefinition,
        source_file: Option<&PathBuf>,
    ) -> Option<LintDiagnostic> {
        if let Some(ref timeout) = test.timeout {
            if let Err(error_msg) = parse_timeout_duration(timeout) {
                return Some(LintDiagnostic::with_location(
                    Self::ID,
                    &format!("Invalid timeout '{}': {}", timeout, error_msg),
                    LintSeverity::Error,
                    source_file.map(|p| p.display().to_string()),
                    None,
                    &test.catalog_id(),
                ));
            }
        }
        None
    }
}

// =============================================================================
// Y006: Duplicate ID Rule
// =============================================================================

/// Rule Y006: Duplicate test ID across YAML files.
///
/// This rule ensures that test IDs are unique across all YAML files in the project.
/// Duplicate IDs would cause confusion and potential test overwrites.
///
/// Unlike other rules, this rule requires knowledge of all tests and their source
/// files to perform cross-file validation.
///
/// # Fires When
///
/// The same test ID appears in multiple YAML files.
///
/// # Severity
///
/// Error - duplicate IDs are a serious configuration mistake.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::yaml_rules::YamlDuplicateIdRule;
/// use cargo_test_catalog::yaml::ExternalTestDefinition;
/// use std::collections::HashMap;
/// use std::path::PathBuf;
///
/// let rule = YamlDuplicateIdRule;
///
/// // Two tests with same ID
/// let tests = vec![
///     ExternalTestDefinition {
///         id: "same_id".to_string(),
///         description: "Test 1".to_string(),
///         command: "echo".to_string(),
///         ..Default::default()
///     },
///     ExternalTestDefinition {
///         id: "same_id".to_string(),
///         description: "Test 2".to_string(),
///         command: "echo".to_string(),
///         ..Default::default()
///     },
/// ];
///
/// let mut sources = HashMap::new();
/// sources.insert("same_id".to_string(), PathBuf::from("file1.yml"));
/// // Note: In practice, the second test would have a different source
///
/// // The check function requires a HashMap mapping ID -> Vec<PathBuf>
/// // to track all files containing each ID
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct YamlDuplicateIdRule;

impl YamlDuplicateIdRule {
    /// Create a new instance of YamlDuplicateIdRule.
    pub fn new() -> Self {
        Self
    }

    /// Rule ID for this lint rule.
    pub const ID: &'static str = "Y006";

    /// Description for this lint rule.
    pub const DESCRIPTION: &'static str = "Duplicate test ID across YAML files";

    /// Check for duplicate IDs across all tests.
    ///
    /// This method takes a map of test ID to all source files that contain that ID.
    /// If any ID appears in multiple files, a diagnostic is generated.
    ///
    /// # Arguments
    ///
    /// * `id_sources` - Map of test ID to vector of source files containing that ID.
    ///
    /// # Returns
    ///
    /// A vector of diagnostics for each duplicate ID.
    pub fn check(&self, id_sources: &HashMap<String, Vec<PathBuf>>) -> Vec<LintDiagnostic> {
        let mut diagnostics = Vec::new();

        for (id, sources) in id_sources {
            if sources.len() > 1 {
                let files_list: Vec<_> = sources.iter().map(|p| p.display().to_string()).collect();
                let message = format!(
                    "Test ID '{}' appears in multiple files: {}",
                    id,
                    files_list.join(", ")
                );

                diagnostics.push(LintDiagnostic::with_location(
                    Self::ID,
                    &message,
                    LintSeverity::Error,
                    sources.first().map(|p| p.display().to_string()),
                    None,
                    &format!("ext/{}", id),
                ));
            }
        }

        // Sort diagnostics by test_id for deterministic output
        diagnostics.sort_by(|a, b| a.test_id.cmp(&b.test_id));
        diagnostics
    }
}

// =============================================================================
// Lint Entry Point
// =============================================================================

/// Default YAML lint rules.
///
/// Returns a tuple of all YAML lint rule instances. These can be used
/// to customize which rules are applied.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::yaml_rules::{
///     default_yaml_rules, YamlMissingDescriptionRule,
/// };
///
/// let (y001, y002, y003, y004, y005, y006) = default_yaml_rules();
/// assert_eq!(YamlMissingDescriptionRule::ID, "Y001");
/// ```
pub fn default_yaml_rules() -> (
    YamlMissingDescriptionRule,
    YamlInvalidSlugRule,
    YamlDuplicateTagsRule,
    YamlCommandNotFoundRule,
    YamlInvalidTimeoutRule,
    YamlDuplicateIdRule,
) {
    (
        YamlMissingDescriptionRule::new(),
        YamlInvalidSlugRule::new(),
        YamlDuplicateTagsRule::new(),
        YamlCommandNotFoundRule::new(),
        YamlInvalidTimeoutRule::new(),
        YamlDuplicateIdRule::new(),
    )
}

/// Lint YAML test definitions.
///
/// This function runs all YAML lint rules against the provided tests and
/// returns a combined result with all diagnostics.
///
/// # Arguments
///
/// * `tests` - The YAML test definitions to lint.
/// * `sources` - Map of test ID to the source YAML file path.
///
/// # Returns
///
/// A [`LintResult`] containing all diagnostics from all rules.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::yaml_rules::lint_yaml_tests;
/// use cargo_test_catalog::yaml::ExternalTestDefinition;
/// use std::collections::HashMap;
/// use std::path::PathBuf;
///
/// let tests = vec![
///     ExternalTestDefinition {
///         id: "smoke_test".to_string(),
///         description: "Basic smoke test".to_string(),
///         command: "echo".to_string(),
///         tags: vec!["smoke".to_string()],
///         ..Default::default()
///     },
/// ];
///
/// let mut sources = HashMap::new();
/// sources.insert("smoke_test".to_string(), PathBuf::from("tests.yml"));
///
/// let result = lint_yaml_tests(&tests, &sources);
/// println!("{}", result.summary());
/// ```
pub fn lint_yaml_tests(
    tests: &[ExternalTestDefinition],
    sources: &HashMap<String, PathBuf>,
) -> LintResult {
    let mut result = LintResult::new();

    let (y001, y002, y003, y004, y005, y006) = default_yaml_rules();

    // Build a map of ID -> all source files for Y006
    // In normal cases, each ID should map to exactly one file.
    // We need to detect the case where the same ID appears in the sources map
    // but also exists multiple times in the tests vector (which indicates
    // duplicates across files that were somehow loaded together).
    let mut id_occurrences: HashMap<String, Vec<PathBuf>> = HashMap::new();

    for test in tests {
        let source_file = sources.get(&test.id);

        // Track ID occurrences for Y006
        if let Some(path) = source_file {
            id_occurrences.entry(test.id.clone()).or_default().push(path.clone());
        }

        // Y001: Missing description
        if let Some(diagnostic) = y001.check(test, source_file) {
            result.add_diagnostic(diagnostic);
        }

        // Y002: Invalid slug
        result.add_diagnostics(y002.check(test, source_file));

        // Y003: Duplicate tags
        result.add_diagnostics(y003.check(test, source_file));

        // Y004: Command not found
        if let Some(diagnostic) = y004.check(test, source_file) {
            result.add_diagnostic(diagnostic);
        }

        // Y005: Invalid timeout
        if let Some(diagnostic) = y005.check(test, source_file) {
            result.add_diagnostic(diagnostic);
        }
    }

    // Y006: Duplicate IDs across files
    result.add_diagnostics(y006.check(&id_occurrences));

    result
}

/// Lint YAML test definitions with custom rules.
///
/// This function allows selective application of lint rules. Rules that are
/// `None` are skipped.
///
/// # Arguments
///
/// * `tests` - The YAML test definitions to lint.
/// * `sources` - Map of test ID to the source YAML file path.
/// * `skip_command_check` - If true, skip Y004 (command not found) check.
///
/// # Returns
///
/// A [`LintResult`] containing all diagnostics from enabled rules.
pub fn lint_yaml_tests_with_options(
    tests: &[ExternalTestDefinition],
    sources: &HashMap<String, PathBuf>,
    skip_command_check: bool,
) -> LintResult {
    let mut result = LintResult::new();

    let (y001, y002, y003, y004, y005, y006) = default_yaml_rules();

    let mut id_occurrences: HashMap<String, Vec<PathBuf>> = HashMap::new();

    for test in tests {
        let source_file = sources.get(&test.id);

        if let Some(path) = source_file {
            id_occurrences.entry(test.id.clone()).or_default().push(path.clone());
        }

        // Y001: Missing description
        if let Some(diagnostic) = y001.check(test, source_file) {
            result.add_diagnostic(diagnostic);
        }

        // Y002: Invalid slug
        result.add_diagnostics(y002.check(test, source_file));

        // Y003: Duplicate tags
        result.add_diagnostics(y003.check(test, source_file));

        // Y004: Command not found (optional)
        if !skip_command_check {
            if let Some(diagnostic) = y004.check(test, source_file) {
                result.add_diagnostic(diagnostic);
            }
        }

        // Y005: Invalid timeout
        if let Some(diagnostic) = y005.check(test, source_file) {
            result.add_diagnostic(diagnostic);
        }
    }

    // Y006: Duplicate IDs across files
    result.add_diagnostics(y006.check(&id_occurrences));

    result
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // Test Helpers
    // =========================================================================

    fn create_test(id: &str, description: &str, command: &str) -> ExternalTestDefinition {
        ExternalTestDefinition {
            id: id.to_string(),
            description: description.to_string(),
            command: command.to_string(),
            ..Default::default()
        }
    }

    fn create_test_with_tags(
        id: &str,
        description: &str,
        command: &str,
        tags: Vec<&str>,
    ) -> ExternalTestDefinition {
        ExternalTestDefinition {
            id: id.to_string(),
            description: description.to_string(),
            command: command.to_string(),
            tags: tags.into_iter().map(String::from).collect(),
            ..Default::default()
        }
    }

    fn create_test_with_timeout(
        id: &str,
        description: &str,
        command: &str,
        timeout: &str,
    ) -> ExternalTestDefinition {
        ExternalTestDefinition {
            id: id.to_string(),
            description: description.to_string(),
            command: command.to_string(),
            timeout: Some(timeout.to_string()),
            ..Default::default()
        }
    }

    // =========================================================================
    // Y001: YamlMissingDescriptionRule Tests
    // =========================================================================

    /// Verifies Y001 fires when description is empty.
    #[test]
    fn test_y001_fires_for_empty_description() {
        let rule = YamlMissingDescriptionRule::new();
        let test = create_test("test_id", "", "echo");

        let diagnostic = rule.check(&test, None);
        assert!(diagnostic.is_some());

        let diag = diagnostic.unwrap();
        assert_eq!(diag.rule_id, "Y001");
        assert_eq!(diag.severity, LintSeverity::Error);
    }

    /// Verifies Y001 fires for whitespace-only description.
    #[test]
    fn test_y001_fires_for_whitespace_description() {
        let rule = YamlMissingDescriptionRule::new();
        let test = create_test("test_id", "   \n\t  ", "echo");

        let diagnostic = rule.check(&test, None);
        assert!(diagnostic.is_some());
    }

    /// Verifies Y001 passes when description is present.
    #[test]
    fn test_y001_passes_with_description() {
        let rule = YamlMissingDescriptionRule::new();
        let test = create_test("test_id", "A valid description", "echo");

        let diagnostic = rule.check(&test, None);
        assert!(diagnostic.is_none());
    }

    /// Verifies Y001 diagnostic includes source file path.
    #[test]
    fn test_y001_includes_source_file() {
        let rule = YamlMissingDescriptionRule::new();
        let test = create_test("test_id", "", "echo");
        let source = PathBuf::from("tests/catalog/smoke.yml");

        let diagnostic = rule.check(&test, Some(&source)).unwrap();
        assert_eq!(diagnostic.file, Some("tests/catalog/smoke.yml".to_string()));
    }

    // =========================================================================
    // Y002: YamlInvalidSlugRule Tests
    // =========================================================================

    /// Verifies Y002 fires for uppercase tag.
    #[test]
    fn test_y002_fires_for_uppercase_tag() {
        let rule = YamlInvalidSlugRule::new();
        let test = create_test_with_tags("test_id", "Desc", "echo", vec!["InvalidTag"]);

        let diagnostics = rule.check(&test, None);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].rule_id, "Y002");
        assert!(diagnostics[0].message.contains("InvalidTag"));
    }

    /// Verifies Y002 fires for each invalid tag.
    #[test]
    fn test_y002_fires_for_multiple_invalid_tags() {
        let rule = YamlInvalidSlugRule::new();
        let test = create_test_with_tags(
            "test_id",
            "Desc",
            "echo",
            vec!["valid", "Invalid", "also Invalid"],
        );

        let diagnostics = rule.check(&test, None);
        assert_eq!(diagnostics.len(), 2);
    }

    /// Verifies Y002 passes for valid lowercase tags.
    #[test]
    fn test_y002_passes_for_valid_tags() {
        let rule = YamlInvalidSlugRule::new();
        let test = create_test_with_tags(
            "test_id",
            "Desc",
            "echo",
            vec!["smoke", "integration-test", "db_test"],
        );

        let diagnostics = rule.check(&test, None);
        assert!(diagnostics.is_empty());
    }

    /// Verifies Y002 passes when no tags present.
    #[test]
    fn test_y002_passes_for_no_tags() {
        let rule = YamlInvalidSlugRule::new();
        let test = create_test("test_id", "Desc", "echo");

        let diagnostics = rule.check(&test, None);
        assert!(diagnostics.is_empty());
    }

    // =========================================================================
    // Y003: YamlDuplicateTagsRule Tests
    // =========================================================================

    /// Verifies Y003 fires for duplicate tags.
    #[test]
    fn test_y003_fires_for_duplicate_tags() {
        let rule = YamlDuplicateTagsRule::new();
        let test = create_test_with_tags("test_id", "Desc", "echo", vec!["slow", "slow"]);

        let diagnostics = rule.check(&test, None);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].rule_id, "Y003");
        assert!(diagnostics[0].message.contains("slow"));
    }

    /// Verifies Y003 fires for each duplicate tag.
    #[test]
    fn test_y003_fires_for_multiple_duplicates() {
        let rule = YamlDuplicateTagsRule::new();
        let test = create_test_with_tags(
            "test_id",
            "Desc",
            "echo",
            vec!["slow", "fast", "slow", "fast"],
        );

        let diagnostics = rule.check(&test, None);
        assert_eq!(diagnostics.len(), 2);
    }

    /// Verifies Y003 passes for unique tags.
    #[test]
    fn test_y003_passes_for_unique_tags() {
        let rule = YamlDuplicateTagsRule::new();
        let test = create_test_with_tags("test_id", "Desc", "echo", vec!["slow", "fast", "smoke"]);

        let diagnostics = rule.check(&test, None);
        assert!(diagnostics.is_empty());
    }

    /// Verifies find_duplicates returns sorted duplicate tags.
    #[test]
    fn test_y003_find_duplicates_helper() {
        let tags = vec![
            "a".to_string(),
            "b".to_string(),
            "a".to_string(),
            "c".to_string(),
            "b".to_string(),
        ];

        let dups = YamlDuplicateTagsRule::find_duplicates(&tags);
        assert_eq!(dups, vec!["a", "b"]);
    }

    // =========================================================================
    // Y004: YamlCommandNotFoundRule Tests
    // =========================================================================

    /// Verifies Y004 passes for common system commands.
    #[test]
    fn test_y004_passes_for_common_commands() {
        let rule = YamlCommandNotFoundRule::new();

        // Test with cat which is a coreutils binary (not just a shell builtin)
        // and should exist in all Unix-like environments including Nix
        let test = create_test("test_id", "Desc", "cat");
        #[cfg_attr(not(unix), allow(unused_variables))]
        let diagnostic = rule.check(&test, None);

        #[cfg(unix)]
        assert!(diagnostic.is_none(), "cat should be found on Unix");
    }

    /// Verifies Y004 fires for nonexistent command.
    #[test]
    fn test_y004_fires_for_nonexistent_command() {
        let rule = YamlCommandNotFoundRule::new();
        let test = create_test("test_id", "Desc", "nonexistent_command_xyz123456");

        let diagnostic = rule.check(&test, None);
        assert!(diagnostic.is_some());

        let diag = diagnostic.unwrap();
        assert_eq!(diag.rule_id, "Y004");
        assert_eq!(diag.severity, LintSeverity::Warning);
        assert!(diag.message.contains("not found"));
    }

    /// Verifies command_exists returns false for nonexistent path.
    #[test]
    fn test_y004_command_exists_for_path() {
        // Test with a path that definitely doesn't exist
        assert!(!YamlCommandNotFoundRule::command_exists(
            "/nonexistent/path/to/command"
        ));
    }

    // =========================================================================
    // Y005: YamlInvalidTimeoutRule Tests
    // =========================================================================

    /// Verifies Y005 fires for invalid timeout format.
    #[test]
    fn test_y005_fires_for_invalid_timeout() {
        let rule = YamlInvalidTimeoutRule::new();
        let test = create_test_with_timeout("test_id", "Desc", "echo", "30x");

        let diagnostic = rule.check(&test, None);
        assert!(diagnostic.is_some());

        let diag = diagnostic.unwrap();
        assert_eq!(diag.rule_id, "Y005");
        assert_eq!(diag.severity, LintSeverity::Error);
        assert!(diag.message.contains("30x"));
    }

    /// Verifies Y005 fires when timeout missing unit suffix.
    #[test]
    fn test_y005_fires_for_missing_unit() {
        let rule = YamlInvalidTimeoutRule::new();
        let test = create_test_with_timeout("test_id", "Desc", "echo", "30");

        let diagnostic = rule.check(&test, None);
        assert!(diagnostic.is_some());
    }

    /// Verifies Y005 passes for valid timeout formats.
    #[test]
    fn test_y005_passes_for_valid_timeouts() {
        let rule = YamlInvalidTimeoutRule::new();

        for timeout in &["30s", "5m", "1h", "1h30m", "2h15m30s"] {
            let test = create_test_with_timeout("test_id", "Desc", "echo", timeout);
            let diagnostic = rule.check(&test, None);
            assert!(
                diagnostic.is_none(),
                "timeout '{}' should be valid",
                timeout
            );
        }
    }

    /// Verifies Y005 passes when no timeout specified.
    #[test]
    fn test_y005_passes_when_no_timeout() {
        let rule = YamlInvalidTimeoutRule::new();
        let test = create_test("test_id", "Desc", "echo");

        let diagnostic = rule.check(&test, None);
        assert!(diagnostic.is_none());
    }

    // =========================================================================
    // Y006: YamlDuplicateIdRule Tests
    // =========================================================================

    /// Verifies Y006 fires for duplicate IDs across files.
    #[test]
    fn test_y006_fires_for_duplicate_ids() {
        let rule = YamlDuplicateIdRule::new();

        let mut id_sources = HashMap::new();
        id_sources.insert(
            "same_id".to_string(),
            vec![PathBuf::from("file1.yml"), PathBuf::from("file2.yml")],
        );

        let diagnostics = rule.check(&id_sources);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].rule_id, "Y006");
        assert!(diagnostics[0].message.contains("same_id"));
        assert!(diagnostics[0].message.contains("file1.yml"));
        assert!(diagnostics[0].message.contains("file2.yml"));
    }

    /// Verifies Y006 passes for unique IDs.
    #[test]
    fn test_y006_passes_for_unique_ids() {
        let rule = YamlDuplicateIdRule::new();

        let mut id_sources = HashMap::new();
        id_sources.insert("id1".to_string(), vec![PathBuf::from("file1.yml")]);
        id_sources.insert("id2".to_string(), vec![PathBuf::from("file2.yml")]);

        let diagnostics = rule.check(&id_sources);
        assert!(diagnostics.is_empty());
    }

    // =========================================================================
    // Integration Tests
    // =========================================================================

    /// Verifies lint_yaml_tests returns clean for valid tests.
    #[test]
    fn test_lint_yaml_tests_no_issues() {
        let tests = vec![create_test_with_tags(
            "smoke_test",
            "Basic smoke test",
            "echo",
            vec!["smoke"],
        )];

        let mut sources = HashMap::new();
        sources.insert("smoke_test".to_string(), PathBuf::from("tests.yml"));

        let result = lint_yaml_tests_with_options(&tests, &sources, true);

        // Should have no errors (skipping command check)
        assert!(result.is_clean());
    }

    /// Verifies lint_yaml_tests detects multiple rule violations.
    #[test]
    fn test_lint_yaml_tests_multiple_issues() {
        let tests = vec![
            ExternalTestDefinition {
                id: "test1".to_string(),
                description: "".to_string(), // Y001
                command: "echo".to_string(),
                tags: vec!["Invalid".to_string()], // Y002
                ..Default::default()
            },
            ExternalTestDefinition {
                id: "test2".to_string(),
                description: "Valid".to_string(),
                command: "echo".to_string(),
                tags: vec!["slow".to_string(), "slow".to_string()], // Y003
                timeout: Some("30x".to_string()),                   // Y005
                ..Default::default()
            },
        ];

        let mut sources = HashMap::new();
        sources.insert("test1".to_string(), PathBuf::from("file1.yml"));
        sources.insert("test2".to_string(), PathBuf::from("file2.yml"));

        let result = lint_yaml_tests_with_options(&tests, &sources, true);

        // Should have: Y001, Y002, Y003, Y005
        assert!(result.has_errors);
        assert!(result.has_warnings);
        assert!(result.total_count() >= 4);
    }
}
