// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test result reporting module for cargo-test-catalog.
//!
//! This module provides functionality to export test execution results with catalog
//! metadata. It supports multiple output formats for CI integration:
//!
//! - **JSON**: Structured test results with full metadata for programmatic consumption
//! - **JUnit XML**: Standard JUnit XML format for CI systems like Jenkins, GitHub Actions
//!
//! # Architecture
//!
//! The result reporting flow is:
//!
//! ```text
//! ExecutionResult (from execution module)
//!     │
//!     ├─► TestResult (status, duration, output paths)
//!     │
//!     └─► TestResultEntry (TestResult + catalog metadata)
//!         │
//!         └─► TestResults (collection with summary)
//!             │
//!             ├─► JSON export (via serde)
//!             └─► JUnit XML export (via junit module)
//! ```
//!
//! # Result Status
//!
//! Test results have four possible status values:
//!
//! - `passed`: Test completed successfully with expected exit code
//! - `failed`: Test completed but with unexpected exit code or assertion failure
//! - `skipped`: Test was not executed (e.g., marked as ignored)
//! - `timed_out`: Test was terminated due to exceeding its timeout
//!
//! # Usage
//!
//! ```no_run
//! use cargo_test_catalog::results::{TestResult, TestResultEntry, TestResults, TestStatus};
//! use cargo_test_catalog::catalog::CatalogEntry;
//! use std::time::Duration;
//!
//! // Create a test result from execution
//! let result = TestResult {
//!     id: "ext/api_smoke".to_string(),
//!     status: TestStatus::Passed,
//!     duration_ms: 150,
//!     stdout_path: Some("/tmp/logs/api_smoke.stdout".into()),
//!     stderr_path: Some("/tmp/logs/api_smoke.stderr".into()),
//!     retry_count: 0,
//!     message: None,
//! };
//!
//! // Combine with catalog metadata
//! let entry = TestResultEntry {
//!     result,
//!     tags: vec!["api".to_string(), "smoke".to_string()],
//!     owner: Some("platform-team".to_string()),
//!     package: "external".to_string(),
//! };
//!
//! // Create results collection
//! let mut results = TestResults::new();
//! results.add_entry(entry);
//!
//! // Export to JSON
//! let json = serde_json::to_string_pretty(&results)?;
//! # Ok::<(), serde_json::Error>(())
//! ```
//!
//! # JUnit XML Format
//!
//! The JUnit XML output follows the standard JUnit schema:
//! - <https://github.com/testmoapp/junitxml>
//! - <https://llg.cubic.org/docs/junit/>
//!
//! Example output:
//!
//! ```xml
//! <?xml version="1.0" encoding="UTF-8"?>
//! <testsuites tests="3" failures="1" errors="0" time="1.234">
//!   <testsuite name="cargo-test-catalog" tests="3" failures="1" errors="0" time="1.234">
//!     <testcase name="ext/api_smoke" classname="external" time="0.150" />
//!     <testcase name="ext/db_migration" classname="external" time="0.500">
//!       <failure message="Test failed">Exit code: 1</failure>
//!     </testcase>
//!     <testcase name="ext/config_validation" classname="external" time="0.100">
//!       <skipped message="Test was skipped" />
//!     </testcase>
//!   </testsuite>
//! </testsuites>
//! ```

pub mod junit;

use std::path::PathBuf;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::catalog::CatalogEntry;
use crate::execution::ExecutionResult;

/// Current schema version for the results format.
///
/// This version is incremented when breaking changes are made to the results
/// structure. Tools consuming the results should check this field and handle
/// version mismatches appropriately.
pub const RESULTS_SCHEMA_VERSION: u32 = 1;

// =============================================================================
// TestStatus
// =============================================================================

/// Status of a test execution.
///
/// This enum represents the possible outcomes of running a test.
///
/// # Serialization
///
/// Status values are serialized in lowercase for JSON output:
/// - `Passed` -> `"passed"`
/// - `Failed` -> `"failed"`
/// - `Skipped` -> `"skipped"`
/// - `TimedOut` -> `"timed_out"`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestStatus {
    /// Test completed successfully with expected exit code.
    Passed,

    /// Test completed but with unexpected exit code or assertion failure.
    Failed,

    /// Test was not executed (e.g., marked as ignored or skipped by filter).
    Skipped,

    /// Test was terminated because it exceeded its timeout.
    TimedOut,
}

impl TestStatus {
    /// Check if the status represents a passing test.
    pub const fn is_passed(&self) -> bool {
        matches!(self, TestStatus::Passed)
    }

    /// Check if the status represents a failing test.
    pub const fn is_failed(&self) -> bool {
        matches!(self, TestStatus::Failed)
    }

    /// Check if the status represents a skipped test.
    pub const fn is_skipped(&self) -> bool {
        matches!(self, TestStatus::Skipped)
    }

    /// Check if the status represents a timed out test.
    pub const fn is_timed_out(&self) -> bool {
        matches!(self, TestStatus::TimedOut)
    }

    /// Check if the status counts as a failure for CI purposes.
    ///
    /// Both `Failed` and `TimedOut` are considered failures.
    pub const fn is_failure(&self) -> bool {
        matches!(self, TestStatus::Failed | TestStatus::TimedOut)
    }
}

impl std::fmt::Display for TestStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TestStatus::Passed => write!(f, "passed"),
            TestStatus::Failed => write!(f, "failed"),
            TestStatus::Skipped => write!(f, "skipped"),
            TestStatus::TimedOut => write!(f, "timed_out"),
        }
    }
}

impl From<&ExecutionResult> for TestStatus {
    fn from(result: &ExecutionResult) -> Self {
        if result.timed_out {
            TestStatus::TimedOut
        } else if result.success {
            TestStatus::Passed
        } else {
            TestStatus::Failed
        }
    }
}

// =============================================================================
// TestResult
// =============================================================================

/// Result of a single test execution.
///
/// This struct contains the execution outcome for a single test, including
/// status, timing, output paths, and retry information.
///
/// # Output Paths
///
/// The `stdout_path` and `stderr_path` fields contain paths to files where
/// the test's stdout and stderr were captured. This allows large outputs to
/// be stored externally rather than embedded in the results JSON.
///
/// # Retry Count
///
/// The `retry_count` field tracks how many times a test was retried before
/// reaching its final status. This is useful for flaky test analysis.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::results::{TestResult, TestStatus};
///
/// let result = TestResult {
///     id: "my_crate/lib:my_crate::test_foo".to_string(),
///     status: TestStatus::Passed,
///     duration_ms: 42,
///     stdout_path: Some("/tmp/test_foo.stdout".into()),
///     stderr_path: Some("/tmp/test_foo.stderr".into()),
///     retry_count: 0,
///     message: None,
/// };
///
/// assert!(result.status.is_passed());
/// assert_eq!(result.duration_ms, 42);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestResult {
    /// The test ID matching the catalog entry ID.
    ///
    /// Format: `{package}/{target_kind}:{target_name}::{path}` for rustdoc tests
    /// or `ext/{id}` for external YAML tests.
    pub id: String,

    /// The execution status of the test.
    pub status: TestStatus,

    /// Test execution duration in milliseconds.
    ///
    /// This is the wall-clock time from process spawn to completion or timeout.
    pub duration_ms: u64,

    /// Path to the file containing captured stdout.
    ///
    /// This is `None` if stdout was not captured or was empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout_path: Option<PathBuf>,

    /// Path to the file containing captured stderr.
    ///
    /// This is `None` if stderr was not captured or was empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr_path: Option<PathBuf>,

    /// Number of times this test was retried before reaching final status.
    ///
    /// A value of 0 means the test passed or failed on the first attempt.
    /// Higher values indicate flaky behavior that required retries.
    #[serde(default)]
    pub retry_count: u32,

    /// Optional message describing the failure or skip reason.
    ///
    /// For failed tests, this typically contains the exit code or error message.
    /// For skipped tests, this explains why the test was skipped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl TestResult {
    /// Create a new test result from an execution result.
    ///
    /// # Arguments
    ///
    /// * `id` - The test ID (from catalog entry).
    /// * `execution` - The execution result from running the test.
    ///
    /// # Example
    ///
    /// ```rust
    /// use cargo_test_catalog::results::TestResult;
    /// use cargo_test_catalog::execution::ExecutionResult;
    /// use std::time::Duration;
    ///
    /// let execution = ExecutionResult {
    ///     success: true,
    ///     exit_code: Some(0),
    ///     stdout: "test output".to_string(),
    ///     stderr: "".to_string(),
    ///     duration: Duration::from_millis(100),
    ///     timed_out: false,
    /// };
    ///
    /// let result = TestResult::from_execution("ext/my_test", &execution);
    /// assert!(result.status.is_passed());
    /// assert_eq!(result.duration_ms, 100);
    /// ```
    pub fn from_execution(id: &str, execution: &ExecutionResult) -> Self {
        let status = TestStatus::from(execution);
        let message = if !execution.success {
            Some(Self::build_failure_message(execution))
        } else {
            None
        };

        Self {
            id: id.to_string(),
            status,
            duration_ms: execution.duration.as_millis() as u64,
            stdout_path: None,
            stderr_path: None,
            retry_count: 0,
            message,
        }
    }

    /// Create a skipped test result.
    ///
    /// # Arguments
    ///
    /// * `id` - The test ID.
    /// * `reason` - The reason for skipping (optional).
    pub fn skipped(id: &str, reason: Option<&str>) -> Self {
        Self {
            id: id.to_string(),
            status: TestStatus::Skipped,
            duration_ms: 0,
            stdout_path: None,
            stderr_path: None,
            retry_count: 0,
            message: reason.map(String::from),
        }
    }

    /// Set the stdout path for this result.
    pub fn with_stdout_path(mut self, path: PathBuf) -> Self {
        self.stdout_path = Some(path);
        self
    }

    /// Set the stderr path for this result.
    pub fn with_stderr_path(mut self, path: PathBuf) -> Self {
        self.stderr_path = Some(path);
        self
    }

    /// Set the retry count for this result.
    pub fn with_retry_count(mut self, count: u32) -> Self {
        self.retry_count = count;
        self
    }

    /// Build a failure message from an execution result.
    fn build_failure_message(execution: &ExecutionResult) -> String {
        if execution.timed_out {
            format!("Test timed out after {}ms", execution.duration.as_millis())
        } else if let Some(code) = execution.exit_code {
            format!("Exit code: {}", code)
        } else {
            "Process terminated without exit code (killed by signal?)".to_string()
        }
    }
}

// =============================================================================
// TestResultEntry
// =============================================================================

/// A test result combined with catalog metadata.
///
/// This struct enriches a test result with metadata from the catalog entry,
/// including tags, owner, and package information. This allows result consumers
/// to filter and analyze results by metadata without needing the original catalog.
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::results::{TestResult, TestResultEntry, TestStatus};
///
/// let result = TestResult {
///     id: "ext/api_smoke".to_string(),
///     status: TestStatus::Passed,
///     duration_ms: 150,
///     stdout_path: None,
///     stderr_path: None,
///     retry_count: 0,
///     message: None,
/// };
///
/// let entry = TestResultEntry {
///     result,
///     tags: vec!["api".to_string(), "smoke".to_string()],
///     owner: Some("platform-team".to_string()),
///     package: "external".to_string(),
/// };
///
/// assert_eq!(entry.tags.len(), 2);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestResultEntry {
    /// The test execution result.
    #[serde(flatten)]
    pub result: TestResult,

    /// Classification tags from the catalog entry.
    ///
    /// These are the `@tag` values from the test's doc comment or YAML definition.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,

    /// Test owner from the catalog entry.
    ///
    /// This is the `@owner` value from the test's doc comment or YAML definition.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,

    /// The package (crate) name from the catalog entry.
    pub package: String,
}

impl TestResultEntry {
    /// Create a new result entry from a test result and catalog entry.
    ///
    /// # Arguments
    ///
    /// * `result` - The test execution result.
    /// * `catalog_entry` - The catalog entry containing metadata.
    ///
    /// # Example
    ///
    /// ```rust
    /// use cargo_test_catalog::results::{TestResult, TestResultEntry, TestStatus};
    /// use cargo_test_catalog::catalog::{CatalogEntry, Origin, TestAttrs};
    ///
    /// let result = TestResult {
    ///     id: "my_crate/lib:my_crate::test_foo".to_string(),
    ///     status: TestStatus::Passed,
    ///     duration_ms: 50,
    ///     stdout_path: None,
    ///     stderr_path: None,
    ///     retry_count: 0,
    ///     message: None,
    /// };
    ///
    /// let catalog_entry = CatalogEntry {
    ///     id: "my_crate/lib:my_crate::test_foo".to_string(),
    ///     id_hash: None,
    ///     package: "my_crate".to_string(),
    ///     target_kind: "lib".to_string(),
    ///     target_name: "my_crate".to_string(),
    ///     path: "test_foo".to_string(),
    ///     summary: None,
    ///     details_markdown: None,
    ///     tags: vec!["unit".to_string()],
    ///     owner: Some("team-a".to_string()),
    ///     ticket: None,
    ///     timeout: None,
    ///     attrs: TestAttrs::default(),
    ///     source: None,
    ///     origin: Origin::Rustdoc,
    ///     origin_ref: None,
    /// };
    ///
    /// let entry = TestResultEntry::from_result_and_catalog(result, &catalog_entry);
    /// assert_eq!(entry.package, "my_crate");
    /// assert_eq!(entry.owner, Some("team-a".to_string()));
    /// ```
    pub fn from_result_and_catalog(result: TestResult, catalog_entry: &CatalogEntry) -> Self {
        Self {
            result,
            tags: catalog_entry.tags.clone(),
            owner: catalog_entry.owner.clone(),
            package: catalog_entry.package.clone(),
        }
    }
}

// =============================================================================
// TestResults
// =============================================================================

/// Summary counts for test results.
///
/// This struct provides aggregated counts of test outcomes for quick reference.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultsSummary {
    /// Total number of tests.
    pub total: usize,

    /// Number of passed tests.
    pub passed: usize,

    /// Number of failed tests.
    pub failed: usize,

    /// Number of skipped tests.
    pub skipped: usize,

    /// Number of timed out tests.
    pub timed_out: usize,
}

impl ResultsSummary {
    /// Create a new empty summary.
    pub fn new() -> Self {
        Self::default()
    }

    /// Check if all tests passed (no failures or timeouts).
    pub fn all_passed(&self) -> bool {
        self.failed == 0 && self.timed_out == 0
    }

    /// Get the number of failures (failed + timed_out).
    pub fn failure_count(&self) -> usize {
        self.failed + self.timed_out
    }
}

/// Collection of test results with metadata.
///
/// This struct represents a complete test run, including all individual results,
/// summary counts, and metadata about when the results were generated.
///
/// # JSON Structure
///
/// ```json
/// {
///   "version": 1,
///   "generated_at": "2025-01-19T12:34:56Z",
///   "summary": {
///     "total": 10,
///     "passed": 8,
///     "failed": 1,
///     "skipped": 0,
///     "timed_out": 1
///   },
///   "entries": [...]
/// }
/// ```
///
/// # Example
///
/// ```rust
/// use cargo_test_catalog::results::{TestResults, TestResultEntry, TestResult, TestStatus};
///
/// let mut results = TestResults::new();
///
/// // Add a result entry
/// let result = TestResult {
///     id: "ext/test1".to_string(),
///     status: TestStatus::Passed,
///     duration_ms: 100,
///     stdout_path: None,
///     stderr_path: None,
///     retry_count: 0,
///     message: None,
/// };
///
/// let entry = TestResultEntry {
///     result,
///     tags: vec![],
///     owner: None,
///     package: "external".to_string(),
/// };
///
/// results.add_entry(entry);
///
/// assert_eq!(results.summary.total, 1);
/// assert_eq!(results.summary.passed, 1);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestResults {
    /// Schema version for forward compatibility.
    pub version: u32,

    /// When the results were generated (ISO 8601 format).
    pub generated_at: String,

    /// Aggregated summary counts.
    pub summary: ResultsSummary,

    /// All test result entries.
    pub entries: Vec<TestResultEntry>,
}

impl Default for TestResults {
    fn default() -> Self {
        Self::new()
    }
}

impl TestResults {
    /// Create a new empty results collection.
    pub fn new() -> Self {
        Self {
            version: RESULTS_SCHEMA_VERSION,
            generated_at: Utc::now().to_rfc3339(),
            summary: ResultsSummary::new(),
            entries: Vec::new(),
        }
    }

    /// Get the current schema version.
    pub const fn current_version() -> u32 {
        RESULTS_SCHEMA_VERSION
    }

    /// Add a result entry and update summary counts.
    pub fn add_entry(&mut self, entry: TestResultEntry) {
        // Update summary counts based on status
        self.summary.total += 1;
        match entry.result.status {
            TestStatus::Passed => self.summary.passed += 1,
            TestStatus::Failed => self.summary.failed += 1,
            TestStatus::Skipped => self.summary.skipped += 1,
            TestStatus::TimedOut => self.summary.timed_out += 1,
        }
        self.entries.push(entry);
    }

    /// Add multiple result entries.
    pub fn add_entries(&mut self, entries: impl IntoIterator<Item = TestResultEntry>) {
        for entry in entries {
            self.add_entry(entry);
        }
    }

    /// Get the total duration of all tests in milliseconds.
    pub fn total_duration_ms(&self) -> u64 {
        self.entries.iter().map(|e| e.result.duration_ms).sum()
    }

    /// Get the total duration of all tests in seconds (as f64 for JUnit XML).
    pub fn total_duration_secs(&self) -> f64 {
        self.total_duration_ms() as f64 / 1000.0
    }

    /// Check if all tests passed.
    pub fn all_passed(&self) -> bool {
        self.summary.all_passed()
    }

    /// Get the number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Check if there are no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Get an iterator over entries with a specific status.
    pub fn entries_with_status(
        &self,
        status: TestStatus,
    ) -> impl Iterator<Item = &TestResultEntry> {
        self.entries.iter().filter(move |e| e.result.status == status)
    }

    /// Get an iterator over failed entries (failed or timed out).
    pub fn failures(&self) -> impl Iterator<Item = &TestResultEntry> {
        self.entries.iter().filter(|e| e.result.status.is_failure())
    }

    /// Serialize to pretty-printed JSON.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Serialize to JUnit XML format.
    ///
    /// # Arguments
    ///
    /// * `suite_name` - Name for the test suite element.
    pub fn to_junit_xml(&self, suite_name: &str) -> String {
        junit::generate_junit_xml(self, suite_name)
    }
}

// =============================================================================
// ResultsFormat
// =============================================================================

/// Output format for test results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultsFormat {
    /// JSON format with full metadata.
    Json,

    /// JUnit XML format for CI integration.
    JunitXml,
}

impl std::str::FromStr for ResultsFormat {
    type Err = String;

    /// Parse a format string.
    ///
    /// Supports the following format names (case-insensitive):
    /// - `json` -> `ResultsFormat::Json`
    /// - `junit`, `junit-xml`, `junit_xml`, `xml` -> `ResultsFormat::JunitXml`
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "json" => Ok(ResultsFormat::Json),
            "junit" | "junit-xml" | "junit_xml" | "xml" => Ok(ResultsFormat::JunitXml),
            _ => Err(format!(
                "Unknown format '{}'. Supported formats: json, junit, junit-xml",
                s
            )),
        }
    }
}

impl std::fmt::Display for ResultsFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResultsFormat::Json => write!(f, "json"),
            ResultsFormat::JunitXml => write!(f, "junit-xml"),
        }
    }
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    // =========================================================================
    // TestStatus Tests
    // =========================================================================

    /// Verifies is_passed returns true only for Passed status.
    #[test]
    fn test_status_is_passed() {
        assert!(TestStatus::Passed.is_passed());
        assert!(!TestStatus::Failed.is_passed());
        assert!(!TestStatus::Skipped.is_passed());
        assert!(!TestStatus::TimedOut.is_passed());
    }

    /// Verifies is_failed returns true only for Failed status.
    #[test]
    fn test_status_is_failed() {
        assert!(!TestStatus::Passed.is_failed());
        assert!(TestStatus::Failed.is_failed());
        assert!(!TestStatus::Skipped.is_failed());
        assert!(!TestStatus::TimedOut.is_failed());
    }

    /// Verifies is_failure returns true for Failed and TimedOut.
    #[test]
    fn test_status_is_failure() {
        assert!(!TestStatus::Passed.is_failure());
        assert!(TestStatus::Failed.is_failure());
        assert!(!TestStatus::Skipped.is_failure());
        assert!(TestStatus::TimedOut.is_failure());
    }

    /// Verifies TestStatus Display shows snake_case names.
    #[test]
    fn test_status_display() {
        assert_eq!(TestStatus::Passed.to_string(), "passed");
        assert_eq!(TestStatus::Failed.to_string(), "failed");
        assert_eq!(TestStatus::Skipped.to_string(), "skipped");
        assert_eq!(TestStatus::TimedOut.to_string(), "timed_out");
    }

    /// Verifies TestStatus serializes to snake_case strings.
    #[test]
    fn test_status_serialization() {
        assert_eq!(
            serde_json::to_string(&TestStatus::Passed).unwrap(),
            "\"passed\""
        );
        assert_eq!(
            serde_json::to_string(&TestStatus::Failed).unwrap(),
            "\"failed\""
        );
        assert_eq!(
            serde_json::to_string(&TestStatus::Skipped).unwrap(),
            "\"skipped\""
        );
        assert_eq!(
            serde_json::to_string(&TestStatus::TimedOut).unwrap(),
            "\"timed_out\""
        );
    }

    /// Verifies successful execution converts to Passed status.
    #[test]
    fn test_status_from_execution_result_passed() {
        let execution = ExecutionResult {
            success: true,
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            duration: Duration::from_millis(100),
            timed_out: false,
        };
        assert_eq!(TestStatus::from(&execution), TestStatus::Passed);
    }

    /// Verifies failed execution converts to Failed status.
    #[test]
    fn test_status_from_execution_result_failed() {
        let execution = ExecutionResult {
            success: false,
            exit_code: Some(1),
            stdout: String::new(),
            stderr: String::new(),
            duration: Duration::from_millis(100),
            timed_out: false,
        };
        assert_eq!(TestStatus::from(&execution), TestStatus::Failed);
    }

    /// Verifies timed out execution converts to TimedOut status.
    #[test]
    fn test_status_from_execution_result_timed_out() {
        let execution = ExecutionResult {
            success: false,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            duration: Duration::from_secs(30),
            timed_out: true,
        };
        assert_eq!(TestStatus::from(&execution), TestStatus::TimedOut);
    }

    // =========================================================================
    // TestResult Tests
    // =========================================================================

    /// Verifies passed execution creates result with no message.
    #[test]
    fn test_result_from_execution_passed() {
        let execution = ExecutionResult {
            success: true,
            exit_code: Some(0),
            stdout: "output".to_string(),
            stderr: String::new(),
            duration: Duration::from_millis(42),
            timed_out: false,
        };

        let result = TestResult::from_execution("test_id", &execution);

        assert_eq!(result.id, "test_id");
        assert_eq!(result.status, TestStatus::Passed);
        assert_eq!(result.duration_ms, 42);
        assert_eq!(result.retry_count, 0);
        assert!(result.message.is_none());
    }

    /// Verifies failed execution creates result with exit code message.
    #[test]
    fn test_result_from_execution_failed() {
        let execution = ExecutionResult {
            success: false,
            exit_code: Some(1),
            stdout: String::new(),
            stderr: "error".to_string(),
            duration: Duration::from_millis(100),
            timed_out: false,
        };

        let result = TestResult::from_execution("test_id", &execution);

        assert_eq!(result.status, TestStatus::Failed);
        assert!(result.message.is_some());
        assert!(result.message.as_ref().unwrap().contains("Exit code: 1"));
    }

    /// Verifies timed out execution creates result with timeout message.
    #[test]
    fn test_result_from_execution_timed_out() {
        let execution = ExecutionResult {
            success: false,
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            duration: Duration::from_secs(30),
            timed_out: true,
        };

        let result = TestResult::from_execution("test_id", &execution);

        assert_eq!(result.status, TestStatus::TimedOut);
        assert!(result.message.is_some());
        assert!(result.message.as_ref().unwrap().contains("timed out"));
    }

    /// Verifies skipped creates result with zero duration.
    #[test]
    fn test_result_skipped() {
        let result = TestResult::skipped("test_id", Some("Test is ignored"));

        assert_eq!(result.id, "test_id");
        assert_eq!(result.status, TestStatus::Skipped);
        assert_eq!(result.duration_ms, 0);
        assert_eq!(result.message, Some("Test is ignored".to_string()));
    }

    /// Verifies with_stdout_path and with_stderr_path set paths.
    #[test]
    fn test_result_with_paths() {
        let result = TestResult::skipped("test_id", None)
            .with_stdout_path("/tmp/stdout.log".into())
            .with_stderr_path("/tmp/stderr.log".into());

        assert_eq!(result.stdout_path, Some(PathBuf::from("/tmp/stdout.log")));
        assert_eq!(result.stderr_path, Some(PathBuf::from("/tmp/stderr.log")));
    }

    /// Verifies with_retry_count sets retry count.
    #[test]
    fn test_result_with_retry_count() {
        let result = TestResult::skipped("test_id", None).with_retry_count(3);
        assert_eq!(result.retry_count, 3);
    }

    /// Verifies TestResult serialization omits optional null fields.
    #[test]
    fn test_result_serialization() {
        let result = TestResult {
            id: "ext/test".to_string(),
            status: TestStatus::Passed,
            duration_ms: 100,
            stdout_path: None,
            stderr_path: None,
            retry_count: 0,
            message: None,
        };

        let json = serde_json::to_value(&result).unwrap();

        assert_eq!(json["id"], "ext/test");
        assert_eq!(json["status"], "passed");
        assert_eq!(json["duration_ms"], 100);
        // Optional fields should be omitted
        assert!(json.get("stdout_path").is_none());
        assert!(json.get("message").is_none());
    }

    // =========================================================================
    // TestResultEntry Tests
    // =========================================================================

    /// Verifies from_result_and_catalog copies catalog metadata.
    #[test]
    fn test_result_entry_from_result_and_catalog() {
        use crate::catalog::{CatalogEntry, Origin, TestAttrs};

        let result = TestResult {
            id: "pkg/lib:pkg::test".to_string(),
            status: TestStatus::Passed,
            duration_ms: 50,
            stdout_path: None,
            stderr_path: None,
            retry_count: 0,
            message: None,
        };

        let catalog_entry = CatalogEntry {
            id: "pkg/lib:pkg::test".to_string(),
            id_hash: None,
            package: "pkg".to_string(),
            target_kind: "lib".to_string(),
            target_name: "pkg".to_string(),
            path: "test".to_string(),
            summary: None,
            details_markdown: None,
            tags: vec!["unit".to_string(), "fast".to_string()],
            owner: Some("team-a".to_string()),
            ticket: None,
            timeout: None,
            attrs: TestAttrs::default(),
            source: None,
            origin: Origin::Rustdoc,
            origin_ref: None,
        };

        let entry = TestResultEntry::from_result_and_catalog(result, &catalog_entry);

        assert_eq!(entry.package, "pkg");
        assert_eq!(entry.tags, vec!["unit", "fast"]);
        assert_eq!(entry.owner, Some("team-a".to_string()));
    }

    /// Verifies TestResultEntry serializes with flattened result fields.
    #[test]
    fn test_result_entry_serialization() {
        let entry = TestResultEntry {
            result: TestResult {
                id: "ext/test".to_string(),
                status: TestStatus::Passed,
                duration_ms: 100,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: None,
            },
            tags: vec!["api".to_string()],
            owner: Some("team".to_string()),
            package: "external".to_string(),
        };

        let json = serde_json::to_value(&entry).unwrap();

        // Flattened result fields
        assert_eq!(json["id"], "ext/test");
        assert_eq!(json["status"], "passed");

        // Metadata fields
        assert_eq!(json["package"], "external");
        assert_eq!(json["owner"], "team");
        assert_eq!(json["tags"], serde_json::json!(["api"]));
    }

    // =========================================================================
    // ResultsSummary Tests
    // =========================================================================

    /// Verifies ResultsSummary::new initializes all counts to zero.
    #[test]
    fn test_summary_new() {
        let summary = ResultsSummary::new();

        assert_eq!(summary.total, 0);
        assert_eq!(summary.passed, 0);
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.skipped, 0);
        assert_eq!(summary.timed_out, 0);
    }

    /// Verifies all_passed returns true only when no failures.
    #[test]
    fn test_summary_all_passed() {
        let mut summary = ResultsSummary::new();
        summary.total = 5;
        summary.passed = 5;

        assert!(summary.all_passed());

        summary.failed = 1;
        assert!(!summary.all_passed());
    }

    /// Verifies failure_count sums failed and timed_out.
    #[test]
    fn test_summary_failure_count() {
        let mut summary = ResultsSummary::new();
        summary.failed = 2;
        summary.timed_out = 1;

        assert_eq!(summary.failure_count(), 3);
    }

    // =========================================================================
    // TestResults Tests
    // =========================================================================

    /// Verifies TestResults::new creates empty results with version.
    #[test]
    fn test_results_new() {
        let results = TestResults::new();

        assert_eq!(results.version, RESULTS_SCHEMA_VERSION);
        assert!(!results.generated_at.is_empty());
        assert!(results.entries.is_empty());
        assert_eq!(results.summary.total, 0);
    }

    /// Verifies add_entry updates entries and summary.
    #[test]
    fn test_results_add_entry() {
        let mut results = TestResults::new();

        let entry = TestResultEntry {
            result: TestResult {
                id: "test1".to_string(),
                status: TestStatus::Passed,
                duration_ms: 100,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: None,
            },
            tags: vec![],
            owner: None,
            package: "pkg".to_string(),
        };

        results.add_entry(entry);

        assert_eq!(results.len(), 1);
        assert_eq!(results.summary.total, 1);
        assert_eq!(results.summary.passed, 1);
    }

    /// Verifies summary tracks counts for all status types.
    #[test]
    fn test_results_summary_counts() {
        let mut results = TestResults::new();

        // Add various statuses
        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "t1".to_string(),
                status: TestStatus::Passed,
                duration_ms: 10,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: None,
            },
            tags: vec![],
            owner: None,
            package: "p".to_string(),
        });

        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "t2".to_string(),
                status: TestStatus::Failed,
                duration_ms: 20,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: None,
            },
            tags: vec![],
            owner: None,
            package: "p".to_string(),
        });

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

        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "t4".to_string(),
                status: TestStatus::TimedOut,
                duration_ms: 30000,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: None,
            },
            tags: vec![],
            owner: None,
            package: "p".to_string(),
        });

        assert_eq!(results.summary.total, 4);
        assert_eq!(results.summary.passed, 1);
        assert_eq!(results.summary.failed, 1);
        assert_eq!(results.summary.skipped, 1);
        assert_eq!(results.summary.timed_out, 1);
        assert!(!results.all_passed());
    }

    /// Verifies total_duration sums all entry durations.
    #[test]
    fn test_results_total_duration() {
        let mut results = TestResults::new();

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

        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "t2".to_string(),
                status: TestStatus::Passed,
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

        assert_eq!(results.total_duration_ms(), 300);
        assert!((results.total_duration_secs() - 0.3).abs() < 0.001);
    }

    /// Verifies entries_with_status filters by status.
    #[test]
    fn test_results_entries_with_status() {
        let mut results = TestResults::new();

        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "t1".to_string(),
                status: TestStatus::Passed,
                duration_ms: 10,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: None,
            },
            tags: vec![],
            owner: None,
            package: "p".to_string(),
        });

        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "t2".to_string(),
                status: TestStatus::Failed,
                duration_ms: 20,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: None,
            },
            tags: vec![],
            owner: None,
            package: "p".to_string(),
        });

        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "t3".to_string(),
                status: TestStatus::Passed,
                duration_ms: 30,
                stdout_path: None,
                stderr_path: None,
                retry_count: 0,
                message: None,
            },
            tags: vec![],
            owner: None,
            package: "p".to_string(),
        });

        let passed: Vec<_> = results.entries_with_status(TestStatus::Passed).collect();
        assert_eq!(passed.len(), 2);

        let failures: Vec<_> = results.failures().collect();
        assert_eq!(failures.len(), 1);
    }

    /// Verifies to_json produces valid JSON with version and entries.
    #[test]
    fn test_results_to_json() {
        let mut results = TestResults::new();

        results.add_entry(TestResultEntry {
            result: TestResult {
                id: "test".to_string(),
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

        let json = results.to_json().unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed["version"], 1);
        assert!(parsed.get("generated_at").is_some());
        assert_eq!(parsed["summary"]["total"], 1);
        assert_eq!(parsed["entries"][0]["id"], "test");
    }

    // =========================================================================
    // ResultsFormat Tests
    // =========================================================================

    /// Verifies ResultsFormat parses from various format strings.
    #[test]
    fn test_format_from_str() {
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
        assert_eq!("xml".parse::<ResultsFormat>(), Ok(ResultsFormat::JunitXml));
        assert!("unknown".parse::<ResultsFormat>().is_err());
    }

    /// Verifies ResultsFormat Display shows canonical format name.
    #[test]
    fn test_format_display() {
        assert_eq!(ResultsFormat::Json.to_string(), "json");
        assert_eq!(ResultsFormat::JunitXml.to_string(), "junit-xml");
    }
}
