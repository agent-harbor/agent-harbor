// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for YAML test discovery.
//!
//! These tests verify the YAML discovery functionality including:
//! - Default path discovery (`tests/catalog/**/*.yml` and `**/*.yaml`)
//! - Custom path discovery via configuration
//! - Deterministic ordering by test ID
//! - Discovery statistics (files found, tests parsed)
//! - Global ID uniqueness validation across files

use std::path::PathBuf;

use cargo_test_catalog::yaml::{
    DEFAULT_YAML_PATTERNS, DEFAULT_YAML_SUBDIR, DiscoveryConfig, DiscoveryResult,
    discover_yaml_tests, discover_yaml_tests_from_file,
};

/// Get the path to the test fixtures directory.
fn fixtures_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Get the path to the yaml-tests fixtures directory.
fn yaml_tests_path() -> PathBuf {
    fixtures_path().join("yaml-tests")
}

/// Get the path to the yaml-tests-duplicates fixtures directory.
fn yaml_tests_duplicates_path() -> PathBuf {
    fixtures_path().join("yaml-tests-duplicates")
}

// =============================================================================
// Default Path Discovery Tests
// =============================================================================

/// Test that the default YAML patterns are correctly defined.
#[test]
fn test_default_yaml_patterns() {
    assert_eq!(DEFAULT_YAML_PATTERNS, &["**/*.yml", "**/*.yaml"]);
}

/// Test that the default YAML subdirectory is correctly defined.
#[test]
fn test_default_yaml_subdir() {
    assert_eq!(DEFAULT_YAML_SUBDIR, "tests/catalog");
}

/// Test that default configuration builds correct search root.
#[test]
fn test_discovery_config_default_for_project() {
    let config = DiscoveryConfig::default_for_project(PathBuf::from("/project"));

    assert_eq!(config.search_root, PathBuf::from("/project/tests/catalog"));
    assert_eq!(config.patterns, vec!["**/*.yml", "**/*.yaml"]);
}

// =============================================================================
// Custom Path Discovery Tests
// =============================================================================

/// Test discovery with a custom search root using default patterns.
#[test]
fn test_discover_yaml_files_custom_path() {
    let config = DiscoveryConfig::with_search_root(yaml_tests_path());
    let result = discover_yaml_tests(&config).expect("should discover YAML files");

    // We have 3 YAML files in the fixtures: basic.yml, advanced.yml, subdir/nested.yml
    assert_eq!(
        result.files_found, 3,
        "Expected 3 YAML files, found {}",
        result.files_found
    );

    // Total tests across all files:
    // basic.yml: 2 tests (basic_smoke, basic_unit)
    // advanced.yml: 2 tests (advanced_integration, advanced_api)
    // subdir/nested.yml: 2 tests (nested_e2e, nested_performance)
    assert_eq!(
        result.tests_parsed, 6,
        "Expected 6 tests, parsed {}",
        result.tests_parsed
    );
}

/// Test discovery with custom patterns.
#[test]
fn test_discover_yaml_files_custom_patterns() {
    // Only match files in the root directory (no subdirectories)
    let config = DiscoveryConfig::with_custom_patterns(
        yaml_tests_path(),
        vec!["*.yml".to_string(), "*.yaml".to_string()],
    );

    let result = discover_yaml_tests(&config).expect("should discover YAML files");

    // Only root-level files: basic.yml and advanced.yml
    assert_eq!(
        result.files_found, 2,
        "Expected 2 root-level YAML files, found {}",
        result.files_found
    );

    // Tests from basic.yml and advanced.yml only
    assert_eq!(
        result.tests_parsed, 4,
        "Expected 4 tests from root files, parsed {}",
        result.tests_parsed
    );
}

/// Test discovery with pattern matching only specific files.
#[test]
fn test_discover_yaml_files_specific_pattern() {
    let config =
        DiscoveryConfig::with_custom_patterns(yaml_tests_path(), vec!["**/nested.yml".to_string()]);

    let result = discover_yaml_tests(&config).expect("should discover YAML files");

    assert_eq!(result.files_found, 1, "Expected only nested.yml");
    assert_eq!(result.tests_parsed, 2, "Expected 2 tests from nested.yml");

    // Verify the specific tests found
    let test_ids: Vec<&str> = result.tests.iter().map(|t| t.id.as_str()).collect();
    assert!(test_ids.contains(&"nested_e2e"));
    assert!(test_ids.contains(&"nested_performance"));
}

// =============================================================================
// Sorting Tests
// =============================================================================

/// Test that discovered tests are sorted by ID for deterministic ordering.
#[test]
fn test_discover_sorts_by_id() {
    let config = DiscoveryConfig::with_search_root(yaml_tests_path());
    let result = discover_yaml_tests(&config).expect("should discover YAML files");

    // Verify tests are sorted alphabetically by ID
    let test_ids: Vec<&str> = result.tests.iter().map(|t| t.id.as_str()).collect();

    // Expected order (alphabetical):
    // advanced_api, advanced_integration, basic_smoke, basic_unit, nested_e2e, nested_performance
    let expected_order = vec![
        "advanced_api",
        "advanced_integration",
        "basic_smoke",
        "basic_unit",
        "nested_e2e",
        "nested_performance",
    ];

    assert_eq!(
        test_ids, expected_order,
        "Tests should be sorted alphabetically by ID"
    );
}

/// Test that sorting is stable and deterministic across runs.
#[test]
fn test_discover_sorting_is_deterministic() {
    let config = DiscoveryConfig::with_search_root(yaml_tests_path());

    // Run discovery multiple times and verify order is consistent
    let result1 = discover_yaml_tests(&config).expect("first run");
    let result2 = discover_yaml_tests(&config).expect("second run");
    let result3 = discover_yaml_tests(&config).expect("third run");

    let ids1: Vec<&str> = result1.tests.iter().map(|t| t.id.as_str()).collect();
    let ids2: Vec<&str> = result2.tests.iter().map(|t| t.id.as_str()).collect();
    let ids3: Vec<&str> = result3.tests.iter().map(|t| t.id.as_str()).collect();

    assert_eq!(ids1, ids2, "Discovery should produce same order");
    assert_eq!(ids2, ids3, "Discovery should produce same order");
}

// =============================================================================
// Statistics Tests
// =============================================================================

/// Test that discovery reports correct statistics.
#[test]
fn test_discover_reports_statistics() {
    let config = DiscoveryConfig::with_search_root(yaml_tests_path());
    let result = discover_yaml_tests(&config).expect("should discover YAML files");

    // Verify file count
    assert_eq!(result.files_found, 3, "Should find 3 YAML files");

    // Verify test count matches tests vector length
    assert_eq!(
        result.tests_parsed,
        result.tests.len(),
        "tests_parsed should match tests.len()"
    );

    // Verify test_sources contains all tests
    assert_eq!(
        result.test_sources.len(),
        result.tests.len(),
        "test_sources should have entry for each test"
    );

    // Verify summary string format
    let summary = result.summary();
    assert!(
        summary.contains("6 tests"),
        "Summary should mention test count: {}",
        summary
    );
    assert!(
        summary.contains("3 files"),
        "Summary should mention file count: {}",
        summary
    );
}

/// Test statistics for empty directory.
#[test]
fn test_discover_reports_statistics_empty_directory() {
    let config =
        DiscoveryConfig::with_search_root(PathBuf::from("/nonexistent/path/that/does/not/exist"));

    let result = discover_yaml_tests(&config).expect("should return empty result");

    assert_eq!(result.files_found, 0);
    assert_eq!(result.tests_parsed, 0);
    assert!(result.tests.is_empty());
    assert!(result.test_sources.is_empty());

    let summary = result.summary();
    assert!(summary.contains("0 tests"), "Summary: {}", summary);
    assert!(summary.contains("0 files"), "Summary: {}", summary);
}

/// Test that test_sources maps tests to their source files.
#[test]
fn test_discover_tracks_test_sources() {
    let config = DiscoveryConfig::with_search_root(yaml_tests_path());
    let result = discover_yaml_tests(&config).expect("should discover YAML files");

    // Check that basic_smoke comes from basic.yml
    let basic_smoke_source = result
        .test_sources
        .get("basic_smoke")
        .expect("should have source for basic_smoke");
    assert!(
        basic_smoke_source.ends_with("basic.yml"),
        "basic_smoke should come from basic.yml, got: {}",
        basic_smoke_source.display()
    );

    // Check that nested_e2e comes from subdir/nested.yml
    let nested_e2e_source = result
        .test_sources
        .get("nested_e2e")
        .expect("should have source for nested_e2e");
    assert!(
        nested_e2e_source.ends_with("nested.yml"),
        "nested_e2e should come from nested.yml, got: {}",
        nested_e2e_source.display()
    );
}

// =============================================================================
// Global ID Uniqueness Tests
// =============================================================================

/// Test that duplicate IDs across files are rejected.
#[test]
fn test_discover_validates_global_id_uniqueness() {
    let config = DiscoveryConfig::with_search_root(yaml_tests_duplicates_path());
    let result = discover_yaml_tests(&config);

    assert!(
        result.is_err(),
        "Should reject duplicate test IDs across files"
    );

    let err = result.unwrap_err();
    assert!(
        err.message.contains("duplicate"),
        "Error should mention 'duplicate': {}",
        err.message
    );
    assert!(
        err.message.contains("duplicate_id"),
        "Error should include the duplicate ID 'duplicate_id': {}",
        err.message
    );
}

/// Test that unique IDs across files are accepted.
#[test]
fn test_discover_accepts_unique_ids_across_files() {
    let config = DiscoveryConfig::with_search_root(yaml_tests_path());
    let result = discover_yaml_tests(&config);

    assert!(result.is_ok(), "Should accept unique IDs across files");
}

// =============================================================================
// Single File Discovery Tests
// =============================================================================

/// Test discovering tests from a single file.
#[test]
fn test_discover_yaml_tests_from_file() {
    let basic_path = yaml_tests_path().join("basic.yml");
    let tests = discover_yaml_tests_from_file(&basic_path).expect("should parse single file");

    assert_eq!(tests.len(), 2, "basic.yml should have 2 tests");

    // Tests should be sorted by ID
    assert_eq!(tests[0].id, "basic_smoke");
    assert_eq!(tests[1].id, "basic_unit");
}

/// Test single file discovery with advanced features.
#[test]
fn test_discover_yaml_tests_from_file_advanced() {
    let advanced_path = yaml_tests_path().join("advanced.yml");
    let tests = discover_yaml_tests_from_file(&advanced_path).expect("should parse advanced file");

    assert_eq!(tests.len(), 2, "advanced.yml should have 2 tests");

    // Find the integration test and verify fields
    let integration_test = tests
        .iter()
        .find(|t| t.id == "advanced_integration")
        .expect("should find advanced_integration");

    assert_eq!(
        integration_test.description,
        "Full integration test with all fields"
    );
    assert_eq!(integration_test.command, "./scripts/integration-test.sh");
    assert_eq!(
        integration_test.name,
        Some("Integration Test Suite".to_string())
    );
    assert_eq!(integration_test.timeout, Some("10m".to_string()));
    assert_eq!(integration_test.serial_group, Some("database".to_string()));
}

// =============================================================================
// Edge Cases
// =============================================================================

/// Test discovery with empty fixtures directory.
#[test]
fn test_discover_empty_fixtures_dir() {
    // Create a temporary empty directory
    let temp_dir = tempfile::tempdir().expect("should create temp dir");
    let config = DiscoveryConfig::with_search_root(temp_dir.path().to_path_buf());

    let result = discover_yaml_tests(&config).expect("should handle empty directory");

    assert_eq!(result.files_found, 0);
    assert_eq!(result.tests_parsed, 0);
    assert!(result.tests.is_empty());
}

/// Test discovery with nested empty subdirectories.
#[test]
fn test_discover_nested_empty_subdirs() {
    let temp_dir = tempfile::tempdir().expect("should create temp dir");

    // Create nested empty directories
    std::fs::create_dir_all(temp_dir.path().join("a/b/c")).expect("should create dirs");

    let config = DiscoveryConfig::with_search_root(temp_dir.path().to_path_buf());
    let result = discover_yaml_tests(&config).expect("should handle nested empty dirs");

    assert_eq!(result.files_found, 0);
    assert_eq!(result.tests_parsed, 0);
}

/// Test that non-YAML files are ignored.
#[test]
fn test_discover_ignores_non_yaml_files() {
    let temp_dir = tempfile::tempdir().expect("should create temp dir");

    // Create a non-YAML file
    std::fs::write(temp_dir.path().join("readme.txt"), "Not a YAML file")
        .expect("should create txt file");
    std::fs::write(temp_dir.path().join("config.json"), r#"{"key": "value"}"#)
        .expect("should create json file");

    // Create a valid YAML file
    std::fs::write(
        temp_dir.path().join("tests.yml"),
        r#"
schema_version: 1
tests:
  - id: temp_test
    description: Test in temp dir
    command: echo temp
"#,
    )
    .expect("should create yml file");

    let config = DiscoveryConfig::with_search_root(temp_dir.path().to_path_buf());
    let result = discover_yaml_tests(&config).expect("should discover YAML files");

    // Should only find the .yml file
    assert_eq!(result.files_found, 1, "Should find only .yml file");
    assert_eq!(result.tests_parsed, 1, "Should parse 1 test");
}

/// Test discovery with both .yml and .yaml extensions.
#[test]
fn test_discover_both_yaml_extensions() {
    let temp_dir = tempfile::tempdir().expect("should create temp dir");

    // Create .yml file
    std::fs::write(
        temp_dir.path().join("tests.yml"),
        r#"
schema_version: 1
tests:
  - id: yml_test
    description: Test from .yml
    command: echo yml
"#,
    )
    .expect("should create yml file");

    // Create .yaml file
    std::fs::write(
        temp_dir.path().join("more-tests.yaml"),
        r#"
schema_version: 1
tests:
  - id: yaml_test
    description: Test from .yaml
    command: echo yaml
"#,
    )
    .expect("should create yaml file");

    let config = DiscoveryConfig::with_search_root(temp_dir.path().to_path_buf());
    let result = discover_yaml_tests(&config).expect("should discover both extensions");

    assert_eq!(result.files_found, 2, "Should find both .yml and .yaml");
    assert_eq!(result.tests_parsed, 2, "Should parse 2 tests");

    let test_ids: Vec<&str> = result.tests.iter().map(|t| t.id.as_str()).collect();
    assert!(test_ids.contains(&"yml_test"));
    assert!(test_ids.contains(&"yaml_test"));
}

// =============================================================================
// DiscoveryResult Summary Tests
// =============================================================================

/// Test summary formatting with plural forms.
#[test]
fn test_discovery_result_summary_pluralization() {
    // Test singular forms
    let mut result = DiscoveryResult {
        tests: vec![],
        files_found: 1,
        tests_parsed: 1,
        warnings: vec![],
        test_sources: std::collections::HashMap::new(),
    };

    assert_eq!(
        result.summary(),
        "Discovered 1 test from 1 file",
        "Singular forms"
    );

    // Test plural forms
    result.files_found = 5;
    result.tests_parsed = 10;

    assert_eq!(
        result.summary(),
        "Discovered 10 tests from 5 files",
        "Plural forms"
    );

    // Test with warnings
    result.warnings = vec!["warning1".to_string()];
    assert!(result.summary().contains("(1 warning)"), "Single warning");

    result.warnings = vec!["w1".to_string(), "w2".to_string()];
    assert!(
        result.summary().contains("(2 warnings)"),
        "Multiple warnings"
    );
}

// =============================================================================
// Error Handling Tests
// =============================================================================

/// Test that invalid YAML files produce clear error messages.
#[test]
fn test_discover_invalid_yaml_produces_error() {
    let temp_dir = tempfile::tempdir().expect("should create temp dir");

    // Create an invalid YAML file
    std::fs::write(
        temp_dir.path().join("invalid.yml"),
        "not: valid: yaml: syntax:",
    )
    .expect("should create invalid yml");

    let config = DiscoveryConfig::with_search_root(temp_dir.path().to_path_buf());
    let result = discover_yaml_tests(&config);

    assert!(result.is_err(), "Should fail on invalid YAML");

    let err = result.unwrap_err();
    assert!(
        err.context.is_some(),
        "Error should include file path context"
    );
}

/// Test that missing required fields produce clear error messages.
#[test]
fn test_discover_missing_required_fields_error() {
    let temp_dir = tempfile::tempdir().expect("should create temp dir");

    // Create YAML missing required 'command' field
    std::fs::write(
        temp_dir.path().join("incomplete.yml"),
        r#"
schema_version: 1
tests:
  - id: incomplete_test
    description: Missing command field
"#,
    )
    .expect("should create incomplete yml");

    let config = DiscoveryConfig::with_search_root(temp_dir.path().to_path_buf());
    let result = discover_yaml_tests(&config);

    assert!(result.is_err(), "Should fail on missing required field");
}

// =============================================================================
// Glob Pattern Tests
// =============================================================================

/// Test that recursive glob patterns work correctly.
#[test]
fn test_discover_recursive_glob() {
    let config =
        DiscoveryConfig::with_custom_patterns(yaml_tests_path(), vec!["**/*.yml".to_string()]);

    let result = discover_yaml_tests(&config).expect("recursive glob should work");

    // Should find all .yml files including nested ones
    assert!(
        result.files_found >= 3,
        "Should find nested .yml files: {} found",
        result.files_found
    );

    // Verify nested file was found
    let nested_ids: Vec<&str> = result.tests.iter().map(|t| t.id.as_str()).collect();
    assert!(
        nested_ids.contains(&"nested_e2e"),
        "Should find test from nested directory"
    );
}

/// Test that non-recursive patterns work correctly.
#[test]
fn test_discover_non_recursive_glob() {
    let config =
        DiscoveryConfig::with_custom_patterns(yaml_tests_path(), vec!["*.yml".to_string()]);

    let result = discover_yaml_tests(&config).expect("non-recursive glob should work");

    // Should only find root-level .yml files
    assert_eq!(
        result.files_found, 2,
        "Should only find root-level .yml files"
    );

    // Verify nested file was NOT found
    let test_ids: Vec<&str> = result.tests.iter().map(|t| t.id.as_str()).collect();
    assert!(
        !test_ids.contains(&"nested_e2e"),
        "Should NOT find test from nested directory"
    );
}
