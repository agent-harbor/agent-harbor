// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the test result reporting module (M28).
//!
//! These tests verify the deliverables for M28:
//! 1. Export results to JSON with id, status, duration, stdout/stderr paths
//! 2. Include catalog metadata (tags, owner) in results
//! 3. Support JUnit XML output format for CI integration
//! 4. Track retry count for flaky test analysis
//!
//! # Verification Tests
//!
//! - [`test_results_json_schema`]: Verifies results JSON matches expected schema
//! - [`test_results_junit_xml_valid`]: Verifies JUnit XML is valid and parseable
//! - [`test_results_include_metadata`]: Verifies results include tags/owner from catalog

use std::path::PathBuf;

use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs};
use cargo_test_catalog::execution::ExecutionResult;
use cargo_test_catalog::results::{
    ResultsFormat, TestResult, TestResultEntry, TestResults, TestStatus,
    junit::{escape_xml, parse_junit_summary, validate_junit_xml},
};

// =============================================================================
// Helper Functions
// =============================================================================

/// Create a test result entry with comprehensive metadata for testing.
fn create_test_result_entry(
    id: &str,
    status: TestStatus,
    duration_ms: u64,
    tags: Vec<&str>,
    owner: Option<&str>,
    retry_count: u32,
) -> TestResultEntry {
    TestResultEntry {
        result: TestResult {
            id: id.to_string(),
            status,
            duration_ms,
            stdout_path: Some(format!("/tmp/logs/{}.stdout", id).into()),
            stderr_path: Some(format!("/tmp/logs/{}.stderr", id).into()),
            retry_count,
            message: if status == TestStatus::Failed {
                Some("Exit code: 1".to_string())
            } else if status == TestStatus::TimedOut {
                Some(format!("Test timed out after {}ms", duration_ms))
            } else if status == TestStatus::Skipped {
                Some("Test is ignored".to_string())
            } else {
                None
            },
        },
        tags: tags.into_iter().map(String::from).collect(),
        owner: owner.map(String::from),
        package: "test-package".to_string(),
    }
}

/// Create a catalog entry for testing metadata propagation.
fn create_catalog_entry(id: &str, tags: Vec<&str>, owner: Option<&str>) -> CatalogEntry {
    CatalogEntry {
        id: id.to_string(),
        id_hash: None,
        package: "test-package".to_string(),
        target_kind: "test".to_string(),
        target_name: "test_crate".to_string(),
        path: id.to_string(),
        summary: Some("Test summary".to_string()),
        details_markdown: None,
        tags: tags.into_iter().map(String::from).collect(),
        owner: owner.map(String::from),
        ticket: None,
        timeout: None,
        attrs: TestAttrs::default(),
        source: None,
        origin: Origin::ExternalYaml,
        origin_ref: None,
    }
}

// =============================================================================
// M28 Verification Test: test_results_json_schema
// =============================================================================

/// Verifies results JSON matches expected schema.
///
/// This test validates that the JSON output contains all required fields:
/// - version: Schema version for forward compatibility
/// - generated_at: ISO 8601 timestamp
/// - summary: Aggregated counts (total, passed, failed, skipped, timed_out)
/// - entries: Array of test result entries with:
///   - id: Test identifier
///   - status: passed/failed/skipped/timed_out
///   - duration_ms: Execution time in milliseconds
///   - stdout_path/stderr_path: Optional output file paths
///   - retry_count: Number of retries (for flaky test analysis)
///   - tags: Classification tags from catalog
///   - owner: Test owner from catalog
///   - package: Package name
#[test]
fn test_results_json_schema() {
    // Create test results with various statuses
    let mut results = TestResults::new();

    results.add_entry(create_test_result_entry(
        "ext/test_passed",
        TestStatus::Passed,
        100,
        vec!["unit", "fast"],
        Some("team-a"),
        0,
    ));

    results.add_entry(create_test_result_entry(
        "ext/test_failed",
        TestStatus::Failed,
        200,
        vec!["integration"],
        Some("team-b"),
        2, // Retried twice
    ));

    results.add_entry(create_test_result_entry(
        "ext/test_skipped",
        TestStatus::Skipped,
        0,
        vec!["legacy"],
        None,
        0,
    ));

    results.add_entry(create_test_result_entry(
        "ext/test_timed_out",
        TestStatus::TimedOut,
        30000,
        vec!["slow", "integration"],
        Some("team-a"),
        1,
    ));

    // Serialize to JSON
    let json_str = results.to_json().expect("Failed to serialize to JSON");
    let json: serde_json::Value = serde_json::from_str(&json_str).expect("Failed to parse JSON");

    // Verify top-level schema
    assert_eq!(json["version"], 1, "Schema version should be 1");
    assert!(
        json["generated_at"].is_string(),
        "generated_at should be a string"
    );
    assert!(
        !json["generated_at"].as_str().unwrap().is_empty(),
        "generated_at should not be empty"
    );

    // Verify summary counts
    let summary = &json["summary"];
    assert_eq!(summary["total"], 4, "Total count should be 4");
    assert_eq!(summary["passed"], 1, "Passed count should be 1");
    assert_eq!(summary["failed"], 1, "Failed count should be 1");
    assert_eq!(summary["skipped"], 1, "Skipped count should be 1");
    assert_eq!(summary["timed_out"], 1, "Timed out count should be 1");

    // Verify entries array
    let entries = json["entries"].as_array().expect("entries should be an array");
    assert_eq!(entries.len(), 4, "Should have 4 entries");

    // Verify passed entry schema
    let passed = &entries[0];
    assert_eq!(passed["id"], "ext/test_passed");
    assert_eq!(passed["status"], "passed");
    assert_eq!(passed["duration_ms"], 100);
    assert!(
        passed["stdout_path"].is_string(),
        "stdout_path should be present"
    );
    assert!(
        passed["stderr_path"].is_string(),
        "stderr_path should be present"
    );
    assert_eq!(passed["retry_count"], 0, "retry_count should be 0");
    assert!(
        passed.get("message").is_none(),
        "Passed test should not have message"
    );
    assert_eq!(passed["package"], "test-package");
    assert_eq!(passed["owner"], "team-a");
    assert_eq!(
        passed["tags"].as_array().unwrap().len(),
        2,
        "Should have 2 tags"
    );

    // Verify failed entry has message and retry count
    let failed = &entries[1];
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["retry_count"], 2, "retry_count should track retries");
    assert!(
        failed["message"].is_string(),
        "Failed test should have message"
    );
    assert!(
        failed["message"].as_str().unwrap().contains("Exit code"),
        "Message should contain exit code info"
    );

    // Verify skipped entry
    let skipped = &entries[2];
    assert_eq!(skipped["status"], "skipped");
    assert_eq!(
        skipped["duration_ms"], 0,
        "Skipped test should have 0 duration"
    );
    assert!(
        skipped["message"].is_string(),
        "Skipped test should have message"
    );

    // Verify timed_out entry
    let timed_out = &entries[3];
    assert_eq!(timed_out["status"], "timed_out");
    assert_eq!(timed_out["duration_ms"], 30000);
    assert!(
        timed_out["message"].as_str().unwrap().contains("timed out"),
        "Timeout message should indicate timeout"
    );
}

// =============================================================================
// M28 Verification Test: test_results_junit_xml_valid
// =============================================================================

/// Verifies JUnit XML is valid and parseable.
///
/// This test validates that the generated JUnit XML:
/// 1. Has valid XML structure with declaration
/// 2. Contains required testsuites/testsuite/testcase elements
/// 3. Has correct attributes (tests, failures, errors, time)
/// 4. Properly represents passed, failed, skipped, and timed out tests
/// 5. Can be parsed back to extract summary counts
#[test]
fn test_results_junit_xml_valid() {
    // Create test results with various statuses
    let mut results = TestResults::new();

    results.add_entry(create_test_result_entry(
        "ext/test_passed",
        TestStatus::Passed,
        100,
        vec!["unit"],
        Some("team-a"),
        0,
    ));

    results.add_entry(create_test_result_entry(
        "ext/test_failed",
        TestStatus::Failed,
        200,
        vec!["integration"],
        Some("team-b"),
        0,
    ));

    results.add_entry(create_test_result_entry(
        "ext/test_skipped",
        TestStatus::Skipped,
        0,
        vec!["legacy"],
        None,
        0,
    ));

    results.add_entry(create_test_result_entry(
        "ext/test_timed_out",
        TestStatus::TimedOut,
        30000,
        vec!["slow"],
        Some("team-c"),
        0,
    ));

    // Generate JUnit XML
    let xml = results.to_junit_xml("cargo-test-catalog");

    // Validate XML structure
    assert!(
        validate_junit_xml(&xml).is_ok(),
        "JUnit XML should be valid: {:?}",
        validate_junit_xml(&xml)
    );

    // Verify XML declaration
    assert!(
        xml.starts_with("<?xml version=\"1.0\""),
        "Should start with XML declaration"
    );

    // Verify testsuites element with correct counts
    assert!(
        xml.contains("<testsuites"),
        "Should have testsuites element"
    );
    assert!(xml.contains("tests=\"4\""), "Should have 4 tests");
    assert!(
        xml.contains("failures=\"2\""),
        "Should have 2 failures (failed + timed_out)"
    );
    assert!(xml.contains("errors=\"0\""), "Should have 0 errors");

    // Verify testsuite element
    assert!(
        xml.contains("<testsuite name=\"cargo-test-catalog\""),
        "Should have testsuite with correct name"
    );
    assert!(xml.contains("skipped=\"1\""), "Should have 1 skipped");
    assert!(xml.contains("timestamp="), "Should have timestamp");

    // Verify testcase elements
    assert!(
        xml.contains("<testcase name=\"ext/test_passed\""),
        "Should have passed testcase"
    );
    assert!(
        xml.contains("<testcase name=\"ext/test_failed\""),
        "Should have failed testcase"
    );
    assert!(
        xml.contains("<testcase name=\"ext/test_skipped\""),
        "Should have skipped testcase"
    );
    assert!(
        xml.contains("<testcase name=\"ext/test_timed_out\""),
        "Should have timed out testcase"
    );

    // Verify failure element for failed test
    assert!(xml.contains("<failure"), "Should have failure element");
    assert!(
        xml.contains("type=\"AssertionError\""),
        "Failed test should have AssertionError type"
    );

    // Verify timeout failure element
    assert!(
        xml.contains("type=\"TimeoutError\""),
        "Timed out test should have TimeoutError type"
    );

    // Verify skipped element
    assert!(xml.contains("<skipped"), "Should have skipped element");

    // Verify closing tags
    assert!(
        xml.contains("</testsuite>"),
        "Should have closing testsuite"
    );
    assert!(
        xml.contains("</testsuites>"),
        "Should have closing testsuites"
    );

    // Parse summary and verify counts
    let (total, failures, errors, skipped) =
        parse_junit_summary(&xml).expect("Should be able to parse JUnit summary");

    assert_eq!(total, 4, "Parsed total should be 4");
    assert_eq!(
        failures, 2,
        "Parsed failures should be 2 (failed + timed_out)"
    );
    assert_eq!(errors, 0, "Parsed errors should be 0");
    assert_eq!(skipped, 1, "Parsed skipped should be 1");
}

// =============================================================================
// M28 Verification Test: test_results_include_metadata
// =============================================================================

/// Verifies results include tags/owner from catalog.
///
/// This test validates that when creating TestResultEntry from a TestResult
/// and CatalogEntry, the catalog metadata (tags, owner, package) is correctly
/// propagated to the result entry.
#[test]
fn test_results_include_metadata() {
    use std::time::Duration;

    // Create an execution result (simulating test execution)
    let execution = ExecutionResult {
        success: true,
        exit_code: Some(0),
        stdout: "Test passed".to_string(),
        stderr: String::new(),
        duration: Duration::from_millis(150),
        timed_out: false,
    };

    // Create a catalog entry with rich metadata
    let catalog_entry = create_catalog_entry(
        "ext/api_smoke",
        vec!["api", "smoke", "critical"],
        Some("platform-team"),
    );

    // Create TestResult from execution
    let test_result = TestResult::from_execution(&catalog_entry.id, &execution);

    // Create TestResultEntry from TestResult and CatalogEntry
    let entry = TestResultEntry::from_result_and_catalog(test_result, &catalog_entry);

    // Verify metadata propagation
    assert_eq!(entry.result.id, "ext/api_smoke", "ID should be preserved");
    assert_eq!(
        entry.package, "test-package",
        "Package should be from catalog"
    );
    assert_eq!(
        entry.owner,
        Some("platform-team".to_string()),
        "Owner should be from catalog"
    );
    assert_eq!(entry.tags.len(), 3, "Should have 3 tags from catalog");
    assert!(
        entry.tags.contains(&"api".to_string()),
        "Should have 'api' tag"
    );
    assert!(
        entry.tags.contains(&"smoke".to_string()),
        "Should have 'smoke' tag"
    );
    assert!(
        entry.tags.contains(&"critical".to_string()),
        "Should have 'critical' tag"
    );

    // Verify this metadata appears in JSON output
    let mut results = TestResults::new();
    results.add_entry(entry);

    let json_str = results.to_json().expect("Failed to serialize to JSON");
    let json: serde_json::Value = serde_json::from_str(&json_str).expect("Failed to parse JSON");

    let entry_json = &json["entries"][0];
    assert_eq!(entry_json["package"], "test-package");
    assert_eq!(entry_json["owner"], "platform-team");

    let tags = entry_json["tags"].as_array().unwrap();
    assert_eq!(tags.len(), 3);
    assert!(tags.iter().any(|t| t == "api"));
    assert!(tags.iter().any(|t| t == "smoke"));
    assert!(tags.iter().any(|t| t == "critical"));

    // Verify metadata appears in JUnit XML output
    let xml = results.to_junit_xml("test-suite");

    // Tags and owner should appear in failure details for failed tests
    // For passed tests, they're just in the classname (package)
    assert!(
        xml.contains("classname=\"test-package\""),
        "Package should be used as classname"
    );
}

// =============================================================================
// Additional Tests for Comprehensive Coverage
// =============================================================================

/// Test that retry count is properly tracked for flaky test analysis.
#[test]
fn test_retry_count_tracking() {
    let mut results = TestResults::new();

    // Test that passed after retries
    results.add_entry(TestResultEntry {
        result: TestResult {
            id: "ext/flaky_test".to_string(),
            status: TestStatus::Passed,
            duration_ms: 100,
            stdout_path: None,
            stderr_path: None,
            retry_count: 3, // Passed on 4th attempt
            message: None,
        },
        tags: vec!["flaky".to_string()],
        owner: None,
        package: "test".to_string(),
    });

    // Test that failed despite retries
    results.add_entry(TestResultEntry {
        result: TestResult {
            id: "ext/persistent_failure".to_string(),
            status: TestStatus::Failed,
            duration_ms: 500,
            stdout_path: None,
            stderr_path: None,
            retry_count: 5, // Failed after 5 retries
            message: Some("Exit code: 1".to_string()),
        },
        tags: vec![],
        owner: None,
        package: "test".to_string(),
    });

    let json_str = results.to_json().expect("Failed to serialize");
    let json: serde_json::Value = serde_json::from_str(&json_str).unwrap();

    // Verify retry counts are in JSON
    assert_eq!(json["entries"][0]["retry_count"], 3);
    assert_eq!(json["entries"][1]["retry_count"], 5);

    // Verify retry count appears in JUnit XML failure details
    let xml = results.to_junit_xml("suite");
    assert!(
        xml.contains("retries: 5"),
        "JUnit XML should include retry count for failed tests"
    );
}

/// Test TestStatus conversion from ExecutionResult.
#[test]
fn test_status_from_execution_result() {
    use std::time::Duration;

    // Passed execution
    let passed = ExecutionResult {
        success: true,
        exit_code: Some(0),
        stdout: String::new(),
        stderr: String::new(),
        duration: Duration::from_millis(100),
        timed_out: false,
    };
    assert_eq!(TestStatus::from(&passed), TestStatus::Passed);

    // Failed execution
    let failed = ExecutionResult {
        success: false,
        exit_code: Some(1),
        stdout: String::new(),
        stderr: "error".to_string(),
        duration: Duration::from_millis(100),
        timed_out: false,
    };
    assert_eq!(TestStatus::from(&failed), TestStatus::Failed);

    // Timed out execution
    let timed_out = ExecutionResult {
        success: false,
        exit_code: None,
        stdout: String::new(),
        stderr: String::new(),
        duration: Duration::from_secs(30),
        timed_out: true,
    };
    assert_eq!(TestStatus::from(&timed_out), TestStatus::TimedOut);
}

/// Test XML escaping for special characters.
#[test]
fn test_xml_escaping() {
    assert_eq!(escape_xml("<"), "&lt;");
    assert_eq!(escape_xml(">"), "&gt;");
    assert_eq!(escape_xml("&"), "&amp;");
    assert_eq!(escape_xml("\""), "&quot;");
    assert_eq!(escape_xml("'"), "&apos;");
    assert_eq!(
        escape_xml("Test <with> \"special\" & 'chars'"),
        "Test &lt;with&gt; &quot;special&quot; &amp; &apos;chars&apos;"
    );
}

/// Test that special characters in test IDs are escaped in JUnit XML.
#[test]
fn test_junit_xml_escapes_special_chars() {
    let mut results = TestResults::new();
    results.add_entry(TestResultEntry {
        result: TestResult {
            id: "ext/test<with>&special\"chars".to_string(),
            status: TestStatus::Passed,
            duration_ms: 100,
            stdout_path: None,
            stderr_path: None,
            retry_count: 0,
            message: None,
        },
        tags: vec![],
        owner: None,
        package: "pkg<test>".to_string(),
    });

    let xml = results.to_junit_xml("suite<name>");

    // Verify XML is still valid
    assert!(validate_junit_xml(&xml).is_ok());

    // Verify escaping occurred
    assert!(xml.contains("&lt;"));
    assert!(xml.contains("&gt;"));
    assert!(xml.contains("&amp;"));
    assert!(xml.contains("&quot;"));
}

/// Test ResultsFormat parsing.
#[test]
fn test_results_format_parsing() {
    use std::str::FromStr;

    assert_eq!("json".parse::<ResultsFormat>(), Ok(ResultsFormat::Json));
    assert_eq!("JSON".parse::<ResultsFormat>(), Ok(ResultsFormat::Json));
    assert_eq!(
        "junit".parse::<ResultsFormat>(),
        Ok(ResultsFormat::JunitXml)
    );
    assert_eq!(
        "junit-xml".parse::<ResultsFormat>(),
        Ok(ResultsFormat::JunitXml)
    );
    assert_eq!(
        "junit_xml".parse::<ResultsFormat>(),
        Ok(ResultsFormat::JunitXml)
    );
    assert_eq!("xml".parse::<ResultsFormat>(), Ok(ResultsFormat::JunitXml));
    assert!(ResultsFormat::from_str("unknown").is_err());
}

/// Test TestResults summary calculations.
#[test]
fn test_results_summary_calculations() {
    let mut results = TestResults::new();

    // Add various test results
    for i in 0..5 {
        results.add_entry(create_test_result_entry(
            &format!("passed_{}", i),
            TestStatus::Passed,
            100,
            vec![],
            None,
            0,
        ));
    }

    for i in 0..3 {
        results.add_entry(create_test_result_entry(
            &format!("failed_{}", i),
            TestStatus::Failed,
            200,
            vec![],
            None,
            0,
        ));
    }

    results.add_entry(create_test_result_entry(
        "skipped",
        TestStatus::Skipped,
        0,
        vec![],
        None,
        0,
    ));
    results.add_entry(create_test_result_entry(
        "timed_out",
        TestStatus::TimedOut,
        30000,
        vec![],
        None,
        0,
    ));

    // Verify summary
    assert_eq!(results.summary.total, 10);
    assert_eq!(results.summary.passed, 5);
    assert_eq!(results.summary.failed, 3);
    assert_eq!(results.summary.skipped, 1);
    assert_eq!(results.summary.timed_out, 1);

    // Verify derived calculations
    assert!(!results.all_passed());
    assert_eq!(results.summary.failure_count(), 4); // failed + timed_out

    // Total duration: 5*100 + 3*200 + 0 + 30000 = 31100ms
    assert_eq!(results.total_duration_ms(), 31100);
}

/// Test empty results handling.
#[test]
fn test_empty_results() {
    let results = TestResults::new();

    // Verify empty state
    assert!(results.is_empty());
    assert_eq!(results.len(), 0);
    assert!(results.all_passed()); // No failures = all passed
    assert_eq!(results.summary.total, 0);

    // Verify JSON output
    let json_str = results.to_json().expect("Failed to serialize");
    let json: serde_json::Value = serde_json::from_str(&json_str).unwrap();

    assert_eq!(json["summary"]["total"], 0);
    assert!(json["entries"].as_array().unwrap().is_empty());

    // Verify JUnit XML output
    let xml = results.to_junit_xml("empty-suite");
    assert!(validate_junit_xml(&xml).is_ok());
    assert!(xml.contains("tests=\"0\""));
    assert!(xml.contains("failures=\"0\""));
}

/// Test TestResult::skipped constructor.
#[test]
fn test_skipped_result_constructor() {
    let result = TestResult::skipped("ext/ignored_test", Some("Platform not supported"));

    assert_eq!(result.id, "ext/ignored_test");
    assert_eq!(result.status, TestStatus::Skipped);
    assert_eq!(result.duration_ms, 0);
    assert_eq!(result.message, Some("Platform not supported".to_string()));
    assert_eq!(result.retry_count, 0);
    assert!(result.stdout_path.is_none());
    assert!(result.stderr_path.is_none());
}

/// Test TestResult builder methods.
#[test]
fn test_result_builder_methods() {
    let result = TestResult::skipped("test", None)
        .with_stdout_path(PathBuf::from("/tmp/stdout.log"))
        .with_stderr_path(PathBuf::from("/tmp/stderr.log"))
        .with_retry_count(3);

    assert_eq!(result.stdout_path, Some(PathBuf::from("/tmp/stdout.log")));
    assert_eq!(result.stderr_path, Some(PathBuf::from("/tmp/stderr.log")));
    assert_eq!(result.retry_count, 3);
}
