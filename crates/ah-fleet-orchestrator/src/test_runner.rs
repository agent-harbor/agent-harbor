// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test execution and result aggregation for fleet orchestration.
//!
//! This module provides functionality for running test commands across a fleet of VMs
//! and aggregating the results. It supports:
//!
//! - Parallel test execution on multiple VMs with concurrency control
//! - Per-host result collection with exit codes, stdout/stderr, and timing
//! - Aggregate result computation with overall pass/fail status
//! - Log file collection from remote VMs to a local results directory
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────┐
//! │                      Test Runner                                     │
//! │                                                                     │
//! │  TestSelector ──► FleetOrchestrator ──► FleetTestResult             │
//! │       │                  │                    │                      │
//! │       ▼                  ▼                    ▼                      │
//! │   VmConfig[]       RemoteExecutor[]     HostTestResult[]            │
//! │                          │                                           │
//! │                          ▼                                           │
//! │                   SSH Execution                                      │
//! └─────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Example
//!
//! ```ignore
//! use ah_fleet_orchestrator::{FleetOrchestrator, TestSelector, FleetTestResult};
//! use std::time::Duration;
//!
//! let result = orchestrator.run_tests(
//!     TestSelector::all(),
//!     "cargo test",
//!     Duration::from_secs(300),
//! ).await?;
//!
//! if result.is_success() {
//!     println!("All {} VMs passed!", result.host_count);
//! } else {
//!     println!("Tests failed on: {:?}", result.failed_hosts());
//! }
//! ```

use std::path::PathBuf;
use std::time::Duration;

use ah_domain_types::OperatingSystem;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Result of a test execution on a single host.
///
/// Contains all information about the test run on one VM, including
/// the exit code, output log paths, and timing information.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct HostTestResult {
    /// Hostname or VM name.
    pub hostname: String,

    /// Operating system of the host.
    pub os: OperatingSystem,

    /// Exit code from the test command.
    ///
    /// 0 indicates success, non-zero indicates failure.
    pub exit_code: i32,

    /// Path to the stdout log file.
    ///
    /// Contains the standard output from the test command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout_log_path: Option<PathBuf>,

    /// Path to the stderr log file.
    ///
    /// Contains the standard error output from the test command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr_log_path: Option<PathBuf>,

    /// Duration of the test execution.
    #[serde(with = "duration_serde")]
    pub duration: Duration,

    /// Timestamp when the test started.
    pub started_at: DateTime<Utc>,

    /// Timestamp when the test completed.
    pub completed_at: DateTime<Utc>,

    /// Standard output content (if captured in memory).
    ///
    /// May be truncated for large outputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,

    /// Standard error content (if captured in memory).
    ///
    /// May be truncated for large outputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,

    /// Error message if the test execution itself failed.
    ///
    /// This is different from test failures - it indicates infrastructure
    /// issues like SSH connection failures.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl HostTestResult {
    /// Create a new successful test result.
    ///
    /// # Arguments
    ///
    /// * `hostname` - The VM name or hostname.
    /// * `os` - The operating system of the host.
    /// * `exit_code` - The exit code from the test command.
    /// * `duration` - How long the test took to run.
    /// * `started_at` - When the test started.
    pub fn new(
        hostname: impl Into<String>,
        os: OperatingSystem,
        exit_code: i32,
        duration: Duration,
        started_at: DateTime<Utc>,
    ) -> Self {
        Self {
            hostname: hostname.into(),
            os,
            exit_code,
            stdout_log_path: None,
            stderr_log_path: None,
            duration,
            started_at,
            completed_at: Utc::now(),
            stdout: None,
            stderr: None,
            error: None,
        }
    }

    /// Create a result for a test that couldn't be executed.
    ///
    /// This is used when infrastructure issues prevent the test from running,
    /// such as SSH connection failures.
    ///
    /// # Arguments
    ///
    /// * `hostname` - The VM name or hostname.
    /// * `os` - The operating system of the host.
    /// * `error` - Description of what went wrong.
    /// * `duration` - How long was spent attempting the test.
    /// * `started_at` - When the attempt started.
    pub fn execution_error(
        hostname: impl Into<String>,
        os: OperatingSystem,
        error: impl Into<String>,
        duration: Duration,
        started_at: DateTime<Utc>,
    ) -> Self {
        Self {
            hostname: hostname.into(),
            os,
            exit_code: -1, // Special value indicating execution failure
            stdout_log_path: None,
            stderr_log_path: None,
            duration,
            started_at,
            completed_at: Utc::now(),
            stdout: None,
            stderr: None,
            error: Some(error.into()),
        }
    }

    /// Set the stdout log path.
    pub fn with_stdout_log(mut self, path: impl Into<PathBuf>) -> Self {
        self.stdout_log_path = Some(path.into());
        self
    }

    /// Set the stderr log path.
    pub fn with_stderr_log(mut self, path: impl Into<PathBuf>) -> Self {
        self.stderr_log_path = Some(path.into());
        self
    }

    /// Set the captured stdout content.
    pub fn with_stdout(mut self, stdout: impl Into<String>) -> Self {
        self.stdout = Some(stdout.into());
        self
    }

    /// Set the captured stderr content.
    pub fn with_stderr(mut self, stderr: impl Into<String>) -> Self {
        self.stderr = Some(stderr.into());
        self
    }

    /// Check if the test passed (exit code 0 and no execution errors).
    pub fn is_success(&self) -> bool {
        self.exit_code == 0 && self.error.is_none()
    }

    /// Check if the test failed (non-zero exit or execution error).
    pub fn is_failure(&self) -> bool {
        !self.is_success()
    }

    /// Get a human-readable status string.
    pub fn status_string(&self) -> &'static str {
        if self.error.is_some() {
            "ERROR"
        } else if self.exit_code == 0 {
            "PASS"
        } else {
            "FAIL"
        }
    }

    /// Get a display name for the operating system.
    pub fn os_display(&self) -> &'static str {
        match self.os {
            OperatingSystem::Linux => "Linux",
            OperatingSystem::Macos => "macOS",
            OperatingSystem::Windows => "Windows",
        }
    }
}

/// Aggregate result of test execution across a fleet.
///
/// This struct collects all per-host results and provides aggregate
/// statistics like overall pass/fail status, total duration, and counts.
///
/// # JSON Serialization
///
/// The struct is designed to be JSON-serializable for harness consumption:
///
/// ```json
/// {
///   "aggregate-exit-code": 1,
///   "total-duration": { "secs": 120, "millis": 500 },
///   "host-count": 3,
///   "success-count": 2,
///   "failure-count": 1,
///   "host-results": [ ... ]
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct FleetTestResult {
    /// Overall exit code for the test run.
    ///
    /// 0 if all hosts passed, non-zero if any host failed.
    /// This follows Unix convention: the value is 1 if any test failed.
    pub aggregate_exit_code: i32,

    /// Total duration from first test start to last test completion.
    #[serde(with = "duration_serde")]
    pub total_duration: Duration,

    /// Number of hosts that were tested.
    pub host_count: usize,

    /// Number of hosts that passed.
    pub success_count: usize,

    /// Number of hosts that failed.
    pub failure_count: usize,

    /// Per-host results.
    pub host_results: Vec<HostTestResult>,

    /// Timestamp when the test run started.
    pub started_at: DateTime<Utc>,

    /// Timestamp when the test run completed.
    pub completed_at: DateTime<Utc>,

    /// Command that was executed on each host.
    pub command: String,

    /// Base directory for log files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub results_dir: Option<PathBuf>,
}

impl FleetTestResult {
    /// Create a new fleet test result.
    ///
    /// # Arguments
    ///
    /// * `command` - The test command that was executed.
    /// * `started_at` - When the test run started.
    pub fn new(command: impl Into<String>, started_at: DateTime<Utc>) -> Self {
        Self {
            aggregate_exit_code: 0,
            total_duration: Duration::ZERO,
            host_count: 0,
            success_count: 0,
            failure_count: 0,
            host_results: Vec::new(),
            started_at,
            completed_at: Utc::now(),
            command: command.into(),
            results_dir: None,
        }
    }

    /// Add a host result to the aggregate.
    ///
    /// This updates the aggregate statistics based on the host's result.
    pub fn add_result(&mut self, result: HostTestResult) {
        self.host_count += 1;

        if result.is_success() {
            self.success_count += 1;
        } else {
            self.failure_count += 1;
            // Set aggregate exit code to non-zero if any host fails
            if self.aggregate_exit_code == 0 {
                self.aggregate_exit_code = 1;
            }
        }

        self.host_results.push(result);
    }

    /// Finalize the result with completion timestamp and total duration.
    pub fn finalize(&mut self) {
        self.completed_at = Utc::now();
        let duration_ms = self
            .completed_at
            .signed_duration_since(self.started_at)
            .num_milliseconds()
            .max(0) as u64;
        self.total_duration = Duration::from_millis(duration_ms);
    }

    /// Set the results directory.
    pub fn with_results_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.results_dir = Some(dir.into());
        self
    }

    /// Check if all tests passed.
    pub fn is_success(&self) -> bool {
        self.aggregate_exit_code == 0 && self.failure_count == 0
    }

    /// Check if any test failed.
    pub fn is_failure(&self) -> bool {
        !self.is_success()
    }

    /// Get the names of hosts that failed.
    pub fn failed_hosts(&self) -> Vec<&str> {
        self.host_results
            .iter()
            .filter(|r| r.is_failure())
            .map(|r| r.hostname.as_str())
            .collect()
    }

    /// Get the names of hosts that passed.
    pub fn successful_hosts(&self) -> Vec<&str> {
        self.host_results
            .iter()
            .filter(|r| r.is_success())
            .map(|r| r.hostname.as_str())
            .collect()
    }

    /// Get the result for a specific host.
    pub fn get_host_result(&self, hostname: &str) -> Option<&HostTestResult> {
        self.host_results.iter().find(|r| r.hostname == hostname)
    }

    /// Convert to a JSON string.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Create from a JSON string.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }
}

impl Default for FleetTestResult {
    fn default() -> Self {
        Self::new("", Utc::now())
    }
}

/// Custom serde implementation for Duration.
///
/// Serializes Duration as an object with `secs` and `millis` fields for
/// better readability in JSON output.
mod duration_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::time::Duration;

    #[derive(Serialize, Deserialize)]
    struct DurationRepr {
        secs: u64,
        millis: u32,
    }

    pub fn serialize<S>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        DurationRepr {
            secs: duration.as_secs(),
            millis: duration.subsec_millis(),
        }
        .serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        let repr = DurationRepr::deserialize(deserializer)?;
        Ok(Duration::new(repr.secs, repr.millis * 1_000_000))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_host_result_creation() {
        let started = Utc::now();
        let result = HostTestResult::new(
            "linux-vm",
            OperatingSystem::Linux,
            0,
            Duration::from_secs(45),
            started,
        );

        assert_eq!(result.hostname, "linux-vm");
        assert_eq!(result.os, OperatingSystem::Linux);
        assert_eq!(result.exit_code, 0);
        assert!(result.is_success());
        assert!(!result.is_failure());
        assert_eq!(result.status_string(), "PASS");
        assert_eq!(result.os_display(), "Linux");
    }

    #[test]
    fn test_host_result_failure() {
        let started = Utc::now();
        let result = HostTestResult::new(
            "macos-vm",
            OperatingSystem::Macos,
            1,
            Duration::from_secs(30),
            started,
        );

        assert!(!result.is_success());
        assert!(result.is_failure());
        assert_eq!(result.status_string(), "FAIL");
    }

    #[test]
    fn test_host_result_execution_error() {
        let started = Utc::now();
        let result = HostTestResult::execution_error(
            "windows-vm",
            OperatingSystem::Windows,
            "SSH connection failed",
            Duration::from_secs(5),
            started,
        );

        assert!(!result.is_success());
        assert!(result.is_failure());
        assert_eq!(result.status_string(), "ERROR");
        assert_eq!(result.exit_code, -1);
        assert!(result.error.is_some());
    }

    #[test]
    fn test_host_result_with_logs() {
        let started = Utc::now();
        let result = HostTestResult::new(
            "linux-vm",
            OperatingSystem::Linux,
            0,
            Duration::from_secs(45),
            started,
        )
        .with_stdout_log("/results/linux-vm/stdout.log")
        .with_stderr_log("/results/linux-vm/stderr.log")
        .with_stdout("test output")
        .with_stderr("");

        assert_eq!(
            result.stdout_log_path,
            Some(PathBuf::from("/results/linux-vm/stdout.log"))
        );
        assert_eq!(
            result.stderr_log_path,
            Some(PathBuf::from("/results/linux-vm/stderr.log"))
        );
        assert_eq!(result.stdout, Some("test output".to_string()));
    }

    #[test]
    fn test_fleet_result_aggregation() {
        let started = Utc::now();
        let mut fleet_result = FleetTestResult::new("cargo test", started);

        // Add successful result
        fleet_result.add_result(HostTestResult::new(
            "linux-vm",
            OperatingSystem::Linux,
            0,
            Duration::from_secs(45),
            started,
        ));

        assert!(fleet_result.is_success());
        assert_eq!(fleet_result.host_count, 1);
        assert_eq!(fleet_result.success_count, 1);
        assert_eq!(fleet_result.failure_count, 0);
        assert_eq!(fleet_result.aggregate_exit_code, 0);

        // Add another successful result
        fleet_result.add_result(HostTestResult::new(
            "macos-vm",
            OperatingSystem::Macos,
            0,
            Duration::from_secs(52),
            started,
        ));

        assert!(fleet_result.is_success());
        assert_eq!(fleet_result.host_count, 2);
        assert_eq!(fleet_result.success_count, 2);

        // Add a failure
        fleet_result.add_result(HostTestResult::new(
            "windows-vm",
            OperatingSystem::Windows,
            1,
            Duration::from_secs(38),
            started,
        ));

        assert!(!fleet_result.is_success());
        assert!(fleet_result.is_failure());
        assert_eq!(fleet_result.host_count, 3);
        assert_eq!(fleet_result.success_count, 2);
        assert_eq!(fleet_result.failure_count, 1);
        assert_eq!(fleet_result.aggregate_exit_code, 1);
    }

    #[test]
    fn test_fleet_result_failed_hosts() {
        let started = Utc::now();
        let mut fleet_result = FleetTestResult::new("cargo test", started);

        fleet_result.add_result(HostTestResult::new(
            "linux-vm",
            OperatingSystem::Linux,
            0,
            Duration::from_secs(45),
            started,
        ));

        fleet_result.add_result(HostTestResult::new(
            "macos-vm",
            OperatingSystem::Macos,
            1,
            Duration::from_secs(52),
            started,
        ));

        fleet_result.add_result(HostTestResult::new(
            "windows-vm",
            OperatingSystem::Windows,
            2,
            Duration::from_secs(38),
            started,
        ));

        let failed = fleet_result.failed_hosts();
        assert_eq!(failed.len(), 2);
        assert!(failed.contains(&"macos-vm"));
        assert!(failed.contains(&"windows-vm"));

        let successful = fleet_result.successful_hosts();
        assert_eq!(successful.len(), 1);
        assert_eq!(successful[0], "linux-vm");
    }

    #[test]
    fn test_fleet_result_get_host() {
        let started = Utc::now();
        let mut fleet_result = FleetTestResult::new("cargo test", started);

        fleet_result.add_result(HostTestResult::new(
            "linux-vm",
            OperatingSystem::Linux,
            0,
            Duration::from_secs(45),
            started,
        ));

        let host_result = fleet_result.get_host_result("linux-vm");
        assert!(host_result.is_some());
        assert_eq!(host_result.unwrap().hostname, "linux-vm");

        let missing = fleet_result.get_host_result("nonexistent");
        assert!(missing.is_none());
    }

    #[test]
    fn test_fleet_result_json_roundtrip() {
        let started = Utc::now();
        let mut fleet_result = FleetTestResult::new("cargo test", started);

        fleet_result.add_result(HostTestResult::new(
            "linux-vm",
            OperatingSystem::Linux,
            0,
            Duration::from_secs(45),
            started,
        ));

        fleet_result.finalize();

        let json = fleet_result.to_json().unwrap();
        assert!(json.contains("linux-vm"));
        assert!(json.contains("cargo test"));

        let parsed = FleetTestResult::from_json(&json).unwrap();
        assert_eq!(parsed.host_count, 1);
        assert_eq!(parsed.command, "cargo test");
    }

    #[test]
    fn test_fleet_result_empty() {
        let started = Utc::now();
        let fleet_result = FleetTestResult::new("cargo test", started);

        assert!(fleet_result.is_success()); // Empty = success (no failures)
        assert_eq!(fleet_result.host_count, 0);
        assert!(fleet_result.failed_hosts().is_empty());
        assert!(fleet_result.successful_hosts().is_empty());
    }

    #[test]
    fn test_aggregate_exit_code_computation() {
        let started = Utc::now();
        let mut fleet_result = FleetTestResult::new("cargo test", started);

        // All pass -> exit code 0
        fleet_result.add_result(HostTestResult::new(
            "vm1",
            OperatingSystem::Linux,
            0,
            Duration::from_secs(10),
            started,
        ));
        assert_eq!(fleet_result.aggregate_exit_code, 0);

        // One fails -> exit code becomes 1
        fleet_result.add_result(HostTestResult::new(
            "vm2",
            OperatingSystem::Macos,
            42, // Non-zero
            Duration::from_secs(10),
            started,
        ));
        assert_eq!(fleet_result.aggregate_exit_code, 1);

        // Another passes -> exit code stays 1
        fleet_result.add_result(HostTestResult::new(
            "vm3",
            OperatingSystem::Windows,
            0,
            Duration::from_secs(10),
            started,
        ));
        assert_eq!(fleet_result.aggregate_exit_code, 1);
    }

    #[test]
    fn test_execution_error_counts_as_failure() {
        let started = Utc::now();
        let mut fleet_result = FleetTestResult::new("cargo test", started);

        // Execution error should count as failure
        fleet_result.add_result(HostTestResult::execution_error(
            "vm1",
            OperatingSystem::Linux,
            "SSH timeout",
            Duration::from_secs(30),
            started,
        ));

        assert!(!fleet_result.is_success());
        assert_eq!(fleet_result.failure_count, 1);
        assert_eq!(fleet_result.aggregate_exit_code, 1);
    }

    #[test]
    fn test_os_display() {
        assert_eq!(
            HostTestResult::new("vm", OperatingSystem::Linux, 0, Duration::ZERO, Utc::now())
                .os_display(),
            "Linux"
        );
        assert_eq!(
            HostTestResult::new("vm", OperatingSystem::Macos, 0, Duration::ZERO, Utc::now())
                .os_display(),
            "macOS"
        );
        assert_eq!(
            HostTestResult::new(
                "vm",
                OperatingSystem::Windows,
                0,
                Duration::ZERO,
                Utc::now()
            )
            .os_display(),
            "Windows"
        );
    }
}
