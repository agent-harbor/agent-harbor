// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linter infrastructure for test catalog validation.
//!
//! This module provides a generic infrastructure for defining and running lint rules
//! against test catalog entries. It is designed to be extensible, allowing new rules
//! to be added without modifying the core linter logic.
//!
//! # Architecture
//!
//! The linter follows a plugin-style architecture:
//!
//! ```text
//! Linter
//! ├── rules: Vec<Box<dyn LintRule>>
//! └── run(entries) -> LintResult
//!     └── For each entry, check against all rules
//!         └── LintRule::check(entry) -> Vec<LintDiagnostic>
//!
//! LintResult
//! ├── diagnostics: Vec<LintDiagnostic>
//! ├── has_errors: bool
//! └── has_warnings: bool
//! ```
//!
//! # Exit Codes
//!
//! The linter uses standard exit codes defined in [`LintExitCode`]:
//! - `SUCCESS (0)`: No violations found
//! - `VIOLATIONS (1)`: One or more violations detected
//! - `TOOL_ERROR (2)`: Internal tool error (e.g., failed to parse catalog)
//!
//! # Output Formats
//!
//! The lint command supports two output formats (see [`output`] module):
//! - **Human**: Colored diagnostic output with summary line (default)
//! - **JSON**: Structured JSON for CI parsing
//!
//! # Usage
//!
//! ```rust
//! use cargo_test_catalog::lint::{Linter, LintRule, LintDiagnostic, LintSeverity};
//! use cargo_test_catalog::catalog::CatalogEntry;
//!
//! // Define a custom lint rule
//! struct RequireOwnerRule;
//!
//! impl LintRule for RequireOwnerRule {
//!     fn id(&self) -> &'static str {
//!         "require-owner"
//!     }
//!
//!     fn description(&self) -> &'static str {
//!         "Ensures all tests have an owner specified"
//!     }
//!
//!     fn severity(&self) -> LintSeverity {
//!         LintSeverity::Warning
//!     }
//!
//!     fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic> {
//!         if entry.owner.is_none() {
//!             vec![LintDiagnostic::new(
//!                 self.id(),
//!                 "Test is missing an owner",
//!                 self.severity(),
//!                 entry,
//!             )]
//!         } else {
//!             vec![]
//!         }
//!     }
//! }
//!
//! // Create and configure linter
//! let mut linter = Linter::new();
//! linter.add_rule(Box::new(RequireOwnerRule));
//!
//! // Run against catalog entries
//! # let entries: Vec<CatalogEntry> = vec![];
//! let result = linter.run(&entries);
//!
//! // Check results
//! if result.has_errors {
//!     eprintln!("Linting failed with errors");
//! }
//! ```
//!
//! # Diagnostic Format
//!
//! Diagnostics are formatted for easy consumption by both humans and tools:
//!
//! ```text
//! file.rs:42: [ERROR] RULE-ID: message (test_id)
//! ```
//!
//! When no source location is available:
//!
//! ```text
//! <unknown>: [WARNING] RULE-ID: message (test_id)
//! ```

pub mod output;
pub mod rules;
pub mod yaml_rules;

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::catalog::CatalogEntry;
use crate::config::TestCatalogConfig;
use rules::{
    DuplicateTagsRule, InvalidSlugRule, MissingDocsRule, MissingSummaryRule, MissingTagsRule,
    UnknownTagRule,
};

// =============================================================================
// Exit Codes
// =============================================================================

/// Standard exit codes for the lint command.
///
/// These exit codes follow common conventions for CLI tools:
/// - 0 indicates success (no violations)
/// - 1 indicates failure due to detected violations
/// - 2 indicates a tool/internal error
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::LintExitCode;
///
/// // Check exit code values
/// assert_eq!(LintExitCode::SUCCESS, 0);
/// assert_eq!(LintExitCode::VIOLATIONS, 1);
/// assert_eq!(LintExitCode::TOOL_ERROR, 2);
///
/// // Convert from LintResult
/// use cargo_test_catalog::lint::LintResult;
///
/// let result = LintResult::new();
/// assert_eq!(LintExitCode::from(&result).0, LintExitCode::SUCCESS);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintExitCode(pub i32);

impl LintExitCode {
    /// Success - no lint violations found.
    pub const SUCCESS: i32 = 0;

    /// Violations - one or more lint violations detected.
    pub const VIOLATIONS: i32 = 1;

    /// Tool error - internal error during linting (e.g., failed to parse catalog).
    pub const TOOL_ERROR: i32 = 2;

    /// Create a new exit code with the given value.
    pub const fn new(code: i32) -> Self {
        Self(code)
    }

    /// Get the exit code value.
    pub const fn code(&self) -> i32 {
        self.0
    }

    /// Check if the exit code indicates success.
    pub const fn is_success(&self) -> bool {
        self.0 == Self::SUCCESS
    }

    /// Check if the exit code indicates violations were found.
    pub const fn has_violations(&self) -> bool {
        self.0 == Self::VIOLATIONS
    }

    /// Check if the exit code indicates a tool error.
    pub const fn is_tool_error(&self) -> bool {
        self.0 == Self::TOOL_ERROR
    }
}

impl Default for LintExitCode {
    fn default() -> Self {
        Self(Self::SUCCESS)
    }
}

impl From<&LintResult> for LintExitCode {
    fn from(result: &LintResult) -> Self {
        if result.has_errors || result.has_warnings {
            Self(Self::VIOLATIONS)
        } else {
            Self(Self::SUCCESS)
        }
    }
}

impl fmt::Display for LintExitCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

// =============================================================================
// Severity
// =============================================================================

/// Severity level for lint diagnostics.
///
/// Severity determines how violations are reported and whether they cause
/// the lint command to fail.
///
/// # Behavior
///
/// - `Error`: Indicates a critical violation that should cause the lint command
///   to exit with a non-zero status code.
/// - `Warning`: Indicates a potential issue that should be reported but may not
///   necessarily cause failure (depending on configuration).
///
/// # Serialization
///
/// Severities are serialized in lowercase for JSON output:
/// - `Error` -> `"error"`
/// - `Warning` -> `"warning"`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LintSeverity {
    /// Error severity - critical violation that should cause lint failure.
    Error,
    /// Warning severity - potential issue that may not cause failure.
    Warning,
}

impl fmt::Display for LintSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LintSeverity::Error => write!(f, "ERROR"),
            LintSeverity::Warning => write!(f, "WARNING"),
        }
    }
}

impl LintSeverity {
    /// Check if this severity is an error.
    pub const fn is_error(&self) -> bool {
        matches!(self, LintSeverity::Error)
    }

    /// Check if this severity is a warning.
    pub const fn is_warning(&self) -> bool {
        matches!(self, LintSeverity::Warning)
    }
}

// =============================================================================
// Diagnostic
// =============================================================================

/// A single lint diagnostic (violation or warning).
///
/// A diagnostic captures all relevant information about a lint finding,
/// including the rule that triggered it, the severity, the message, and
/// the location (if available).
///
/// # Format
///
/// Diagnostics can be formatted for display using the [`Display`] trait:
///
/// ```text
/// file.rs:42: [ERROR] RULE-ID: message (test_id)
/// ```
///
/// # Serialization
///
/// Diagnostics can be serialized to JSON for tool consumption:
///
/// ```json
/// {
///   "rule_id": "require-owner",
///   "message": "Test is missing an owner",
///   "severity": "warning",
///   "file": "tests/auth.rs",
///   "line": 42,
///   "test_id": "my_crate/test:integration::test_login"
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintDiagnostic {
    /// The ID of the lint rule that generated this diagnostic.
    pub rule_id: String,

    /// A human-readable message describing the violation.
    pub message: String,

    /// The severity level of this diagnostic.
    pub severity: LintSeverity,

    /// The source file path (if available).
    ///
    /// This is `None` if the test was generated by a macro or if rustdoc
    /// didn't provide location information.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,

    /// The line number where the violation occurred (if available).
    ///
    /// Line numbers are 1-indexed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,

    /// The ID of the test entry that triggered this diagnostic.
    pub test_id: String,
}

impl LintDiagnostic {
    /// Create a new diagnostic from a lint rule check.
    ///
    /// This constructor extracts source location information from the
    /// catalog entry when available.
    ///
    /// # Arguments
    ///
    /// * `rule_id` - The ID of the lint rule generating this diagnostic.
    /// * `message` - A human-readable description of the violation.
    /// * `severity` - The severity level of the diagnostic.
    /// * `entry` - The catalog entry that triggered the diagnostic.
    ///
    /// # Example
    ///
    /// ```rust
    /// use cargo_test_catalog::lint::{LintDiagnostic, LintSeverity};
    /// use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs};
    ///
    /// let entry = CatalogEntry {
    ///     id: "my_crate/lib:my_crate::test_foo".to_string(),
    ///     id_hash: None,
    ///     package: "my_crate".to_string(),
    ///     target_kind: "lib".to_string(),
    ///     target_name: "my_crate".to_string(),
    ///     path: "test_foo".to_string(),
    ///     summary: None,
    ///     details_markdown: None,
    ///     tags: vec![],
    ///     owner: None,
    ///     ticket: None,
    ///     timeout: None,
    ///     attrs: TestAttrs::default(),
    ///     source: None,
    ///     origin: Origin::Rustdoc,
    ///     origin_ref: None,
    /// };
    ///
    /// let diagnostic = LintDiagnostic::new(
    ///     "require-owner",
    ///     "Test is missing an owner",
    ///     LintSeverity::Warning,
    ///     &entry,
    /// );
    ///
    /// assert_eq!(diagnostic.rule_id, "require-owner");
    /// assert_eq!(diagnostic.test_id, "my_crate/lib:my_crate::test_foo");
    /// ```
    pub fn new(rule_id: &str, message: &str, severity: LintSeverity, entry: &CatalogEntry) -> Self {
        let (file, line) = entry
            .source
            .as_ref()
            .map(|s| (Some(s.file.display().to_string()), Some(s.line)))
            .unwrap_or((None, None));

        Self {
            rule_id: rule_id.to_string(),
            message: message.to_string(),
            severity,
            file,
            line,
            test_id: entry.id.clone(),
        }
    }

    /// Create a diagnostic with explicit file and line information.
    ///
    /// This is useful when creating diagnostics for situations where the
    /// source location differs from the catalog entry's source.
    ///
    /// # Arguments
    ///
    /// * `rule_id` - The ID of the lint rule generating this diagnostic.
    /// * `message` - A human-readable description of the violation.
    /// * `severity` - The severity level of the diagnostic.
    /// * `file` - The source file path (or `None` if unknown).
    /// * `line` - The line number (or `None` if unknown).
    /// * `test_id` - The test ID associated with this diagnostic.
    pub fn with_location(
        rule_id: &str,
        message: &str,
        severity: LintSeverity,
        file: Option<String>,
        line: Option<u32>,
        test_id: &str,
    ) -> Self {
        Self {
            rule_id: rule_id.to_string(),
            message: message.to_string(),
            severity,
            file,
            line,
            test_id: test_id.to_string(),
        }
    }

    /// Check if this diagnostic is an error.
    pub fn is_error(&self) -> bool {
        self.severity.is_error()
    }

    /// Check if this diagnostic is a warning.
    pub fn is_warning(&self) -> bool {
        self.severity.is_warning()
    }

    /// Format the source location for display.
    ///
    /// Returns a string in the format `file:line` or `<unknown>` if no
    /// location information is available.
    pub fn location_string(&self) -> String {
        match (&self.file, self.line) {
            (Some(file), Some(line)) => format!("{}:{}", file, line),
            (Some(file), None) => file.clone(),
            (None, Some(line)) => format!("<unknown>:{}", line),
            (None, None) => "<unknown>".to_string(),
        }
    }
}

impl fmt::Display for LintDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: [{}] {}: {} ({})",
            self.location_string(),
            self.severity,
            self.rule_id,
            self.message,
            self.test_id
        )
    }
}

// =============================================================================
// LintResult
// =============================================================================

/// Result of running the linter against a catalog.
///
/// This struct aggregates all diagnostics from all rules and provides
/// convenience methods for querying the results.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::{LintResult, LintDiagnostic, LintSeverity, LintExitCode};
///
/// let mut result = LintResult::new();
///
/// // Initially no issues
/// assert!(!result.has_errors);
/// assert!(!result.has_warnings);
/// assert!(result.diagnostics.is_empty());
/// assert_eq!(LintExitCode::from(&result).code(), LintExitCode::SUCCESS);
///
/// // Add a warning
/// result.add_diagnostic(LintDiagnostic::with_location(
///     "missing-docs",
///     "Test is missing documentation",
///     LintSeverity::Warning,
///     Some("src/lib.rs".to_string()),
///     Some(42),
///     "my_crate/lib:my_crate::test_foo",
/// ));
///
/// assert!(result.has_warnings);
/// assert!(!result.has_errors);
/// assert_eq!(result.diagnostics.len(), 1);
/// assert_eq!(LintExitCode::from(&result).code(), LintExitCode::VIOLATIONS);
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LintResult {
    /// All diagnostics collected from running lint rules.
    pub diagnostics: Vec<LintDiagnostic>,

    /// Whether any error-level diagnostics were found.
    pub has_errors: bool,

    /// Whether any warning-level diagnostics were found.
    pub has_warnings: bool,
}

impl LintResult {
    /// Create a new empty lint result.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a diagnostic to the result.
    ///
    /// This automatically updates the `has_errors` and `has_warnings` flags
    /// based on the diagnostic's severity.
    pub fn add_diagnostic(&mut self, diagnostic: LintDiagnostic) {
        match diagnostic.severity {
            LintSeverity::Error => self.has_errors = true,
            LintSeverity::Warning => self.has_warnings = true,
        }
        self.diagnostics.push(diagnostic);
    }

    /// Add multiple diagnostics to the result.
    ///
    /// This is more efficient than calling `add_diagnostic` in a loop as it
    /// pre-computes the error/warning flags.
    pub fn add_diagnostics(&mut self, diagnostics: Vec<LintDiagnostic>) {
        for diagnostic in diagnostics {
            self.add_diagnostic(diagnostic);
        }
    }

    /// Merge another lint result into this one.
    ///
    /// This combines the diagnostics from both results and updates the
    /// error/warning flags accordingly.
    pub fn merge(&mut self, other: LintResult) {
        self.has_errors = self.has_errors || other.has_errors;
        self.has_warnings = self.has_warnings || other.has_warnings;
        self.diagnostics.extend(other.diagnostics);
    }

    /// Get the count of error-level diagnostics.
    pub fn error_count(&self) -> usize {
        self.diagnostics.iter().filter(|d| d.is_error()).count()
    }

    /// Get the count of warning-level diagnostics.
    pub fn warning_count(&self) -> usize {
        self.diagnostics.iter().filter(|d| d.is_warning()).count()
    }

    /// Get the total count of diagnostics.
    pub fn total_count(&self) -> usize {
        self.diagnostics.len()
    }

    /// Check if there are no diagnostics.
    pub fn is_clean(&self) -> bool {
        self.diagnostics.is_empty()
    }

    /// Get the appropriate exit code for this result.
    pub fn exit_code(&self) -> LintExitCode {
        LintExitCode::from(self)
    }

    /// Get an iterator over error-level diagnostics.
    pub fn errors(&self) -> impl Iterator<Item = &LintDiagnostic> {
        self.diagnostics.iter().filter(|d| d.is_error())
    }

    /// Get an iterator over warning-level diagnostics.
    pub fn warnings(&self) -> impl Iterator<Item = &LintDiagnostic> {
        self.diagnostics.iter().filter(|d| d.is_warning())
    }

    /// Format a summary of the lint results.
    ///
    /// Returns a string like "Found 3 errors and 5 warnings" or "No issues found".
    pub fn summary(&self) -> String {
        let errors = self.error_count();
        let warnings = self.warning_count();

        match (errors, warnings) {
            (0, 0) => "No issues found".to_string(),
            (1, 0) => "Found 1 error".to_string(),
            (e, 0) => format!("Found {} errors", e),
            (0, 1) => "Found 1 warning".to_string(),
            (0, w) => format!("Found {} warnings", w),
            (1, 1) => "Found 1 error and 1 warning".to_string(),
            (1, w) => format!("Found 1 error and {} warnings", w),
            (e, 1) => format!("Found {} errors and 1 warning", e),
            (e, w) => format!("Found {} errors and {} warnings", e, w),
        }
    }
}

// =============================================================================
// LintRule Trait
// =============================================================================

/// Trait for implementing lint rules.
///
/// A lint rule defines a specific check that is applied to each catalog entry.
/// Rules are identified by a unique ID and have an associated severity level.
///
/// # Implementing a Rule
///
/// To implement a lint rule, create a struct and implement this trait:
///
/// ```rust
/// use cargo_test_catalog::lint::{LintRule, LintDiagnostic, LintSeverity};
/// use cargo_test_catalog::catalog::CatalogEntry;
///
/// /// Ensures all tests have at least one tag.
/// struct RequireTagsRule;
///
/// impl LintRule for RequireTagsRule {
///     fn id(&self) -> &'static str {
///         "require-tags"
///     }
///
///     fn description(&self) -> &'static str {
///         "Ensures all tests have at least one classification tag"
///     }
///
///     fn severity(&self) -> LintSeverity {
///         LintSeverity::Warning
///     }
///
///     fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic> {
///         if entry.tags.is_empty() {
///             vec![LintDiagnostic::new(
///                 self.id(),
///                 "Test has no classification tags",
///                 self.severity(),
///                 entry,
///             )]
///         } else {
///             vec![]
///         }
///     }
/// }
/// ```
///
/// # Rule IDs
///
/// Rule IDs should be:
/// - Lowercase with hyphens (kebab-case)
/// - Descriptive and concise
/// - Unique across all rules
///
/// Examples: `require-owner`, `valid-timeout`, `no-empty-tags`
///
/// # Multiple Diagnostics
///
/// A single rule can return multiple diagnostics if it detects multiple
/// issues in a single entry:
///
/// ```rust
/// # use cargo_test_catalog::lint::{LintRule, LintDiagnostic, LintSeverity};
/// # use cargo_test_catalog::catalog::CatalogEntry;
/// struct ValidTagsRule;
///
/// impl LintRule for ValidTagsRule {
///     fn id(&self) -> &'static str { "valid-tags" }
///     fn description(&self) -> &'static str { "Validates tag format" }
///     fn severity(&self) -> LintSeverity { LintSeverity::Error }
///
///     fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic> {
///         // Return a diagnostic for each invalid tag
///         entry.tags.iter()
///             .filter(|tag| tag.contains(' '))  // Example: no spaces allowed
///             .map(|tag| LintDiagnostic::new(
///                 self.id(),
///                 &format!("Tag '{}' contains spaces", tag),
///                 self.severity(),
///                 entry,
///             ))
///             .collect()
///     }
/// }
/// ```
pub trait LintRule: Send + Sync {
    /// Get the unique identifier for this rule.
    ///
    /// The ID should be lowercase with hyphens (kebab-case).
    fn id(&self) -> &'static str;

    /// Get a human-readable description of what this rule checks.
    fn description(&self) -> &'static str;

    /// Get the default severity level for this rule.
    fn severity(&self) -> LintSeverity;

    /// Check a single catalog entry against this rule.
    ///
    /// Returns a vector of diagnostics. An empty vector indicates the
    /// entry passed the check.
    ///
    /// # Arguments
    ///
    /// * `entry` - The catalog entry to check.
    ///
    /// # Returns
    ///
    /// A vector of [`LintDiagnostic`] for any violations found.
    fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic>;
}

// =============================================================================
// Linter
// =============================================================================

/// The main linter that runs all registered rules against catalog entries.
///
/// The linter holds a collection of lint rules and provides methods to run
/// them against catalog entries. It aggregates all diagnostics from all rules
/// into a single [`LintResult`].
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::{Linter, LintRule, LintDiagnostic, LintSeverity};
/// use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs};
///
/// // Create a simple rule
/// struct RequireDocRule;
///
/// impl LintRule for RequireDocRule {
///     fn id(&self) -> &'static str { "require-docs" }
///     fn description(&self) -> &'static str { "Ensures tests have documentation" }
///     fn severity(&self) -> LintSeverity { LintSeverity::Warning }
///
///     fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic> {
///         if entry.summary.is_none() {
///             vec![LintDiagnostic::new(
///                 self.id(),
///                 "Test is missing documentation",
///                 self.severity(),
///                 entry,
///             )]
///         } else {
///             vec![]
///         }
///     }
/// }
///
/// // Create and configure linter
/// let mut linter = Linter::new();
/// linter.add_rule(Box::new(RequireDocRule));
///
/// assert_eq!(linter.rule_count(), 1);
///
/// // Create test entries
/// let entries = vec![
///     CatalogEntry {
///         id: "pkg/lib:pkg::test_with_docs".to_string(),
///         id_hash: None,
///         package: "pkg".to_string(),
///         target_kind: "lib".to_string(),
///         target_name: "pkg".to_string(),
///         path: "test_with_docs".to_string(),
///         summary: Some("This test has docs".to_string()),
///         details_markdown: None,
///         tags: vec![],
///         owner: None,
///         ticket: None,
///         timeout: None,
///         attrs: TestAttrs::default(),
///         source: None,
///         origin: Origin::Rustdoc,
///         origin_ref: None,
///     },
///     CatalogEntry {
///         id: "pkg/lib:pkg::test_no_docs".to_string(),
///         id_hash: None,
///         package: "pkg".to_string(),
///         target_kind: "lib".to_string(),
///         target_name: "pkg".to_string(),
///         path: "test_no_docs".to_string(),
///         summary: None,
///         details_markdown: None,
///         tags: vec![],
///         owner: None,
///         ticket: None,
///         timeout: None,
///         attrs: TestAttrs::default(),
///         source: None,
///         origin: Origin::Rustdoc,
///         origin_ref: None,
///     },
/// ];
///
/// // Run linter
/// let result = linter.run(&entries);
///
/// assert_eq!(result.total_count(), 1);
/// assert!(result.has_warnings);
/// assert!(!result.has_errors);
/// ```
#[derive(Default)]
pub struct Linter {
    rules: Vec<Box<dyn LintRule>>,
}

impl Linter {
    /// Create a new linter with no rules.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a lint rule to the linter.
    ///
    /// Rules are applied in the order they are added.
    ///
    /// # Arguments
    ///
    /// * `rule` - The lint rule to add.
    pub fn add_rule(&mut self, rule: Box<dyn LintRule>) {
        self.rules.push(rule);
    }

    /// Add multiple lint rules to the linter.
    ///
    /// # Arguments
    ///
    /// * `rules` - An iterator of lint rules to add.
    pub fn add_rules(&mut self, rules: impl IntoIterator<Item = Box<dyn LintRule>>) {
        self.rules.extend(rules);
    }

    /// Get the number of registered rules.
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    /// Check if the linter has any registered rules.
    pub fn has_rules(&self) -> bool {
        !self.rules.is_empty()
    }

    /// Get an iterator over the rule IDs.
    pub fn rule_ids(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.rules.iter().map(|r| r.id())
    }

    /// Run all registered rules against the provided catalog entries.
    ///
    /// This method iterates through all entries and applies each rule to
    /// each entry, collecting all diagnostics into a single result.
    ///
    /// # Arguments
    ///
    /// * `entries` - The catalog entries to lint.
    ///
    /// # Returns
    ///
    /// A [`LintResult`] containing all diagnostics from all rules.
    ///
    /// # Performance
    ///
    /// The time complexity is O(entries * rules), where each rule's check
    /// may have its own complexity.
    pub fn run(&self, entries: &[CatalogEntry]) -> LintResult {
        let mut result = LintResult::new();

        for entry in entries {
            for rule in &self.rules {
                let diagnostics = rule.check(entry);
                result.add_diagnostics(diagnostics);
            }
        }

        result
    }

    /// Run all registered rules against a single entry.
    ///
    /// This is useful for incremental linting or when processing entries
    /// one at a time.
    ///
    /// # Arguments
    ///
    /// * `entry` - The catalog entry to lint.
    ///
    /// # Returns
    ///
    /// A [`LintResult`] containing all diagnostics for this entry.
    pub fn run_single(&self, entry: &CatalogEntry) -> LintResult {
        let mut result = LintResult::new();

        for rule in &self.rules {
            let diagnostics = rule.check(entry);
            result.add_diagnostics(diagnostics);
        }

        result
    }
}

impl fmt::Debug for Linter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Linter")
            .field("rule_count", &self.rules.len())
            .field("rule_ids", &self.rule_ids().collect::<Vec<_>>())
            .finish()
    }
}

// =============================================================================
// Default Rules
// =============================================================================

/// Returns a vector containing all built-in lint rules.
///
/// This function provides a convenient way to initialize a linter with all
/// the standard rules. The rules returned are:
///
/// | ID   | Description                                      | Severity |
/// |------|--------------------------------------------------|----------|
/// | R001 | Test function has no doc comment                 | Error    |
/// | R002 | Doc comment exists but missing summary line      | Warning  |
/// | R003 | Invalid tag slug format                          | Error    |
/// | R004 | Duplicate tag in test                            | Warning  |
/// | R005 | Unknown tag - not in configured taxonomy         | Error    |
/// | R006 | Missing tags - no tags present                   | Warning  |
///
/// Note: R005 and R006 are conditionally included based on configuration.
/// Use [`rules_from_config`] to get rules that include R005 and R006 when enabled.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::{Linter, default_rules};
///
/// // Create a linter with all default rules
/// let mut linter = Linter::new();
/// linter.add_rules(default_rules());
///
/// // Verify the rules were added
/// assert_eq!(linter.rule_count(), 4);
///
/// // Check rule IDs
/// let ids: Vec<_> = linter.rule_ids().collect();
/// assert!(ids.contains(&"R001"));
/// assert!(ids.contains(&"R002"));
/// assert!(ids.contains(&"R003"));
/// assert!(ids.contains(&"R004"));
/// ```
///
/// # Usage with Custom Rules
///
/// You can combine default rules with custom rules:
///
/// ```rust
/// use cargo_test_catalog::lint::{Linter, LintRule, LintDiagnostic, LintSeverity, default_rules};
/// use cargo_test_catalog::catalog::CatalogEntry;
///
/// // Define a custom rule
/// struct CustomRule;
///
/// impl LintRule for CustomRule {
///     fn id(&self) -> &'static str { "custom" }
///     fn description(&self) -> &'static str { "Custom rule" }
///     fn severity(&self) -> LintSeverity { LintSeverity::Warning }
///     fn check(&self, _entry: &CatalogEntry) -> Vec<LintDiagnostic> { vec![] }
/// }
///
/// // Create linter with default + custom rules
/// let mut linter = Linter::new();
/// linter.add_rules(default_rules());
/// linter.add_rule(Box::new(CustomRule));
///
/// assert_eq!(linter.rule_count(), 5);
/// ```
pub fn default_rules() -> Vec<Box<dyn LintRule>> {
    vec![
        Box::new(MissingDocsRule::new()),
        Box::new(MissingSummaryRule::new()),
        Box::new(InvalidSlugRule::new()),
        Box::new(DuplicateTagsRule::new()),
    ]
}

/// Returns lint rules based on configuration, including conditional rules.
///
/// This function returns all default rules plus additional rules that are
/// enabled based on configuration:
///
/// | ID   | Description                                      | Severity | Condition                                         |
/// |------|--------------------------------------------------|----------|---------------------------------------------------|
/// | R001 | Test function has no doc comment                 | Error    | Always enabled                                    |
/// | R002 | Doc comment exists but missing summary line      | Warning  | Always enabled                                    |
/// | R003 | Invalid tag slug format                          | Error    | Always enabled                                    |
/// | R004 | Duplicate tag in test                            | Warning  | Always enabled                                    |
/// | R005 | Unknown tag - not in configured taxonomy         | Error    | `require_known_tags = true` and taxonomy defined  |
/// | R006 | Missing tags - no tags present                   | Warning  | `require_tags = true`                             |
///
/// # Arguments
///
/// * `config` - The test catalog configuration.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::{Linter, rules_from_config};
/// use cargo_test_catalog::config::TestCatalogConfig;
///
/// // Create config with taxonomy validation enabled
/// let toml = r#"
/// [taxonomy]
/// tags = ["unit", "integration"]
///
/// [defaults]
/// require_known_tags = true
/// require_tags = true
/// "#;
/// let config = TestCatalogConfig::from_toml(toml).unwrap();
///
/// // Get rules based on config
/// let rules = rules_from_config(&config);
///
/// // Should have 6 rules: R001, R002, R003, R004, R005, R006
/// assert_eq!(rules.len(), 6);
///
/// // Create linter with config-based rules
/// let mut linter = Linter::new();
/// linter.add_rules(rules);
/// ```
///
/// # Example Without Taxonomy
///
/// ```rust
/// use cargo_test_catalog::lint::{Linter, rules_from_config};
/// use cargo_test_catalog::config::TestCatalogConfig;
///
/// // Default config has no taxonomy
/// let config = TestCatalogConfig::default();
///
/// // Get rules based on config
/// let rules = rules_from_config(&config);
///
/// // Should have 4 rules: R001, R002, R003, R004 (no R005, R006)
/// assert_eq!(rules.len(), 4);
/// ```
pub fn rules_from_config(config: &TestCatalogConfig) -> Vec<Box<dyn LintRule>> {
    let mut rules = default_rules();

    // Add R005 if taxonomy is configured and require_known_tags is true
    if let Some(rule) = UnknownTagRule::from_config(config) {
        rules.push(Box::new(rule));
    }

    // Add R006 if require_tags is true
    if let Some(rule) = MissingTagsRule::from_config(config) {
        rules.push(Box::new(rule));
    }

    rules
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Origin, Source, TestAttrs};
    use std::path::PathBuf;

    // =========================================================================
    // LintExitCode Tests
    // =========================================================================

    /// Verifies LintExitCode constants have expected values.
    #[test]
    fn test_exit_code_constants() {
        assert_eq!(LintExitCode::SUCCESS, 0);
        assert_eq!(LintExitCode::VIOLATIONS, 1);
        assert_eq!(LintExitCode::TOOL_ERROR, 2);
    }

    /// Verifies LintExitCode::new creates code with correct state.
    #[test]
    fn test_exit_code_new() {
        let code = LintExitCode::new(0);
        assert_eq!(code.code(), 0);
        assert!(code.is_success());
        assert!(!code.has_violations());
        assert!(!code.is_tool_error());
    }

    /// Verifies LintExitCode::default returns SUCCESS.
    #[test]
    fn test_exit_code_default() {
        let code = LintExitCode::default();
        assert_eq!(code.code(), LintExitCode::SUCCESS);
    }

    /// Verifies exit code from empty result is SUCCESS.
    #[test]
    fn test_exit_code_from_result_success() {
        let result = LintResult::new();
        let code = LintExitCode::from(&result);
        assert_eq!(code.code(), LintExitCode::SUCCESS);
    }

    /// Verifies exit code from result with errors is VIOLATIONS.
    #[test]
    fn test_exit_code_from_result_with_errors() {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "test-rule",
            "test message",
            LintSeverity::Error,
            None,
            None,
            "test_id",
        ));
        let code = LintExitCode::from(&result);
        assert_eq!(code.code(), LintExitCode::VIOLATIONS);
    }

    /// Verifies exit code from result with warnings is VIOLATIONS.
    #[test]
    fn test_exit_code_from_result_with_warnings() {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "test-rule",
            "test message",
            LintSeverity::Warning,
            None,
            None,
            "test_id",
        ));
        let code = LintExitCode::from(&result);
        assert_eq!(code.code(), LintExitCode::VIOLATIONS);
    }

    /// Verifies LintExitCode Display shows numeric value.
    #[test]
    fn test_exit_code_display() {
        let code = LintExitCode::new(1);
        assert_eq!(format!("{}", code), "1");
    }

    // =========================================================================
    // LintSeverity Tests
    // =========================================================================

    /// Verifies LintSeverity::Error has correct properties.
    #[test]
    fn test_severity_error() {
        let severity = LintSeverity::Error;
        assert!(severity.is_error());
        assert!(!severity.is_warning());
        assert_eq!(format!("{}", severity), "ERROR");
    }

    /// Verifies LintSeverity::Warning has correct properties.
    #[test]
    fn test_severity_warning() {
        let severity = LintSeverity::Warning;
        assert!(!severity.is_error());
        assert!(severity.is_warning());
        assert_eq!(format!("{}", severity), "WARNING");
    }

    /// Verifies LintSeverity serializes to lowercase strings.
    #[test]
    fn test_severity_serialization() {
        let error = LintSeverity::Error;
        let warning = LintSeverity::Warning;

        let error_json = serde_json::to_string(&error).unwrap();
        let warning_json = serde_json::to_string(&warning).unwrap();

        assert_eq!(error_json, "\"error\"");
        assert_eq!(warning_json, "\"warning\"");
    }

    /// Verifies LintSeverity deserializes from lowercase strings.
    #[test]
    fn test_severity_deserialization() {
        let error: LintSeverity = serde_json::from_str("\"error\"").unwrap();
        let warning: LintSeverity = serde_json::from_str("\"warning\"").unwrap();

        assert_eq!(error, LintSeverity::Error);
        assert_eq!(warning, LintSeverity::Warning);
    }

    // =========================================================================
    // LintDiagnostic Tests
    // =========================================================================

    fn create_test_entry_with_source() -> CatalogEntry {
        CatalogEntry {
            id: "my_crate/lib:my_crate::test_foo".to_string(),
            id_hash: None,
            package: "my_crate".to_string(),
            target_kind: "lib".to_string(),
            target_name: "my_crate".to_string(),
            path: "test_foo".to_string(),
            summary: Some("Test summary".to_string()),
            details_markdown: None,
            tags: vec!["smoke".to_string()],
            owner: Some("team-a".to_string()),
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: Some(Source {
                file: PathBuf::from("src/lib.rs"),
                line: 42,
            }),
            origin: Origin::Rustdoc,
            origin_ref: None,
        }
    }

    fn create_test_entry_no_source() -> CatalogEntry {
        CatalogEntry {
            id: "my_crate/lib:my_crate::test_no_source".to_string(),
            id_hash: None,
            package: "my_crate".to_string(),
            target_kind: "lib".to_string(),
            target_name: "my_crate".to_string(),
            path: "test_no_source".to_string(),
            summary: None,
            details_markdown: None,
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::Rustdoc,
            origin_ref: None,
        }
    }

    /// Verifies diagnostic created from entry with source has location.
    #[test]
    fn test_diagnostic_new_with_source() {
        let entry = create_test_entry_with_source();
        let diag = LintDiagnostic::new("test-rule", "Test message", LintSeverity::Error, &entry);

        assert_eq!(diag.rule_id, "test-rule");
        assert_eq!(diag.message, "Test message");
        assert_eq!(diag.severity, LintSeverity::Error);
        assert_eq!(diag.file, Some("src/lib.rs".to_string()));
        assert_eq!(diag.line, Some(42));
        assert_eq!(diag.test_id, "my_crate/lib:my_crate::test_foo");
    }

    /// Verifies diagnostic created from entry without source has no location.
    #[test]
    fn test_diagnostic_new_without_source() {
        let entry = create_test_entry_no_source();
        let diag = LintDiagnostic::new("test-rule", "Test message", LintSeverity::Warning, &entry);

        assert_eq!(diag.file, None);
        assert_eq!(diag.line, None);
        assert_eq!(diag.test_id, "my_crate/lib:my_crate::test_no_source");
    }

    /// Verifies with_location creates diagnostic with explicit location.
    #[test]
    fn test_diagnostic_with_location() {
        let diag = LintDiagnostic::with_location(
            "custom-rule",
            "Custom message",
            LintSeverity::Error,
            Some("custom/path.rs".to_string()),
            Some(100),
            "custom_test_id",
        );

        assert_eq!(diag.rule_id, "custom-rule");
        assert_eq!(diag.file, Some("custom/path.rs".to_string()));
        assert_eq!(diag.line, Some(100));
        assert_eq!(diag.test_id, "custom_test_id");
    }

    /// Verifies is_error returns true for Error severity.
    #[test]
    fn test_diagnostic_is_error() {
        let diag =
            LintDiagnostic::with_location("rule", "msg", LintSeverity::Error, None, None, "test");
        assert!(diag.is_error());
        assert!(!diag.is_warning());
    }

    /// Verifies is_warning returns true for Warning severity.
    #[test]
    fn test_diagnostic_is_warning() {
        let diag =
            LintDiagnostic::with_location("rule", "msg", LintSeverity::Warning, None, None, "test");
        assert!(!diag.is_error());
        assert!(diag.is_warning());
    }

    /// Verifies location_string formats file:line correctly.
    #[test]
    fn test_diagnostic_location_string() {
        // With file and line
        let diag1 = LintDiagnostic::with_location(
            "rule",
            "msg",
            LintSeverity::Error,
            Some("src/lib.rs".to_string()),
            Some(42),
            "test",
        );
        assert_eq!(diag1.location_string(), "src/lib.rs:42");

        // With file only
        let diag2 = LintDiagnostic::with_location(
            "rule",
            "msg",
            LintSeverity::Error,
            Some("src/lib.rs".to_string()),
            None,
            "test",
        );
        assert_eq!(diag2.location_string(), "src/lib.rs");

        // With line only
        let diag3 = LintDiagnostic::with_location(
            "rule",
            "msg",
            LintSeverity::Error,
            None,
            Some(42),
            "test",
        );
        assert_eq!(diag3.location_string(), "<unknown>:42");

        // With neither
        let diag4 =
            LintDiagnostic::with_location("rule", "msg", LintSeverity::Error, None, None, "test");
        assert_eq!(diag4.location_string(), "<unknown>");
    }

    /// Verifies Display formats diagnostic with location and message.
    #[test]
    fn test_diagnostic_display() {
        let diag = LintDiagnostic::with_location(
            "require-owner",
            "Test is missing an owner",
            LintSeverity::Warning,
            Some("tests/auth.rs".to_string()),
            Some(42),
            "my_crate/test:integration::test_login",
        );

        let display = format!("{}", diag);
        assert_eq!(
            display,
            "tests/auth.rs:42: [WARNING] require-owner: Test is missing an owner (my_crate/test:integration::test_login)"
        );
    }

    /// Verifies Display uses unknown for missing location.
    #[test]
    fn test_diagnostic_display_no_location() {
        let diag = LintDiagnostic::with_location(
            "require-docs",
            "Missing documentation",
            LintSeverity::Error,
            None,
            None,
            "test_id",
        );

        let display = format!("{}", diag);
        assert!(display.starts_with("<unknown>:"));
        assert!(display.contains("[ERROR]"));
    }

    /// Verifies diagnostic serializes all fields to JSON.
    #[test]
    fn test_diagnostic_serialization() {
        let diag = LintDiagnostic::with_location(
            "test-rule",
            "Test message",
            LintSeverity::Warning,
            Some("src/lib.rs".to_string()),
            Some(42),
            "my_crate/lib:my_crate::test",
        );

        let json = serde_json::to_value(&diag).unwrap();

        assert_eq!(json["rule_id"], "test-rule");
        assert_eq!(json["message"], "Test message");
        assert_eq!(json["severity"], "warning");
        assert_eq!(json["file"], "src/lib.rs");
        assert_eq!(json["line"], 42);
        assert_eq!(json["test_id"], "my_crate/lib:my_crate::test");
    }

    /// Verifies serialization omits optional null fields.
    #[test]
    fn test_diagnostic_serialization_without_location() {
        let diag = LintDiagnostic::with_location(
            "test-rule",
            "Test message",
            LintSeverity::Error,
            None,
            None,
            "test_id",
        );

        let json = serde_json::to_value(&diag).unwrap();

        // Optional fields should be omitted
        assert!(json.get("file").is_none());
        assert!(json.get("line").is_none());
    }

    // =========================================================================
    // LintResult Tests
    // =========================================================================

    /// Verifies LintResult::new creates empty clean result.
    #[test]
    fn test_result_new() {
        let result = LintResult::new();
        assert!(result.diagnostics.is_empty());
        assert!(!result.has_errors);
        assert!(!result.has_warnings);
        assert!(result.is_clean());
    }

    /// Verifies adding error diagnostic sets has_errors flag.
    #[test]
    fn test_result_add_diagnostic_error() {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "rule",
            "msg",
            LintSeverity::Error,
            None,
            None,
            "test",
        ));

        assert!(result.has_errors);
        assert!(!result.has_warnings);
        assert_eq!(result.diagnostics.len(), 1);
        assert!(!result.is_clean());
    }

    /// Verifies adding warning diagnostic sets has_warnings flag.
    #[test]
    fn test_result_add_diagnostic_warning() {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "rule",
            "msg",
            LintSeverity::Warning,
            None,
            None,
            "test",
        ));

        assert!(!result.has_errors);
        assert!(result.has_warnings);
        assert_eq!(result.diagnostics.len(), 1);
    }

    /// Verifies add_diagnostics adds multiple and updates flags.
    #[test]
    fn test_result_add_diagnostics() {
        let mut result = LintResult::new();
        let diags = vec![
            LintDiagnostic::with_location("rule1", "msg1", LintSeverity::Error, None, None, "t1"),
            LintDiagnostic::with_location("rule2", "msg2", LintSeverity::Warning, None, None, "t2"),
        ];
        result.add_diagnostics(diags);

        assert!(result.has_errors);
        assert!(result.has_warnings);
        assert_eq!(result.diagnostics.len(), 2);
    }

    /// Verifies merge combines results and updates flags.
    #[test]
    fn test_result_merge() {
        let mut result1 = LintResult::new();
        result1.add_diagnostic(LintDiagnostic::with_location(
            "rule1",
            "msg1",
            LintSeverity::Error,
            None,
            None,
            "t1",
        ));

        let mut result2 = LintResult::new();
        result2.add_diagnostic(LintDiagnostic::with_location(
            "rule2",
            "msg2",
            LintSeverity::Warning,
            None,
            None,
            "t2",
        ));

        result1.merge(result2);

        assert!(result1.has_errors);
        assert!(result1.has_warnings);
        assert_eq!(result1.diagnostics.len(), 2);
    }

    /// Verifies error_count, warning_count, total_count are correct.
    #[test]
    fn test_result_counts() {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "rule1",
            "msg1",
            LintSeverity::Error,
            None,
            None,
            "t1",
        ));
        result.add_diagnostic(LintDiagnostic::with_location(
            "rule2",
            "msg2",
            LintSeverity::Error,
            None,
            None,
            "t2",
        ));
        result.add_diagnostic(LintDiagnostic::with_location(
            "rule3",
            "msg3",
            LintSeverity::Warning,
            None,
            None,
            "t3",
        ));

        assert_eq!(result.error_count(), 2);
        assert_eq!(result.warning_count(), 1);
        assert_eq!(result.total_count(), 3);
    }

    /// Verifies exit_code returns correct code based on diagnostics.
    #[test]
    fn test_result_exit_code() {
        let clean = LintResult::new();
        assert_eq!(clean.exit_code().code(), LintExitCode::SUCCESS);

        let mut with_errors = LintResult::new();
        with_errors.add_diagnostic(LintDiagnostic::with_location(
            "rule",
            "msg",
            LintSeverity::Error,
            None,
            None,
            "test",
        ));
        assert_eq!(with_errors.exit_code().code(), LintExitCode::VIOLATIONS);
    }

    /// Verifies errors() and warnings() iterators filter correctly.
    #[test]
    fn test_result_iterators() {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "rule1",
            "msg1",
            LintSeverity::Error,
            None,
            None,
            "t1",
        ));
        result.add_diagnostic(LintDiagnostic::with_location(
            "rule2",
            "msg2",
            LintSeverity::Warning,
            None,
            None,
            "t2",
        ));
        result.add_diagnostic(LintDiagnostic::with_location(
            "rule3",
            "msg3",
            LintSeverity::Warning,
            None,
            None,
            "t3",
        ));

        let errors: Vec<_> = result.errors().collect();
        let warnings: Vec<_> = result.warnings().collect();

        assert_eq!(errors.len(), 1);
        assert_eq!(warnings.len(), 2);
    }

    /// Verifies summary formats counts with correct pluralization.
    #[test]
    fn test_result_summary() {
        // No issues
        let clean = LintResult::new();
        assert_eq!(clean.summary(), "No issues found");

        // One error
        let mut one_error = LintResult::new();
        one_error.add_diagnostic(LintDiagnostic::with_location(
            "r",
            "m",
            LintSeverity::Error,
            None,
            None,
            "t",
        ));
        assert_eq!(one_error.summary(), "Found 1 error");

        // Multiple errors
        let mut multi_errors = LintResult::new();
        multi_errors.add_diagnostic(LintDiagnostic::with_location(
            "r",
            "m",
            LintSeverity::Error,
            None,
            None,
            "t1",
        ));
        multi_errors.add_diagnostic(LintDiagnostic::with_location(
            "r",
            "m",
            LintSeverity::Error,
            None,
            None,
            "t2",
        ));
        assert_eq!(multi_errors.summary(), "Found 2 errors");

        // One warning
        let mut one_warning = LintResult::new();
        one_warning.add_diagnostic(LintDiagnostic::with_location(
            "r",
            "m",
            LintSeverity::Warning,
            None,
            None,
            "t",
        ));
        assert_eq!(one_warning.summary(), "Found 1 warning");

        // Multiple warnings
        let mut multi_warnings = LintResult::new();
        multi_warnings.add_diagnostic(LintDiagnostic::with_location(
            "r",
            "m",
            LintSeverity::Warning,
            None,
            None,
            "t1",
        ));
        multi_warnings.add_diagnostic(LintDiagnostic::with_location(
            "r",
            "m",
            LintSeverity::Warning,
            None,
            None,
            "t2",
        ));
        multi_warnings.add_diagnostic(LintDiagnostic::with_location(
            "r",
            "m",
            LintSeverity::Warning,
            None,
            None,
            "t3",
        ));
        assert_eq!(multi_warnings.summary(), "Found 3 warnings");

        // Mixed
        let mut mixed = LintResult::new();
        mixed.add_diagnostic(LintDiagnostic::with_location(
            "r",
            "m",
            LintSeverity::Error,
            None,
            None,
            "t1",
        ));
        mixed.add_diagnostic(LintDiagnostic::with_location(
            "r",
            "m",
            LintSeverity::Warning,
            None,
            None,
            "t2",
        ));
        assert_eq!(mixed.summary(), "Found 1 error and 1 warning");

        // Many mixed
        mixed.add_diagnostic(LintDiagnostic::with_location(
            "r",
            "m",
            LintSeverity::Error,
            None,
            None,
            "t3",
        ));
        mixed.add_diagnostic(LintDiagnostic::with_location(
            "r",
            "m",
            LintSeverity::Warning,
            None,
            None,
            "t4",
        ));
        assert_eq!(mixed.summary(), "Found 2 errors and 2 warnings");
    }

    // =========================================================================
    // Linter Tests
    // =========================================================================

    /// A simple mock rule for testing that checks if owner is present.
    struct MockRequireOwnerRule;

    impl LintRule for MockRequireOwnerRule {
        fn id(&self) -> &'static str {
            "mock-require-owner"
        }

        fn description(&self) -> &'static str {
            "Mock rule that requires an owner"
        }

        fn severity(&self) -> LintSeverity {
            LintSeverity::Warning
        }

        fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic> {
            if entry.owner.is_none() {
                vec![LintDiagnostic::new(
                    self.id(),
                    "Test is missing an owner",
                    self.severity(),
                    entry,
                )]
            } else {
                vec![]
            }
        }
    }

    /// A mock rule that always fails with an error.
    struct MockAlwaysErrorRule;

    impl LintRule for MockAlwaysErrorRule {
        fn id(&self) -> &'static str {
            "mock-always-error"
        }

        fn description(&self) -> &'static str {
            "Mock rule that always reports an error"
        }

        fn severity(&self) -> LintSeverity {
            LintSeverity::Error
        }

        fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic> {
            vec![LintDiagnostic::new(
                self.id(),
                "This rule always fails",
                self.severity(),
                entry,
            )]
        }
    }

    /// A mock rule that checks for empty tags.
    struct MockRequireTagsRule;

    impl LintRule for MockRequireTagsRule {
        fn id(&self) -> &'static str {
            "mock-require-tags"
        }

        fn description(&self) -> &'static str {
            "Mock rule that requires at least one tag"
        }

        fn severity(&self) -> LintSeverity {
            LintSeverity::Warning
        }

        fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic> {
            if entry.tags.is_empty() {
                vec![LintDiagnostic::new(
                    self.id(),
                    "Test has no tags",
                    self.severity(),
                    entry,
                )]
            } else {
                vec![]
            }
        }
    }

    /// Verifies Linter::new creates linter with no rules.
    #[test]
    fn test_linter_new() {
        let linter = Linter::new();
        assert_eq!(linter.rule_count(), 0);
        assert!(!linter.has_rules());
    }

    /// Verifies add_rule increments rule count.
    #[test]
    fn test_linter_add_rule() {
        let mut linter = Linter::new();
        linter.add_rule(Box::new(MockRequireOwnerRule));

        assert_eq!(linter.rule_count(), 1);
        assert!(linter.has_rules());
    }

    /// Verifies add_rules adds multiple rules at once.
    #[test]
    fn test_linter_add_rules() {
        let mut linter = Linter::new();
        linter.add_rules(vec![
            Box::new(MockRequireOwnerRule) as Box<dyn LintRule>,
            Box::new(MockRequireTagsRule) as Box<dyn LintRule>,
        ]);

        assert_eq!(linter.rule_count(), 2);
    }

    /// Verifies rule_ids returns IDs of all added rules.
    #[test]
    fn test_linter_rule_ids() {
        let mut linter = Linter::new();
        linter.add_rule(Box::new(MockRequireOwnerRule));
        linter.add_rule(Box::new(MockRequireTagsRule));

        let ids: Vec<_> = linter.rule_ids().collect();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&"mock-require-owner"));
        assert!(ids.contains(&"mock-require-tags"));
    }

    /// Verifies run with no rules produces clean result.
    #[test]
    fn test_linter_run_no_rules() {
        let linter = Linter::new();
        let entries = vec![create_test_entry_no_source()];

        let result = linter.run(&entries);

        assert!(result.is_clean());
        assert_eq!(result.total_count(), 0);
    }

    /// Verifies run with passing entry produces clean result.
    #[test]
    fn test_linter_run_no_violations() {
        let mut linter = Linter::new();
        linter.add_rule(Box::new(MockRequireOwnerRule));

        let entry = create_test_entry_with_source(); // Has an owner
        let result = linter.run(&[entry]);

        assert!(result.is_clean());
        assert!(!result.has_warnings);
        assert!(!result.has_errors);
    }

    /// Verifies run detects violations and creates diagnostics.
    #[test]
    fn test_linter_run_with_violations() {
        let mut linter = Linter::new();
        linter.add_rule(Box::new(MockRequireOwnerRule));

        let entry = create_test_entry_no_source(); // No owner
        let result = linter.run(&[entry]);

        assert!(!result.is_clean());
        assert!(result.has_warnings);
        assert!(!result.has_errors);
        assert_eq!(result.total_count(), 1);
        assert_eq!(result.diagnostics[0].rule_id, "mock-require-owner");
    }

    /// Verifies run applies all rules to each entry.
    #[test]
    fn test_linter_run_multiple_rules() {
        let mut linter = Linter::new();
        linter.add_rule(Box::new(MockRequireOwnerRule));
        linter.add_rule(Box::new(MockRequireTagsRule));

        let entry = create_test_entry_no_source(); // No owner, no tags
        let result = linter.run(&[entry]);

        // Should have two warnings (missing owner and missing tags)
        assert_eq!(result.total_count(), 2);
        assert!(result.has_warnings);
        assert!(!result.has_errors);
    }

    /// Verifies run checks each entry independently.
    #[test]
    fn test_linter_run_multiple_entries() {
        let mut linter = Linter::new();
        linter.add_rule(Box::new(MockRequireOwnerRule));

        let entries = vec![
            create_test_entry_with_source(), // Has owner - passes
            create_test_entry_no_source(),   // No owner - fails
        ];

        let result = linter.run(&entries);

        // Only one entry should fail
        assert_eq!(result.total_count(), 1);
    }

    /// Verifies run with error rule produces VIOLATIONS exit code.
    #[test]
    fn test_linter_run_with_error_rule() {
        let mut linter = Linter::new();
        linter.add_rule(Box::new(MockAlwaysErrorRule));

        let entry = create_test_entry_with_source();
        let result = linter.run(&[entry]);

        assert!(result.has_errors);
        assert!(!result.has_warnings);
        assert_eq!(result.exit_code().code(), LintExitCode::VIOLATIONS);
    }

    /// Verifies run_single checks single entry against all rules.
    #[test]
    fn test_linter_run_single() {
        let mut linter = Linter::new();
        linter.add_rule(Box::new(MockRequireOwnerRule));
        linter.add_rule(Box::new(MockRequireTagsRule));

        let entry = create_test_entry_no_source();
        let result = linter.run_single(&entry);

        assert_eq!(result.total_count(), 2);
    }

    /// Verifies Debug shows rule count and IDs.
    #[test]
    fn test_linter_debug() {
        let mut linter = Linter::new();
        linter.add_rule(Box::new(MockRequireOwnerRule));

        let debug_str = format!("{:?}", linter);
        assert!(debug_str.contains("Linter"));
        assert!(debug_str.contains("rule_count"));
        assert!(debug_str.contains("mock-require-owner"));
    }

    // =========================================================================
    // rules_from_config Tests
    // =========================================================================

    /// Verifies default config returns only base rules R001-R004.
    #[test]
    fn test_rules_from_config_default() {
        use crate::config::TestCatalogConfig;

        let config = TestCatalogConfig::default();
        let rules = super::rules_from_config(&config);

        // Should only have the 4 default rules (no R005, R006)
        assert_eq!(rules.len(), 4);
        let ids: Vec<_> = rules.iter().map(|r| r.id()).collect();
        assert!(ids.contains(&"R001"));
        assert!(ids.contains(&"R002"));
        assert!(ids.contains(&"R003"));
        assert!(ids.contains(&"R004"));
        assert!(!ids.contains(&"R005"));
        assert!(!ids.contains(&"R006"));
    }

    /// Verifies taxonomy with require_known_tags adds R005.
    #[test]
    fn test_rules_from_config_with_taxonomy_and_require_known_tags() {
        use crate::config::TestCatalogConfig;

        let toml = r#"
[taxonomy]
tags = ["unit", "integration"]

[defaults]
require_known_tags = true
"#;
        let config = TestCatalogConfig::from_toml(toml).unwrap();
        let rules = super::rules_from_config(&config);

        // Should have 5 rules: default 4 + R005
        assert_eq!(rules.len(), 5);
        let ids: Vec<_> = rules.iter().map(|r| r.id()).collect();
        assert!(ids.contains(&"R005"));
        assert!(!ids.contains(&"R006"));
    }

    /// Verifies require_tags adds R006.
    #[test]
    fn test_rules_from_config_with_require_tags() {
        use crate::config::TestCatalogConfig;

        let toml = r#"
[defaults]
require_tags = true
"#;
        let config = TestCatalogConfig::from_toml(toml).unwrap();
        let rules = super::rules_from_config(&config);

        // Should have 5 rules: default 4 + R006
        assert_eq!(rules.len(), 5);
        let ids: Vec<_> = rules.iter().map(|r| r.id()).collect();
        assert!(!ids.contains(&"R005"));
        assert!(ids.contains(&"R006"));
    }

    /// Verifies full config enables all six rules.
    #[test]
    fn test_rules_from_config_full() {
        use crate::config::TestCatalogConfig;

        let toml = r#"
[taxonomy]
tags = ["unit", "integration", "smoke"]

[defaults]
require_known_tags = true
require_tags = true
"#;
        let config = TestCatalogConfig::from_toml(toml).unwrap();
        let rules = super::rules_from_config(&config);

        // Should have 6 rules: default 4 + R005 + R006
        assert_eq!(rules.len(), 6);
        let ids: Vec<_> = rules.iter().map(|r| r.id()).collect();
        assert!(ids.contains(&"R001"));
        assert!(ids.contains(&"R002"));
        assert!(ids.contains(&"R003"));
        assert!(ids.contains(&"R004"));
        assert!(ids.contains(&"R005"));
        assert!(ids.contains(&"R006"));
    }

    /// Verifies taxonomy without require_known_tags skips R005.
    #[test]
    fn test_rules_from_config_taxonomy_without_require_known_tags() {
        use crate::config::TestCatalogConfig;

        // Taxonomy defined but require_known_tags not set
        let toml = r#"
[taxonomy]
tags = ["unit", "integration"]
"#;
        let config = TestCatalogConfig::from_toml(toml).unwrap();
        let rules = super::rules_from_config(&config);

        // R005 should not be added since require_known_tags is false
        assert_eq!(rules.len(), 4);
        let ids: Vec<_> = rules.iter().map(|r| r.id()).collect();
        assert!(!ids.contains(&"R005"));
    }

    /// Verifies require_known_tags without taxonomy skips R005.
    #[test]
    fn test_rules_from_config_require_known_tags_without_taxonomy() {
        use crate::config::TestCatalogConfig;

        // require_known_tags set but no taxonomy
        let toml = r#"
[defaults]
require_known_tags = true
"#;
        let config = TestCatalogConfig::from_toml(toml).unwrap();
        let rules = super::rules_from_config(&config);

        // R005 should not be added since taxonomy is empty
        assert_eq!(rules.len(), 4);
        let ids: Vec<_> = rules.iter().map(|r| r.id()).collect();
        assert!(!ids.contains(&"R005"));
    }
}
