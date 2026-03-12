// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Result types for remote build operations.
//!
//! This module provides the result types returned by build and test operations,
//! including exit codes, output streams, timing information, and log file paths.

use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Result of a remote build operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct BuildResult {
    /// Exit code from the build command.
    ///
    /// A value of 0 indicates success, non-zero indicates failure.
    pub exit_code: i32,

    /// Duration of the build operation.
    ///
    /// This measures the wall-clock time from command start to completion,
    /// not including the Mutagen flush time.
    pub duration: Duration,

    /// Path to the log file containing full build output.
    ///
    /// This file contains both stdout and stderr from the build.
    pub log_path: PathBuf,

    /// Standard output from the build (may be truncated for large outputs).
    pub stdout: String,

    /// Standard error from the build (may be truncated for large outputs).
    pub stderr: String,

    /// The host where the build was executed.
    pub host: String,

    /// Operating system of the remote host.
    pub os: String,

    /// Timestamp when the build started.
    pub started_at: DateTime<Utc>,

    /// Timestamp when the build completed.
    pub completed_at: DateTime<Utc>,

    /// Whether Mutagen flush was performed before the build.
    pub sync_flushed: bool,

    /// Duration of the Mutagen flush operation (if performed).
    #[serde(default)]
    pub flush_duration: Option<Duration>,
}

impl BuildResult {
    /// Create a new build result.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        exit_code: i32,
        duration: Duration,
        log_path: PathBuf,
        stdout: String,
        stderr: String,
        host: String,
        os: String,
        started_at: DateTime<Utc>,
    ) -> Self {
        Self {
            exit_code,
            duration,
            log_path,
            stdout,
            stderr,
            host,
            os,
            started_at,
            completed_at: Utc::now(),
            sync_flushed: false,
            flush_duration: None,
        }
    }

    /// Check if the build succeeded (exit code 0).
    pub fn is_success(&self) -> bool {
        self.exit_code == 0
    }

    /// Get stdout with trailing whitespace trimmed.
    pub fn stdout_trimmed(&self) -> &str {
        self.stdout.trim()
    }

    /// Get stderr with trailing whitespace trimmed.
    pub fn stderr_trimmed(&self) -> &str {
        self.stderr.trim()
    }

    /// Set the flush information.
    pub fn with_flush(mut self, flushed: bool, duration: Option<Duration>) -> Self {
        self.sync_flushed = flushed;
        self.flush_duration = duration;
        self
    }

    /// Get stdout lines as an iterator.
    pub fn stdout_lines(&self) -> impl Iterator<Item = &str> {
        self.stdout.lines()
    }

    /// Get stderr lines as an iterator.
    pub fn stderr_lines(&self) -> impl Iterator<Item = &str> {
        self.stderr.lines()
    }

    /// Get log file size if the file exists.
    pub fn log_file_size(&self) -> Option<u64> {
        std::fs::metadata(&self.log_path).ok().map(|m| m.len())
    }

    /// Format a summary of the build result.
    pub fn summary(&self) -> String {
        let status = if self.is_success() {
            "SUCCESS"
        } else {
            "FAILED"
        };
        format!(
            "{}: {} on {} ({:?}) - log: {} ({} bytes)",
            status,
            self.host,
            self.os,
            self.duration,
            self.log_path.display(),
            self.log_file_size().unwrap_or(0)
        )
    }
}

impl std::fmt::Display for BuildResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "BuildResult {{ exit_code: {}, host: {}, os: {}, duration: {:?}, log: {} }}",
            self.exit_code,
            self.host,
            self.os,
            self.duration,
            self.log_path.display()
        )
    }
}

/// Result of a remote test operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct TestResult {
    /// Exit code from the test command.
    ///
    /// A value of 0 indicates all tests passed, non-zero indicates failure.
    pub exit_code: i32,

    /// Duration of the test operation.
    pub duration: Duration,

    /// Path to the log file containing full test output.
    pub log_path: PathBuf,

    /// Standard output from the tests (may be truncated).
    pub stdout: String,

    /// Standard error from the tests (may be truncated).
    pub stderr: String,

    /// The host where the tests were executed.
    pub host: String,

    /// Operating system of the remote host.
    pub os: String,

    /// Timestamp when the tests started.
    pub started_at: DateTime<Utc>,

    /// Timestamp when the tests completed.
    pub completed_at: DateTime<Utc>,

    /// Whether Mutagen flush was performed before the tests.
    pub sync_flushed: bool,

    /// Duration of the Mutagen flush operation (if performed).
    #[serde(default)]
    pub flush_duration: Option<Duration>,

    /// Name of the specific test or test suite that was run.
    ///
    /// If None, the entire test suite was executed.
    #[serde(default)]
    pub test_name: Option<String>,

    /// Number of tests that passed (if parseable from output).
    #[serde(default)]
    pub tests_passed: Option<u32>,

    /// Number of tests that failed (if parseable from output).
    #[serde(default)]
    pub tests_failed: Option<u32>,

    /// Number of tests that were ignored/skipped (if parseable from output).
    #[serde(default)]
    pub tests_ignored: Option<u32>,
}

impl TestResult {
    /// Create a new test result.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        exit_code: i32,
        duration: Duration,
        log_path: PathBuf,
        stdout: String,
        stderr: String,
        host: String,
        os: String,
        started_at: DateTime<Utc>,
        test_name: Option<String>,
    ) -> Self {
        Self {
            exit_code,
            duration,
            log_path,
            stdout,
            stderr,
            host,
            os,
            started_at,
            completed_at: Utc::now(),
            sync_flushed: false,
            flush_duration: None,
            test_name,
            tests_passed: None,
            tests_failed: None,
            tests_ignored: None,
        }
    }

    /// Check if all tests passed (exit code 0).
    pub fn is_success(&self) -> bool {
        self.exit_code == 0
    }

    /// Get stdout with trailing whitespace trimmed.
    pub fn stdout_trimmed(&self) -> &str {
        self.stdout.trim()
    }

    /// Get stderr with trailing whitespace trimmed.
    pub fn stderr_trimmed(&self) -> &str {
        self.stderr.trim()
    }

    /// Set the flush information.
    pub fn with_flush(mut self, flushed: bool, duration: Option<Duration>) -> Self {
        self.sync_flushed = flushed;
        self.flush_duration = duration;
        self
    }

    /// Set parsed test counts.
    pub fn with_test_counts(
        mut self,
        passed: Option<u32>,
        failed: Option<u32>,
        ignored: Option<u32>,
    ) -> Self {
        self.tests_passed = passed;
        self.tests_failed = failed;
        self.tests_ignored = ignored;
        self
    }

    /// Get log file size if the file exists.
    pub fn log_file_size(&self) -> Option<u64> {
        std::fs::metadata(&self.log_path).ok().map(|m| m.len())
    }

    /// Format a summary of the test result.
    pub fn summary(&self) -> String {
        let status = if self.is_success() {
            "PASSED"
        } else {
            "FAILED"
        };
        let test_desc = self.test_name.as_deref().unwrap_or("all tests");

        let counts = match (self.tests_passed, self.tests_failed) {
            (Some(p), Some(f)) => format!(" ({} passed, {} failed)", p, f),
            _ => String::new(),
        };

        format!(
            "{}: {} on {} ({:?}){} - log: {} ({} bytes)",
            status,
            test_desc,
            self.host,
            self.duration,
            counts,
            self.log_path.display(),
            self.log_file_size().unwrap_or(0)
        )
    }

    /// Attempt to parse test counts from cargo test output.
    ///
    /// This looks for the typical cargo test summary line:
    /// "test result: ok. X passed; Y failed; Z ignored;"
    pub fn parse_cargo_test_counts(&mut self) {
        // Look for the cargo test summary line in stdout
        for line in self.stdout.lines() {
            if let Some(counts) = parse_cargo_test_summary(line) {
                self.tests_passed = Some(counts.0);
                self.tests_failed = Some(counts.1);
                self.tests_ignored = Some(counts.2);
                return;
            }
        }
    }
}

/// Parse cargo test summary line to extract test counts.
///
/// Format: "test result: ok. X passed; Y failed; Z ignored; W measured; ..."
fn parse_cargo_test_summary(line: &str) -> Option<(u32, u32, u32)> {
    if !line.starts_with("test result:") {
        return None;
    }

    let mut passed = 0u32;
    let mut failed = 0u32;
    let mut ignored = 0u32;

    // The format is: "test result: ok. 15 passed; 2 failed; 3 ignored; ..."
    // After "test result: ok/FAILED.", the counts are separated by semicolons.
    // We need to look for patterns like "15 passed", "2 failed", etc.

    // Split by semicolons and parse each part
    for part in line.split(';') {
        let part = part.trim();
        // Handle parts like "ok. 15 passed" or just "2 failed"
        if let Some(num) = extract_count_before_word(part, "passed") {
            passed = num;
        } else if let Some(num) = extract_count_before_word(part, "failed") {
            failed = num;
        } else if let Some(num) = extract_count_before_word(part, "ignored") {
            ignored = num;
        }
    }

    Some((passed, failed, ignored))
}

/// Extract a number that appears before a word.
///
/// For example, from "ok. 15 passed" or "15 passed", extracts 15.
fn extract_count_before_word(s: &str, word: &str) -> Option<u32> {
    // Find the word and look for the number before it
    if let Some(word_pos) = s.find(word) {
        // Get the part before the word
        let before = s[..word_pos].trim();
        // The number should be the last token in this part
        before.split_whitespace().next_back().and_then(|n| n.parse().ok())
    } else {
        None
    }
}

impl std::fmt::Display for TestResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "TestResult {{ exit_code: {}, host: {}, os: {}, duration: {:?}, test: {:?}, log: {} }}",
            self.exit_code,
            self.host,
            self.os,
            self.duration,
            self.test_name,
            self.log_path.display()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_result_creation() {
        let started = Utc::now();
        let result = BuildResult::new(
            0,
            Duration::from_secs(120),
            PathBuf::from("/tmp/build.log"),
            "Build succeeded".to_string(),
            String::new(),
            "linux-vm".to_string(),
            "linux".to_string(),
            started,
        );

        assert!(result.is_success());
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.host, "linux-vm");
    }

    #[test]
    fn test_build_result_failure() {
        let started = Utc::now();
        let result = BuildResult::new(
            1,
            Duration::from_secs(60),
            PathBuf::from("/tmp/build.log"),
            String::new(),
            "error: compilation failed".to_string(),
            "linux-vm".to_string(),
            "linux".to_string(),
            started,
        );

        assert!(!result.is_success());
        assert_eq!(result.exit_code, 1);
        assert!(result.stderr_trimmed().contains("compilation failed"));
    }

    #[test]
    fn test_build_result_summary() {
        let started = Utc::now();
        let result = BuildResult::new(
            0,
            Duration::from_secs(120),
            PathBuf::from("/tmp/build.log"),
            String::new(),
            String::new(),
            "linux-vm".to_string(),
            "linux".to_string(),
            started,
        );

        let summary = result.summary();
        assert!(summary.contains("SUCCESS"));
        assert!(summary.contains("linux-vm"));
    }

    #[test]
    fn test_test_result_creation() {
        let started = Utc::now();
        let result = TestResult::new(
            0,
            Duration::from_secs(60),
            PathBuf::from("/tmp/test.log"),
            "test result: ok. 10 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out"
                .to_string(),
            String::new(),
            "linux-vm".to_string(),
            "linux".to_string(),
            started,
            Some("unit_tests".to_string()),
        );

        assert!(result.is_success());
        assert_eq!(result.test_name, Some("unit_tests".to_string()));
    }

    #[test]
    fn test_test_result_with_counts() {
        let started = Utc::now();
        let result = TestResult::new(
            0,
            Duration::from_secs(60),
            PathBuf::from("/tmp/test.log"),
            String::new(),
            String::new(),
            "linux-vm".to_string(),
            "linux".to_string(),
            started,
            None,
        )
        .with_test_counts(Some(10), Some(0), Some(2));

        assert_eq!(result.tests_passed, Some(10));
        assert_eq!(result.tests_failed, Some(0));
        assert_eq!(result.tests_ignored, Some(2));
    }

    #[test]
    fn test_parse_cargo_test_summary() {
        let line = "test result: ok. 15 passed; 2 failed; 3 ignored; 0 measured; 0 filtered out";
        let counts = parse_cargo_test_summary(line);

        assert_eq!(counts, Some((15, 2, 3)));
    }

    #[test]
    fn test_parse_cargo_test_summary_no_match() {
        let line = "running 10 tests";
        let counts = parse_cargo_test_summary(line);

        assert_eq!(counts, None);
    }

    #[test]
    fn test_test_result_parse_counts() {
        let started = Utc::now();
        let mut result = TestResult::new(
            0,
            Duration::from_secs(60),
            PathBuf::from("/tmp/test.log"),
            "running 12 tests\ntest result: ok. 10 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out".to_string(),
            String::new(),
            "linux-vm".to_string(),
            "linux".to_string(),
            started,
            None,
        );

        result.parse_cargo_test_counts();

        assert_eq!(result.tests_passed, Some(10));
        assert_eq!(result.tests_failed, Some(0));
        assert_eq!(result.tests_ignored, Some(2));
    }
}
