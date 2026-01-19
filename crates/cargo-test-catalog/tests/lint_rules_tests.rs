// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for lint rules R001 and R002 (Milestone M11).
//!
//! These tests verify the behavior of the built-in lint rules:
//! - R001: Test function has no doc comment
//! - R002: Doc comment exists but missing summary line
//!
//! # Test Guidelines
//!
//! Following the test writing guidelines:
//! - Each test creates a unique log file capturing its full output
//! - On success: minimal output to keep logs out of AI context windows
//! - On failure: print path and size of relevant log(s)

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Result;
use tempfile::TempDir;

use cargo_test_catalog::catalog::{CatalogEntry, Origin, Source, TestAttrs};
use cargo_test_catalog::lint::rules::{MissingDocsRule, MissingSummaryRule};
use cargo_test_catalog::lint::{LintRule, LintSeverity, Linter, default_rules};

// =============================================================================
// Test Logging Utilities
// =============================================================================

/// Append diagnostic output to a log file for post-mortem debugging.
fn append_to_log(log: &Path, message: &str) -> Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(log)?;
    writeln!(file, "{}", message)?;
    Ok(())
}

/// Create a unique log file path within the temp directory.
fn unique_log(tmp: &TempDir, name: &str) -> PathBuf {
    tmp.path().join(format!("{name}.log"))
}

/// Panic with log path and size for easy debugging.
fn panic_with_log(prefix: &str, log: &Path) -> ! {
    let size = fs::metadata(log).map(|m| m.len()).unwrap_or(0);
    panic!("{prefix}: log={} ({} bytes)", log.display(), size);
}

// =============================================================================
// Test Entry Creation Helpers
// =============================================================================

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

// =============================================================================
// R001: Missing Docs Rule Tests
// =============================================================================

/// Test R001 fires for missing docs.
///
/// Verifies that the rule produces a diagnostic when both summary and
/// details_markdown are None.
#[test]
fn test_r001_fires_for_missing_docs() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "r001-fires-missing-docs");

    append_to_log(&log, "Testing R001 fires for missing docs...")?;

    let rule = MissingDocsRule::new();

    // Entry with no documentation at all
    let entry = create_entry("test_no_docs", None, None, None);
    let diagnostics = rule.check(&entry);

    append_to_log(&log, &format!("Diagnostic count: {}", diagnostics.len()))?;

    if diagnostics.len() != 1 {
        append_to_log(
            &log,
            &format!("Expected 1 diagnostic, got {}", diagnostics.len()),
        )?;
        panic_with_log("R001 should fire for entry with no docs", &log);
    }

    if diagnostics[0].rule_id != "R001" {
        append_to_log(
            &log,
            &format!("Expected rule_id R001, got {}", diagnostics[0].rule_id),
        )?;
        panic_with_log("Wrong rule_id in diagnostic", &log);
    }

    if diagnostics[0].severity != LintSeverity::Error {
        append_to_log(&log, "Expected Error severity")?;
        panic_with_log("R001 should have Error severity", &log);
    }

    append_to_log(&log, "test_r001_fires_for_missing_docs: PASSED")?;

    Ok(())
}

/// Test R001 fires for empty strings.
///
/// Verifies that empty and whitespace-only strings are treated as missing.
#[test]
fn test_r001_fires_for_empty_docs() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "r001-fires-empty-docs");

    append_to_log(&log, "Testing R001 fires for empty docs...")?;

    let rule = MissingDocsRule::new();

    // Empty strings
    let entry = create_entry("test_empty", Some(""), Some(""), None);
    let diagnostics = rule.check(&entry);

    if diagnostics.len() != 1 {
        append_to_log(
            &log,
            &format!(
                "Expected 1 diagnostic for empty strings, got {}",
                diagnostics.len()
            ),
        )?;
        panic_with_log("R001 should fire for empty strings", &log);
    }

    // Whitespace-only strings
    let entry = create_entry("test_whitespace", Some("   "), Some("  \n  "), None);
    let diagnostics = rule.check(&entry);

    if diagnostics.len() != 1 {
        append_to_log(
            &log,
            &format!(
                "Expected 1 diagnostic for whitespace, got {}",
                diagnostics.len()
            ),
        )?;
        panic_with_log("R001 should fire for whitespace-only strings", &log);
    }

    append_to_log(&log, "test_r001_fires_for_empty_docs: PASSED")?;

    Ok(())
}

/// Test R001 does not fire when docs are present.
///
/// Verifies that the rule does not produce a diagnostic when either
/// summary or details_markdown is present and non-empty.
#[test]
fn test_r001_does_not_fire_when_docs_present() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "r001-not-fire-docs-present");

    append_to_log(&log, "Testing R001 does not fire when docs present...")?;

    let rule = MissingDocsRule::new();

    // Case 1: Summary only
    let entry = create_entry("test_summary_only", Some("Test description"), None, None);
    let diagnostics = rule.check(&entry);

    if !diagnostics.is_empty() {
        append_to_log(&log, "R001 should not fire when summary is present")?;
        panic_with_log("Unexpected diagnostic for entry with summary", &log);
    }

    // Case 2: Details only
    let entry = create_entry("test_details_only", None, Some("Full documentation."), None);
    let diagnostics = rule.check(&entry);

    if !diagnostics.is_empty() {
        append_to_log(&log, "R001 should not fire when details are present")?;
        panic_with_log("Unexpected diagnostic for entry with details", &log);
    }

    // Case 3: Both present
    let entry = create_entry(
        "test_both",
        Some("Summary line"),
        Some("Summary line\n\nMore details."),
        None,
    );
    let diagnostics = rule.check(&entry);

    if !diagnostics.is_empty() {
        append_to_log(&log, "R001 should not fire when both are present")?;
        panic_with_log("Unexpected diagnostic for entry with both", &log);
    }

    append_to_log(&log, "test_r001_does_not_fire_when_docs_present: PASSED")?;

    Ok(())
}

// =============================================================================
// R002: Missing Summary Rule Tests
// =============================================================================

/// Test R002 fires when summary is blank but details exist.
///
/// Verifies that the rule produces a diagnostic when details_markdown is
/// present but summary is None or empty.
#[test]
fn test_r002_fires_when_summary_blank_but_details_exist() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "r002-fires-summary-blank");

    append_to_log(
        &log,
        "Testing R002 fires when summary blank but details exist...",
    )?;

    let rule = MissingSummaryRule::new();

    // Case 1: summary is None, details is present
    let entry = create_entry(
        "test_no_summary",
        None,
        Some("Documentation content."),
        None,
    );
    let diagnostics = rule.check(&entry);

    append_to_log(
        &log,
        &format!("Case 1 diagnostic count: {}", diagnostics.len()),
    )?;

    if diagnostics.len() != 1 {
        append_to_log(
            &log,
            &format!(
                "Expected 1 diagnostic for None summary, got {}",
                diagnostics.len()
            ),
        )?;
        panic_with_log("R002 should fire when summary is None", &log);
    }

    if diagnostics[0].rule_id != "R002" {
        append_to_log(
            &log,
            &format!("Expected rule_id R002, got {}", diagnostics[0].rule_id),
        )?;
        panic_with_log("Wrong rule_id in diagnostic", &log);
    }

    if diagnostics[0].severity != LintSeverity::Warning {
        append_to_log(&log, "Expected Warning severity")?;
        panic_with_log("R002 should have Warning severity", &log);
    }

    // Case 2: summary is empty string, details is present
    let entry = create_entry("test_empty_summary", Some(""), Some("Content here."), None);
    let diagnostics = rule.check(&entry);

    if diagnostics.len() != 1 {
        append_to_log(
            &log,
            &format!(
                "Expected 1 diagnostic for empty summary, got {}",
                diagnostics.len()
            ),
        )?;
        panic_with_log("R002 should fire for empty summary string", &log);
    }

    // Case 3: summary is whitespace-only, details is present
    let entry = create_entry(
        "test_whitespace_summary",
        Some("   "),
        Some("Content here."),
        None,
    );
    let diagnostics = rule.check(&entry);

    if diagnostics.len() != 1 {
        append_to_log(
            &log,
            &format!(
                "Expected 1 diagnostic for whitespace summary, got {}",
                diagnostics.len()
            ),
        )?;
        panic_with_log("R002 should fire for whitespace-only summary", &log);
    }

    append_to_log(
        &log,
        "test_r002_fires_when_summary_blank_but_details_exist: PASSED",
    )?;

    Ok(())
}

/// Test R002 does not fire for complete docs.
///
/// Verifies that the rule does not produce a diagnostic when both
/// summary and details are present and non-empty.
#[test]
fn test_r002_does_not_fire_for_complete_docs() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "r002-not-fire-complete-docs");

    append_to_log(&log, "Testing R002 does not fire for complete docs...")?;

    let rule = MissingSummaryRule::new();

    // Complete documentation
    let entry = create_entry(
        "test_complete",
        Some("Summary line"),
        Some("Summary line\n\nMore details."),
        None,
    );
    let diagnostics = rule.check(&entry);

    if !diagnostics.is_empty() {
        append_to_log(&log, "R002 should not fire for complete docs")?;
        panic_with_log("Unexpected diagnostic for complete docs", &log);
    }

    // Summary only (no details)
    let entry = create_entry("test_summary_only", Some("Just a summary"), None, None);
    let diagnostics = rule.check(&entry);

    if !diagnostics.is_empty() {
        append_to_log(&log, "R002 should not fire for summary-only")?;
        panic_with_log("Unexpected diagnostic for summary-only", &log);
    }

    // No docs at all (R001 should fire, not R002)
    let entry = create_entry("test_no_docs", None, None, None);
    let diagnostics = rule.check(&entry);

    if !diagnostics.is_empty() {
        append_to_log(&log, "R002 should not fire when no docs present")?;
        panic_with_log("R002 fired when R001 should handle this case", &log);
    }

    // Empty details (should not fire because details is effectively absent)
    let entry = create_entry("test_empty_details", None, Some(""), None);
    let diagnostics = rule.check(&entry);

    if !diagnostics.is_empty() {
        append_to_log(&log, "R002 should not fire for empty details")?;
        panic_with_log("Unexpected diagnostic for empty details", &log);
    }

    append_to_log(&log, "test_r002_does_not_fire_for_complete_docs: PASSED")?;

    Ok(())
}

// =============================================================================
// Source Location Tests
// =============================================================================

/// Test that rules include file and line in diagnostics.
///
/// Verifies that diagnostics contain source location information when
/// the catalog entry has a source field.
#[test]
fn test_rules_include_file_line_in_diagnostic() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "rules-include-file-line");

    append_to_log(&log, "Testing rules include file/line in diagnostic...")?;

    // Test R001 with source location
    let r001 = MissingDocsRule::new();
    let entry = create_entry("test_r001_source", None, None, Some(("src/lib.rs", 42)));
    let diagnostics = r001.check(&entry);

    if diagnostics.len() != 1 {
        panic_with_log("R001 should produce one diagnostic", &log);
    }

    if diagnostics[0].file != Some("src/lib.rs".to_string()) {
        append_to_log(&log, &format!("R001 file: {:?}", diagnostics[0].file))?;
        panic_with_log("R001 diagnostic should include file", &log);
    }

    if diagnostics[0].line != Some(42) {
        append_to_log(&log, &format!("R001 line: {:?}", diagnostics[0].line))?;
        panic_with_log("R001 diagnostic should include line", &log);
    }

    // Test R002 with source location
    let r002 = MissingSummaryRule::new();
    let entry = create_entry(
        "test_r002_source",
        None,
        Some("Content"),
        Some(("tests/foo.rs", 100)),
    );
    let diagnostics = r002.check(&entry);

    if diagnostics.len() != 1 {
        panic_with_log("R002 should produce one diagnostic", &log);
    }

    if diagnostics[0].file != Some("tests/foo.rs".to_string()) {
        append_to_log(&log, &format!("R002 file: {:?}", diagnostics[0].file))?;
        panic_with_log("R002 diagnostic should include file", &log);
    }

    if diagnostics[0].line != Some(100) {
        append_to_log(&log, &format!("R002 line: {:?}", diagnostics[0].line))?;
        panic_with_log("R002 diagnostic should include line", &log);
    }

    // Test without source location
    let entry = create_entry("test_no_source", None, None, None);
    let diagnostics = r001.check(&entry);

    if diagnostics[0].file.is_some() {
        panic_with_log("File should be None when no source", &log);
    }

    if diagnostics[0].line.is_some() {
        panic_with_log("Line should be None when no source", &log);
    }

    append_to_log(&log, "test_rules_include_file_line_in_diagnostic: PASSED")?;

    Ok(())
}

// =============================================================================
// default_rules() Tests
// =============================================================================

/// Test that default_rules() returns the expected rules.
#[test]
fn test_default_rules_returns_expected_rules() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "default-rules-expected");

    append_to_log(&log, "Testing default_rules() returns expected rules...")?;

    let rules = default_rules();

    if rules.len() != 2 {
        append_to_log(
            &log,
            &format!("Expected 2 default rules, got {}", rules.len()),
        )?;
        panic_with_log("Wrong number of default rules", &log);
    }

    // Check rule IDs
    let ids: Vec<_> = rules.iter().map(|r| r.id()).collect();
    append_to_log(&log, &format!("Rule IDs: {:?}", ids))?;

    if !ids.contains(&"R001") {
        panic_with_log("default_rules should include R001", &log);
    }

    if !ids.contains(&"R002") {
        panic_with_log("default_rules should include R002", &log);
    }

    // Verify severities
    for rule in &rules {
        match rule.id() {
            "R001" => {
                if rule.severity() != LintSeverity::Error {
                    panic_with_log("R001 should have Error severity", &log);
                }
            }
            "R002" => {
                if rule.severity() != LintSeverity::Warning {
                    panic_with_log("R002 should have Warning severity", &log);
                }
            }
            _ => {
                append_to_log(&log, &format!("Unexpected rule ID: {}", rule.id()))?;
                panic_with_log("Unexpected rule in default_rules", &log);
            }
        }
    }

    append_to_log(&log, "test_default_rules_returns_expected_rules: PASSED")?;

    Ok(())
}

/// Test using default_rules with Linter.
#[test]
fn test_default_rules_with_linter() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "default-rules-with-linter");

    append_to_log(&log, "Testing default_rules with Linter...")?;

    let mut linter = Linter::new();
    linter.add_rules(default_rules());

    if linter.rule_count() != 2 {
        panic_with_log("Linter should have 2 rules after add_rules", &log);
    }

    // Test with entry that has no docs (R001 should fire)
    let entry_no_docs = create_entry("test_no_docs", None, None, None);
    let result = linter.run(&[entry_no_docs]);

    if result.total_count() != 1 {
        append_to_log(
            &log,
            &format!(
                "Expected 1 diagnostic for no docs, got {}",
                result.total_count()
            ),
        )?;
        panic_with_log("Wrong diagnostic count for no docs entry", &log);
    }

    if !result.has_errors {
        panic_with_log("Should have errors (R001 is Error severity)", &log);
    }

    // Test with entry that has details but no summary (R002 should fire)
    let entry_no_summary = create_entry("test_no_summary", None, Some("Content"), None);
    let result = linter.run(&[entry_no_summary]);

    if result.total_count() != 1 {
        append_to_log(
            &log,
            &format!(
                "Expected 1 diagnostic for no summary, got {}",
                result.total_count()
            ),
        )?;
        panic_with_log("Wrong diagnostic count for no summary entry", &log);
    }

    if !result.has_warnings {
        panic_with_log("Should have warnings (R002 is Warning severity)", &log);
    }

    // Test with complete entry (no diagnostics)
    let entry_complete = create_entry(
        "test_complete",
        Some("Summary"),
        Some("Summary\n\nDetails"),
        None,
    );
    let result = linter.run(&[entry_complete]);

    if !result.is_clean() {
        append_to_log(
            &log,
            &format!(
                "Expected clean result, got {} diagnostics",
                result.total_count()
            ),
        )?;
        panic_with_log("Complete entry should produce no diagnostics", &log);
    }

    append_to_log(&log, "test_default_rules_with_linter: PASSED")?;

    Ok(())
}

// =============================================================================
// Rule Interaction Tests
// =============================================================================

/// Test that R001 and R002 don't both fire for the same entry.
#[test]
fn test_r001_r002_mutually_exclusive() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "r001-r002-mutually-exclusive");

    append_to_log(&log, "Testing R001 and R002 are mutually exclusive...")?;

    let mut linter = Linter::new();
    linter.add_rules(default_rules());

    // Case 1: No docs - only R001 should fire
    let entry = create_entry("no_docs", None, None, None);
    let result = linter.run(&[entry]);

    let rule_ids: Vec<_> = result.diagnostics.iter().map(|d| d.rule_id.as_str()).collect();
    append_to_log(&log, &format!("Case 1 (no docs) rules: {:?}", rule_ids))?;

    if result.total_count() != 1 || !rule_ids.contains(&"R001") {
        panic_with_log("Only R001 should fire for no docs", &log);
    }

    if rule_ids.contains(&"R002") {
        panic_with_log("R002 should not fire when R001 fires", &log);
    }

    // Case 2: Details but no summary - only R002 should fire
    let entry = create_entry("details_no_summary", None, Some("Content"), None);
    let result = linter.run(&[entry]);

    let rule_ids: Vec<_> = result.diagnostics.iter().map(|d| d.rule_id.as_str()).collect();
    append_to_log(
        &log,
        &format!("Case 2 (details no summary) rules: {:?}", rule_ids),
    )?;

    if result.total_count() != 1 || !rule_ids.contains(&"R002") {
        panic_with_log("Only R002 should fire for details without summary", &log);
    }

    if rule_ids.contains(&"R001") {
        panic_with_log("R001 should not fire when R002 fires", &log);
    }

    // Case 3: Summary only - neither should fire
    let entry = create_entry("summary_only", Some("Summary"), None, None);
    let result = linter.run(&[entry]);

    if !result.is_clean() {
        append_to_log(
            &log,
            &format!(
                "Case 3 (summary only) had {} diagnostics",
                result.total_count()
            ),
        )?;
        panic_with_log("Neither rule should fire for summary-only", &log);
    }

    // Case 4: Complete docs - neither should fire
    let entry = create_entry(
        "complete",
        Some("Summary"),
        Some("Summary\n\nDetails"),
        None,
    );
    let result = linter.run(&[entry]);

    if !result.is_clean() {
        append_to_log(
            &log,
            &format!("Case 4 (complete) had {} diagnostics", result.total_count()),
        )?;
        panic_with_log("Neither rule should fire for complete docs", &log);
    }

    append_to_log(&log, "test_r001_r002_mutually_exclusive: PASSED")?;

    Ok(())
}

/// Test linting multiple entries with mixed documentation states.
#[test]
fn test_lint_multiple_entries() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "lint-multiple-entries");

    append_to_log(&log, "Testing lint with multiple entries...")?;

    let mut linter = Linter::new();
    linter.add_rules(default_rules());

    let entries = vec![
        create_entry("test_no_docs", None, None, Some(("src/a.rs", 10))),
        create_entry(
            "test_complete",
            Some("Good test"),
            Some("Good test with details"),
            Some(("src/b.rs", 20)),
        ),
        create_entry(
            "test_no_summary",
            None,
            Some("Details but no summary"),
            Some(("src/c.rs", 30)),
        ),
        create_entry(
            "test_summary_only",
            Some("Just summary"),
            None,
            Some(("src/d.rs", 40)),
        ),
    ];

    let result = linter.run(&entries);

    append_to_log(
        &log,
        &format!("Total diagnostics: {}", result.total_count()),
    )?;
    append_to_log(&log, &format!("Errors: {}", result.error_count()))?;
    append_to_log(&log, &format!("Warnings: {}", result.warning_count()))?;

    // Expected: 1 error (R001 for test_no_docs) + 1 warning (R002 for test_no_summary)
    if result.total_count() != 2 {
        for d in &result.diagnostics {
            append_to_log(
                &log,
                &format!("  {}: {} ({})", d.rule_id, d.message, d.test_id),
            )?;
        }
        panic_with_log("Expected 2 diagnostics total", &log);
    }

    if result.error_count() != 1 {
        panic_with_log("Expected 1 error", &log);
    }

    if result.warning_count() != 1 {
        panic_with_log("Expected 1 warning", &log);
    }

    // Verify the correct test IDs are flagged
    let error_ids: Vec<_> = result.errors().map(|d| d.test_id.as_str()).collect();
    let warning_ids: Vec<_> = result.warnings().map(|d| d.test_id.as_str()).collect();

    if !error_ids.contains(&"test_no_docs") {
        panic_with_log("test_no_docs should have error", &log);
    }

    if !warning_ids.contains(&"test_no_summary") {
        panic_with_log("test_no_summary should have warning", &log);
    }

    append_to_log(&log, "test_lint_multiple_entries: PASSED")?;

    Ok(())
}

// =============================================================================
// Rule Properties Tests
// =============================================================================

/// Test rule metadata properties.
#[test]
fn test_rule_properties() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "rule-properties");

    append_to_log(&log, "Testing rule properties...")?;

    // R001 properties
    let r001 = MissingDocsRule::new();
    if r001.id() != "R001" {
        panic_with_log("R001 has wrong ID", &log);
    }
    if r001.description().is_empty() {
        panic_with_log("R001 has empty description", &log);
    }
    if r001.severity() != LintSeverity::Error {
        panic_with_log("R001 should have Error severity", &log);
    }

    // R002 properties
    let r002 = MissingSummaryRule::new();
    if r002.id() != "R002" {
        panic_with_log("R002 has wrong ID", &log);
    }
    if r002.description().is_empty() {
        panic_with_log("R002 has empty description", &log);
    }
    if r002.severity() != LintSeverity::Warning {
        panic_with_log("R002 should have Warning severity", &log);
    }

    append_to_log(&log, "test_rule_properties: PASSED")?;

    Ok(())
}

/// Test diagnostic formatting includes all expected fields.
#[test]
fn test_diagnostic_formatting() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "diagnostic-formatting");

    append_to_log(&log, "Testing diagnostic formatting...")?;

    let r001 = MissingDocsRule::new();
    let entry = create_entry("test_foo", None, None, Some(("src/lib.rs", 42)));
    let diagnostics = r001.check(&entry);

    let diag = &diagnostics[0];
    let formatted = format!("{}", diag);
    append_to_log(&log, &format!("Formatted: {}", formatted))?;

    // Verify format components
    if !formatted.contains("src/lib.rs:42") {
        panic_with_log("Format should include file:line", &log);
    }

    if !formatted.contains("[ERROR]") {
        panic_with_log("Format should include severity", &log);
    }

    if !formatted.contains("R001") {
        panic_with_log("Format should include rule ID", &log);
    }

    if !formatted.contains("test_foo") {
        panic_with_log("Format should include test ID", &log);
    }

    append_to_log(&log, "test_diagnostic_formatting: PASSED")?;

    Ok(())
}
