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
        CatalogEntry {
            id: id.to_string(),
            package: "test_pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "test_pkg".to_string(),
            path: id.to_string(),
            summary: summary.map(|s| s.to_string()),
            details_markdown: details.map(|d| d.to_string()),
            tags: vec![],
            owner: None,
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: source.map(|(file, line)| Source {
                file: PathBuf::from(file),
                line,
            }),
            origin: Origin::Rustdoc,
        }
    }

    // =========================================================================
    // R001: MissingDocsRule Tests
    // =========================================================================

    #[test]
    fn test_r001_rule_properties() {
        let rule = MissingDocsRule::new();

        assert_eq!(rule.id(), "R001");
        assert_eq!(rule.description(), "Test function has no doc comment");
        assert_eq!(rule.severity(), LintSeverity::Error);
    }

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

    #[test]
    fn test_r001_does_not_fire_with_summary() {
        let rule = MissingDocsRule;
        let entry = create_entry("test_with_summary", Some("Test description"), None, None);

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    #[test]
    fn test_r001_does_not_fire_with_details() {
        let rule = MissingDocsRule;
        let entry = create_entry("test_with_details", None, Some("Full documentation."), None);

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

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

    #[test]
    fn test_r001_includes_source_location() {
        let rule = MissingDocsRule;
        let entry = create_entry("test_with_source", None, None, Some(("src/lib.rs", 42)));

        let diagnostics = rule.check(&entry);

        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].file, Some("src/lib.rs".to_string()));
        assert_eq!(diagnostics[0].line, Some(42));
    }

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

    #[test]
    fn test_r002_does_not_fire_for_summary_only() {
        let rule = MissingSummaryRule;
        let entry = create_entry("test_summary_only", Some("Just a summary"), None, None);

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

    #[test]
    fn test_r002_does_not_fire_for_no_docs() {
        // R001 should fire instead, not R002
        let rule = MissingSummaryRule;
        let entry = create_entry("test_no_docs", None, None, None);

        let diagnostics = rule.check(&entry);

        assert!(diagnostics.is_empty());
    }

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
}
