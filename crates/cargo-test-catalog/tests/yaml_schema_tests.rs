// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the YAML schema module.
//!
//! These tests verify the parsing and validation of external test definitions
//! in YAML format, ensuring that:
//! - Minimal valid YAML files parse correctly
//! - Full YAML files with all fields parse correctly
//! - Unknown fields are rejected (deny_unknown_fields)
//! - Timeout formats are parsed correctly
//! - Tag validation works as expected
//! - Schema version validation is enforced

use std::collections::HashMap;
use std::time::Duration;

use cargo_test_catalog::yaml::{
    ExternalTestDefinition, ExternalTestFile, YAML_SCHEMA_VERSION, parse_timeout_duration,
    parse_yaml_content,
};

// =============================================================================
// Minimal YAML Parsing Tests
// =============================================================================

/// Test that a minimal valid YAML file parses successfully.
///
/// A minimal file must have:
/// - schema_version: 1
/// - At least one test with id, description, and command
#[test]
fn test_yaml_schema_parses_minimal() {
    let yaml = r#"
schema_version: 1
tests:
  - id: smoke_test
    description: A basic smoke test
    command: ./test.sh
"#;

    let result = parse_yaml_content(yaml).expect("should parse minimal YAML");

    assert_eq!(result.file.schema_version, YAML_SCHEMA_VERSION);
    assert_eq!(result.file.tests.len(), 1);

    let test = &result.file.tests[0];
    assert_eq!(test.id, "smoke_test");
    assert_eq!(test.description, "A basic smoke test");
    assert_eq!(test.command, "./test.sh");

    // Optional fields should have default values
    assert!(test.name.is_none());
    assert!(test.args.is_empty());
    assert!(test.tags.is_empty());
    assert!(test.cwd.is_none());
    assert!(test.env.is_empty());
    assert!(test.timeout.is_none());
    assert!(test.expected_exit.is_none());
    assert!(test.owner.is_none());
    assert!(test.ticket.is_none());
    assert!(test.platform.is_none());
    assert!(test.requires.is_empty());
    assert!(test.serial_group.is_none());
    assert!(!test.exclusive);
    assert!(test.max_parallel.is_none());

    // No warnings for a valid minimal file
    assert!(result.warnings.is_empty());
}

/// Test parsing a minimal file with multiple tests.
#[test]
fn test_yaml_schema_parses_multiple_minimal_tests() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test_one
    description: First test
    command: ./test1.sh
  - id: test_two
    description: Second test
    command: ./test2.sh
  - id: test_three
    description: Third test
    command: ./test3.sh
"#;

    let result = parse_yaml_content(yaml).expect("should parse multiple tests");

    assert_eq!(result.file.tests.len(), 3);
    assert_eq!(result.file.tests[0].id, "test_one");
    assert_eq!(result.file.tests[1].id, "test_two");
    assert_eq!(result.file.tests[2].id, "test_three");
}

// =============================================================================
// Full YAML Parsing Tests
// =============================================================================

/// Test that a full YAML file with all optional fields parses successfully.
#[test]
fn test_yaml_schema_parses_full() {
    let yaml = r#"
schema_version: 1
tests:
  - id: db_migration
    description: Verify database migrations run successfully
    command: ./scripts/test-migration.sh
    name: Database Migration Test
    args:
      - "--verbose"
      - "--timeout=300"
    tags:
      - database
      - slow
      - integration
    cwd: ./tests/integration
    env:
      DATABASE_URL: postgres://localhost/test
      LOG_LEVEL: debug
    timeout: 5m
    expected_exit: 0
    owner: platform-team
    ticket: JIRA-1234
    platform: linux
    requires:
      - docker
      - postgres
    serial_group: database
    exclusive: false
    max_parallel: 2
"#;

    let result = parse_yaml_content(yaml).expect("should parse full YAML");

    assert_eq!(result.file.schema_version, 1);
    assert_eq!(result.file.tests.len(), 1);

    let test = &result.file.tests[0];
    assert_eq!(test.id, "db_migration");
    assert_eq!(
        test.description,
        "Verify database migrations run successfully"
    );
    assert_eq!(test.command, "./scripts/test-migration.sh");
    assert_eq!(test.name, Some("Database Migration Test".to_string()));
    assert_eq!(test.args, vec!["--verbose", "--timeout=300"]);
    assert_eq!(test.tags, vec!["database", "slow", "integration"]);
    assert_eq!(test.cwd, Some("./tests/integration".to_string()));

    let mut expected_env = HashMap::new();
    expected_env.insert(
        "DATABASE_URL".to_string(),
        "postgres://localhost/test".to_string(),
    );
    expected_env.insert("LOG_LEVEL".to_string(), "debug".to_string());
    assert_eq!(test.env, expected_env);

    assert_eq!(test.timeout, Some("5m".to_string()));
    assert_eq!(test.expected_exit, Some(0));
    assert_eq!(test.owner, Some("platform-team".to_string()));
    assert_eq!(test.ticket, Some("JIRA-1234".to_string()));
    assert_eq!(test.platform, Some("linux".to_string()));
    assert_eq!(test.requires, vec!["docker", "postgres"]);
    assert_eq!(test.serial_group, Some("database".to_string()));
    assert!(!test.exclusive);
    assert_eq!(test.max_parallel, Some(2));

    // No warnings for valid tags
    assert!(result.warnings.is_empty());
}

/// Test parsing the example from the specification.
#[test]
fn test_yaml_schema_parses_spec_example() {
    let yaml = r#"
schema_version: 1
tests:
  - id: db_migration
    description: Verify database migrations run successfully
    command: ./scripts/test-migration.sh
    tags:
      - database
      - slow
    timeout: 5m

  - id: api_smoke
    description: Basic API health check
    command: curl
    args: ["-f", "http://localhost:8080/health"]
    expected_exit: 0
"#;

    let result = parse_yaml_content(yaml).expect("should parse spec example");

    assert_eq!(result.file.tests.len(), 2);

    let db_test = &result.file.tests[0];
    assert_eq!(db_test.id, "db_migration");
    assert_eq!(db_test.tags, vec!["database", "slow"]);
    assert_eq!(db_test.timeout, Some("5m".to_string()));

    let api_test = &result.file.tests[1];
    assert_eq!(api_test.id, "api_smoke");
    assert_eq!(api_test.command, "curl");
    assert_eq!(api_test.args, vec!["-f", "http://localhost:8080/health"]);
    assert_eq!(api_test.expected_exit, Some(0));
}

/// Test parsing with exclusive flag set to true.
#[test]
fn test_yaml_schema_parses_exclusive_test() {
    let yaml = r#"
schema_version: 1
tests:
  - id: resource_intensive
    description: A test that requires exclusive access
    command: ./heavy-test.sh
    exclusive: true
    max_parallel: 1
"#;

    let result = parse_yaml_content(yaml).expect("should parse exclusive test");

    let test = &result.file.tests[0];
    assert!(test.exclusive);
    assert_eq!(test.max_parallel, Some(1));
}

// =============================================================================
// Unknown Field Rejection Tests
// =============================================================================

/// Test that unknown fields at the root level are rejected.
#[test]
fn test_yaml_schema_rejects_unknown_keys_root() {
    let yaml = r#"
schema_version: 1
tests: []
unknown_field: some_value
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err());

    let err = result.unwrap_err();
    assert!(
        err.message.contains("unknown field"),
        "Expected unknown field error, got: {}",
        err.message
    );
}

/// Test that unknown fields in test definitions are rejected.
#[test]
fn test_yaml_schema_rejects_unknown_keys_test() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test
    description: A test
    command: ./test.sh
    unknown_field: value
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err());

    let err = result.unwrap_err();
    assert!(
        err.message.contains("unknown field"),
        "Expected unknown field error, got: {}",
        err.message
    );
}

/// Test that misspelled fields are rejected.
#[test]
fn test_yaml_schema_rejects_misspelled_fields() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test
    description: A test
    command: ./test.sh
    tiemout: 30s
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err());

    let err = result.unwrap_err();
    assert!(
        err.message.contains("unknown field"),
        "Expected unknown field error for misspelled 'tiemout', got: {}",
        err.message
    );
}

// =============================================================================
// Schema Version Validation Tests
// =============================================================================

/// Test that schema version 1 is accepted.
#[test]
fn test_yaml_schema_accepts_version_1() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test
    description: Test
    command: echo
"#;

    let result = parse_yaml_content(yaml).expect("should accept version 1");
    assert_eq!(result.file.schema_version, 1);
}

/// Test that schema version 0 is rejected.
#[test]
fn test_yaml_schema_rejects_version_0() {
    let yaml = r#"
schema_version: 0
tests:
  - id: test
    description: Test
    command: echo
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err());

    let err = result.unwrap_err();
    assert!(
        err.message.contains("unsupported schema version"),
        "Expected schema version error, got: {}",
        err.message
    );
}

/// Test that schema version 2 is rejected (future version).
#[test]
fn test_yaml_schema_rejects_version_2() {
    let yaml = r#"
schema_version: 2
tests:
  - id: test
    description: Test
    command: echo
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err());

    let err = result.unwrap_err();
    assert!(
        err.message.contains("unsupported schema version"),
        "Expected schema version error, got: {}",
        err.message
    );
}

// =============================================================================
// Timeout Format Parsing Tests
// =============================================================================

/// Test parsing timeout in seconds.
#[test]
fn test_timeout_format_parsing_seconds() {
    assert_eq!(
        parse_timeout_duration("30s").unwrap(),
        Duration::from_secs(30)
    );
    assert_eq!(
        parse_timeout_duration("1s").unwrap(),
        Duration::from_secs(1)
    );
    assert_eq!(
        parse_timeout_duration("120s").unwrap(),
        Duration::from_secs(120)
    );
}

/// Test parsing timeout in minutes.
#[test]
fn test_timeout_format_parsing_minutes() {
    assert_eq!(
        parse_timeout_duration("5m").unwrap(),
        Duration::from_secs(300)
    );
    assert_eq!(
        parse_timeout_duration("1m").unwrap(),
        Duration::from_secs(60)
    );
    assert_eq!(
        parse_timeout_duration("10m").unwrap(),
        Duration::from_secs(600)
    );
}

/// Test parsing timeout in hours.
#[test]
fn test_timeout_format_parsing_hours() {
    assert_eq!(
        parse_timeout_duration("1h").unwrap(),
        Duration::from_secs(3600)
    );
    assert_eq!(
        parse_timeout_duration("2h").unwrap(),
        Duration::from_secs(7200)
    );
}

/// Test parsing combined timeout formats.
#[test]
fn test_timeout_format_parsing_combined() {
    // 1h30m = 5400s
    assert_eq!(
        parse_timeout_duration("1h30m").unwrap(),
        Duration::from_secs(5400)
    );

    // 2h15m30s = 2*3600 + 15*60 + 30 = 7200 + 900 + 30 = 8130s
    assert_eq!(
        parse_timeout_duration("2h15m30s").unwrap(),
        Duration::from_secs(8130)
    );

    // 5m30s = 330s
    assert_eq!(
        parse_timeout_duration("5m30s").unwrap(),
        Duration::from_secs(330)
    );
}

/// Test that invalid timeout formats are rejected.
#[test]
fn test_timeout_format_parsing_invalid() {
    // Empty string
    assert!(parse_timeout_duration("").is_err());

    // Missing unit
    assert!(parse_timeout_duration("30").is_err());

    // Unknown unit
    assert!(parse_timeout_duration("30x").is_err());

    // Invalid format
    assert!(parse_timeout_duration("abc").is_err());

    // Zero duration
    assert!(parse_timeout_duration("0s").is_err());
}

/// Test timeout parsing with whitespace.
#[test]
fn test_timeout_format_parsing_whitespace() {
    assert_eq!(
        parse_timeout_duration(" 30s ").unwrap(),
        Duration::from_secs(30)
    );
    assert_eq!(
        parse_timeout_duration("  1h  ").unwrap(),
        Duration::from_secs(3600)
    );
}

// =============================================================================
// Tag Validation Tests
// =============================================================================

/// Test that valid tags produce no warnings.
#[test]
fn test_yaml_valid_tags_no_warnings() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test
    description: Test
    command: echo
    tags:
      - smoke
      - regression
      - slow
      - unit-test
      - test_category
      - 123-numeric-start
"#;

    let result = parse_yaml_content(yaml).expect("should parse valid tags");
    assert!(
        result.warnings.is_empty(),
        "Expected no warnings for valid tags, got: {:?}",
        result.warnings
    );
}

/// Test that invalid tags produce warnings (not errors).
#[test]
fn test_yaml_invalid_tags_produce_warnings() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test
    description: Test
    command: echo
    tags:
      - InvalidTag
      - "has space"
      - -starts-with-hyphen
"#;

    let result = parse_yaml_content(yaml).expect("should parse despite invalid tags");

    // Should have warnings for invalid tags
    assert_eq!(result.warnings.len(), 3);

    // But parsing should still succeed
    assert_eq!(result.file.tests[0].tags.len(), 3);
}

// =============================================================================
// Required Field Validation Tests
// =============================================================================

/// Test that missing id field causes an error.
#[test]
fn test_yaml_missing_id_error() {
    let yaml = r#"
schema_version: 1
tests:
  - description: Test without id
    command: echo
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err());
}

/// Test that empty id field causes an error.
#[test]
fn test_yaml_empty_id_error() {
    let yaml = r#"
schema_version: 1
tests:
  - id: ""
    description: Test with empty id
    command: echo
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err());

    let err = result.unwrap_err();
    assert!(err.message.contains("id cannot be empty"));
}

/// Test that missing description field causes an error.
#[test]
fn test_yaml_missing_description_error() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test
    command: echo
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err());
}

/// Test that empty description field causes an error.
#[test]
fn test_yaml_empty_description_error() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test
    description: ""
    command: echo
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err());

    let err = result.unwrap_err();
    assert!(err.message.contains("description cannot be empty"));
}

/// Test that missing command field causes an error.
#[test]
fn test_yaml_missing_command_error() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test
    description: Test
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err());
}

/// Test that empty command field causes an error.
#[test]
fn test_yaml_empty_command_error() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test
    description: Test
    command: ""
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err());

    let err = result.unwrap_err();
    assert!(err.message.contains("command cannot be empty"));
}

// =============================================================================
// Serde Roundtrip Tests
// =============================================================================

/// Test that serialization and deserialization are consistent.
#[test]
fn test_yaml_serde_roundtrip() {
    let original = ExternalTestFile {
        schema_version: 1,
        default_env: HashMap::new(),
        tests: vec![ExternalTestDefinition {
            id: "test_one".to_string(),
            description: "First test".to_string(),
            command: "./test.sh".to_string(),
            name: Some("Test One".to_string()),
            args: vec!["--flag".to_string()],
            tags: vec!["smoke".to_string()],
            cwd: Some("/tmp".to_string()),
            env: {
                let mut env = HashMap::new();
                env.insert("KEY".to_string(), "value".to_string());
                env
            },
            timeout: Some("30s".to_string()),
            expected_exit: Some(0),
            owner: Some("team".to_string()),
            ticket: Some("JIRA-1".to_string()),
            platform: Some("linux".to_string()),
            requires: vec!["docker".to_string()],
            skip_in_ci: None,
            serial_group: Some("db".to_string()),
            exclusive: false,
            max_parallel: Some(2),
        }],
    };

    // Serialize to YAML
    let yaml = serde_yaml::to_string(&original).expect("should serialize");

    // Deserialize back
    let deserialized: ExternalTestFile = serde_yaml::from_str(&yaml).expect("should deserialize");

    assert_eq!(original, deserialized);
}

// =============================================================================
// Helper Method Tests
// =============================================================================

/// Test display_name returns name when set.
#[test]
fn test_display_name_with_name() {
    let test = ExternalTestDefinition {
        id: "test_id".to_string(),
        description: "Test".to_string(),
        command: "echo".to_string(),
        name: Some("Custom Name".to_string()),
        ..Default::default()
    };

    assert_eq!(test.display_name(), "Custom Name");
}

/// Test display_name falls back to id when name is not set.
#[test]
fn test_display_name_fallback_to_id() {
    let test = ExternalTestDefinition {
        id: "test_id".to_string(),
        description: "Test".to_string(),
        command: "echo".to_string(),
        name: None,
        ..Default::default()
    };

    assert_eq!(test.display_name(), "test_id");
}

/// Test expected_exit_code defaults to 0.
#[test]
fn test_expected_exit_code_default() {
    let test = ExternalTestDefinition {
        id: "test".to_string(),
        description: "Test".to_string(),
        command: "echo".to_string(),
        expected_exit: None,
        ..Default::default()
    };

    assert_eq!(test.expected_exit_code(), 0);
}

/// Test expected_exit_code returns custom value.
#[test]
fn test_expected_exit_code_custom() {
    let test = ExternalTestDefinition {
        id: "test".to_string(),
        description: "Test".to_string(),
        command: "echo".to_string(),
        expected_exit: Some(1),
        ..Default::default()
    };

    assert_eq!(test.expected_exit_code(), 1);
}

/// Test timeout_duration parses correctly.
#[test]
fn test_timeout_duration_method() {
    let test = ExternalTestDefinition {
        id: "test".to_string(),
        description: "Test".to_string(),
        command: "echo".to_string(),
        timeout: Some("5m".to_string()),
        ..Default::default()
    };

    assert_eq!(test.timeout_duration(), Some(Duration::from_secs(300)));
}

/// Test timeout_duration returns None when timeout is not set.
#[test]
fn test_timeout_duration_none() {
    let test = ExternalTestDefinition {
        id: "test".to_string(),
        description: "Test".to_string(),
        command: "echo".to_string(),
        timeout: None,
        ..Default::default()
    };

    assert_eq!(test.timeout_duration(), None);
}

/// Test catalog_id generation.
#[test]
fn test_catalog_id_method() {
    let test = ExternalTestDefinition {
        id: "api_smoke".to_string(),
        description: "Test".to_string(),
        command: "echo".to_string(),
        ..Default::default()
    };

    assert_eq!(test.catalog_id(), "ext/api_smoke");
}

// =============================================================================
// Edge Case Tests
// =============================================================================

/// Test empty tests list is valid.
#[test]
fn test_yaml_empty_tests_list() {
    let yaml = r#"
schema_version: 1
tests: []
"#;

    let result = parse_yaml_content(yaml).expect("should parse empty tests list");
    assert!(result.file.tests.is_empty());
}

/// Test inline array syntax for args.
#[test]
fn test_yaml_inline_args_syntax() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test
    description: Test
    command: curl
    args: ["-f", "-v", "http://localhost"]
"#;

    let result = parse_yaml_content(yaml).expect("should parse inline args");
    assert_eq!(
        result.file.tests[0].args,
        vec!["-f", "-v", "http://localhost"]
    );
}

/// Test inline object syntax for env.
#[test]
fn test_yaml_inline_env_syntax() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test
    description: Test
    command: echo
    env: {KEY1: value1, KEY2: value2}
"#;

    let result = parse_yaml_content(yaml).expect("should parse inline env");

    let env = &result.file.tests[0].env;
    assert_eq!(env.get("KEY1"), Some(&"value1".to_string()));
    assert_eq!(env.get("KEY2"), Some(&"value2".to_string()));
}

/// Test negative expected_exit code.
#[test]
fn test_yaml_negative_expected_exit() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test
    description: Test that exits with signal
    command: ./crash.sh
    expected_exit: -1
"#;

    let result = parse_yaml_content(yaml).expect("should parse negative exit code");
    assert_eq!(result.file.tests[0].expected_exit, Some(-1));
}

/// Test special characters in strings.
#[test]
fn test_yaml_special_characters() {
    let yaml = r#"
schema_version: 1
tests:
  - id: special_test
    description: 'Test with "quotes" and special chars: $HOME'
    command: ./test.sh
    env:
      PATH_VAR: "/usr/bin:/usr/local/bin"
      COMPLEX: "value with = equals"
"#;

    let result = parse_yaml_content(yaml).expect("should parse special characters");

    let test = &result.file.tests[0];
    assert!(test.description.contains("quotes"));
    assert!(test.description.contains("$HOME"));

    assert_eq!(
        test.env.get("PATH_VAR"),
        Some(&"/usr/bin:/usr/local/bin".to_string())
    );
    assert_eq!(
        test.env.get("COMPLEX"),
        Some(&"value with = equals".to_string())
    );
}

// =============================================================================
// Duplicate ID Validation Tests (M17)
// =============================================================================

/// Test that duplicate test IDs within a file are rejected.
///
/// Each test ID must be unique within a YAML file. This test verifies that
/// when two tests have the same ID, parsing fails with an appropriate error.
#[test]
fn test_yaml_rejects_duplicate_ids() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test_one
    description: First test
    command: echo 1
  - id: test_one
    description: Duplicate test with same ID
    command: echo 2
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err(), "Should reject duplicate test IDs");

    let err = result.unwrap_err();
    assert!(
        err.message.contains("duplicate"),
        "Error message should mention 'duplicate', got: {}",
        err.message
    );
    assert!(
        err.message.contains("test_one"),
        "Error message should include the duplicate ID, got: {}",
        err.message
    );
}

/// Test that the duplicate ID error message is clear and actionable.
///
/// The error message should:
/// - Clearly state that a duplicate ID was found
/// - Include the ID that is duplicated
/// - Indicate that each test must have a unique ID
#[test]
fn test_yaml_duplicate_id_error_message() {
    let yaml = r#"
schema_version: 1
tests:
  - id: api_smoke
    description: First API smoke test
    command: curl -f http://localhost/health
  - id: db_test
    description: Database test
    command: ./test-db.sh
  - id: api_smoke
    description: Another API smoke test (duplicate!)
    command: curl -f http://localhost/ready
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err());

    let err = result.unwrap_err();

    // Verify error message contains the duplicate ID
    assert!(
        err.message.contains("api_smoke"),
        "Error message should contain the duplicate ID 'api_smoke', got: {}",
        err.message
    );

    // Verify error message is actionable (explains what went wrong)
    assert!(
        err.message.contains("unique"),
        "Error message should mention uniqueness requirement, got: {}",
        err.message
    );

    // Verify context includes helpful location information
    assert!(
        err.context.is_some(),
        "Error should include context for locating the issue"
    );
}

/// Test that three tests with the same ID are rejected on the first duplicate.
#[test]
fn test_yaml_rejects_triple_duplicate_ids() {
    let yaml = r#"
schema_version: 1
tests:
  - id: repeated_test
    description: First occurrence
    command: echo 1
  - id: repeated_test
    description: Second occurrence (first duplicate)
    command: echo 2
  - id: repeated_test
    description: Third occurrence (second duplicate)
    command: echo 3
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err());

    let err = result.unwrap_err();
    assert!(err.message.contains("duplicate"));
    assert!(err.message.contains("repeated_test"));
}

/// Test that unique IDs across multiple tests are accepted.
#[test]
fn test_yaml_accepts_unique_ids() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test_alpha
    description: First test
    command: echo alpha
  - id: test_beta
    description: Second test
    command: echo beta
  - id: test_gamma
    description: Third test
    command: echo gamma
  - id: test_delta
    description: Fourth test
    command: echo delta
"#;

    let result = parse_yaml_content(yaml).expect("Should accept unique IDs");
    assert_eq!(result.file.tests.len(), 4);
}

/// Test that similar but different IDs are not confused as duplicates.
#[test]
fn test_yaml_distinguishes_similar_ids() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test
    description: Base test
    command: echo test
  - id: test_1
    description: Test with suffix 1
    command: echo test_1
  - id: test_2
    description: Test with suffix 2
    command: echo test_2
  - id: test_long_name
    description: Test with long name
    command: echo test_long_name
"#;

    let result = parse_yaml_content(yaml).expect("Should distinguish similar IDs");
    assert_eq!(result.file.tests.len(), 4);
}

/// Test that ID comparison is case-sensitive (test_a and Test_A are different).
#[test]
fn test_yaml_id_comparison_case_sensitive() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test_case
    description: Lowercase ID
    command: echo lower
  - id: TEST_CASE
    description: Uppercase ID
    command: echo upper
  - id: Test_Case
    description: Mixed case ID
    command: echo mixed
"#;

    let result = parse_yaml_content(yaml).expect("Should treat IDs as case-sensitive");
    assert_eq!(result.file.tests.len(), 3);
}

// =============================================================================
// Timeout Validation Error Tests (M17)
// =============================================================================

/// Test that invalid timeout format produces an error (not a warning).
///
/// M17 requirement: Timeout validation should produce errors because invalid
/// timeouts indicate a configuration mistake that would cause test execution
/// to fail or behave unexpectedly.
#[test]
fn test_yaml_invalid_timeout_produces_error() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test_bad_timeout
    description: Test with invalid timeout format
    command: echo test
    timeout: invalid
"#;

    let result = parse_yaml_content(yaml);
    assert!(
        result.is_err(),
        "Invalid timeout should produce an error, not a warning"
    );

    let err = result.unwrap_err();
    assert!(
        err.message.contains("timeout") || err.message.contains("invalid"),
        "Error message should reference the invalid timeout, got: {}",
        err.message
    );
}

/// Test that timeout without unit produces an error.
#[test]
fn test_yaml_timeout_missing_unit_error() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test_no_unit
    description: Test with timeout missing unit
    command: echo test
    timeout: "30"
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err(), "Timeout without unit should be an error");

    let err = result.unwrap_err();
    assert!(
        err.message.contains("missing") || err.message.contains("unit"),
        "Error should mention missing unit, got: {}",
        err.message
    );
}

/// Test that timeout with unknown unit produces an error.
#[test]
fn test_yaml_timeout_unknown_unit_error() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test_bad_unit
    description: Test with unknown timeout unit
    command: echo test
    timeout: 30x
"#;

    let result = parse_yaml_content(yaml);
    assert!(
        result.is_err(),
        "Timeout with unknown unit should be an error"
    );

    let err = result.unwrap_err();
    assert!(
        err.message.contains("unknown") || err.message.contains("unit"),
        "Error should mention unknown unit, got: {}",
        err.message
    );
}

/// Test that zero timeout produces an error.
#[test]
fn test_yaml_timeout_zero_error() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test_zero_timeout
    description: Test with zero timeout
    command: echo test
    timeout: 0s
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err(), "Zero timeout should be an error");

    let err = result.unwrap_err();
    assert!(
        err.message.contains("zero") || err.message.contains("greater than"),
        "Error should mention zero timeout issue, got: {}",
        err.message
    );
}

/// Test that empty timeout string produces an error.
#[test]
fn test_yaml_timeout_empty_error() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test_empty_timeout
    description: Test with empty timeout
    command: echo test
    timeout: ""
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err(), "Empty timeout should be an error");

    let err = result.unwrap_err();
    assert!(
        err.message.contains("empty") || err.message.contains("invalid"),
        "Error should mention empty timeout, got: {}",
        err.message
    );
}

/// Test that valid timeout formats still work.
#[test]
fn test_yaml_valid_timeout_formats_accepted() {
    let yaml = r#"
schema_version: 1
tests:
  - id: test_seconds
    description: Test with seconds timeout
    command: echo 1
    timeout: 30s
  - id: test_minutes
    description: Test with minutes timeout
    command: echo 2
    timeout: 5m
  - id: test_hours
    description: Test with hours timeout
    command: echo 3
    timeout: 1h
  - id: test_combined
    description: Test with combined timeout
    command: echo 4
    timeout: 1h30m15s
"#;

    let result = parse_yaml_content(yaml).expect("Valid timeout formats should be accepted");
    assert_eq!(result.file.tests.len(), 4);
    assert!(
        result.warnings.is_empty(),
        "No warnings expected for valid timeouts"
    );
}

/// Test that timeout error message includes the test ID for context.
#[test]
fn test_yaml_timeout_error_includes_context() {
    let yaml = r#"
schema_version: 1
tests:
  - id: good_test
    description: Test with valid timeout
    command: echo good
    timeout: 30s
  - id: problematic_test
    description: Test with problematic timeout
    command: echo bad
    timeout: abc
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err());

    let err = result.unwrap_err();

    // Context should include the test ID so users can locate the error
    let context = err.context.as_ref().expect("Error should have context");
    assert!(
        context.contains("problematic_test"),
        "Context should reference the test ID, got: {}",
        context
    );
}

// =============================================================================
// Whitespace ID Edge Cases (M17)
// =============================================================================

/// Test that whitespace-only ID is rejected.
#[test]
fn test_yaml_whitespace_only_id_error() {
    let yaml = r#"
schema_version: 1
tests:
  - id: "   "
    description: Test with whitespace-only ID
    command: echo test
"#;

    let result = parse_yaml_content(yaml);
    assert!(result.is_err(), "Whitespace-only ID should be rejected");

    let err = result.unwrap_err();
    assert!(
        err.message.contains("empty") || err.message.contains("whitespace"),
        "Error should mention the whitespace issue, got: {}",
        err.message
    );
}
