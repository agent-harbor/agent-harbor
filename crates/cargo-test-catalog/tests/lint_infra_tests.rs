// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the lint infrastructure (Milestone M10).
//!
//! These tests verify:
//! - LintRule trait implementation with mock rules
//! - LintDiagnostic formatting (file:line: RULE message)
//! - Linter runs all registered rules
//! - Correct exit codes for various outcomes
//! - Severity levels work correctly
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
use cargo_test_catalog::lint::{
    LintDiagnostic, LintExitCode, LintResult, LintRule, LintSeverity, Linter,
};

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

/// Create a minimal CatalogEntry for testing.
fn create_test_entry(id: &str, owner: Option<&str>, tags: Vec<&str>) -> CatalogEntry {
    CatalogEntry {
        id: id.to_string(),
        id_hash: None,
        package: "test_pkg".to_string(),
        target_kind: "lib".to_string(),
        target_name: "test_pkg".to_string(),
        path: id.to_string(),
        summary: None,
        details_markdown: None,
        tags: tags.into_iter().map(|t| t.to_string()).collect(),
        owner: owner.map(|o| o.to_string()),
        ticket: None,
        timeout: None,
        attrs: TestAttrs::default(),
        source: None,
        origin: Origin::Rustdoc,
        origin_ref: None,
    }
}

/// Create a CatalogEntry with source location information.
fn create_test_entry_with_source(
    id: &str,
    file: &str,
    line: u32,
    owner: Option<&str>,
) -> CatalogEntry {
    CatalogEntry {
        id: id.to_string(),
        id_hash: None,
        package: "test_pkg".to_string(),
        target_kind: "lib".to_string(),
        target_name: "test_pkg".to_string(),
        path: id.to_string(),
        summary: Some("Test with source location".to_string()),
        details_markdown: None,
        tags: vec!["smoke".to_string()],
        owner: owner.map(|o| o.to_string()),
        ticket: None,
        timeout: None,
        attrs: TestAttrs::default(),
        source: Some(Source {
            file: PathBuf::from(file),
            line,
        }),
        origin: Origin::Rustdoc,
        origin_ref: None,
    }
}

// =============================================================================
// Mock Lint Rules for Testing
// =============================================================================

/// Mock rule that checks if an owner is present.
struct MockRequireOwnerRule;

impl LintRule for MockRequireOwnerRule {
    fn id(&self) -> &'static str {
        "require-owner"
    }

    fn description(&self) -> &'static str {
        "Ensures all tests have an owner specified"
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

/// Mock rule that checks if at least one tag is present.
struct MockRequireTagsRule;

impl LintRule for MockRequireTagsRule {
    fn id(&self) -> &'static str {
        "require-tags"
    }

    fn description(&self) -> &'static str {
        "Ensures all tests have at least one classification tag"
    }

    fn severity(&self) -> LintSeverity {
        LintSeverity::Warning
    }

    fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic> {
        if entry.tags.is_empty() {
            vec![LintDiagnostic::new(
                self.id(),
                "Test has no classification tags",
                self.severity(),
                entry,
            )]
        } else {
            vec![]
        }
    }
}

/// Mock rule that always reports an error (for testing error handling).
struct MockAlwaysErrorRule;

impl LintRule for MockAlwaysErrorRule {
    fn id(&self) -> &'static str {
        "always-error"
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

/// Mock rule that returns multiple diagnostics per entry.
struct MockMultipleDiagnosticsRule;

impl LintRule for MockMultipleDiagnosticsRule {
    fn id(&self) -> &'static str {
        "multiple-diagnostics"
    }

    fn description(&self) -> &'static str {
        "Mock rule that returns multiple diagnostics"
    }

    fn severity(&self) -> LintSeverity {
        LintSeverity::Warning
    }

    fn check(&self, entry: &CatalogEntry) -> Vec<LintDiagnostic> {
        // Return one diagnostic for each tag (for testing multiple diagnostics)
        entry
            .tags
            .iter()
            .map(|tag| {
                LintDiagnostic::new(
                    self.id(),
                    &format!("Processing tag: {}", tag),
                    self.severity(),
                    entry,
                )
            })
            .collect()
    }
}

/// Mock rule that never reports any issues (always passes).
struct MockAlwaysPassRule;

impl LintRule for MockAlwaysPassRule {
    fn id(&self) -> &'static str {
        "always-pass"
    }

    fn description(&self) -> &'static str {
        "Mock rule that always passes"
    }

    fn severity(&self) -> LintSeverity {
        LintSeverity::Error
    }

    fn check(&self, _entry: &CatalogEntry) -> Vec<LintDiagnostic> {
        vec![]
    }
}

// =============================================================================
// Test: LintRule Trait Implementation
// =============================================================================

/// Test that a custom LintRule implementation works correctly.
///
/// Verifies:
/// - Rule ID is accessible
/// - Rule description is accessible
/// - Rule severity is correct
/// - check() returns appropriate diagnostics
#[test]
fn test_lint_rule_trait_implementation() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "lint-rule-trait");

    append_to_log(&log, "Testing LintRule trait implementation...")?;

    let rule = MockRequireOwnerRule;

    // Verify rule metadata
    if rule.id() != "require-owner" {
        append_to_log(&log, &format!("Wrong rule ID: {}", rule.id()))?;
        panic_with_log("Rule ID mismatch", &log);
    }

    if rule.description().is_empty() {
        append_to_log(&log, "Rule description should not be empty")?;
        panic_with_log("Empty rule description", &log);
    }

    if rule.severity() != LintSeverity::Warning {
        append_to_log(&log, &format!("Wrong severity: {:?}", rule.severity()))?;
        panic_with_log("Severity mismatch", &log);
    }

    // Test check() with entry missing owner
    let entry_no_owner = create_test_entry("test_no_owner", None, vec!["smoke"]);
    let diagnostics = rule.check(&entry_no_owner);

    if diagnostics.len() != 1 {
        append_to_log(
            &log,
            &format!("Expected 1 diagnostic, got {}", diagnostics.len()),
        )?;
        panic_with_log("Wrong diagnostic count for missing owner", &log);
    }

    if diagnostics[0].rule_id != "require-owner" {
        append_to_log(
            &log,
            &format!("Wrong diagnostic rule_id: {}", diagnostics[0].rule_id),
        )?;
        panic_with_log("Diagnostic rule_id mismatch", &log);
    }

    // Test check() with entry having owner
    let entry_with_owner = create_test_entry("test_with_owner", Some("team-a"), vec!["smoke"]);
    let diagnostics = rule.check(&entry_with_owner);

    if !diagnostics.is_empty() {
        append_to_log(
            &log,
            &format!("Expected 0 diagnostics, got {}", diagnostics.len()),
        )?;
        panic_with_log("Should not report diagnostics for entry with owner", &log);
    }

    append_to_log(&log, "LintRule trait implementation test: PASSED")?;

    Ok(())
}

/// Test that multiple different rules can be implemented and used.
#[test]
fn test_multiple_rule_implementations() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "multiple-rules");

    append_to_log(&log, "Testing multiple rule implementations...")?;

    let rules: Vec<Box<dyn LintRule>> = vec![
        Box::new(MockRequireOwnerRule),
        Box::new(MockRequireTagsRule),
        Box::new(MockAlwaysErrorRule),
        Box::new(MockAlwaysPassRule),
    ];

    // Verify each rule has unique ID
    let ids: Vec<_> = rules.iter().map(|r| r.id()).collect();
    let unique_ids: std::collections::HashSet<_> = ids.iter().collect();

    if ids.len() != unique_ids.len() {
        append_to_log(&log, "Rule IDs are not unique")?;
        panic_with_log("Duplicate rule IDs found", &log);
    }

    // Verify severities
    for rule in &rules {
        let severity = rule.severity();
        if !matches!(severity, LintSeverity::Error | LintSeverity::Warning) {
            append_to_log(&log, &format!("Unknown severity for rule {}", rule.id()))?;
            panic_with_log("Invalid severity", &log);
        }
    }

    append_to_log(&log, "Multiple rule implementations test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: LintDiagnostic Formatting
// =============================================================================

/// Test that LintDiagnostic formats correctly with file and line information.
///
/// Verifies:
/// - Format: file:line: [SEVERITY] RULE: message (test_id)
#[test]
fn test_lint_diagnostic_formatting_with_source() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "diagnostic-format-source");

    append_to_log(&log, "Testing diagnostic formatting with source...")?;

    let entry = create_test_entry_with_source("test_foo", "src/lib.rs", 42, None);
    let diag = LintDiagnostic::new(
        "require-owner",
        "Test is missing an owner",
        LintSeverity::Warning,
        &entry,
    );

    let formatted = format!("{}", diag);
    append_to_log(&log, &format!("Formatted diagnostic: {}", formatted))?;

    // Verify format components
    if !formatted.contains("src/lib.rs:42") {
        append_to_log(&log, "Missing file:line location")?;
        panic_with_log("Format missing location", &log);
    }

    if !formatted.contains("[WARNING]") {
        append_to_log(&log, "Missing severity indicator")?;
        panic_with_log("Format missing severity", &log);
    }

    if !formatted.contains("require-owner") {
        append_to_log(&log, "Missing rule ID")?;
        panic_with_log("Format missing rule ID", &log);
    }

    if !formatted.contains("Test is missing an owner") {
        append_to_log(&log, "Missing message")?;
        panic_with_log("Format missing message", &log);
    }

    if !formatted.contains("test_foo") {
        append_to_log(&log, "Missing test ID")?;
        panic_with_log("Format missing test ID", &log);
    }

    // Verify complete expected format
    let expected_format =
        "src/lib.rs:42: [WARNING] require-owner: Test is missing an owner (test_foo)";
    if formatted != expected_format {
        append_to_log(&log, &format!("Expected: {}", expected_format))?;
        append_to_log(&log, &format!("Got:      {}", formatted))?;
        panic_with_log("Diagnostic format mismatch", &log);
    }

    append_to_log(&log, "Diagnostic formatting with source test: PASSED")?;

    Ok(())
}

/// Test that LintDiagnostic formats correctly without source information.
#[test]
fn test_lint_diagnostic_formatting_without_source() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "diagnostic-format-no-source");

    append_to_log(&log, "Testing diagnostic formatting without source...")?;

    let entry = create_test_entry("test_bar", None, vec![]);
    let diag = LintDiagnostic::new(
        "require-tags",
        "Test has no tags",
        LintSeverity::Error,
        &entry,
    );

    let formatted = format!("{}", diag);
    append_to_log(&log, &format!("Formatted diagnostic: {}", formatted))?;

    // Should use <unknown> for missing location
    if !formatted.contains("<unknown>") {
        append_to_log(&log, "Should show <unknown> for missing location")?;
        panic_with_log("Missing <unknown> placeholder", &log);
    }

    if !formatted.contains("[ERROR]") {
        append_to_log(&log, "Missing ERROR severity")?;
        panic_with_log("Format missing ERROR severity", &log);
    }

    append_to_log(&log, "Diagnostic formatting without source test: PASSED")?;

    Ok(())
}

/// Test LintDiagnostic::with_location constructor.
#[test]
fn test_lint_diagnostic_with_location() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "diagnostic-with-location");

    append_to_log(&log, "Testing LintDiagnostic::with_location...")?;

    let diag = LintDiagnostic::with_location(
        "custom-rule",
        "Custom message",
        LintSeverity::Error,
        Some("custom/path.rs".to_string()),
        Some(100),
        "custom_test_id",
    );

    if diag.rule_id != "custom-rule" {
        panic_with_log("Wrong rule_id", &log);
    }

    if diag.message != "Custom message" {
        panic_with_log("Wrong message", &log);
    }

    if diag.severity != LintSeverity::Error {
        panic_with_log("Wrong severity", &log);
    }

    if diag.file != Some("custom/path.rs".to_string()) {
        panic_with_log("Wrong file", &log);
    }

    if diag.line != Some(100) {
        panic_with_log("Wrong line", &log);
    }

    if diag.test_id != "custom_test_id" {
        panic_with_log("Wrong test_id", &log);
    }

    append_to_log(&log, "LintDiagnostic::with_location test: PASSED")?;

    Ok(())
}

/// Test diagnostic location_string() method.
#[test]
fn test_lint_diagnostic_location_string() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "diagnostic-location-string");

    append_to_log(&log, "Testing location_string() method...")?;

    // Case 1: file and line present
    let diag1 = LintDiagnostic::with_location(
        "rule",
        "msg",
        LintSeverity::Warning,
        Some("src/lib.rs".to_string()),
        Some(42),
        "test",
    );
    if diag1.location_string() != "src/lib.rs:42" {
        append_to_log(&log, &format!("Case 1 failed: {}", diag1.location_string()))?;
        panic_with_log("location_string case 1 failed", &log);
    }

    // Case 2: file only
    let diag2 = LintDiagnostic::with_location(
        "rule",
        "msg",
        LintSeverity::Warning,
        Some("src/lib.rs".to_string()),
        None,
        "test",
    );
    if diag2.location_string() != "src/lib.rs" {
        append_to_log(&log, &format!("Case 2 failed: {}", diag2.location_string()))?;
        panic_with_log("location_string case 2 failed", &log);
    }

    // Case 3: line only
    let diag3 =
        LintDiagnostic::with_location("rule", "msg", LintSeverity::Warning, None, Some(42), "test");
    if diag3.location_string() != "<unknown>:42" {
        append_to_log(&log, &format!("Case 3 failed: {}", diag3.location_string()))?;
        panic_with_log("location_string case 3 failed", &log);
    }

    // Case 4: neither
    let diag4 =
        LintDiagnostic::with_location("rule", "msg", LintSeverity::Warning, None, None, "test");
    if diag4.location_string() != "<unknown>" {
        append_to_log(&log, &format!("Case 4 failed: {}", diag4.location_string()))?;
        panic_with_log("location_string case 4 failed", &log);
    }

    append_to_log(&log, "location_string() test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Linter Runs All Registered Rules
// =============================================================================

/// Test that the Linter runs all registered rules against each entry.
///
/// Verifies:
/// - All rules are executed
/// - Diagnostics from all rules are collected
#[test]
fn test_linter_runs_all_rules() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "linter-runs-all-rules");

    append_to_log(&log, "Testing that linter runs all registered rules...")?;

    let mut linter = Linter::new();
    linter.add_rule(Box::new(MockRequireOwnerRule));
    linter.add_rule(Box::new(MockRequireTagsRule));

    if linter.rule_count() != 2 {
        append_to_log(
            &log,
            &format!("Expected 2 rules, got {}", linter.rule_count()),
        )?;
        panic_with_log("Wrong rule count", &log);
    }

    // Create an entry that fails both rules (no owner, no tags)
    let entry = create_test_entry("test_fails_both", None, vec![]);
    let result = linter.run(&[entry]);

    append_to_log(
        &log,
        &format!("Total diagnostics: {}", result.total_count()),
    )?;

    // Should have 2 diagnostics (one from each rule)
    if result.total_count() != 2 {
        append_to_log(
            &log,
            &format!("Expected 2 diagnostics, got {}", result.total_count()),
        )?;
        for d in &result.diagnostics {
            append_to_log(&log, &format!("  - {}: {}", d.rule_id, d.message))?;
        }
        panic_with_log("Wrong diagnostic count", &log);
    }

    // Verify both rules reported
    let rule_ids: Vec<_> = result.diagnostics.iter().map(|d| d.rule_id.as_str()).collect();
    if !rule_ids.contains(&"require-owner") || !rule_ids.contains(&"require-tags") {
        append_to_log(&log, &format!("Missing expected rule IDs: {:?}", rule_ids))?;
        panic_with_log("Not all rules reported diagnostics", &log);
    }

    append_to_log(&log, "Linter runs all rules test: PASSED")?;

    Ok(())
}

/// Test that the Linter correctly handles multiple entries.
#[test]
fn test_linter_multiple_entries() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "linter-multiple-entries");

    append_to_log(&log, "Testing linter with multiple entries...")?;

    let mut linter = Linter::new();
    linter.add_rule(Box::new(MockRequireOwnerRule));

    let entries = vec![
        create_test_entry("test_1_no_owner", None, vec!["smoke"]),
        create_test_entry("test_2_has_owner", Some("team-a"), vec!["smoke"]),
        create_test_entry("test_3_no_owner", None, vec!["regression"]),
    ];

    let result = linter.run(&entries);

    // Should have 2 diagnostics (test_1 and test_3 missing owner)
    if result.total_count() != 2 {
        append_to_log(
            &log,
            &format!("Expected 2 diagnostics, got {}", result.total_count()),
        )?;
        for d in &result.diagnostics {
            append_to_log(&log, &format!("  - {}", d.test_id))?;
        }
        panic_with_log("Wrong diagnostic count for multiple entries", &log);
    }

    append_to_log(&log, "Linter multiple entries test: PASSED")?;

    Ok(())
}

/// Test that the Linter handles rules returning multiple diagnostics.
#[test]
fn test_linter_multiple_diagnostics_per_rule() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "linter-multiple-diags-per-rule");

    append_to_log(
        &log,
        "Testing linter with rule returning multiple diagnostics...",
    )?;

    let mut linter = Linter::new();
    linter.add_rule(Box::new(MockMultipleDiagnosticsRule));

    // Entry with 3 tags
    let entry = create_test_entry("test_multi", None, vec!["tag1", "tag2", "tag3"]);
    let result = linter.run(&[entry]);

    // Should have 3 diagnostics (one per tag)
    if result.total_count() != 3 {
        append_to_log(
            &log,
            &format!("Expected 3 diagnostics, got {}", result.total_count()),
        )?;
        panic_with_log("Wrong diagnostic count for multiple diagnostics rule", &log);
    }

    append_to_log(&log, "Linter multiple diagnostics per rule test: PASSED")?;

    Ok(())
}

/// Test linter with no rules.
#[test]
fn test_linter_no_rules() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "linter-no-rules");

    append_to_log(&log, "Testing linter with no rules...")?;

    let linter = Linter::new();

    if linter.has_rules() {
        panic_with_log("New linter should have no rules", &log);
    }

    let entry = create_test_entry("test", None, vec![]);
    let result = linter.run(&[entry]);

    if !result.is_clean() {
        panic_with_log("Linter with no rules should return clean result", &log);
    }

    append_to_log(&log, "Linter no rules test: PASSED")?;

    Ok(())
}

/// Test linter run_single method.
#[test]
fn test_linter_run_single() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "linter-run-single");

    append_to_log(&log, "Testing linter run_single method...")?;

    let mut linter = Linter::new();
    linter.add_rule(Box::new(MockRequireOwnerRule));
    linter.add_rule(Box::new(MockRequireTagsRule));

    let entry = create_test_entry("test_single", None, vec![]);
    let result = linter.run_single(&entry);

    // Should have 2 diagnostics
    if result.total_count() != 2 {
        panic_with_log("run_single should check all rules", &log);
    }

    append_to_log(&log, "Linter run_single test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Exit Codes
// =============================================================================

/// Test correct exit codes for various lint outcomes.
///
/// Verifies:
/// - SUCCESS (0) when no violations
/// - VIOLATIONS (1) when errors or warnings found
/// - Correct exit code from LintResult
#[test]
fn test_exit_codes_for_various_outcomes() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "exit-codes");

    append_to_log(&log, "Testing exit codes for various outcomes...")?;

    // Test 1: Clean result should be SUCCESS
    {
        let mut linter = Linter::new();
        linter.add_rule(Box::new(MockAlwaysPassRule));

        let entry = create_test_entry("test_pass", Some("team"), vec!["smoke"]);
        let result = linter.run(&[entry]);

        let exit_code = result.exit_code();
        if exit_code.code() != LintExitCode::SUCCESS {
            append_to_log(
                &log,
                &format!("Clean result should be SUCCESS, got {}", exit_code),
            )?;
            panic_with_log("Wrong exit code for clean result", &log);
        }

        if !exit_code.is_success() {
            panic_with_log("is_success() should return true", &log);
        }
    }

    // Test 2: Result with warnings should be VIOLATIONS
    {
        let mut linter = Linter::new();
        linter.add_rule(Box::new(MockRequireOwnerRule)); // Warning severity

        let entry = create_test_entry("test_warning", None, vec!["smoke"]);
        let result = linter.run(&[entry]);

        let exit_code = result.exit_code();
        if exit_code.code() != LintExitCode::VIOLATIONS {
            append_to_log(
                &log,
                &format!(
                    "Result with warnings should be VIOLATIONS, got {}",
                    exit_code
                ),
            )?;
            panic_with_log("Wrong exit code for warnings", &log);
        }

        if !exit_code.has_violations() {
            panic_with_log("has_violations() should return true", &log);
        }
    }

    // Test 3: Result with errors should be VIOLATIONS
    {
        let mut linter = Linter::new();
        linter.add_rule(Box::new(MockAlwaysErrorRule)); // Error severity

        let entry = create_test_entry("test_error", Some("team"), vec!["smoke"]);
        let result = linter.run(&[entry]);

        let exit_code = result.exit_code();
        if exit_code.code() != LintExitCode::VIOLATIONS {
            append_to_log(
                &log,
                &format!("Result with errors should be VIOLATIONS, got {}", exit_code),
            )?;
            panic_with_log("Wrong exit code for errors", &log);
        }
    }

    // Test 4: Verify exit code constants
    if LintExitCode::SUCCESS != 0 {
        panic_with_log("SUCCESS should be 0", &log);
    }

    if LintExitCode::VIOLATIONS != 1 {
        panic_with_log("VIOLATIONS should be 1", &log);
    }

    if LintExitCode::TOOL_ERROR != 2 {
        panic_with_log("TOOL_ERROR should be 2", &log);
    }

    append_to_log(&log, "Exit codes test: PASSED")?;

    Ok(())
}

/// Test LintExitCode::new and helper methods.
#[test]
fn test_exit_code_methods() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "exit-code-methods");

    append_to_log(&log, "Testing LintExitCode methods...")?;

    let success = LintExitCode::new(LintExitCode::SUCCESS);
    let violations = LintExitCode::new(LintExitCode::VIOLATIONS);
    let tool_error = LintExitCode::new(LintExitCode::TOOL_ERROR);

    // Test code() method
    if success.code() != 0 {
        panic_with_log("success.code() should be 0", &log);
    }

    if violations.code() != 1 {
        panic_with_log("violations.code() should be 1", &log);
    }

    if tool_error.code() != 2 {
        panic_with_log("tool_error.code() should be 2", &log);
    }

    // Test is_* methods
    if !success.is_success() || success.has_violations() || success.is_tool_error() {
        panic_with_log("success flag methods incorrect", &log);
    }

    if violations.is_success() || !violations.has_violations() || violations.is_tool_error() {
        panic_with_log("violations flag methods incorrect", &log);
    }

    if tool_error.is_success() || tool_error.has_violations() || !tool_error.is_tool_error() {
        panic_with_log("tool_error flag methods incorrect", &log);
    }

    // Test Display
    let display_str = format!("{}", violations);
    if display_str != "1" {
        panic_with_log("Display format incorrect", &log);
    }

    append_to_log(&log, "LintExitCode methods test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Severity Levels
// =============================================================================

/// Test that severity levels work correctly.
///
/// Verifies:
/// - Error severity is tracked correctly
/// - Warning severity is tracked correctly
/// - Result flags are set appropriately
#[test]
fn test_severity_levels() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "severity-levels");

    append_to_log(&log, "Testing severity levels...")?;

    // Test 1: Warning severity
    {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "warn-rule",
            "Warning message",
            LintSeverity::Warning,
            None,
            None,
            "test",
        ));

        if !result.has_warnings {
            panic_with_log("has_warnings should be true", &log);
        }

        if result.has_errors {
            panic_with_log("has_errors should be false", &log);
        }

        if result.warning_count() != 1 {
            panic_with_log("warning_count should be 1", &log);
        }

        if result.error_count() != 0 {
            panic_with_log("error_count should be 0", &log);
        }
    }

    // Test 2: Error severity
    {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "error-rule",
            "Error message",
            LintSeverity::Error,
            None,
            None,
            "test",
        ));

        if result.has_warnings {
            panic_with_log("has_warnings should be false", &log);
        }

        if !result.has_errors {
            panic_with_log("has_errors should be true", &log);
        }

        if result.warning_count() != 0 {
            panic_with_log("warning_count should be 0", &log);
        }

        if result.error_count() != 1 {
            panic_with_log("error_count should be 1", &log);
        }
    }

    // Test 3: Mixed severities
    {
        let mut result = LintResult::new();
        result.add_diagnostic(LintDiagnostic::with_location(
            "warn-rule",
            "Warning",
            LintSeverity::Warning,
            None,
            None,
            "t1",
        ));
        result.add_diagnostic(LintDiagnostic::with_location(
            "error-rule",
            "Error",
            LintSeverity::Error,
            None,
            None,
            "t2",
        ));
        result.add_diagnostic(LintDiagnostic::with_location(
            "warn-rule",
            "Another warning",
            LintSeverity::Warning,
            None,
            None,
            "t3",
        ));

        if !result.has_warnings || !result.has_errors {
            panic_with_log("Both has_warnings and has_errors should be true", &log);
        }

        if result.warning_count() != 2 {
            panic_with_log("warning_count should be 2", &log);
        }

        if result.error_count() != 1 {
            panic_with_log("error_count should be 1", &log);
        }

        if result.total_count() != 3 {
            panic_with_log("total_count should be 3", &log);
        }
    }

    // Test 4: Severity enum methods
    {
        let error = LintSeverity::Error;
        let warning = LintSeverity::Warning;

        if !error.is_error() || error.is_warning() {
            panic_with_log("Error severity methods incorrect", &log);
        }

        if warning.is_error() || !warning.is_warning() {
            panic_with_log("Warning severity methods incorrect", &log);
        }

        // Test Display
        if format!("{}", error) != "ERROR" {
            panic_with_log("Error display incorrect", &log);
        }

        if format!("{}", warning) != "WARNING" {
            panic_with_log("Warning display incorrect", &log);
        }
    }

    append_to_log(&log, "Severity levels test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: LintResult Methods
// =============================================================================

/// Test LintResult helper methods.
#[test]
fn test_lint_result_methods() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "lint-result-methods");

    append_to_log(&log, "Testing LintResult methods...")?;

    // Test new() creates empty result
    let result = LintResult::new();
    if !result.is_clean() || !result.diagnostics.is_empty() {
        panic_with_log("new() should create clean result", &log);
    }

    // Test add_diagnostics (plural)
    let mut result = LintResult::new();
    result.add_diagnostics(vec![
        LintDiagnostic::with_location("r1", "m1", LintSeverity::Error, None, None, "t1"),
        LintDiagnostic::with_location("r2", "m2", LintSeverity::Warning, None, None, "t2"),
    ]);
    if result.total_count() != 2 {
        panic_with_log("add_diagnostics should add all", &log);
    }

    // Test merge
    let mut result1 = LintResult::new();
    result1.add_diagnostic(LintDiagnostic::with_location(
        "r1",
        "m1",
        LintSeverity::Error,
        None,
        None,
        "t1",
    ));

    let mut result2 = LintResult::new();
    result2.add_diagnostic(LintDiagnostic::with_location(
        "r2",
        "m2",
        LintSeverity::Warning,
        None,
        None,
        "t2",
    ));

    result1.merge(result2);
    if result1.total_count() != 2 || !result1.has_errors || !result1.has_warnings {
        panic_with_log("merge should combine results", &log);
    }

    // Test iterators
    let errors: Vec<_> = result1.errors().collect();
    let warnings: Vec<_> = result1.warnings().collect();

    if errors.len() != 1 || warnings.len() != 1 {
        panic_with_log("Iterators should filter correctly", &log);
    }

    // Test summary
    let mut empty = LintResult::new();
    if empty.summary() != "No issues found" {
        panic_with_log("Empty summary incorrect", &log);
    }

    empty.add_diagnostic(LintDiagnostic::with_location(
        "r",
        "m",
        LintSeverity::Error,
        None,
        None,
        "t",
    ));
    if empty.summary() != "Found 1 error" {
        panic_with_log("Single error summary incorrect", &log);
    }

    append_to_log(&log, "LintResult methods test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Serialization
// =============================================================================

/// Test that lint types serialize correctly to JSON.
#[test]
fn test_lint_serialization() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "lint-serialization");

    append_to_log(&log, "Testing lint type serialization...")?;

    // Test LintSeverity serialization
    let error_json = serde_json::to_string(&LintSeverity::Error)?;
    let warning_json = serde_json::to_string(&LintSeverity::Warning)?;

    if error_json != "\"error\"" {
        append_to_log(&log, &format!("Error severity JSON: {}", error_json))?;
        panic_with_log("Error severity should serialize to 'error'", &log);
    }

    if warning_json != "\"warning\"" {
        panic_with_log("Warning severity should serialize to 'warning'", &log);
    }

    // Test LintDiagnostic serialization
    let diag = LintDiagnostic::with_location(
        "test-rule",
        "Test message",
        LintSeverity::Warning,
        Some("src/lib.rs".to_string()),
        Some(42),
        "test_id",
    );

    let diag_json = serde_json::to_value(&diag)?;
    append_to_log(&log, &format!("Diagnostic JSON: {}", diag_json))?;

    if diag_json["rule_id"] != "test-rule" {
        panic_with_log("rule_id not serialized correctly", &log);
    }

    if diag_json["severity"] != "warning" {
        panic_with_log("severity not serialized correctly", &log);
    }

    if diag_json["file"] != "src/lib.rs" {
        panic_with_log("file not serialized correctly", &log);
    }

    if diag_json["line"] != 42 {
        panic_with_log("line not serialized correctly", &log);
    }

    // Test LintResult serialization
    let mut result = LintResult::new();
    result.add_diagnostic(diag);

    let result_json = serde_json::to_value(&result)?;

    if !result_json["diagnostics"].is_array() {
        panic_with_log("diagnostics should be array", &log);
    }

    if result_json["has_errors"] != false {
        panic_with_log("has_errors not serialized correctly", &log);
    }

    if result_json["has_warnings"] != true {
        panic_with_log("has_warnings not serialized correctly", &log);
    }

    // Test optional fields are omitted when None
    let diag_no_location =
        LintDiagnostic::with_location("rule", "msg", LintSeverity::Error, None, None, "test");

    let no_loc_json = serde_json::to_value(&diag_no_location)?;
    if no_loc_json.get("file").is_some() {
        panic_with_log("file should be omitted when None", &log);
    }

    if no_loc_json.get("line").is_some() {
        panic_with_log("line should be omitted when None", &log);
    }

    append_to_log(&log, "Lint serialization test: PASSED")?;

    Ok(())
}

/// Test that lint types deserialize correctly from JSON.
#[test]
fn test_lint_deserialization() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "lint-deserialization");

    append_to_log(&log, "Testing lint type deserialization...")?;

    // Test LintSeverity deserialization
    let error: LintSeverity = serde_json::from_str("\"error\"")?;
    let warning: LintSeverity = serde_json::from_str("\"warning\"")?;

    if error != LintSeverity::Error {
        panic_with_log("Error deserialization failed", &log);
    }

    if warning != LintSeverity::Warning {
        panic_with_log("Warning deserialization failed", &log);
    }

    // Test LintDiagnostic deserialization
    let json = r#"{
        "rule_id": "test-rule",
        "message": "Test message",
        "severity": "error",
        "file": "src/lib.rs",
        "line": 42,
        "test_id": "test_id"
    }"#;

    let diag: LintDiagnostic = serde_json::from_str(json)?;

    if diag.rule_id != "test-rule" {
        panic_with_log("rule_id deserialization failed", &log);
    }

    if diag.severity != LintSeverity::Error {
        panic_with_log("severity deserialization failed", &log);
    }

    if diag.file != Some("src/lib.rs".to_string()) {
        panic_with_log("file deserialization failed", &log);
    }

    if diag.line != Some(42) {
        panic_with_log("line deserialization failed", &log);
    }

    append_to_log(&log, "Lint deserialization test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Linter Configuration
// =============================================================================

/// Test linter add_rules method.
#[test]
fn test_linter_add_rules() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "linter-add-rules");

    append_to_log(&log, "Testing linter add_rules method...")?;

    let mut linter = Linter::new();

    let rules: Vec<Box<dyn LintRule>> = vec![
        Box::new(MockRequireOwnerRule),
        Box::new(MockRequireTagsRule),
        Box::new(MockAlwaysPassRule),
    ];

    linter.add_rules(rules);

    if linter.rule_count() != 3 {
        panic_with_log("add_rules should add all rules", &log);
    }

    append_to_log(&log, "Linter add_rules test: PASSED")?;

    Ok(())
}

/// Test linter rule_ids method.
#[test]
fn test_linter_rule_ids() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "linter-rule-ids");

    append_to_log(&log, "Testing linter rule_ids method...")?;

    let mut linter = Linter::new();
    linter.add_rule(Box::new(MockRequireOwnerRule));
    linter.add_rule(Box::new(MockRequireTagsRule));

    let ids: Vec<_> = linter.rule_ids().collect();

    if ids.len() != 2 {
        panic_with_log("Should have 2 rule IDs", &log);
    }

    if !ids.contains(&"require-owner") {
        panic_with_log("Missing require-owner rule ID", &log);
    }

    if !ids.contains(&"require-tags") {
        panic_with_log("Missing require-tags rule ID", &log);
    }

    append_to_log(&log, "Linter rule_ids test: PASSED")?;

    Ok(())
}

/// Test linter Debug implementation.
#[test]
fn test_linter_debug() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "linter-debug");

    append_to_log(&log, "Testing linter Debug implementation...")?;

    let mut linter = Linter::new();
    linter.add_rule(Box::new(MockRequireOwnerRule));

    let debug_str = format!("{:?}", linter);
    append_to_log(&log, &format!("Debug output: {}", debug_str))?;

    if !debug_str.contains("Linter") {
        panic_with_log("Debug should contain 'Linter'", &log);
    }

    if !debug_str.contains("rule_count") {
        panic_with_log("Debug should contain 'rule_count'", &log);
    }

    if !debug_str.contains("require-owner") {
        panic_with_log("Debug should contain rule ID", &log);
    }

    append_to_log(&log, "Linter Debug test: PASSED")?;

    Ok(())
}

// =============================================================================
// Test: Diagnostic Helper Methods
// =============================================================================

/// Test diagnostic is_error and is_warning methods.
#[test]
fn test_diagnostic_helper_methods() -> Result<()> {
    let tmp = TempDir::new()?;
    let log = unique_log(&tmp, "diagnostic-helpers");

    append_to_log(&log, "Testing diagnostic helper methods...")?;

    let error_diag =
        LintDiagnostic::with_location("rule", "msg", LintSeverity::Error, None, None, "test");

    let warning_diag =
        LintDiagnostic::with_location("rule", "msg", LintSeverity::Warning, None, None, "test");

    if !error_diag.is_error() || error_diag.is_warning() {
        panic_with_log("Error diagnostic methods incorrect", &log);
    }

    if warning_diag.is_error() || !warning_diag.is_warning() {
        panic_with_log("Warning diagnostic methods incorrect", &log);
    }

    append_to_log(&log, "Diagnostic helper methods test: PASSED")?;

    Ok(())
}
