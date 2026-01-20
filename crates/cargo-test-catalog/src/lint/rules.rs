// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Built-in lint rules for test catalog validation.
//!
//! This module provides the default lint rules that are applied to test catalog entries.
//! Each rule checks for specific documentation or metadata requirements.
//!
//! # Available Rules
//!
//! | ID   | Description                                      | Severity |
//! |------|--------------------------------------------------|----------|
//! | R001 | Test function has no doc comment                 | Error    |
//! | R002 | Doc comment exists but missing summary line      | Warning  |
//! | R003 | Invalid tag slug format                          | Error    |
//! | R004 | Duplicate tag in test                            | Warning  |
//! | R005 | Unknown tag - tag not in configured taxonomy     | Error    |
//! | R006 | Missing tags - no tags present                   | Warning  |
//!
//! # Usage
//!
//! ```rust
//! use cargo_test_catalog::lint::{Linter, default_rules};
//! use cargo_test_catalog::catalog::CatalogEntry;
//!
//! // Create a linter with all default rules
//! let mut linter = Linter::new();
//! linter.add_rules(default_rules());
//!
//! // Run against catalog entries
//! # let entries: Vec<CatalogEntry> = vec![];
//! let result = linter.run(&entries);
//! ```
//!
//! # Rule Details
//!
//! ## R001: Missing Docs
//!
//! This rule fires when a test function has no documentation at all. Having
//! documentation on tests is important for:
//! - Understanding the purpose and scope of each test
//! - Enabling metadata extraction (tags, owner, ticket, timeout)
//! - Maintaining test catalogs for reporting purposes
//!
//! The rule checks that at least one of `summary` or `details_markdown` is
//! present and non-empty.
//!
//! ## R002: Missing Summary
//!
//! This rule fires when a test has some documentation but the first line
//! (summary) is blank or missing. The summary line is important because:
//! - It provides a brief description visible in test reports
//! - It serves as the primary identifier in test listings
//! - It's extracted from the first non-directive line of the doc comment
//!
//! The rule fires when `details_markdown` is present but `summary` is None
//! or empty.

use std::collections::HashSet;

use crate::catalog::CatalogEntry;
use crate::lint::{LintDiagnostic, LintRule, LintSeverity};

// =============================================================================
// R001: Missing Docs Rule
// =============================================================================

/// Rule R001: Test function has no doc comment.
///
/// This rule ensures that all test functions have documentation. Documentation
/// is essential for understanding the purpose of each test and for extracting
/// metadata such as tags, owner, and ticket information.
///
/// # Fires When
///
/// - `entry.summary` is `None` or empty AND
/// - `entry.details_markdown` is `None` or empty
///
/// # Severity
///
/// Error - missing documentation is considered a significant issue that should
/// be addressed before merging code.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::rules::MissingDocsRule;
/// use cargo_test_catalog::lint::{LintRule, LintSeverity};
/// use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs};
///
/// let rule = MissingDocsRule;
///
/// // Verify rule properties
/// assert_eq!(rule.id(), "R001");
/// assert_eq!(rule.severity(), LintSeverity::Error);
///
/// // Entry with no docs will trigger the rule
/// let entry = CatalogEntry {
///     id: "pkg/lib:pkg::test_no_docs".to_string(),
///     id_hash: None,
///     package: "pkg".to_string(),
///     target_kind: "lib".to_string(),
///     target_name: "pkg".to_string(),
///     path: "test_no_docs".to_string(),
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
/// let diagnostics = rule.check(&entry);
/// assert_eq!(diagnostics.len(), 1);
/// assert_eq!(diagnostics[0].rule_id, "R001");
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct MissingDocsRule;

impl MissingDocsRule {
    /// Create a new instance of the MissingDocsRule.
    pub fn new() -> Self {
        Self
    }

    /// Check if the entry has any documentation.
    ///
    /// Returns `true` if either summary or details_markdown is present and non-empty.
    fn has_any_docs(entry: &CatalogEntry) -> bool {
        let has_summary = entry.summary.as_ref().is_some_and(|s| !s.trim().is_empty());

        let has_details = entry.details_markdown.as_ref().is_some_and(|d| !d.trim().is_empty());

        has_summary || has_details
    }
}

impl LintRule for MissingDocsRule {
    fn id(&self) -> &'static str {
        "R001"
    }

    fn description(&self) -> &'static str {
        "Test function has no doc comment"
    }

    fn severity(&self) -> LintSeverity {
        LintSeverity::Error
    }

    fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic> {
        if Self::has_any_docs(entry) {
            // Has documentation, rule passes
            vec![]
        } else {
            // No documentation at all
            vec![LintDiagnostic::new(
                self.id(),
                "Test function has no doc comment",
                self.severity(),
                entry,
            )]
        }
    }
}

// =============================================================================
// R002: Missing Summary Rule
// =============================================================================

/// Rule R002: Doc comment exists but missing summary line.
///
/// This rule ensures that test functions with documentation have a proper
/// summary line. The summary is the first non-directive, non-empty line of
/// the documentation and serves as a brief description of the test.
///
/// # Fires When
///
/// - `entry.details_markdown` is present (non-None and non-empty) AND
/// - `entry.summary` is `None` or empty
///
/// This indicates that the test has some documentation, but the first line
/// is blank or missing.
///
/// # Severity
///
/// Warning - having documentation without a summary is not critical but should
/// be improved for better test reporting.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::rules::MissingSummaryRule;
/// use cargo_test_catalog::lint::{LintRule, LintSeverity};
/// use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs};
///
/// let rule = MissingSummaryRule;
///
/// // Verify rule properties
/// assert_eq!(rule.id(), "R002");
/// assert_eq!(rule.severity(), LintSeverity::Warning);
///
/// // Entry with details but no summary will trigger the rule
/// let entry = CatalogEntry {
///     id: "pkg/lib:pkg::test_no_summary".to_string(),
///     id_hash: None,
///     package: "pkg".to_string(),
///     target_kind: "lib".to_string(),
///     target_name: "pkg".to_string(),
///     path: "test_no_summary".to_string(),
///     summary: None,
///     details_markdown: Some("Some documentation content.".to_string()),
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
/// let diagnostics = rule.check(&entry);
/// assert_eq!(diagnostics.len(), 1);
/// assert_eq!(diagnostics[0].rule_id, "R002");
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct MissingSummaryRule;

impl MissingSummaryRule {
    /// Create a new instance of the MissingSummaryRule.
    pub fn new() -> Self {
        Self
    }

    /// Check if the entry has details but no summary.
    ///
    /// Returns `true` if details_markdown is present and non-empty,
    /// but summary is None or empty.
    fn has_details_but_no_summary(entry: &CatalogEntry) -> bool {
        let has_details = entry.details_markdown.as_ref().is_some_and(|d| !d.trim().is_empty());

        let has_summary = entry.summary.as_ref().is_some_and(|s| !s.trim().is_empty());

        has_details && !has_summary
    }
}

impl LintRule for MissingSummaryRule {
    fn id(&self) -> &'static str {
        "R002"
    }

    fn description(&self) -> &'static str {
        "Doc comment exists but missing summary line"
    }

    fn severity(&self) -> LintSeverity {
        LintSeverity::Warning
    }

    fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic> {
        if Self::has_details_but_no_summary(entry) {
            // Has documentation but no summary line
            vec![LintDiagnostic::new(
                self.id(),
                "Doc comment exists but missing summary line",
                self.severity(),
                entry,
            )]
        } else {
            // Either has summary, or doesn't have details (R001 would fire instead)
            vec![]
        }
    }
}

// =============================================================================
// R003: Invalid Slug Rule
// =============================================================================

/// Maximum length allowed for a tag slug.
///
/// Tag slugs must be between 1 and 32 characters long.
pub const MAX_SLUG_LENGTH: usize = 32;

/// Rule R003: Invalid tag slug format.
///
/// This rule ensures that all tag slugs follow a valid format. Valid slugs:
/// - Must start with a lowercase letter or digit `[a-z0-9]`
/// - Can contain lowercase letters, digits, underscores, or hyphens `[a-z0-9_-]`
/// - Must be between 1 and 32 characters long
///
/// # Fires When
///
/// For each tag in `entry.tags` that does not match the pattern
/// `^[a-z0-9][a-z0-9_-]{0,31}$`.
///
/// # Severity
///
/// Error - invalid slugs can cause issues with tag-based filtering and reporting.
///
/// # Valid Slugs
///
/// - `"integration"` - all lowercase letters
/// - `"unit-test"` - lowercase with hyphens
/// - `"db_migration"` - lowercase with underscores
/// - `"a1"` - starts with letter, contains digit
/// - `"slow"` - short valid slug
/// - `"1-digit-start"` - starts with digit
///
/// # Invalid Slugs
///
/// - `"Integration"` - contains uppercase
/// - `"unit test"` - contains space
/// - `""` - empty string
/// - `"this-is-way-too-long-for-a-tag-slug"` - exceeds 32 characters
/// - `"-invalid-start"` - starts with hyphen
/// - `"_invalid_start"` - starts with underscore
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::rules::InvalidSlugRule;
/// use cargo_test_catalog::lint::{LintRule, LintSeverity};
/// use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs};
///
/// let rule = InvalidSlugRule;
///
/// // Verify rule properties
/// assert_eq!(rule.id(), "R003");
/// assert_eq!(rule.severity(), LintSeverity::Error);
///
/// // Entry with invalid tag will trigger the rule
/// let entry = CatalogEntry {
///     id: "pkg/lib:pkg::test_invalid_tag".to_string(),
///     id_hash: None,
///     package: "pkg".to_string(),
///     target_kind: "lib".to_string(),
///     target_name: "pkg".to_string(),
///     path: "test_invalid_tag".to_string(),
///     summary: Some("Test with invalid tag".to_string()),
///     details_markdown: None,
///     tags: vec!["Invalid-Tag".to_string()],  // uppercase
///     owner: None,
///     ticket: None,
///     timeout: None,
///     attrs: TestAttrs::default(),
///     source: None,
///     origin: Origin::Rustdoc,
///     origin_ref: None,
/// };
///
/// let diagnostics = rule.check(&entry);
/// assert_eq!(diagnostics.len(), 1);
/// assert_eq!(diagnostics[0].rule_id, "R003");
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct InvalidSlugRule;

impl InvalidSlugRule {
    /// Create a new instance of the InvalidSlugRule.
    pub fn new() -> Self {
        Self
    }

    /// Check if a tag slug is valid.
    ///
    /// A valid slug:
    /// - Starts with `[a-z0-9]`
    /// - Contains only `[a-z0-9_-]`
    /// - Has length between 1 and 32 (inclusive)
    ///
    /// # Arguments
    ///
    /// * `slug` - The tag slug to validate.
    ///
    /// # Returns
    ///
    /// `true` if the slug is valid, `false` otherwise.
    pub fn is_valid_slug(slug: &str) -> bool {
        // Check length constraints
        if slug.is_empty() || slug.len() > MAX_SLUG_LENGTH {
            return false;
        }

        let mut chars = slug.chars();

        // First character must be [a-z0-9]
        let first = match chars.next() {
            Some(c) => c,
            None => return false, // Empty string already handled above
        };

        if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
            return false;
        }

        // Remaining characters must be [a-z0-9_-]
        for c in chars {
            if !c.is_ascii_lowercase() && !c.is_ascii_digit() && c != '_' && c != '-' {
                return false;
            }
        }

        true
    }
}

impl LintRule for InvalidSlugRule {
    fn id(&self) -> &'static str {
        "R003"
    }

    fn description(&self) -> &'static str {
        "Invalid tag slug format"
    }

    fn severity(&self) -> LintSeverity {
        LintSeverity::Error
    }

    fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic> {
        entry
            .tags
            .iter()
            .filter(|tag| !Self::is_valid_slug(tag))
            .map(|tag| {
                LintDiagnostic::new(
                    self.id(),
                    &format!("Invalid tag slug: '{}'", tag),
                    self.severity(),
                    entry,
                )
            })
            .collect()
    }
}

// =============================================================================
// R004: Duplicate Tags Rule
// =============================================================================

/// Rule R004: Duplicate tag in test.
///
/// This rule ensures that all tags in a test are unique. Duplicate tags are
/// wasteful and may indicate copy-paste errors or confusion about tag usage.
///
/// # Fires When
///
/// The same tag appears more than once in `entry.tags`.
///
/// # Severity
///
/// Warning - duplicate tags don't prevent functionality but indicate potential
/// issues with test metadata.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::rules::DuplicateTagsRule;
/// use cargo_test_catalog::lint::{LintRule, LintSeverity};
/// use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs};
///
/// let rule = DuplicateTagsRule;
///
/// // Verify rule properties
/// assert_eq!(rule.id(), "R004");
/// assert_eq!(rule.severity(), LintSeverity::Warning);
///
/// // Entry with duplicate tags will trigger the rule
/// let entry = CatalogEntry {
///     id: "pkg/lib:pkg::test_dup_tags".to_string(),
///     id_hash: None,
///     package: "pkg".to_string(),
///     target_kind: "lib".to_string(),
///     target_name: "pkg".to_string(),
///     path: "test_dup_tags".to_string(),
///     summary: Some("Test with duplicate tags".to_string()),
///     details_markdown: None,
///     tags: vec!["slow".to_string(), "integration".to_string(), "slow".to_string()],
///     owner: None,
///     ticket: None,
///     timeout: None,
///     attrs: TestAttrs::default(),
///     source: None,
///     origin: Origin::Rustdoc,
///     origin_ref: None,
/// };
///
/// let diagnostics = rule.check(&entry);
/// assert_eq!(diagnostics.len(), 1);
/// assert_eq!(diagnostics[0].rule_id, "R004");
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct DuplicateTagsRule;

impl DuplicateTagsRule {
    /// Create a new instance of the DuplicateTagsRule.
    pub fn new() -> Self {
        Self
    }

    /// Find duplicate tags in a list of tags.
    ///
    /// Returns a vector of tags that appear more than once.
    /// Each duplicate is reported only once, regardless of how many times
    /// it appears.
    ///
    /// # Arguments
    ///
    /// * `tags` - The list of tags to check for duplicates.
    ///
    /// # Returns
    ///
    /// A vector of duplicate tag strings.
    pub fn find_duplicates(tags: &[String]) -> Vec<&str> {
        let mut seen = HashSet::new();
        let mut duplicates = HashSet::new();

        for tag in tags {
            if !seen.insert(tag.as_str()) {
                duplicates.insert(tag.as_str());
            }
        }

        // Return duplicates in a deterministic order (sorted)
        let mut result: Vec<_> = duplicates.into_iter().collect();
        result.sort();
        result
    }
}

impl LintRule for DuplicateTagsRule {
    fn id(&self) -> &'static str {
        "R004"
    }

    fn description(&self) -> &'static str {
        "Duplicate tag in test"
    }

    fn severity(&self) -> LintSeverity {
        LintSeverity::Warning
    }

    fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic> {
        Self::find_duplicates(&entry.tags)
            .into_iter()
            .map(|tag| {
                LintDiagnostic::new(
                    self.id(),
                    &format!("Duplicate tag: '{}'", tag),
                    self.severity(),
                    entry,
                )
            })
            .collect()
    }
}

// =============================================================================
// R005: Unknown Tag Rule
// =============================================================================

/// Rule R005: Unknown tag - tag not in configured taxonomy.
///
/// This rule ensures that all tags used in tests are from a known vocabulary.
/// This helps maintain consistency in tag usage across the project and prevents
/// typos or ad-hoc tags from being used.
///
/// # Configuration
///
/// This rule is only active when:
/// 1. A `[taxonomy]` section is configured with a non-empty `tags` list
/// 2. `require_known_tags = true` is set in the `[defaults]` section
///
/// # Fires When
///
/// For each tag in `entry.tags` that is not present in the configured
/// taxonomy tags list.
///
/// # Severity
///
/// Error - unknown tags should be added to the taxonomy or corrected to
/// match existing tags.
///
/// # Example Configuration
///
/// ```toml
/// [taxonomy]
/// tags = ["unit", "integration", "smoke", "slow", "database"]
///
/// [defaults]
/// require_known_tags = true
/// ```
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::rules::UnknownTagRule;
/// use cargo_test_catalog::lint::{LintRule, LintSeverity};
/// use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs};
///
/// // Create rule with allowed tags
/// let rule = UnknownTagRule::new(vec!["unit".to_string(), "integration".to_string()]);
///
/// // Verify rule properties
/// assert_eq!(rule.id(), "R005");
/// assert_eq!(rule.severity(), LintSeverity::Error);
///
/// // Entry with unknown tag will trigger the rule
/// let entry = CatalogEntry {
///     id: "pkg/lib:pkg::test_unknown_tag".to_string(),
///     id_hash: None,
///     package: "pkg".to_string(),
///     target_kind: "lib".to_string(),
///     target_name: "pkg".to_string(),
///     path: "test_unknown_tag".to_string(),
///     summary: Some("Test with unknown tag".to_string()),
///     details_markdown: None,
///     tags: vec!["unknown-tag".to_string()],
///     owner: None,
///     ticket: None,
///     timeout: None,
///     attrs: TestAttrs::default(),
///     source: None,
///     origin: Origin::Rustdoc,
///     origin_ref: None,
/// };
///
/// let diagnostics = rule.check(&entry);
/// assert_eq!(diagnostics.len(), 1);
/// assert_eq!(diagnostics[0].rule_id, "R005");
/// ```
#[derive(Debug, Clone)]
pub struct UnknownTagRule {
    /// Set of allowed tag slugs from the configured taxonomy.
    allowed_tags: HashSet<String>,
}

impl UnknownTagRule {
    /// Create a new UnknownTagRule with the specified allowed tags.
    ///
    /// # Arguments
    ///
    /// * `allowed_tags` - List of tags that are allowed in the taxonomy.
    pub fn new(allowed_tags: Vec<String>) -> Self {
        Self {
            allowed_tags: allowed_tags.into_iter().collect(),
        }
    }

    /// Create an UnknownTagRule from configuration if taxonomy validation is enabled.
    ///
    /// Returns `Some(rule)` if:
    /// - The taxonomy section has non-empty tags
    /// - `require_known_tags` is `true` in defaults
    ///
    /// Returns `None` if taxonomy validation is not enabled.
    ///
    /// # Arguments
    ///
    /// * `config` - The test catalog configuration.
    pub fn from_config(config: &crate::config::TestCatalogConfig) -> Option<Self> {
        // Only create the rule if:
        // 1. Taxonomy has tags defined
        // 2. require_known_tags is true
        if config.has_taxonomy() && config.require_known_tags() {
            Some(Self::new(config.taxonomy.tags.clone()))
        } else {
            None
        }
    }
}

impl LintRule for UnknownTagRule {
    fn id(&self) -> &'static str {
        "R005"
    }

    fn description(&self) -> &'static str {
        "Unknown tag - tag not in configured taxonomy"
    }

    fn severity(&self) -> LintSeverity {
        LintSeverity::Error
    }

    fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic> {
        entry
            .tags
            .iter()
            .filter(|tag| !self.allowed_tags.contains(*tag))
            .map(|tag| {
                LintDiagnostic::new(
                    self.id(),
                    &format!("Unknown tag '{}' not in taxonomy", tag),
                    self.severity(),
                    entry,
                )
            })
            .collect()
    }
}

// =============================================================================
// R006: Missing Tags Rule
// =============================================================================

/// Rule R006: Missing tags - no tags present when required.
///
/// This rule ensures that all tests have at least one classification tag.
/// Tags are useful for filtering tests, generating reports, and understanding
/// test coverage across different categories.
///
/// # Configuration
///
/// This rule is only active when `require_tags = true` is set in the
/// `[defaults]` section of the configuration.
///
/// # Fires When
///
/// The `entry.tags` list is empty.
///
/// # Severity
///
/// Warning - missing tags don't prevent tests from running but reduce
/// the ability to filter and categorize tests.
///
/// # Example Configuration
///
/// ```toml
/// [defaults]
/// require_tags = true
/// ```
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::lint::rules::MissingTagsRule;
/// use cargo_test_catalog::lint::{LintRule, LintSeverity};
/// use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs};
///
/// let rule = MissingTagsRule;
///
/// // Verify rule properties
/// assert_eq!(rule.id(), "R006");
/// assert_eq!(rule.severity(), LintSeverity::Warning);
///
/// // Entry with no tags will trigger the rule
/// let entry = CatalogEntry {
///     id: "pkg/lib:pkg::test_no_tags".to_string(),
///     id_hash: None,
///     package: "pkg".to_string(),
///     target_kind: "lib".to_string(),
///     target_name: "pkg".to_string(),
///     path: "test_no_tags".to_string(),
///     summary: Some("Test with no tags".to_string()),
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
/// let diagnostics = rule.check(&entry);
/// assert_eq!(diagnostics.len(), 1);
/// assert_eq!(diagnostics[0].rule_id, "R006");
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct MissingTagsRule;

impl MissingTagsRule {
    /// Create a new instance of the MissingTagsRule.
    pub fn new() -> Self {
        Self
    }

    /// Create a MissingTagsRule from configuration if tag requirement is enabled.
    ///
    /// Returns `Some(rule)` if `require_tags` is `true` in defaults.
    /// Returns `None` otherwise.
    ///
    /// # Arguments
    ///
    /// * `config` - The test catalog configuration.
    pub fn from_config(config: &crate::config::TestCatalogConfig) -> Option<Self> {
        if config.require_tags() {
            Some(Self::new())
        } else {
            None
        }
    }
}

impl LintRule for MissingTagsRule {
    fn id(&self) -> &'static str {
        "R006"
    }

    fn description(&self) -> &'static str {
        "Missing tags - no tags present"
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

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Origin, Source, TestAttrs};
    use std::path::PathBuf;

    // =========================================================================
    // Test Entry Helpers
    // =========================================================================

    /// Create a test entry with specified documentation fields.
    fn create_entry(
        id: &str,
        summary: Option<&str>,
        details: Option<&str>,
        source: Option<(&str, u32)>,
    ) -> CatalogEntry {
        create_entry_with_tags(id, summary, details, source, vec![])
    }

    /// Create a test entry with specified documentation fields and tags.
    fn create_entry_with_tags(
        id: &str,
        summary: Option<&str>,
        details: Option<&str>,
        source: Option<(&str, u32)>,
        tags: Vec<&str>,
    ) -> CatalogEntry {
        CatalogEntry {
            id: id.to_string(),
            id_hash: None,
            package: "test_pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "test_pkg".to_string(),
            path: id.to_string(),
            summary: summary.map(|s| s.to_string()),
            details_markdown: details.map(|d| d.to_string()),
            tags: tags.into_iter().map(|t| t.to_string()).collect(),
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: source.map(|(file, line)| Source {
                file: PathBuf::from(file),
                line,
            }),
            origin: Origin::Rustdoc,
            origin_ref: None,
        }
    }

    // =========================================================================
    // R001: MissingDocsRule Tests
    // =========================================================================

    /// Verifies R001 rule has correct ID, description, and severity.
    #[test]
    fn test_r001_rule_properties() {
        let rule = MissingDocsRule::new();

        assert_eq!(rule.id(), "R001");
        assert_eq!(rule.description(), "Test function has no doc comment");
        assert_eq!(rule.severity(), LintSeverity::Error);
    }

    /// Verifies R001 fires when entry has no documentation.
    #[test]
    fn test_r001_fires_for_no_docs() {
        let rule = MissingDocsRule;
        let entry = create_entry("test_no_docs", None, None, None);

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].rule_id, "R001");
        assert_eq!(diagnostics[0].severity, LintSeverity::Error);
        assert!(diagnostics[0].message.contains("no doc comment"));
    }

    /// Verifies R001 fires for empty or whitespace-only documentation.
    #[test]
    fn test_r001_fires_for_empty_summary_and_details() {
        let rule = MissingDocsRule;

        // Empty strings should be treated as missing
        let entry = create_entry("test_empty", Some(""), Some(""), None);
        let diagnostics = rule.check(&entry);
        assert_eq!(diagnostics.len(), 1);

        // Whitespace-only should be treated as missing
        let entry = create_entry("test_whitespace", Some("   "), Some("  \n  "), None);
        let diagnostics = rule.check(&entry);
        assert_eq!(diagnostics.len(), 1);
    }

    /// Verifies R001 does not fire when summary is present.
    #[test]
    fn test_r001_does_not_fire_with_summary() {
        let rule = MissingDocsRule;
        let entry = create_entry("test_with_summary", Some("Test description"), None, None);

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R001 does not fire when details are present.
    #[test]
    fn test_r001_does_not_fire_with_details() {
        let rule = MissingDocsRule;
        let entry = create_entry("test_with_details", None, Some("Full documentation."), None);

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R001 does not fire when both summary and details present.
    #[test]
    fn test_r001_does_not_fire_with_both() {
        let rule = MissingDocsRule;
        let entry = create_entry(
            "test_complete",
            Some("Summary line"),
            Some("Summary line\n\nMore details."),
            None,
        );

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R001 diagnostic includes file and line from source.
    #[test]
    fn test_r001_includes_source_location() {
        let rule = MissingDocsRule;
        let entry = create_entry("test_with_source", None, None, Some(("src/lib.rs", 42)));

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].file, Some("src/lib.rs".to_string()));
        assert_eq!(diagnostics[0].line, Some(42));
    }

    /// Verifies R001 diagnostic has None location when source missing.
    #[test]
    fn test_r001_no_source_location() {
        let rule = MissingDocsRule;
        let entry = create_entry("test_no_source", None, None, None);

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].file, None);
        assert_eq!(diagnostics[0].line, None);
    }

    // =========================================================================
    // R002: MissingSummaryRule Tests
    // =========================================================================

    /// Verifies R002 rule has correct ID, description, and severity.
    #[test]
    fn test_r002_rule_properties() {
        let rule = MissingSummaryRule::new();

        assert_eq!(rule.id(), "R002");
        assert_eq!(
            rule.description(),
            "Doc comment exists but missing summary line"
        );
        assert_eq!(rule.severity(), LintSeverity::Warning);
    }

    /// Verifies R002 fires when details exist but summary missing.
    #[test]
    fn test_r002_fires_when_details_but_no_summary() {
        let rule = MissingSummaryRule;
        let entry = create_entry(
            "test_no_summary",
            None,
            Some("Documentation content."),
            None,
        );

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].rule_id, "R002");
        assert_eq!(diagnostics[0].severity, LintSeverity::Warning);
        assert!(diagnostics[0].message.contains("missing summary"));
    }

    /// Verifies R002 fires for empty or whitespace summary with details.
    #[test]
    fn test_r002_fires_when_empty_summary_but_details() {
        let rule = MissingSummaryRule;

        // Empty summary string with details
        let entry = create_entry("test_empty_summary", Some(""), Some("Content here."), None);
        let diagnostics = rule.check(&entry);
        assert_eq!(diagnostics.len(), 1);

        // Whitespace-only summary with details
        let entry = create_entry(
            "test_whitespace_summary",
            Some("   "),
            Some("Content here."),
            None,
        );
        let diagnostics = rule.check(&entry);
        assert_eq!(diagnostics.len(), 1);
    }

    /// Verifies R002 does not fire when both summary and details present.
    #[test]
    fn test_r002_does_not_fire_for_complete_docs() {
        let rule = MissingSummaryRule;
        let entry = create_entry(
            "test_complete",
            Some("Summary line"),
            Some("Summary line\n\nMore details."),
            None,
        );

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R002 does not fire when only summary is present.
    #[test]
    fn test_r002_does_not_fire_for_summary_only() {
        let rule = MissingSummaryRule;
        let entry = create_entry("test_summary_only", Some("Just a summary"), None, None);

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R002 does not fire when no docs present (R001 handles that).
    #[test]
    fn test_r002_does_not_fire_for_no_docs() {
        // R001 should fire instead, not R002
        let rule = MissingSummaryRule;
        let entry = create_entry("test_no_docs", None, None, None);

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R002 does not fire for empty details without summary.
    #[test]
    fn test_r002_does_not_fire_for_empty_details() {
        let rule = MissingSummaryRule;

        // Empty details with no summary should not fire R002
        let entry = create_entry("test_empty_details", None, Some(""), None);
        let diagnostics = rule.check(&entry);
        assert!(diagnostics.is_empty());

        // Whitespace-only details should not fire R002
        let entry = create_entry("test_whitespace_details", None, Some("   \n   "), None);
        let diagnostics = rule.check(&entry);
        assert!(diagnostics.is_empty());
    }

    /// Verifies R002 diagnostic includes file and line from source.
    #[test]
    fn test_r002_includes_source_location() {
        let rule = MissingSummaryRule;
        let entry = create_entry(
            "test_with_source",
            None,
            Some("Content"),
            Some(("tests/foo.rs", 100)),
        );

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].file, Some("tests/foo.rs".to_string()));
        assert_eq!(diagnostics[0].line, Some(100));
    }

    // =========================================================================
    // Rule Interaction Tests
    // =========================================================================

    /// Verifies R001 and R002 never fire together for same entry.
    #[test]
    fn test_r001_and_r002_mutually_exclusive() {
        // For any given entry, at most one of R001 and R002 should fire
        let r001 = MissingDocsRule;
        let r002 = MissingSummaryRule;

        // Case 1: No docs - R001 fires, R002 does not
        let entry = create_entry("no_docs", None, None, None);
        assert_eq!(r001.check(&entry).len(), 1);
        assert_eq!(r002.check(&entry).len(), 0);

        // Case 2: Details but no summary - R002 fires, R001 does not
        let entry = create_entry("details_no_summary", None, Some("Content"), None);
        assert_eq!(r001.check(&entry).len(), 0);
        assert_eq!(r002.check(&entry).len(), 1);

        // Case 3: Summary only - neither fires
        let entry = create_entry("summary_only", Some("Summary"), None, None);
        assert_eq!(r001.check(&entry).len(), 0);
        assert_eq!(r002.check(&entry).len(), 0);

        // Case 4: Complete docs - neither fires
        let entry = create_entry(
            "complete",
            Some("Summary"),
            Some("Summary\n\nDetails"),
            None,
        );
        assert_eq!(r001.check(&entry).len(), 0);
        assert_eq!(r002.check(&entry).len(), 0);
    }

    // =========================================================================
    // R003: InvalidSlugRule Tests
    // =========================================================================

    /// Verifies R003 rule has correct ID, description, and severity.
    #[test]
    fn test_r003_rule_properties() {
        let rule = InvalidSlugRule::new();

        assert_eq!(rule.id(), "R003");
        assert_eq!(rule.description(), "Invalid tag slug format");
        assert_eq!(rule.severity(), LintSeverity::Error);
    }

    /// Verifies is_valid_slug accepts valid slug formats.
    #[test]
    fn test_r003_valid_slug_validation() {
        // Valid slugs
        assert!(InvalidSlugRule::is_valid_slug("integration"));
        assert!(InvalidSlugRule::is_valid_slug("unit-test"));
        assert!(InvalidSlugRule::is_valid_slug("db_migration"));
        assert!(InvalidSlugRule::is_valid_slug("a1"));
        assert!(InvalidSlugRule::is_valid_slug("slow"));
        assert!(InvalidSlugRule::is_valid_slug("1-digit-start"));
        assert!(InvalidSlugRule::is_valid_slug("a")); // Single char
        assert!(InvalidSlugRule::is_valid_slug("0")); // Single digit
        assert!(InvalidSlugRule::is_valid_slug("a_b-c")); // Mixed separators

        // 32 characters exactly (max length)
        let max_len = "a".repeat(MAX_SLUG_LENGTH);
        assert!(InvalidSlugRule::is_valid_slug(&max_len));
    }

    /// Verifies is_valid_slug rejects invalid slug formats.
    #[test]
    fn test_r003_invalid_slug_validation() {
        // Uppercase letters
        assert!(!InvalidSlugRule::is_valid_slug("Integration"));
        assert!(!InvalidSlugRule::is_valid_slug("UPPER"));
        assert!(!InvalidSlugRule::is_valid_slug("camelCase"));

        // Spaces
        assert!(!InvalidSlugRule::is_valid_slug("unit test"));
        assert!(!InvalidSlugRule::is_valid_slug(" leading"));
        assert!(!InvalidSlugRule::is_valid_slug("trailing "));

        // Empty string
        assert!(!InvalidSlugRule::is_valid_slug(""));

        // Too long (33 characters, exceeds 32)
        let too_long = "a".repeat(MAX_SLUG_LENGTH + 1);
        assert!(!InvalidSlugRule::is_valid_slug(&too_long));

        // Invalid start characters
        assert!(!InvalidSlugRule::is_valid_slug("-hyphen-start"));
        assert!(!InvalidSlugRule::is_valid_slug("_underscore_start"));

        // Special characters
        assert!(!InvalidSlugRule::is_valid_slug("test.dot"));
        assert!(!InvalidSlugRule::is_valid_slug("test@sign"));
        assert!(!InvalidSlugRule::is_valid_slug("test#hash"));
        assert!(!InvalidSlugRule::is_valid_slug("test/slash"));
    }

    /// Verifies R003 fires for uppercase tag slugs.
    #[test]
    fn test_r003_fires_for_uppercase_slug() {
        let rule = InvalidSlugRule;
        let entry =
            create_entry_with_tags("test_uppercase", Some("Test"), None, None, vec!["Invalid"]);

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].rule_id, "R003");
        assert_eq!(diagnostics[0].severity, LintSeverity::Error);
        assert!(diagnostics[0].message.contains("Invalid"));
    }

    /// Verifies R003 fires for tag slugs containing spaces.
    #[test]
    fn test_r003_fires_for_slug_with_spaces() {
        let rule = InvalidSlugRule;
        let entry =
            create_entry_with_tags("test_spaces", Some("Test"), None, None, vec!["unit test"]);

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].rule_id, "R003");
        assert!(diagnostics[0].message.contains("unit test"));
    }

    /// Verifies R003 fires for tag slugs exceeding max length.
    #[test]
    fn test_r003_fires_for_slug_too_long() {
        let rule = InvalidSlugRule;
        let too_long = "this-is-way-too-long-for-a-tag-slug"; // 35 chars
        assert!(too_long.len() > MAX_SLUG_LENGTH);

        let entry =
            create_entry_with_tags("test_too_long", Some("Test"), None, None, vec![too_long]);

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].rule_id, "R003");
        assert!(diagnostics[0].message.contains(too_long));
    }

    /// Verifies R003 fires for empty tag slugs.
    #[test]
    fn test_r003_fires_for_empty_slug() {
        let rule = InvalidSlugRule;
        let entry = create_entry_with_tags("test_empty", Some("Test"), None, None, vec![""]);

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].rule_id, "R003");
    }

    /// Verifies R003 fires for slugs starting with hyphen or underscore.
    #[test]
    fn test_r003_fires_for_invalid_start_char() {
        let rule = InvalidSlugRule;
        let entry = create_entry_with_tags(
            "test_invalid_start",
            Some("Test"),
            None,
            None,
            vec!["-hyphen-start", "_underscore_start"],
        );

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 2);
        for diag in &diagnostics {
            assert_eq!(diag.rule_id, "R003");
        }
    }

    /// Verifies R003 does not fire for valid slug formats.
    #[test]
    fn test_r003_does_not_fire_for_valid_slugs() {
        let rule = InvalidSlugRule;
        let entry = create_entry_with_tags(
            "test_valid",
            Some("Test"),
            None,
            None,
            vec!["integration", "unit-test", "db_migration", "slow", "1test"],
        );

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R003 does not fire when no tags present.
    #[test]
    fn test_r003_does_not_fire_for_no_tags() {
        let rule = InvalidSlugRule;
        let entry = create_entry("test_no_tags", Some("Test"), None, None);

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R003 fires once for each invalid slug.
    #[test]
    fn test_r003_fires_for_multiple_invalid_slugs() {
        let rule = InvalidSlugRule;
        let entry = create_entry_with_tags(
            "test_multiple_invalid",
            Some("Test"),
            None,
            None,
            vec!["valid", "Invalid", "another valid", "Also-Invalid"],
        );

        let diagnostics = rule.check(&entry);

        // Should fire for "Invalid", "another valid", and "Also-Invalid"
        assert_eq!(diagnostics.len(), 3);
        for diag in &diagnostics {
            assert_eq!(diag.rule_id, "R003");
            assert_eq!(diag.severity, LintSeverity::Error);
        }
    }

    /// Verifies R003 diagnostic includes file and line from source.
    #[test]
    fn test_r003_includes_source_location() {
        let rule = InvalidSlugRule;
        let entry = create_entry_with_tags(
            "test_source",
            Some("Test"),
            None,
            Some(("src/test.rs", 50)),
            vec!["Invalid"],
        );

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].file, Some("src/test.rs".to_string()));
        assert_eq!(diagnostics[0].line, Some(50));
    }

    // =========================================================================
    // R004: DuplicateTagsRule Tests
    // =========================================================================

    /// Verifies R004 rule has correct ID, description, and severity.
    #[test]
    fn test_r004_rule_properties() {
        let rule = DuplicateTagsRule::new();

        assert_eq!(rule.id(), "R004");
        assert_eq!(rule.description(), "Duplicate tag in test");
        assert_eq!(rule.severity(), LintSeverity::Warning);
    }

    /// Verifies find_duplicates helper function works correctly.
    #[test]
    fn test_r004_find_duplicates_helper() {
        // No duplicates
        let tags = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert!(DuplicateTagsRule::find_duplicates(&tags).is_empty());

        // Single duplicate
        let tags = vec!["a".to_string(), "b".to_string(), "a".to_string()];
        let dups = DuplicateTagsRule::find_duplicates(&tags);
        assert_eq!(dups, vec!["a"]);

        // Multiple duplicates
        let tags = vec![
            "a".to_string(),
            "b".to_string(),
            "a".to_string(),
            "c".to_string(),
            "b".to_string(),
        ];
        let dups = DuplicateTagsRule::find_duplicates(&tags);
        assert_eq!(dups, vec!["a", "b"]); // Sorted order

        // Triple occurrence (should only report once)
        let tags = vec!["a".to_string(), "a".to_string(), "a".to_string()];
        let dups = DuplicateTagsRule::find_duplicates(&tags);
        assert_eq!(dups, vec!["a"]);

        // Empty list
        let tags: Vec<String> = vec![];
        assert!(DuplicateTagsRule::find_duplicates(&tags).is_empty());
    }

    /// Verifies R004 fires when duplicate tags are present.
    #[test]
    fn test_r004_fires_for_duplicate_tags() {
        let rule = DuplicateTagsRule;
        let entry = create_entry_with_tags(
            "test_duplicates",
            Some("Test"),
            None,
            None,
            vec!["slow", "integration", "slow"],
        );

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].rule_id, "R004");
        assert_eq!(diagnostics[0].severity, LintSeverity::Warning);
        assert!(diagnostics[0].message.contains("slow"));
    }

    /// Verifies R004 fires separately for each duplicate tag.
    #[test]
    fn test_r004_fires_for_multiple_duplicate_tags() {
        let rule = DuplicateTagsRule;
        let entry = create_entry_with_tags(
            "test_multiple_dups",
            Some("Test"),
            None,
            None,
            vec!["slow", "fast", "slow", "fast", "integration"],
        );

        let diagnostics = rule.check(&entry);

        // Should fire once for "slow" and once for "fast"
        assert_eq!(diagnostics.len(), 2);
        for diag in &diagnostics {
            assert_eq!(diag.rule_id, "R004");
            assert_eq!(diag.severity, LintSeverity::Warning);
        }

        // Check messages contain the duplicate tags
        let messages: Vec<_> = diagnostics.iter().map(|d| d.message.as_str()).collect();
        assert!(messages.iter().any(|m| m.contains("fast")));
        assert!(messages.iter().any(|m| m.contains("slow")));
    }

    /// Verifies R004 does not fire when all tags are unique.
    #[test]
    fn test_r004_does_not_fire_for_unique_tags() {
        let rule = DuplicateTagsRule;
        let entry = create_entry_with_tags(
            "test_unique",
            Some("Test"),
            None,
            None,
            vec!["slow", "integration", "unit", "smoke"],
        );

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R004 does not fire when no tags present.
    #[test]
    fn test_r004_does_not_fire_for_no_tags() {
        let rule = DuplicateTagsRule;
        let entry = create_entry("test_no_tags", Some("Test"), None, None);

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R004 does not fire with only one tag.
    #[test]
    fn test_r004_does_not_fire_for_single_tag() {
        let rule = DuplicateTagsRule;
        let entry = create_entry_with_tags("test_single", Some("Test"), None, None, vec!["slow"]);

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R004 diagnostic includes file and line from source.
    #[test]
    fn test_r004_includes_source_location() {
        let rule = DuplicateTagsRule;
        let entry = create_entry_with_tags(
            "test_source",
            Some("Test"),
            None,
            Some(("tests/dup.rs", 75)),
            vec!["slow", "slow"],
        );

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].file, Some("tests/dup.rs".to_string()));
        assert_eq!(diagnostics[0].line, Some(75));
    }

    /// Verifies R004 reports each duplicate tag only once.
    #[test]
    fn test_r004_reports_duplicate_only_once() {
        let rule = DuplicateTagsRule;
        // Tag appears 3 times, but should only get one diagnostic
        let entry = create_entry_with_tags(
            "test_triple",
            Some("Test"),
            None,
            None,
            vec!["slow", "slow", "slow"],
        );

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].message.contains("slow"));
    }

    // =========================================================================
    // R003 and R004 Interaction Tests
    // =========================================================================

    /// Verifies R003 and R004 can fire together for same entry.
    #[test]
    fn test_r003_and_r004_can_both_fire() {
        // An entry can have both invalid slugs and duplicate tags
        let r003 = InvalidSlugRule;
        let r004 = DuplicateTagsRule;

        // Invalid slug "Invalid" appears twice
        let entry = create_entry_with_tags(
            "test_both",
            Some("Test"),
            None,
            None,
            vec!["valid", "Invalid", "Invalid"],
        );

        let r003_diags = r003.check(&entry);
        let r004_diags = r004.check(&entry);

        // R003 should fire twice (once for each "Invalid")
        assert_eq!(r003_diags.len(), 2);
        // R004 should fire once for the duplicate "Invalid"
        assert_eq!(r004_diags.len(), 1);
    }

    // =========================================================================
    // R005: UnknownTagRule Tests
    // =========================================================================

    /// Verifies R005 rule has correct ID, description, and severity.
    #[test]
    fn test_r005_rule_properties() {
        let rule = UnknownTagRule::new(vec!["unit".to_string()]);

        assert_eq!(rule.id(), "R005");
        assert_eq!(
            rule.description(),
            "Unknown tag - tag not in configured taxonomy"
        );
        assert_eq!(rule.severity(), LintSeverity::Error);
    }

    /// Verifies R005 fires for tags not in taxonomy.
    #[test]
    fn test_r005_fires_for_unknown_tag() {
        let rule = UnknownTagRule::new(vec!["unit".to_string(), "integration".to_string()]);
        let entry = create_entry_with_tags(
            "test_unknown",
            Some("Test"),
            None,
            None,
            vec!["unknown-tag"],
        );

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].rule_id, "R005");
        assert_eq!(diagnostics[0].severity, LintSeverity::Error);
        assert!(diagnostics[0].message.contains("unknown-tag"));
    }

    /// Verifies R005 fires once for each unknown tag.
    #[test]
    fn test_r005_fires_for_multiple_unknown_tags() {
        let rule = UnknownTagRule::new(vec!["unit".to_string(), "integration".to_string()]);
        let entry = create_entry_with_tags(
            "test_multiple_unknown",
            Some("Test"),
            None,
            None,
            vec!["unit", "unknown1", "unknown2"],
        );

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 2);
        for diag in &diagnostics {
            assert_eq!(diag.rule_id, "R005");
        }
    }

    /// Verifies R005 does not fire for tags in taxonomy.
    #[test]
    fn test_r005_does_not_fire_for_known_tags() {
        let rule = UnknownTagRule::new(vec![
            "unit".to_string(),
            "integration".to_string(),
            "smoke".to_string(),
        ]);
        let entry = create_entry_with_tags(
            "test_known",
            Some("Test"),
            None,
            None,
            vec!["unit", "integration"],
        );

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R005 does not fire when no tags present.
    #[test]
    fn test_r005_does_not_fire_for_no_tags() {
        let rule = UnknownTagRule::new(vec!["unit".to_string()]);
        let entry = create_entry("test_no_tags", Some("Test"), None, None);

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R005 treats all tags as unknown when taxonomy is empty.
    #[test]
    fn test_r005_with_empty_taxonomy() {
        // Edge case: if allowed_tags is empty, all tags are unknown
        let rule = UnknownTagRule::new(vec![]);
        let entry = create_entry_with_tags(
            "test_empty_taxonomy",
            Some("Test"),
            None,
            None,
            vec!["unit"],
        );

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert!(diagnostics[0].message.contains("unit"));
    }

    /// Verifies R005 diagnostic includes file and line from source.
    #[test]
    fn test_r005_includes_source_location() {
        let rule = UnknownTagRule::new(vec!["unit".to_string()]);
        let entry = create_entry_with_tags(
            "test_source",
            Some("Test"),
            None,
            Some(("src/test.rs", 42)),
            vec!["unknown"],
        );

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].file, Some("src/test.rs".to_string()));
        assert_eq!(diagnostics[0].line, Some(42));
    }

    // =========================================================================
    // R006: MissingTagsRule Tests
    // =========================================================================

    /// Verifies R006 rule has correct ID, description, and severity.
    #[test]
    fn test_r006_rule_properties() {
        let rule = MissingTagsRule::new();

        assert_eq!(rule.id(), "R006");
        assert_eq!(rule.description(), "Missing tags - no tags present");
        assert_eq!(rule.severity(), LintSeverity::Warning);
    }

    /// Verifies R006 fires when entry has no tags.
    #[test]
    fn test_r006_fires_for_no_tags() {
        let rule = MissingTagsRule;
        let entry = create_entry("test_no_tags", Some("Test"), None, None);

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].rule_id, "R006");
        assert_eq!(diagnostics[0].severity, LintSeverity::Warning);
        assert!(diagnostics[0].message.contains("no tags"));
    }

    /// Verifies R006 does not fire when tags are present.
    #[test]
    fn test_r006_does_not_fire_for_tags_present() {
        let rule = MissingTagsRule;
        let entry =
            create_entry_with_tags("test_with_tags", Some("Test"), None, None, vec!["unit"]);

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R006 does not fire when multiple tags are present.
    #[test]
    fn test_r006_does_not_fire_for_multiple_tags() {
        let rule = MissingTagsRule;
        let entry = create_entry_with_tags(
            "test_multiple_tags",
            Some("Test"),
            None,
            None,
            vec!["unit", "integration", "smoke"],
        );

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    /// Verifies R006 diagnostic includes file and line from source.
    #[test]
    fn test_r006_includes_source_location() {
        let rule = MissingTagsRule;
        let entry = create_entry("test_source", Some("Test"), None, Some(("src/test.rs", 50)));

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].file, Some("src/test.rs".to_string()));
        assert_eq!(diagnostics[0].line, Some(50));
    }

    // =========================================================================
    // R005 and R006 Interaction Tests
    // =========================================================================

    /// Verifies R005 and R006 operate independently.
    #[test]
    fn test_r005_and_r006_are_independent() {
        // R005 checks for unknown tags, R006 checks for missing tags
        // They shouldn't interfere with each other
        let r005 = UnknownTagRule::new(vec!["unit".to_string()]);
        let r006 = MissingTagsRule;

        // Entry with no tags - only R006 should fire
        let entry_no_tags = create_entry("no_tags", Some("Test"), None, None);
        assert!(r005.check(&entry_no_tags).is_empty());
        assert_eq!(r006.check(&entry_no_tags).len(), 1);

        // Entry with unknown tag - only R005 should fire
        let entry_unknown =
            create_entry_with_tags("unknown", Some("Test"), None, None, vec!["unknown"]);
        assert_eq!(r005.check(&entry_unknown).len(), 1);
        assert!(r006.check(&entry_unknown).is_empty());

        // Entry with known tag - neither should fire
        let entry_known = create_entry_with_tags("known", Some("Test"), None, None, vec!["unit"]);
        assert!(r005.check(&entry_known).is_empty());
        assert!(r006.check(&entry_known).is_empty());
    }
}
