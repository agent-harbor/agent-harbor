// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for YAML lint rules (Y001-Y006).
//!
//! These tests verify that the YAML-specific lint rules correctly identify
//! issues in external test definitions.

use std::collections::HashMap;
use std::path::PathBuf;

use cargo_test_catalog::lint::LintSeverity;
use cargo_test_catalog::lint::yaml_rules::{
    YamlCommandNotFoundRule, YamlDuplicateIdRule, YamlDuplicateTagsRule, YamlInvalidSlugRule,
    YamlInvalidTimeoutRule, YamlMissingDescriptionRule, lint_yaml_tests,
    lint_yaml_tests_with_options,
};
use cargo_test_catalog::yaml::ExternalTestDefinition;

// =============================================================================
// Test Helpers
// =============================================================================

/// Create a basic test definition with required fields.
fn create_test(id: &str, description: &str, command: &str) -> ExternalTestDefinition {
    ExternalTestDefinition {
        id: id.to_string(),
        description: description.to_string(),
        command: command.to_string(),
        ..Default::default()
    }
}

/// Create a test definition with tags.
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

/// Create a test definition with a timeout.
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

/// Create source map for a single test.
fn source_for(id: &str, file: &str) -> HashMap<String, PathBuf> {
    let mut sources = HashMap::new();
    sources.insert(id.to_string(), PathBuf::from(file));
    sources
}

// =============================================================================
// Y001: Missing Description Tests
// =============================================================================

/// Verifies Y001 fires when test description is empty.
#[test]
fn test_y001_missing_description() {
    // Test that Y001 fires when description is empty
    let rule = YamlMissingDescriptionRule::new();
    let test = create_test("test_no_desc", "", "echo");
    let source = PathBuf::from("tests.yml");

    let diagnostic = rule.check(&test, Some(&source));

    assert!(
        diagnostic.is_some(),
        "Y001 should fire for empty description"
    );
    let diag = diagnostic.unwrap();
    assert_eq!(diag.rule_id, "Y001");
    assert_eq!(diag.severity, LintSeverity::Error);
    assert_eq!(diag.file, Some("tests.yml".to_string()));
    assert_eq!(diag.test_id, "ext/test_no_desc");
}

/// Verifies Y001 fires when description contains only whitespace.
#[test]
fn test_y001_whitespace_only_description() {
    // Test that Y001 fires when description is whitespace-only
    let rule = YamlMissingDescriptionRule::new();
    let test = create_test("test_ws_desc", "   \t\n  ", "echo");

    let diagnostic = rule.check(&test, None);

    assert!(
        diagnostic.is_some(),
        "Y001 should fire for whitespace-only description"
    );
}

/// Verifies Y001 passes when description is valid.
#[test]
fn test_y001_valid_description() {
    // Test that Y001 passes for valid description
    let rule = YamlMissingDescriptionRule::new();
    let test = create_test("test_valid", "This is a valid description", "echo");

    let diagnostic = rule.check(&test, None);

    assert!(
        diagnostic.is_none(),
        "Y001 should pass for valid description"
    );
}

// =============================================================================
// Y002: Invalid Slug Tests
// =============================================================================

/// Verifies Y002 fires for tags with invalid slug format.
#[test]
fn test_y002_invalid_slug() {
    // Test that Y002 fires for tags with invalid slug format
    let rule = YamlInvalidSlugRule::new();
    let test = create_test_with_tags("test_invalid_slug", "Desc", "echo", vec!["InvalidTag"]);
    let source = PathBuf::from("tests.yml");

    let diagnostics = rule.check(&test, Some(&source));

    assert_eq!(diagnostics.len(), 1, "Y002 should fire for invalid slug");
    assert_eq!(diagnostics[0].rule_id, "Y002");
    assert_eq!(diagnostics[0].severity, LintSeverity::Error);
    assert!(diagnostics[0].message.contains("InvalidTag"));
    assert_eq!(diagnostics[0].file, Some("tests.yml".to_string()));
}

/// Verifies Y002 fires for each invalid tag slug.
#[test]
fn test_y002_multiple_invalid_slugs() {
    // Test that Y002 fires for multiple invalid tags
    let rule = YamlInvalidSlugRule::new();
    let test = create_test_with_tags(
        "test_multi_invalid",
        "Desc",
        "echo",
        vec!["valid-tag", "Invalid1", "also Invalid", "another-valid"],
    );

    let diagnostics = rule.check(&test, None);

    assert_eq!(diagnostics.len(), 2, "Y002 should fire for 2 invalid slugs");
    for diag in &diagnostics {
        assert_eq!(diag.rule_id, "Y002");
    }
}

/// Verifies Y002 passes for valid tag slugs.
#[test]
fn test_y002_valid_slugs() {
    // Test that Y002 passes for valid tags
    let rule = YamlInvalidSlugRule::new();
    let test = create_test_with_tags(
        "test_valid_slugs",
        "Desc",
        "echo",
        vec![
            "smoke",
            "integration-test",
            "db_migration",
            "1-starts-digit",
        ],
    );

    let diagnostics = rule.check(&test, None);

    assert!(diagnostics.is_empty(), "Y002 should pass for valid slugs");
}

/// Verifies Y002 fires for empty tag slug.
#[test]
fn test_y002_empty_slug() {
    // Test that Y002 fires for empty tag
    let rule = YamlInvalidSlugRule::new();
    let test = create_test_with_tags("test_empty_slug", "Desc", "echo", vec![""]);

    let diagnostics = rule.check(&test, None);

    assert_eq!(diagnostics.len(), 1, "Y002 should fire for empty slug");
}

/// Verifies Y002 fires for slug exceeding 32 characters.
#[test]
fn test_y002_slug_too_long() {
    // Test that Y002 fires for slug exceeding 32 characters
    let rule = YamlInvalidSlugRule::new();
    let long_tag = "a".repeat(33);
    let test = create_test_with_tags("test_long_slug", "Desc", "echo", vec![&long_tag]);

    let diagnostics = rule.check(&test, None);

    assert_eq!(diagnostics.len(), 1, "Y002 should fire for slug > 32 chars");
}

// =============================================================================
// Y003: Duplicate Tags Tests
// =============================================================================

/// Verifies Y003 fires when duplicate tags are present.
#[test]
fn test_y003_duplicate_tags() {
    // Test that Y003 fires when same tag appears multiple times
    let rule = YamlDuplicateTagsRule::new();
    let test = create_test_with_tags(
        "test_dup_tags",
        "Desc",
        "echo",
        vec!["slow", "integration", "slow"],
    );
    let source = PathBuf::from("tests.yml");

    let diagnostics = rule.check(&test, Some(&source));

    assert_eq!(diagnostics.len(), 1, "Y003 should fire for duplicate tag");
    assert_eq!(diagnostics[0].rule_id, "Y003");
    assert_eq!(diagnostics[0].severity, LintSeverity::Warning);
    assert!(diagnostics[0].message.contains("slow"));
    assert_eq!(diagnostics[0].file, Some("tests.yml".to_string()));
}

/// Verifies Y003 fires separately for each duplicate tag.
#[test]
fn test_y003_multiple_duplicate_tags() {
    // Test that Y003 fires for multiple different duplicate tags
    let rule = YamlDuplicateTagsRule::new();
    let test = create_test_with_tags(
        "test_multi_dup",
        "Desc",
        "echo",
        vec!["slow", "fast", "slow", "fast", "unique"],
    );

    let diagnostics = rule.check(&test, None);

    assert_eq!(
        diagnostics.len(),
        2,
        "Y003 should fire for 2 duplicate tags"
    );

    let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert!(
        messages.iter().any(|m| m.contains("fast")),
        "Should report 'fast' as duplicate"
    );
    assert!(
        messages.iter().any(|m| m.contains("slow")),
        "Should report 'slow' as duplicate"
    );
}

/// Verifies Y003 passes when all tags are unique.
#[test]
fn test_y003_unique_tags() {
    // Test that Y003 passes for unique tags
    let rule = YamlDuplicateTagsRule::new();
    let test = create_test_with_tags(
        "test_unique_tags",
        "Desc",
        "echo",
        vec!["slow", "fast", "integration", "smoke"],
    );

    let diagnostics = rule.check(&test, None);

    assert!(diagnostics.is_empty(), "Y003 should pass for unique tags");
}

/// Verifies Y003 reports once even if tag appears three or more times.
#[test]
fn test_y003_triple_duplicate() {
    // Test that Y003 reports duplicate only once even if tag appears 3+ times
    let rule = YamlDuplicateTagsRule::new();
    let test = create_test_with_tags(
        "test_triple_dup",
        "Desc",
        "echo",
        vec!["slow", "slow", "slow"],
    );

    let diagnostics = rule.check(&test, None);

    assert_eq!(
        diagnostics.len(),
        1,
        "Y003 should fire once for triple duplicate"
    );
}

// =============================================================================
// Y004: Command Not Found Tests
// =============================================================================

/// Verifies Y004 fires for nonexistent command.
#[test]
fn test_y004_command_not_found() {
    // Test that Y004 fires for nonexistent command
    let rule = YamlCommandNotFoundRule::new();
    let test = create_test("test_bad_cmd", "Desc", "nonexistent_command_xyz123456789");
    let source = PathBuf::from("tests.yml");

    let diagnostic = rule.check(&test, Some(&source));

    assert!(
        diagnostic.is_some(),
        "Y004 should fire for nonexistent command"
    );
    let diag = diagnostic.unwrap();
    assert_eq!(diag.rule_id, "Y004");
    assert_eq!(diag.severity, LintSeverity::Warning);
    assert!(diag.message.contains("not found"));
}

/// Verifies Y004 passes for existing commands like cat.
#[test]
fn test_y004_command_exists() {
    // Test that Y004 passes for common commands that should exist
    let rule = YamlCommandNotFoundRule::new();

    // 'cat' is a coreutils binary (not just a shell builtin) and should exist
    // in all Unix-like environments including Nix
    let test = create_test("test_cat", "Desc", "cat");

    #[cfg_attr(not(unix), allow(unused_variables))]
    let diagnostic = rule.check(&test, None);

    #[cfg(unix)]
    assert!(
        diagnostic.is_none(),
        "Y004 should pass for 'cat' on Unix systems"
    );
}

/// Verifies Y004 fires for nonexistent file path command.
#[test]
fn test_y004_path_command_not_found() {
    // Test that Y004 fires for nonexistent file path command
    let rule = YamlCommandNotFoundRule::new();
    let test = create_test("test_path_cmd", "Desc", "/nonexistent/path/to/script.sh");

    let diagnostic = rule.check(&test, None);

    assert!(
        diagnostic.is_some(),
        "Y004 should fire for nonexistent path"
    );
}

// =============================================================================
// Y005: Invalid Timeout Tests
// =============================================================================

/// Verifies Y005 fires for invalid timeout format.
#[test]
fn test_y005_invalid_timeout() {
    // Test that Y005 fires for invalid timeout format
    let rule = YamlInvalidTimeoutRule::new();
    let test = create_test_with_timeout("test_bad_timeout", "Desc", "echo", "30x");
    let source = PathBuf::from("tests.yml");

    let diagnostic = rule.check(&test, Some(&source));

    assert!(diagnostic.is_some(), "Y005 should fire for invalid timeout");
    let diag = diagnostic.unwrap();
    assert_eq!(diag.rule_id, "Y005");
    assert_eq!(diag.severity, LintSeverity::Error);
    assert!(diag.message.contains("30x"));
    assert_eq!(diag.file, Some("tests.yml".to_string()));
}

/// Verifies Y005 fires for timeout without time unit.
#[test]
fn test_y005_missing_unit() {
    // Test that Y005 fires for timeout without unit
    let rule = YamlInvalidTimeoutRule::new();
    let test = create_test_with_timeout("test_no_unit", "Desc", "echo", "30");

    let diagnostic = rule.check(&test, None);

    assert!(
        diagnostic.is_some(),
        "Y005 should fire for timeout without unit"
    );
    assert!(diagnostic.unwrap().message.contains("missing time unit"));
}

/// Verifies Y005 fires for zero timeout value.
#[test]
fn test_y005_zero_timeout() {
    // Test that Y005 fires for zero timeout
    let rule = YamlInvalidTimeoutRule::new();
    let test = create_test_with_timeout("test_zero", "Desc", "echo", "0s");

    let diagnostic = rule.check(&test, None);

    assert!(diagnostic.is_some(), "Y005 should fire for zero timeout");
}

/// Verifies Y005 passes for valid timeout formats like 30s, 5m, 1h.
#[test]
fn test_y005_valid_timeouts() {
    // Test that Y005 passes for valid timeout formats
    let rule = YamlInvalidTimeoutRule::new();

    let valid_timeouts = ["30s", "5m", "1h", "1h30m", "2h15m30s", "120s"];

    for timeout in &valid_timeouts {
        let test = create_test_with_timeout("test_valid", "Desc", "echo", timeout);
        let diagnostic = rule.check(&test, None);
        assert!(
            diagnostic.is_none(),
            "Y005 should pass for timeout '{}'",
            timeout
        );
    }
}

/// Verifies Y005 passes when timeout is not specified.
#[test]
fn test_y005_no_timeout() {
    // Test that Y005 passes when no timeout is set
    let rule = YamlInvalidTimeoutRule::new();
    let test = create_test("test_no_timeout", "Desc", "echo");

    let diagnostic = rule.check(&test, None);

    assert!(
        diagnostic.is_none(),
        "Y005 should pass when timeout is not set"
    );
}

// =============================================================================
// Y006: Duplicate ID Tests
// =============================================================================

/// Verifies Y006 fires when same test ID appears in multiple files.
#[test]
fn test_y006_duplicate_id() {
    // Test that Y006 fires when same ID appears in multiple files
    let rule = YamlDuplicateIdRule::new();

    let mut id_sources = HashMap::new();
    id_sources.insert(
        "same_id".to_string(),
        vec![PathBuf::from("file1.yml"), PathBuf::from("file2.yml")],
    );

    let diagnostics = rule.check(&id_sources);

    assert_eq!(diagnostics.len(), 1, "Y006 should fire for duplicate ID");
    assert_eq!(diagnostics[0].rule_id, "Y006");
    assert_eq!(diagnostics[0].severity, LintSeverity::Error);
    assert!(diagnostics[0].message.contains("same_id"));
    assert!(diagnostics[0].message.contains("file1.yml"));
    assert!(diagnostics[0].message.contains("file2.yml"));
}

/// Verifies Y006 passes when all test IDs are unique.
#[test]
fn test_y006_unique_ids() {
    // Test that Y006 passes for unique IDs across files
    let rule = YamlDuplicateIdRule::new();

    let mut id_sources = HashMap::new();
    id_sources.insert("id1".to_string(), vec![PathBuf::from("file1.yml")]);
    id_sources.insert("id2".to_string(), vec![PathBuf::from("file2.yml")]);
    id_sources.insert("id3".to_string(), vec![PathBuf::from("file1.yml")]);

    let diagnostics = rule.check(&id_sources);

    assert!(diagnostics.is_empty(), "Y006 should pass for unique IDs");
}

/// Verifies Y006 fires separately for each duplicate ID.
#[test]
fn test_y006_multiple_duplicates() {
    // Test that Y006 fires for multiple different duplicate IDs
    let rule = YamlDuplicateIdRule::new();

    let mut id_sources = HashMap::new();
    id_sources.insert(
        "dup_a".to_string(),
        vec![PathBuf::from("file1.yml"), PathBuf::from("file2.yml")],
    );
    id_sources.insert(
        "dup_b".to_string(),
        vec![PathBuf::from("file2.yml"), PathBuf::from("file3.yml")],
    );
    id_sources.insert("unique".to_string(), vec![PathBuf::from("file1.yml")]);

    let diagnostics = rule.check(&id_sources);

    assert_eq!(diagnostics.len(), 2, "Y006 should fire for 2 duplicate IDs");
}

// =============================================================================
// Integration Tests: lint_yaml_tests
// =============================================================================

/// Verifies lint_yaml_tests returns clean result for valid tests.
#[test]
fn test_lint_yaml_tests_no_issues() {
    // Test that lint_yaml_tests returns clean result for valid tests
    let tests = vec![create_test_with_tags(
        "valid_test",
        "A valid test description",
        "echo",
        vec!["smoke", "fast"],
    )];

    let sources = source_for("valid_test", "tests/catalog/smoke.yml");

    // Use skip_command_check to avoid platform dependency
    let result = lint_yaml_tests_with_options(&tests, &sources, true);

    assert!(
        result.is_clean(),
        "lint_yaml_tests should return clean for valid tests"
    );
}

/// Verifies lint_yaml_tests detects multiple violations at once.
#[test]
fn test_lint_yaml_tests_multiple_issues() {
    // Test that lint_yaml_tests catches multiple issues
    let tests = vec![
        ExternalTestDefinition {
            id: "test1".to_string(),
            description: "".to_string(), // Y001
            command: "echo".to_string(),
            tags: vec!["InvalidTag".to_string()], // Y002
            ..Default::default()
        },
        ExternalTestDefinition {
            id: "test2".to_string(),
            description: "Valid description".to_string(),
            command: "echo".to_string(),
            tags: vec!["slow".to_string(), "slow".to_string()], // Y003
            timeout: Some("invalid".to_string()),               // Y005
            ..Default::default()
        },
    ];

    let mut sources = HashMap::new();
    sources.insert("test1".to_string(), PathBuf::from("file1.yml"));
    sources.insert("test2".to_string(), PathBuf::from("file2.yml"));

    // Skip command check to focus on other rules
    let result = lint_yaml_tests_with_options(&tests, &sources, true);

    assert!(result.has_errors, "Should have errors (Y001, Y002, Y005)");
    assert!(result.has_warnings, "Should have warnings (Y003)");

    // Count specific rules
    let y001_count = result.diagnostics.iter().filter(|d| d.rule_id == "Y001").count();
    let y002_count = result.diagnostics.iter().filter(|d| d.rule_id == "Y002").count();
    let y003_count = result.diagnostics.iter().filter(|d| d.rule_id == "Y003").count();
    let y005_count = result.diagnostics.iter().filter(|d| d.rule_id == "Y005").count();

    assert_eq!(y001_count, 1, "Should have 1 Y001 error");
    assert_eq!(y002_count, 1, "Should have 1 Y002 error");
    assert_eq!(y003_count, 1, "Should have 1 Y003 warning");
    assert_eq!(y005_count, 1, "Should have 1 Y005 error");
}

/// Verifies lint summary accurately reflects error and warning counts.
#[test]
fn test_lint_yaml_tests_summary() {
    // Test that summary accurately reflects the results
    let tests = vec![
        create_test("test1", "", "echo"), // Y001
        create_test_with_tags("test2", "Desc", "echo", vec!["slow", "slow"]), // Y003
    ];

    let mut sources = HashMap::new();
    sources.insert("test1".to_string(), PathBuf::from("tests.yml"));
    sources.insert("test2".to_string(), PathBuf::from("tests.yml"));

    let result = lint_yaml_tests_with_options(&tests, &sources, true);

    let summary = result.summary();
    assert!(
        summary.contains("1 error"),
        "Summary should mention 1 error, got: {}",
        summary
    );
    assert!(
        summary.contains("1 warning"),
        "Summary should mention 1 warning, got: {}",
        summary
    );
}

/// Verifies command existence check produces Y004 for missing commands.
#[test]
fn test_lint_yaml_tests_with_command_check() {
    // Test that command check is applied when not skipped
    let tests = vec![create_test(
        "test_bad_cmd",
        "Description",
        "nonexistent_command_xyz123456",
    )];

    let sources = source_for("test_bad_cmd", "tests.yml");

    // With command check enabled
    let result = lint_yaml_tests(&tests, &sources);

    // Should have Y004 warning
    let y004_count = result.diagnostics.iter().filter(|d| d.rule_id == "Y004").count();
    assert_eq!(y004_count, 1, "Should have Y004 warning for bad command");
}

/// Verifies fully compliant test definition passes all lint rules.
#[test]
fn test_lint_yaml_tests_all_rules_pass() {
    // Test a fully compliant test definition
    let tests = vec![ExternalTestDefinition {
        id: "complete_test".to_string(),
        description: "A complete and valid test".to_string(),
        command: "echo".to_string(), // Should exist on most systems
        name: Some("Complete Test".to_string()),
        args: vec!["hello".to_string()],
        tags: vec!["smoke".to_string(), "fast".to_string()],
        cwd: None,
        env: HashMap::new(),
        timeout: Some("30s".to_string()),
        expected_exit: Some(0),
        owner: Some("test-team".to_string()),
        ticket: Some("TEST-123".to_string()),
        platform: None,
        requires: vec![],
        skip_in_ci: None,
        serial_group: None,
        exclusive: false,
        max_parallel: None,
    }];

    let sources = source_for("complete_test", "tests.yml");

    // Skip command check to avoid platform dependency
    let result = lint_yaml_tests_with_options(&tests, &sources, true);

    assert!(
        result.is_clean(),
        "Fully compliant test should pass all rules: {:?}",
        result.diagnostics
    );
}
