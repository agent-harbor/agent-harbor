// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! JUnit XML generation for test results.
//!
//! This module provides functionality to export test results in JUnit XML format,
//! which is widely supported by CI systems for test result reporting.
//!
//! # JUnit XML Format
//!
//! The JUnit XML format is a de facto standard for reporting test results. This
//! implementation follows the JUnit 4/5 XML schema with extensions commonly
//! supported by CI tools.
//!
//! ## References
//!
//! - JUnit XML Schema: <https://github.com/testmoapp/junitxml>
//! - Jenkins JUnit Plugin: <https://plugins.jenkins.io/junit/>
//! - GitHub Actions: <https://github.com/marketplace/actions/junit-reporter>
//!
//! # Output Structure
//!
//! The generated XML follows this structure:
//!
//! ```xml
//! <?xml version="1.0" encoding="UTF-8"?>
//! <testsuites tests="N" failures="M" errors="0" time="T.TTT">
//!   <testsuite name="suite-name" tests="N" failures="M" errors="0" time="T.TTT" timestamp="ISO-8601">
//!     <testcase name="test-id" classname="package" time="T.TTT">
//!       <!-- For failed tests -->
//!       <failure message="reason" type="AssertionError">details</failure>
//!       <!-- For skipped tests -->
//!       <skipped message="reason" />
//!     </testcase>
//!   </testsuite>
//! </testsuites>
//! ```
//!
//! # Mapping to JUnit Elements
//!
//! | Test Catalog          | JUnit Element        | Notes                           |
//! |-----------------------|----------------------|---------------------------------|
//! | TestResults           | testsuites           | Container for all results       |
//! | -                     | testsuite            | Single suite per run            |
//! | TestResultEntry       | testcase             | One per test                    |
//! | package               | classname            | Package as classname            |
//! | id                    | name                 | Full test ID                    |
//! | duration_ms           | time                 | Converted to seconds            |
//! | TestStatus::Failed    | failure              | With message and details        |
//! | TestStatus::TimedOut  | failure              | Marked as timeout               |
//! | TestStatus::Skipped   | skipped              | With optional reason            |
//!
//! # Example
//!
//! ```rust
//! use cargo_test_catalog::results::{TestResults, TestResultEntry, TestResult, TestStatus};
//! use cargo_test_catalog::results::junit::generate_junit_xml;
//!
//! let mut results = TestResults::new();
//! results.add_entry(TestResultEntry {
//!     result: TestResult {
//!         id: "ext/api_smoke".to_string(),
//!         status: TestStatus::Passed,
//!         duration_ms: 150,
//!         stdout_path: None,
//!         stderr_path: None,
//!         retry_count: 0,
//!         message: None,
//!     },
//!     tags: vec!["api".to_string()],
//!     owner: Some("platform-team".to_string()),
//!     package: "external".to_string(),
//! });
//!
//! let xml = generate_junit_xml(&results, "cargo-test-catalog");
//! assert!(xml.contains("<?xml version="));
//! assert!(xml.contains("<testsuites"));
//! assert!(xml.contains("<testsuite"));
//! assert!(xml.contains("ext/api_smoke"));
//! ```

use crate::results::{TestResultEntry, TestResults, TestStatus};

/// Generate JUnit XML from test results.
///
/// This function produces a well-formed JUnit XML document that can be consumed
/// by CI systems like Jenkins, GitHub Actions, GitLab CI, etc.
///
/// # Arguments
///
/// * `results` - The test results to export.
/// * `suite_name` - Name for the test suite element (e.g., "cargo-test-catalog").
///
/// # Returns
///
/// A string containing the complete JUnit XML document.
///
/// # XML Escaping
///
/// All text content is properly escaped for XML:
/// - `<` becomes `&lt;`
/// - `>` becomes `&gt;`
/// - `&` becomes `&amp;`
/// - `"` becomes `&quot;`
/// - `'` becomes `&apos;`
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::results::{TestResults, TestResultEntry, TestResult, TestStatus};
/// use cargo_test_catalog::results::junit::generate_junit_xml;
///
/// let mut results = TestResults::new();
/// results.add_entry(TestResultEntry {
///     result: TestResult {
///         id: "test<special>".to_string(),  // Contains special chars
///         status: TestStatus::Passed,
///         duration_ms: 100,
///         stdout_path: None,
///         stderr_path: None,
///         retry_count: 0,
///         message: None,
///     },
///     tags: vec![],
///     owner: None,
///     package: "pkg".to_string(),
/// });
///
/// let xml = generate_junit_xml(&results, "suite");
/// assert!(xml.contains("test&lt;special&gt;"));
/// ```
pub fn generate_junit_xml(results: &TestResults, suite_name: &str) -> String {
    let mut xml = String::new();

    // XML declaration
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");

    // Root testsuites element
    let total_time = results.total_duration_secs();
    xml.push_str(&format!(
        "<testsuites tests=\"{}\" failures=\"{}\" errors=\"0\" time=\"{:.3}\">\n",
        results.summary.total,
        results.summary.failure_count(),
        total_time
    ));

    // Single testsuite containing all tests
    xml.push_str(&format!(
        "  <testsuite name=\"{}\" tests=\"{}\" failures=\"{}\" errors=\"0\" skipped=\"{}\" time=\"{:.3}\" timestamp=\"{}\">\n",
        escape_xml(suite_name),
        results.summary.total,
        results.summary.failure_count(),
        results.summary.skipped,
        total_time,
        escape_xml(&results.generated_at)
    ));

    // Test cases
    for entry in &results.entries {
        xml.push_str(&format_testcase(entry));
    }

    // Close elements
    xml.push_str("  </testsuite>\n");
    xml.push_str("</testsuites>\n");

    xml
}

/// Format a single test case as XML.
///
/// This internal function generates the XML for a single testcase element,
/// including any failure or skipped child elements.
fn format_testcase(entry: &TestResultEntry) -> String {
    let time_secs = entry.result.duration_ms as f64 / 1000.0;
    let classname = escape_xml(&entry.package);
    let name = escape_xml(&entry.result.id);

    match entry.result.status {
        TestStatus::Passed => {
            format!(
                "    <testcase name=\"{}\" classname=\"{}\" time=\"{:.3}\" />\n",
                name, classname, time_secs
            )
        }
        TestStatus::Failed => {
            let message = entry.result.message.as_deref().unwrap_or("Test failed");
            let failure_type = "AssertionError";

            // Build failure details with any available info
            let details = build_failure_details(entry);

            format!(
                "    <testcase name=\"{}\" classname=\"{}\" time=\"{:.3}\">\n      <failure message=\"{}\" type=\"{}\">{}</failure>\n    </testcase>\n",
                name,
                classname,
                time_secs,
                escape_xml(message),
                failure_type,
                escape_xml(&details)
            )
        }
        TestStatus::TimedOut => {
            let message = entry.result.message.as_deref().unwrap_or("Test timed out");

            // Build failure details with timeout info and any other relevant metadata
            let details = build_failure_details(entry);

            format!(
                "    <testcase name=\"{}\" classname=\"{}\" time=\"{:.3}\">\n      <failure message=\"{}\" type=\"TimeoutError\">{}</failure>\n    </testcase>\n",
                name,
                classname,
                time_secs,
                escape_xml(message),
                escape_xml(&details)
            )
        }
        TestStatus::Skipped => {
            let message = entry.result.message.as_deref().unwrap_or("Test was skipped");

            format!(
                "    <testcase name=\"{}\" classname=\"{}\" time=\"{:.3}\">\n      <skipped message=\"{}\" />\n    </testcase>\n",
                name,
                classname,
                time_secs,
                escape_xml(message)
            )
        }
    }
}

/// Build failure details string from test result entry.
///
/// This includes information about output files, retry count, tags, and owner
/// to help with debugging.
fn build_failure_details(entry: &TestResultEntry) -> String {
    let mut details = Vec::new();

    // Add message if available
    if let Some(msg) = &entry.result.message {
        details.push(msg.clone());
    }

    // Add output file references
    if let Some(path) = &entry.result.stdout_path {
        details.push(format!("stdout: {}", path.display()));
    }
    if let Some(path) = &entry.result.stderr_path {
        details.push(format!("stderr: {}", path.display()));
    }

    // Add retry count if > 0
    if entry.result.retry_count > 0 {
        details.push(format!("retries: {}", entry.result.retry_count));
    }

    // Add metadata
    if !entry.tags.is_empty() {
        details.push(format!("tags: {}", entry.tags.join(", ")));
    }
    if let Some(owner) = &entry.owner {
        details.push(format!("owner: {}", owner));
    }

    details.join("\n")
}

/// Escape special XML characters in text content.
///
/// This function replaces XML special characters with their entity references
/// to produce valid XML text content.
///
/// # Characters Escaped
///
/// - `<` -> `&lt;`
/// - `>` -> `&gt;`
/// - `&` -> `&amp;`
/// - `"` -> `&quot;`
/// - `'` -> `&apos;`
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::results::junit::escape_xml;
///
/// assert_eq!(escape_xml("Hello <World>"), "Hello &lt;World&gt;");
/// assert_eq!(escape_xml("A & B"), "A &amp; B");
/// assert_eq!(escape_xml("\"quoted\""), "&quot;quoted&quot;");
/// ```
pub fn escape_xml(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            '&' => result.push_str("&amp;"),
            '"' => result.push_str("&quot;"),
            '\'' => result.push_str("&apos;"),
            _ => result.push(c),
        }
    }
    result
}

/// Parse a JUnit XML document back into test results.
///
/// This function is primarily useful for testing - it parses a JUnit XML
/// document and extracts basic result information.
///
/// # Arguments
///
/// * `xml` - The JUnit XML document as a string.
///
/// # Returns
///
/// A tuple of (total, failures, errors, skipped) counts extracted from the
/// testsuites element, or an error if parsing fails.
///
/// # Limitations
///
/// This is a simple parser for testing purposes. It does not:
/// - Parse individual testcase elements
/// - Handle multiple testsuite elements
/// - Validate the XML schema
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::results::junit::parse_junit_summary;
///
/// let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
/// <testsuites tests="10" failures="2" errors="1" time="1.234">
///   <testsuite name="suite" tests="10" failures="2" errors="1" skipped="3" time="1.234">
///   </testsuite>
/// </testsuites>"#;
///
/// let (total, failures, errors, skipped) = parse_junit_summary(xml).unwrap();
/// assert_eq!(total, 10);
/// assert_eq!(failures, 2);
/// assert_eq!(errors, 1);
/// assert_eq!(skipped, 3);
/// ```
pub fn parse_junit_summary(xml: &str) -> Result<(usize, usize, usize, usize), String> {
    // Simple string-based parsing for validation purposes
    // This avoids adding a regex dependency just for testing

    // Find the testsuites element - look for "<testsuites " or "<testsuites>"
    let testsuites_start = find_element_start(xml, "testsuites")
        .ok_or_else(|| "Missing testsuites element".to_string())?;
    let testsuites_end = xml[testsuites_start..]
        .find('>')
        .ok_or_else(|| "Malformed testsuites element".to_string())?;
    let testsuites_tag = &xml[testsuites_start..testsuites_start + testsuites_end + 1];

    // Extract attributes from testsuites
    let total = extract_xml_attr(testsuites_tag, "tests")?;
    let failures = extract_xml_attr(testsuites_tag, "failures")?;
    let errors = extract_xml_attr(testsuites_tag, "errors")?;

    // Find the testsuite element (not testsuites) for skipped count
    // Start searching after testsuites to avoid matching it
    let search_start = testsuites_start + testsuites_end;
    let skipped = if let Some(testsuite_offset) =
        find_element_start(&xml[search_start..], "testsuite")
    {
        let testsuite_start = search_start + testsuite_offset;
        let testsuite_end = xml[testsuite_start..].find('>').unwrap_or(xml.len() - testsuite_start);
        let testsuite_tag = &xml[testsuite_start..testsuite_start + testsuite_end + 1];
        extract_xml_attr(testsuite_tag, "skipped").unwrap_or(0)
    } else {
        0
    };

    Ok((total, failures, errors, skipped))
}

/// Find the start of an XML element by name.
///
/// This function handles the difference between `<testsuite ...>` and
/// `<testsuites ...>` by checking that the character after the tag name
/// is either a space or `>`.
fn find_element_start(xml: &str, element_name: &str) -> Option<usize> {
    let pattern = format!("<{}", element_name);
    let mut search_pos = 0;

    while let Some(pos) = xml[search_pos..].find(&pattern) {
        let abs_pos = search_pos + pos;
        let after_tag = abs_pos + pattern.len();

        // Check if the character after the tag name is a space or >
        // This distinguishes <testsuite from <testsuites
        if after_tag < xml.len() {
            let next_char = xml[after_tag..].chars().next().unwrap_or(' ');
            if next_char == ' ' || next_char == '>' || next_char == '\n' || next_char == '\r' {
                return Some(abs_pos);
            }
        } else {
            // At end of string, this is a partial match
            return None;
        }

        // Continue searching after this position
        search_pos = abs_pos + 1;
    }

    None
}

/// Extract a numeric attribute from an XML tag.
fn extract_xml_attr(tag: &str, attr_name: &str) -> Result<usize, String> {
    let pattern = format!("{}=\"", attr_name);
    let attr_start =
        tag.find(&pattern).ok_or_else(|| format!("Missing {} attribute", attr_name))?;
    let value_start = attr_start + pattern.len();
    let value_end = tag[value_start..]
        .find('"')
        .ok_or_else(|| format!("Malformed {} attribute", attr_name))?;
    let value = &tag[value_start..value_start + value_end];

    value
        .parse()
        .map_err(|e| format!("Invalid {} value '{}': {}", attr_name, value, e))
}

/// Validate that a string is well-formed JUnit XML.
///
/// This function performs basic validation that the XML is parseable and
/// contains the expected JUnit structure.
///
/// # Arguments
///
/// * `xml` - The XML document to validate.
///
/// # Returns
///
/// `Ok(())` if the XML is valid, or an error describing the validation failure.
///
/// # Checks Performed
///
/// - XML declaration present
/// - Root element is `testsuites`
/// - Contains at least one `testsuite` element
/// - Required attributes present on testsuites
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::results::junit::validate_junit_xml;
///
/// let valid_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
/// <testsuites tests="1" failures="0" errors="0" time="0.1">
///   <testsuite name="test" tests="1" failures="0" errors="0" skipped="0" time="0.1" timestamp="2025-01-01T00:00:00Z">
///     <testcase name="test1" classname="pkg" time="0.1" />
///   </testsuite>
/// </testsuites>"#;
///
/// assert!(validate_junit_xml(valid_xml).is_ok());
///
/// let invalid_xml = "<html><body>Not JUnit</body></html>";
/// assert!(validate_junit_xml(invalid_xml).is_err());
/// ```
pub fn validate_junit_xml(xml: &str) -> Result<(), String> {
    // Check XML declaration
    if !xml.trim().starts_with("<?xml") {
        return Err("Missing XML declaration".to_string());
    }

    // Check for testsuites element
    if find_element_start(xml, "testsuites").is_none() {
        return Err("Missing testsuites root element".to_string());
    }

    // Check for testsuite element (distinct from testsuites)
    if find_element_start(xml, "testsuite").is_none() {
        return Err("Missing testsuite element".to_string());
    }

    // Check for required attributes on testsuites
    let required_attrs = ["tests=", "failures=", "errors="];
    for attr in required_attrs {
        if !xml.contains(attr) {
            return Err(format!(
                "Missing required attribute: {}",
                attr.trim_end_matches('=')
            ));
        }
    }

    // Check for closing tags
    if !xml.contains("</testsuites>") {
        return Err("Missing closing testsuites tag".to_string());
    }

    // testsuite can be closed with </testsuite> or be self-closing in empty case
    // But we already checked for <testsuite element above

    Ok(())
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::results::{TestResult, TestResultEntry, TestResults, TestStatus};

    // =========================================================================
    // escape_xml Tests
    // =========================================================================

    /// Verifies plain text passes through without escaping.
    #[test]
    fn test_escape_xml_no_special_chars() {
        assert_eq!(escape_xml("hello world"), "hello world");
        assert_eq!(escape_xml("test123"), "test123");
    }

    /// Verifies less-than character is escaped.
    #[test]
    fn test_escape_xml_less_than() {
        assert_eq!(escape_xml("<"), "&lt;");
        assert_eq!(escape_xml("a < b"), "a &lt; b");
    }

    /// Verifies greater-than character is escaped.
    #[test]
    fn test_escape_xml_greater_than() {
        assert_eq!(escape_xml(">"), "&gt;");
        assert_eq!(escape_xml("a > b"), "a &gt; b");
    }

    /// Verifies ampersand character is escaped.
    #[test]
    fn test_escape_xml_ampersand() {
        assert_eq!(escape_xml("&"), "&amp;");
        assert_eq!(escape_xml("a & b"), "a &amp; b");
    }

    /// Verifies quote characters are escaped.
    #[test]
    fn test_escape_xml_quotes() {
        assert_eq!(escape_xml("\""), "&quot;");
        assert_eq!(escape_xml("'"), "&apos;");
        assert_eq!(escape_xml("\"quoted\""), "&quot;quoted&quot;");
    }

    /// Verifies multiple special characters are all escaped.
    #[test]
    fn test_escape_xml_multiple_specials() {
        assert_eq!(
            escape_xml("<tag attr=\"val\">text & more</tag>"),
            "&lt;tag attr=&quot;val&quot;&gt;text &amp; more&lt;/tag&gt;"
        );
    }

    /// Verifies empty string returns empty.
    #[test]
    fn test_escape_xml_empty_string() {
        assert_eq!(escape_xml(""), "");
    }

    // =========================================================================
    // generate_junit_xml Tests
    // =========================================================================

    /// Verifies empty results produce valid JUnit XML structure.
    #[test]
    fn test_generate_junit_xml_empty() {
        let results = TestResults::new();
        let xml = generate_junit_xml(&results, "test-suite");

        assert!(xml.starts_with("<?xml version=\"1.0\""));
        assert!(xml.contains("<testsuites tests=\"0\""));
        assert!(xml.contains("failures=\"0\""));
        assert!(xml.contains("<testsuite name=\"test-suite\""));
        assert!(xml.contains("</testsuites>"));
    }

    /// Verifies passed test generates self-closing testcase.
    #[test]
    fn test_generate_junit_xml_passed_test() {
        let mut results = TestResults::new();
        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "ext/test1".to_string(),
                status: TestStatus::Passed,
                duration_ms: 100,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: None,
            },
            tags: vec!["unit".to_string()],
            owner: None,
            package: "pkg".to_string(),
        });

        let xml = generate_junit_xml(&results, "suite");

        assert!(xml.contains("tests=\"1\""));
        assert!(xml.contains("failures=\"0\""));
        assert!(xml.contains("name=\"ext/test1\""));
        assert!(xml.contains("classname=\"pkg\""));
        assert!(xml.contains("time=\"0.100\""));
        // Passed tests should be self-closing
        assert!(xml.contains("/>"));
    }

    /// Verifies failed test includes failure element with message.
    #[test]
    fn test_generate_junit_xml_failed_test() {
        let mut results = TestResults::new();
        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "ext/test1".to_string(),
                status: TestStatus::Failed,
                duration_ms: 200,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: Some("Exit code: 1".to_string()),
            },
            tags: vec![],
            owner: Some("team-a".to_string()),
            package: "pkg".to_string(),
        });

        let xml = generate_junit_xml(&results, "suite");

        assert!(xml.contains("failures=\"1\""));
        assert!(xml.contains("<failure"));
        assert!(xml.contains("message=\"Exit code: 1\""));
        assert!(xml.contains("type=\"AssertionError\""));
        assert!(xml.contains("owner: team-a"));
    }

    /// Verifies timed out test includes TimeoutError type.
    #[test]
    fn test_generate_junit_xml_timed_out_test() {
        let mut results = TestResults::new();
        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "ext/slow_test".to_string(),
                status: TestStatus::TimedOut,
                duration_ms: 30000,
                stdout_path: None,
                stderr_path: None,
                retry_count: 2,
                message: Some("Test timed out after 30000ms".to_string()),
            },
            tags: vec![],
            owner: None,
            package: "pkg".to_string(),
        });

        let xml = generate_junit_xml(&results, "suite");

        assert!(xml.contains("failures=\"1\""));
        assert!(xml.contains("<failure"));
        assert!(xml.contains("type=\"TimeoutError\""));
        assert!(xml.contains("retries: 2"));
    }

    /// Verifies skipped test includes skipped element.
    #[test]
    fn test_generate_junit_xml_skipped_test() {
        let mut results = TestResults::new();
        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "ext/ignored_test".to_string(),
                status: TestStatus::Skipped,
                duration_ms: 0,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: Some("Test is ignored".to_string()),
            },
            tags: vec![],
            owner: None,
            package: "pkg".to_string(),
        });

        let xml = generate_junit_xml(&results, "suite");

        assert!(xml.contains("skipped=\"1\""));
        assert!(xml.contains("<skipped"));
        assert!(xml.contains("message=\"Test is ignored\""));
    }

    /// Verifies mixed results have correct counts.
    #[test]
    fn test_generate_junit_xml_mixed_results() {
        let mut results = TestResults::new();

        // Passed
        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "t1".to_string(),
                status: TestStatus::Passed,
                duration_ms: 100,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: None,
            },
            tags: vec![],
            owner: None,
            package: "p".to_string(),
        });

        // Failed
        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "t2".to_string(),
                status: TestStatus::Failed,
                duration_ms: 200,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: None,
            },
            tags: vec![],
            owner: None,
            package: "p".to_string(),
        });

        // Skipped
        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "t3".to_string(),
                status: TestStatus::Skipped,
                duration_ms: 0,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: None,
            },
            tags: vec![],
            owner: None,
            package: "p".to_string(),
        });

        let xml = generate_junit_xml(&results, "suite");

        assert!(xml.contains("tests=\"3\""));
        assert!(xml.contains("failures=\"1\""));
        assert!(xml.contains("skipped=\"1\""));
    }

    /// Verifies special characters in names are escaped.
    #[test]
    fn test_generate_junit_xml_special_characters() {
        let mut results = TestResults::new();
        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "ext/test<special>&chars".to_string(),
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

        let xml = generate_junit_xml(&results, "suite<name>");

        assert!(xml.contains("name=\"suite&lt;name&gt;\""));
        assert!(xml.contains("name=\"ext/test&lt;special&gt;&amp;chars\""));
        assert!(xml.contains("classname=\"pkg&lt;test&gt;\""));
    }

    /// Verifies output paths are included in failure body.
    #[test]
    fn test_generate_junit_xml_with_output_paths() {
        let mut results = TestResults::new();
        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "ext/test1".to_string(),
                status: TestStatus::Failed,
                duration_ms: 100,
                stdout_path: Some("/tmp/stdout.log".into()),
                stderr_path: Some("/tmp/stderr.log".into()),
                retry_count: 0,
                message: Some("Exit code: 1".to_string()),
            },
            tags: vec![],
            owner: None,
            package: "pkg".to_string(),
        });

        let xml = generate_junit_xml(&results, "suite");

        assert!(xml.contains("stdout: /tmp/stdout.log"));
        assert!(xml.contains("stderr: /tmp/stderr.log"));
    }

    // =========================================================================
    // parse_junit_summary Tests
    // =========================================================================

    /// Verifies basic JUnit summary parses all counts.
    #[test]
    fn test_parse_junit_summary_basic() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites tests="10" failures="2" errors="1" time="1.234">
  <testsuite name="suite" tests="10" failures="2" errors="1" skipped="3" time="1.234" timestamp="2025-01-01">
  </testsuite>
</testsuites>"#;

        let (total, failures, errors, skipped) = parse_junit_summary(xml).unwrap();

        assert_eq!(total, 10);
        assert_eq!(failures, 2);
        assert_eq!(errors, 1);
        assert_eq!(skipped, 3);
    }

    /// Verifies missing skipped attribute defaults to zero.
    #[test]
    fn test_parse_junit_summary_no_skipped() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites tests="5" failures="0" errors="0" time="0.5">
  <testsuite name="suite" tests="5" failures="0" errors="0" time="0.5">
  </testsuite>
</testsuites>"#;

        let (total, failures, errors, skipped) = parse_junit_summary(xml).unwrap();

        assert_eq!(total, 5);
        assert_eq!(failures, 0);
        assert_eq!(errors, 0);
        assert_eq!(skipped, 0);
    }

    /// Verifies non-JUnit XML returns error.
    #[test]
    fn test_parse_junit_summary_invalid_xml() {
        let xml = "<html><body>Not JUnit</body></html>";
        assert!(parse_junit_summary(xml).is_err());
    }

    // =========================================================================
    // validate_junit_xml Tests
    // =========================================================================

    /// Verifies valid JUnit XML passes validation.
    #[test]
    fn test_validate_junit_xml_valid() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites tests="1" failures="0" errors="0" time="0.1">
  <testsuite name="test" tests="1" failures="0" errors="0" skipped="0" time="0.1" timestamp="2025-01-01">
    <testcase name="test1" classname="pkg" time="0.1" />
  </testsuite>
</testsuites>"#;

        assert!(validate_junit_xml(xml).is_ok());
    }

    /// Verifies missing XML declaration fails validation.
    #[test]
    fn test_validate_junit_xml_missing_declaration() {
        let xml = r#"<testsuites tests="1" failures="0" errors="0" time="0.1">
</testsuites>"#;

        let result = validate_junit_xml(xml);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("XML declaration"));
    }

    /// Verifies missing testsuites element fails validation.
    #[test]
    fn test_validate_junit_xml_missing_testsuites() {
        let xml = r#"<?xml version="1.0"?>
<tests>
</tests>"#;

        let result = validate_junit_xml(xml);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("testsuites"));
    }

    /// Verifies missing testsuite element fails validation.
    #[test]
    fn test_validate_junit_xml_missing_testsuite() {
        let xml = r#"<?xml version="1.0"?>
<testsuites tests="1" failures="0" errors="0" time="0.1">
</testsuites>"#;

        let result = validate_junit_xml(xml);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("testsuite"));
    }

    /// Verifies missing required attributes fail validation.
    #[test]
    fn test_validate_junit_xml_missing_required_attrs() {
        let xml = r#"<?xml version="1.0"?>
<testsuites time="0.1">
  <testsuite name="test">
  </testsuite>
</testsuites>"#;

        let result = validate_junit_xml(xml);
        assert!(result.is_err());
        // Should complain about missing tests, failures, or errors
    }

    // =========================================================================
    // Integration Tests
    // =========================================================================

    /// Verifies generated XML passes validation round-trip.
    #[test]
    fn test_roundtrip_generate_and_validate() {
        let mut results = TestResults::new();

        // Add various test types
        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "t1".to_string(),
                status: TestStatus::Passed,
                duration_ms: 100,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: None,
            },
            tags: vec!["unit".to_string()],
            owner: Some("team".to_string()),
            package: "pkg".to_string(),
        });

        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "t2".to_string(),
                status: TestStatus::Failed,
                duration_ms: 200,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: Some("Failed".to_string()),
            },
            tags: vec![],
            owner: None,
            package: "pkg".to_string(),
        });

        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "t3".to_string(),
                status: TestStatus::Skipped,
                duration_ms: 0,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: Some("Ignored".to_string()),
            },
            tags: vec![],
            owner: None,
            package: "pkg".to_string(),
        });

        // Generate XML
        let xml = generate_junit_xml(&results, "cargo-test-catalog");

        // Validate it
        assert!(validate_junit_xml(&xml).is_ok());

        // Parse summary and verify counts
        let (total, failures, _, skipped) = parse_junit_summary(&xml).unwrap();
        assert_eq!(total, 3);
        assert_eq!(failures, 1);
        assert_eq!(skipped, 1);
    }
}
