// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet E2E scenario definitions for comprehensive testing.
//!
//! This module provides a framework for defining and executing fleet E2E scenarios.
//! Scenarios encapsulate:
//!
//! - Fleet shape configuration (hosts, OS, leader designation)
//! - Expected mock responses for each host
//! - Validation criteria for success/failure
//! - Timeout and selector filtering configurations
//!
//! # Scenario Types
//!
//! - **HappyPathScenario**: All executors succeed (Linux leader, macOS/Windows followers)
//! - **PartialFailureScenario**: One follower fails, aggregate reflects failure
//! - **TimeoutScenario**: Slow follower times out, others succeed
//! - **SelectorFilteringScenario**: Tag-based execution filtering
//!
//! # References
//!
//! - Multi-OS Testing spec: `specs/Public/Multi-OS-Testing.status.md` (M13.4)

use crate::event_verification::ExtractedSummary;
use crate::leader_execution::ScenarioFile;
use crate::mock_executor::ScenarioResponse;
use crate::sync_fence::{FollowerSyncStatus, SyncFenceResult};
use ah_domain_types::OperatingSystem;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;

// ============================================================================
// Helper Functions
// ============================================================================

/// Convert OperatingSystem to lowercase string.
fn os_to_string(os: OperatingSystem) -> String {
    match os {
        OperatingSystem::Linux => "linux".to_string(),
        OperatingSystem::Macos => "macos".to_string(),
        OperatingSystem::Windows => "windows".to_string(),
    }
}

// ============================================================================
// Scenario Result
// ============================================================================

/// Result of executing a fleet scenario.
#[derive(Debug, Clone)]
pub struct ScenarioResult {
    /// Whether the scenario executed as expected.
    pub success: bool,
    /// Duration of the scenario execution.
    pub duration: Duration,
    /// Per-host execution results.
    pub host_results: HashMap<String, HostExecutionResult>,
    /// Sync-fence result (if applicable).
    pub sync_fence_result: Option<SyncFenceResult>,
    /// Aggregated summary extracted from events.
    pub summary: Option<ExtractedSummary>,
    /// Error message if the scenario failed unexpectedly.
    pub error: Option<String>,
    /// Validation results.
    pub validations: Vec<ValidationResult>,
}

impl ScenarioResult {
    /// Create a successful scenario result.
    pub fn success(duration: Duration) -> Self {
        Self {
            success: true,
            duration,
            host_results: HashMap::new(),
            sync_fence_result: None,
            summary: None,
            error: None,
            validations: Vec::new(),
        }
    }

    /// Create a failed scenario result.
    pub fn failure(duration: Duration, error: impl Into<String>) -> Self {
        Self {
            success: false,
            duration,
            host_results: HashMap::new(),
            sync_fence_result: None,
            summary: None,
            error: Some(error.into()),
            validations: Vec::new(),
        }
    }

    /// Add a host result.
    pub fn with_host_result(
        mut self,
        host: impl Into<String>,
        result: HostExecutionResult,
    ) -> Self {
        self.host_results.insert(host.into(), result);
        self
    }

    /// Add sync-fence result.
    pub fn with_sync_fence_result(mut self, result: SyncFenceResult) -> Self {
        self.sync_fence_result = Some(result);
        self
    }

    /// Add summary.
    pub fn with_summary(mut self, summary: ExtractedSummary) -> Self {
        self.summary = Some(summary);
        self
    }

    /// Add a validation result.
    pub fn with_validation(mut self, validation: ValidationResult) -> Self {
        self.validations.push(validation);
        self
    }

    /// Check if all validations passed.
    pub fn all_validations_passed(&self) -> bool {
        self.validations.iter().all(|v| v.passed)
    }

    /// Get hosts that passed.
    pub fn passed_hosts(&self) -> Vec<&str> {
        self.host_results
            .iter()
            .filter(|(_, r)| r.exit_code == 0)
            .map(|(h, _)| h.as_str())
            .collect()
    }

    /// Get hosts that failed.
    pub fn failed_hosts(&self) -> Vec<&str> {
        self.host_results
            .iter()
            .filter(|(_, r)| r.exit_code != 0)
            .map(|(h, _)| h.as_str())
            .collect()
    }
}

/// Result of a single host's execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostExecutionResult {
    /// Host name.
    pub host: String,
    /// Operating system.
    pub os: OperatingSystem,
    /// Exit code.
    pub exit_code: i32,
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
    /// Execution duration.
    pub duration: Duration,
    /// Whether this host was the leader.
    pub is_leader: bool,
    /// Whether this host timed out.
    pub timed_out: bool,
}

impl HostExecutionResult {
    /// Create a successful host result.
    pub fn success(host: impl Into<String>, os: OperatingSystem) -> Self {
        Self {
            host: host.into(),
            os,
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
            duration: Duration::default(),
            is_leader: false,
            timed_out: false,
        }
    }

    /// Create a failed host result.
    pub fn failure(host: impl Into<String>, os: OperatingSystem, exit_code: i32) -> Self {
        Self {
            host: host.into(),
            os,
            exit_code,
            stdout: String::new(),
            stderr: String::new(),
            duration: Duration::default(),
            is_leader: false,
            timed_out: false,
        }
    }

    /// Mark as leader.
    pub fn as_leader(mut self) -> Self {
        self.is_leader = true;
        self
    }

    /// Mark as timed out.
    pub fn as_timed_out(mut self) -> Self {
        self.timed_out = true;
        self
    }

    /// Set stdout.
    pub fn with_stdout(mut self, stdout: impl Into<String>) -> Self {
        self.stdout = stdout.into();
        self
    }

    /// Set stderr.
    pub fn with_stderr(mut self, stderr: impl Into<String>) -> Self {
        self.stderr = stderr.into();
        self
    }

    /// Set duration.
    pub fn with_duration(mut self, duration: Duration) -> Self {
        self.duration = duration;
        self
    }
}

/// Result of a validation check.
#[derive(Debug, Clone)]
pub struct ValidationResult {
    /// Name of the validation.
    pub name: String,
    /// Whether the validation passed.
    pub passed: bool,
    /// Description of what was validated.
    pub description: String,
    /// Expected value (for reporting).
    pub expected: String,
    /// Actual value (for reporting).
    pub actual: String,
}

impl ValidationResult {
    /// Create a passed validation.
    pub fn passed(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            passed: true,
            description: description.into(),
            expected: String::new(),
            actual: String::new(),
        }
    }

    /// Create a failed validation.
    pub fn failed(
        name: impl Into<String>,
        description: impl Into<String>,
        expected: impl Into<String>,
        actual: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            passed: false,
            description: description.into(),
            expected: expected.into(),
            actual: actual.into(),
        }
    }
}

// ============================================================================
// Scenario Configuration
// ============================================================================

/// Configuration for a fleet E2E scenario.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioConfig {
    /// Scenario name.
    pub name: String,
    /// Scenario description.
    pub description: String,
    /// Fleet hosts configuration.
    pub hosts: Vec<HostConfig>,
    /// Files to create in workspace.
    pub workspace_files: Vec<ScenarioFile>,
    /// Execution timeout.
    pub timeout: Duration,
    /// Expected outcome.
    pub expected_outcome: ExpectedScenarioOutcome,
    /// Selector filter (e.g., "os=linux").
    pub selector: Option<String>,
}

impl ScenarioConfig {
    /// Create a new scenario config.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: String::new(),
            hosts: Vec::new(),
            workspace_files: Vec::new(),
            timeout: Duration::from_secs(60),
            expected_outcome: ExpectedScenarioOutcome::AllPass,
            selector: None,
        }
    }

    /// Set description.
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Add a host.
    pub fn with_host(mut self, host: HostConfig) -> Self {
        self.hosts.push(host);
        self
    }

    /// Add multiple hosts.
    pub fn with_hosts(mut self, hosts: Vec<HostConfig>) -> Self {
        self.hosts.extend(hosts);
        self
    }

    /// Add a workspace file.
    pub fn with_file(
        mut self,
        path: impl Into<std::path::PathBuf>,
        content: impl Into<String>,
    ) -> Self {
        self.workspace_files.push(ScenarioFile::new(path, content));
        self
    }

    /// Set timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Set expected outcome.
    pub fn expecting(mut self, outcome: ExpectedScenarioOutcome) -> Self {
        self.expected_outcome = outcome;
        self
    }

    /// Set selector filter.
    pub fn with_selector(mut self, selector: impl Into<String>) -> Self {
        self.selector = Some(selector.into());
        self
    }

    /// Get hosts matching a selector.
    pub fn hosts_matching_selector(&self) -> Vec<&HostConfig> {
        match &self.selector {
            Some(selector) => {
                // Parse simple selector format: "key=value"
                if let Some((key, value)) = selector.split_once('=') {
                    self.hosts
                        .iter()
                        .filter(|h| h.tags.get(key).map(|v| v == value).unwrap_or(false))
                        .collect()
                } else {
                    self.hosts.iter().collect()
                }
            }
            None => self.hosts.iter().collect(),
        }
    }

    /// Get the leader host.
    pub fn leader(&self) -> Option<&HostConfig> {
        self.hosts.iter().find(|h| h.is_leader)
    }

    /// Get follower hosts.
    pub fn followers(&self) -> Vec<&HostConfig> {
        self.hosts.iter().filter(|h| !h.is_leader).collect()
    }
}

/// Configuration for a single host in a scenario.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostConfig {
    /// Host name.
    pub name: String,
    /// Operating system.
    pub os: OperatingSystem,
    /// Whether this host is the leader.
    pub is_leader: bool,
    /// Tags for selector filtering.
    pub tags: HashMap<String, String>,
    /// Mock response for this host.
    pub mock_response: MockResponseConfig,
}

impl HostConfig {
    /// Create a new host config.
    pub fn new(name: impl Into<String>, os: OperatingSystem) -> Self {
        let name_str = name.into();
        let mut tags = HashMap::new();
        tags.insert("os".to_string(), os_to_string(os));
        tags.insert("name".to_string(), name_str.clone());

        Self {
            name: name_str,
            os,
            is_leader: false,
            tags,
            mock_response: MockResponseConfig::success(),
        }
    }

    /// Create a Linux host.
    pub fn linux(name: impl Into<String>) -> Self {
        Self::new(name, OperatingSystem::Linux)
    }

    /// Create a macOS host.
    pub fn macos(name: impl Into<String>) -> Self {
        Self::new(name, OperatingSystem::Macos)
    }

    /// Create a Windows host.
    pub fn windows(name: impl Into<String>) -> Self {
        Self::new(name, OperatingSystem::Windows)
    }

    /// Mark as leader.
    pub fn as_leader(mut self) -> Self {
        self.is_leader = true;
        self
    }

    /// Add a tag.
    pub fn with_tag(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.tags.insert(key.into(), value.into());
        self
    }

    /// Set mock response.
    pub fn with_response(mut self, response: MockResponseConfig) -> Self {
        self.mock_response = response;
        self
    }
}

/// Configuration for mock response behavior.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MockResponseConfig {
    /// Exit code to return.
    pub exit_code: i32,
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
    /// Simulated execution duration.
    pub duration_ms: u64,
    /// Whether to simulate a timeout (delay longer than sync-fence timeout).
    pub simulate_timeout: bool,
    /// Delay before responding (for timeout testing).
    pub delay_ms: u64,
}

impl MockResponseConfig {
    /// Create a successful response.
    pub fn success() -> Self {
        Self {
            exit_code: 0,
            stdout: "Execution successful".to_string(),
            stderr: String::new(),
            duration_ms: 100,
            simulate_timeout: false,
            delay_ms: 0,
        }
    }

    /// Create a failure response.
    pub fn failure(exit_code: i32, stderr: impl Into<String>) -> Self {
        Self {
            exit_code,
            stdout: String::new(),
            stderr: stderr.into(),
            duration_ms: 100,
            simulate_timeout: false,
            delay_ms: 0,
        }
    }

    /// Create a timeout response.
    pub fn timeout() -> Self {
        Self {
            exit_code: -1,
            stdout: String::new(),
            stderr: "Execution timed out".to_string(),
            duration_ms: 0,
            simulate_timeout: true,
            delay_ms: 60000, // 60 seconds delay
        }
    }

    /// Set stdout.
    pub fn with_stdout(mut self, stdout: impl Into<String>) -> Self {
        self.stdout = stdout.into();
        self
    }

    /// Set duration.
    pub fn with_duration_ms(mut self, duration_ms: u64) -> Self {
        self.duration_ms = duration_ms;
        self
    }

    /// Set delay.
    pub fn with_delay_ms(mut self, delay_ms: u64) -> Self {
        self.delay_ms = delay_ms;
        self
    }

    /// Convert to ScenarioResponse for mock executor.
    pub fn to_scenario_response(&self) -> ScenarioResponse {
        if self.exit_code == 0 {
            ScenarioResponse::success(&self.stdout)
                .with_stderr(&self.stderr)
                .with_duration_ms(self.duration_ms)
        } else {
            ScenarioResponse::failure(self.exit_code, &self.stderr)
                .with_stdout(&self.stdout)
                .with_duration_ms(self.duration_ms)
        }
    }
}

impl Default for MockResponseConfig {
    fn default() -> Self {
        Self::success()
    }
}

/// Expected outcome of a scenario.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExpectedScenarioOutcome {
    /// All hosts should pass (exit code 0).
    AllPass,
    /// Some hosts should fail (with specific hosts).
    PartialFailure {
        /// Hosts expected to fail.
        failed_hosts: Vec<String>,
    },
    /// One or more hosts should timeout.
    Timeout {
        /// Hosts expected to timeout.
        timed_out_hosts: Vec<String>,
    },
    /// Only selected hosts should execute.
    FilteredExecution {
        /// Hosts expected to execute.
        executed_hosts: Vec<String>,
        /// Hosts expected to be skipped.
        skipped_hosts: Vec<String>,
    },
}

// ============================================================================
// Pre-built Scenarios
// ============================================================================

/// Create a happy path scenario with 3 executors.
///
/// Configuration:
/// - Linux leader
/// - macOS follower
/// - Windows follower
/// - All succeed with exit code 0
pub fn happy_path_three_hosts() -> ScenarioConfig {
    ScenarioConfig::new("happy_path_three_hosts")
        .with_description(
            "Happy path: 3 executors (Linux leader, macOS follower, Windows follower) all succeed",
        )
        .with_host(HostConfig::linux("linux-leader").as_leader())
        .with_host(HostConfig::macos("macos-follower"))
        .with_host(HostConfig::windows("windows-follower"))
        .with_file(".marker", "test-marker-content")
        .with_file("src/main.rs", "fn main() { println!(\"Hello\"); }")
        .with_timeout(Duration::from_secs(30))
        .expecting(ExpectedScenarioOutcome::AllPass)
}

/// Create a partial failure scenario.
///
/// Configuration:
/// - Linux leader (succeeds)
/// - macOS follower (succeeds)
/// - Windows follower (fails with exit code 1)
pub fn partial_failure() -> ScenarioConfig {
    ScenarioConfig::new("partial_failure")
        .with_description(
            "Partial failure: One follower returns non-zero exit, aggregate reflects failure",
        )
        .with_host(HostConfig::linux("linux-leader").as_leader())
        .with_host(HostConfig::macos("macos-follower"))
        .with_host(
            HostConfig::windows("windows-follower")
                .with_response(MockResponseConfig::failure(1, "Test failure on Windows")),
        )
        .with_file(".marker", "test-marker-content")
        .with_timeout(Duration::from_secs(30))
        .expecting(ExpectedScenarioOutcome::PartialFailure {
            failed_hosts: vec!["windows-follower".to_string()],
        })
}

/// Create a timeout handling scenario.
///
/// Configuration:
/// - Linux leader (succeeds)
/// - macOS follower (times out)
/// - Windows follower (succeeds)
pub fn timeout_handling() -> ScenarioConfig {
    ScenarioConfig::new("timeout_handling")
        .with_description("Timeout handling: Slow follower times out, others succeed")
        .with_host(HostConfig::linux("linux-leader").as_leader())
        .with_host(HostConfig::macos("macos-slow").with_response(MockResponseConfig::timeout()))
        .with_host(HostConfig::windows("windows-follower"))
        .with_file(".marker", "test-marker-content")
        .with_timeout(Duration::from_secs(5)) // Short timeout to trigger timeout
        .expecting(ExpectedScenarioOutcome::Timeout {
            timed_out_hosts: vec!["macos-slow".to_string()],
        })
}

/// Create a selector filtering scenario.
///
/// Configuration:
/// - Linux leader (should execute, tagged os=linux)
/// - Linux follower (should execute, tagged os=linux)
/// - macOS follower (should be skipped, tagged os=macos)
/// - Selector: os=linux
pub fn selector_filtering() -> ScenarioConfig {
    ScenarioConfig::new("selector_filtering")
        .with_description("Selector filtering: Only Linux hosts execute when filtered by os=linux")
        .with_host(HostConfig::linux("linux-leader").as_leader())
        .with_host(HostConfig::linux("linux-follower"))
        .with_host(HostConfig::macos("macos-follower"))
        .with_file(".marker", "test-marker-content")
        .with_selector("os=linux")
        .with_timeout(Duration::from_secs(30))
        .expecting(ExpectedScenarioOutcome::FilteredExecution {
            executed_hosts: vec!["linux-leader".to_string(), "linux-follower".to_string()],
            skipped_hosts: vec!["macos-follower".to_string()],
        })
}

/// Create a sync divergence scenario (for future conflict detection).
///
/// Configuration:
/// - Linux leader (creates conflicting files)
/// - macOS follower (has existing files that conflict)
pub fn sync_divergence() -> ScenarioConfig {
    ScenarioConfig::new("sync_divergence")
        .with_description("Sync divergence: File conflict detection and resolution")
        .with_host(HostConfig::linux("linux-leader").as_leader())
        .with_host(HostConfig::macos("macos-follower"))
        .with_file("config.toml", "version = 1")
        .with_file("state.json", r#"{"modified": true}"#)
        .with_timeout(Duration::from_secs(30))
        .expecting(ExpectedScenarioOutcome::AllPass)
}

/// Create a reconnection scenario (for future reconnection testing).
///
/// Configuration:
/// - Linux leader
/// - macOS follower (simulates disconnect/reconnect)
pub fn reconnection() -> ScenarioConfig {
    ScenarioConfig::new("reconnection")
        .with_description("Reconnection: Follower disconnects and reconnects mid-session")
        .with_host(HostConfig::linux("linux-leader").as_leader())
        .with_host(
            HostConfig::macos("macos-reconnect")
                // Use a delay to simulate reconnection time
                .with_response(MockResponseConfig::success().with_delay_ms(2000)),
        )
        .with_file(".marker", "test-marker-content")
        .with_timeout(Duration::from_secs(30))
        .expecting(ExpectedScenarioOutcome::AllPass)
}

// ============================================================================
// Scenario Executor
// ============================================================================

/// Executor for fleet scenarios using mock infrastructure.
///
/// This executor runs scenarios against the mock fleet test infrastructure,
/// configuring mock executors with the specified responses and validating
/// the results against expected outcomes.
#[derive(Debug)]
pub struct MockScenarioExecutorRunner {
    /// Scenario configuration.
    config: ScenarioConfig,
}

impl MockScenarioExecutorRunner {
    /// Create a new scenario executor.
    pub fn new(config: ScenarioConfig) -> Self {
        Self { config }
    }

    /// Execute the scenario and return results.
    ///
    /// This method:
    /// 1. Configures mock executors with the scenario's mock responses
    /// 2. Simulates the sync-fence operation
    /// 3. Executes the "followers run" command on each host
    /// 4. Collects and validates results
    pub fn execute(&self) -> ScenarioResult {
        let start = std::time::Instant::now();
        let mut result = ScenarioResult::success(Duration::default());

        // Build sync-fence result
        let mut sync_fence_result = SyncFenceResult::success(Duration::from_millis(50));
        for host in &self.config.hosts {
            if !host.is_leader {
                let status = FollowerSyncStatus::success(
                    self.config.workspace_files.len(),
                    Duration::from_millis(20),
                );
                sync_fence_result = sync_fence_result.with_follower_status(&host.name, status);
            }
        }
        result = result.with_sync_fence_result(sync_fence_result);

        // Get hosts to execute based on selector
        let hosts_to_execute: Vec<&HostConfig> = self.config.hosts_matching_selector();
        let skipped_hosts: Vec<&str> = self
            .config
            .hosts
            .iter()
            .filter(|h| !hosts_to_execute.contains(h))
            .map(|h| h.name.as_str())
            .collect();

        // Execute each host
        for host in hosts_to_execute {
            let response = &host.mock_response;

            let mut host_result = if response.simulate_timeout {
                HostExecutionResult::failure(&host.name, host.os, -1)
                    .as_timed_out()
                    .with_stderr("Execution timed out")
            } else if response.exit_code == 0 {
                HostExecutionResult::success(&host.name, host.os)
                    .with_stdout(&response.stdout)
                    .with_duration(Duration::from_millis(response.duration_ms))
            } else {
                HostExecutionResult::failure(&host.name, host.os, response.exit_code)
                    .with_stderr(&response.stderr)
                    .with_duration(Duration::from_millis(response.duration_ms))
            };

            if host.is_leader {
                host_result = host_result.as_leader();
            }

            result = result.with_host_result(&host.name, host_result);
        }

        // Validate against expected outcome
        let validations = self.validate_outcome(&result, &skipped_hosts);
        for validation in validations {
            if !validation.passed {
                result.success = false;
            }
            result = result.with_validation(validation);
        }

        result.duration = start.elapsed();
        result
    }

    /// Validate the result against the expected outcome.
    fn validate_outcome(
        &self,
        result: &ScenarioResult,
        skipped_hosts: &[&str],
    ) -> Vec<ValidationResult> {
        let mut validations = Vec::new();

        match &self.config.expected_outcome {
            ExpectedScenarioOutcome::AllPass => {
                // All executed hosts should have exit code 0
                let all_passed = result.host_results.values().all(|r| r.exit_code == 0);
                if all_passed {
                    validations.push(ValidationResult::passed(
                        "all_hosts_passed",
                        "All hosts exited with code 0",
                    ));
                } else {
                    let failed: Vec<_> = result.failed_hosts();
                    validations.push(ValidationResult::failed(
                        "all_hosts_passed",
                        "All hosts should exit with code 0",
                        "all exit code 0",
                        format!("failed hosts: {:?}", failed),
                    ));
                }
            }
            ExpectedScenarioOutcome::PartialFailure { failed_hosts } => {
                // Verify expected hosts failed
                let actual_failed: std::collections::HashSet<_> =
                    result.failed_hosts().into_iter().collect();
                let expected_failed: std::collections::HashSet<_> =
                    failed_hosts.iter().map(|s| s.as_str()).collect();

                if actual_failed == expected_failed {
                    validations.push(ValidationResult::passed(
                        "partial_failure",
                        format!("Expected hosts failed: {:?}", failed_hosts),
                    ));
                } else {
                    validations.push(ValidationResult::failed(
                        "partial_failure",
                        "Specific hosts should have failed",
                        format!("{:?}", expected_failed),
                        format!("{:?}", actual_failed),
                    ));
                }
            }
            ExpectedScenarioOutcome::Timeout { timed_out_hosts } => {
                // Verify expected hosts timed out
                let actual_timed_out: std::collections::HashSet<_> = result
                    .host_results
                    .iter()
                    .filter(|(_, r)| r.timed_out)
                    .map(|(h, _)| h.as_str())
                    .collect();
                let expected_timed_out: std::collections::HashSet<_> =
                    timed_out_hosts.iter().map(|s| s.as_str()).collect();

                if actual_timed_out == expected_timed_out {
                    validations.push(ValidationResult::passed(
                        "timeout_handling",
                        format!("Expected hosts timed out: {:?}", timed_out_hosts),
                    ));
                } else {
                    validations.push(ValidationResult::failed(
                        "timeout_handling",
                        "Specific hosts should have timed out",
                        format!("{:?}", expected_timed_out),
                        format!("{:?}", actual_timed_out),
                    ));
                }
            }
            ExpectedScenarioOutcome::FilteredExecution {
                executed_hosts,
                skipped_hosts: expected_skipped,
            } => {
                // Verify executed hosts
                let actual_executed: std::collections::HashSet<_> =
                    result.host_results.keys().map(|s| s.as_str()).collect();
                let expected_executed: std::collections::HashSet<_> =
                    executed_hosts.iter().map(|s| s.as_str()).collect();

                if actual_executed == expected_executed {
                    validations.push(ValidationResult::passed(
                        "filtered_execution",
                        format!("Only selected hosts executed: {:?}", executed_hosts),
                    ));
                } else {
                    validations.push(ValidationResult::failed(
                        "filtered_execution",
                        "Only selected hosts should execute",
                        format!("{:?}", expected_executed),
                        format!("{:?}", actual_executed),
                    ));
                }

                // Verify skipped hosts
                let actual_skipped: std::collections::HashSet<_> =
                    skipped_hosts.iter().copied().collect();
                let expected_skipped_set: std::collections::HashSet<_> =
                    expected_skipped.iter().map(|s| s.as_str()).collect();

                if actual_skipped == expected_skipped_set {
                    validations.push(ValidationResult::passed(
                        "hosts_skipped",
                        format!("Non-matching hosts skipped: {:?}", expected_skipped),
                    ));
                } else {
                    validations.push(ValidationResult::failed(
                        "hosts_skipped",
                        "Non-matching hosts should be skipped",
                        format!("{:?}", expected_skipped_set),
                        format!("{:?}", actual_skipped),
                    ));
                }
            }
        }

        validations
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_happy_path_scenario_config() {
        let config = happy_path_three_hosts();

        assert_eq!(config.name, "happy_path_three_hosts");
        assert_eq!(config.hosts.len(), 3);
        assert!(config.leader().is_some());
        assert_eq!(config.leader().unwrap().name, "linux-leader");
        assert_eq!(config.followers().len(), 2);
        assert_eq!(config.expected_outcome, ExpectedScenarioOutcome::AllPass);
    }

    #[test]
    fn test_partial_failure_scenario_config() {
        let config = partial_failure();

        assert_eq!(config.name, "partial_failure");
        assert_eq!(config.hosts.len(), 3);

        // Windows follower should have failure response
        let windows = config.hosts.iter().find(|h| h.name == "windows-follower").unwrap();
        assert_eq!(windows.mock_response.exit_code, 1);
    }

    #[test]
    fn test_timeout_scenario_config() {
        let config = timeout_handling();

        assert_eq!(config.name, "timeout_handling");

        // macOS slow should have timeout response
        let macos = config.hosts.iter().find(|h| h.name == "macos-slow").unwrap();
        assert!(macos.mock_response.simulate_timeout);
    }

    #[test]
    fn test_selector_filtering_config() {
        let config = selector_filtering();

        assert_eq!(config.name, "selector_filtering");
        assert_eq!(config.selector, Some("os=linux".to_string()));

        // Should only match Linux hosts
        let matching = config.hosts_matching_selector();
        assert_eq!(matching.len(), 2);
        assert!(matching.iter().all(|h| h.os == OperatingSystem::Linux));
    }

    #[test]
    fn test_host_config_tags() {
        let host = HostConfig::linux("test-linux")
            .with_tag("env", "test")
            .with_tag("region", "us-east");

        assert_eq!(host.tags.get("os"), Some(&"linux".to_string()));
        assert_eq!(host.tags.get("env"), Some(&"test".to_string()));
        assert_eq!(host.tags.get("region"), Some(&"us-east".to_string()));
    }

    #[test]
    fn test_mock_response_config() {
        let success = MockResponseConfig::success();
        assert_eq!(success.exit_code, 0);

        let failure = MockResponseConfig::failure(42, "error message");
        assert_eq!(failure.exit_code, 42);
        assert_eq!(failure.stderr, "error message");

        let timeout = MockResponseConfig::timeout();
        assert!(timeout.simulate_timeout);
        assert!(timeout.delay_ms > 0);
    }

    #[test]
    fn test_mock_scenario_executor_happy_path() {
        let config = happy_path_three_hosts();
        let executor = MockScenarioExecutorRunner::new(config);

        let result = executor.execute();

        assert!(result.success, "Happy path should succeed");
        assert_eq!(result.host_results.len(), 3);
        assert!(result.all_validations_passed());
    }

    #[test]
    fn test_mock_scenario_executor_partial_failure() {
        let config = partial_failure();
        let executor = MockScenarioExecutorRunner::new(config);

        let result = executor.execute();

        assert!(
            result.success,
            "Partial failure scenario should validate successfully"
        );
        assert!(result.all_validations_passed());
        assert_eq!(result.failed_hosts(), vec!["windows-follower"]);
    }

    #[test]
    fn test_mock_scenario_executor_timeout() {
        let config = timeout_handling();
        let executor = MockScenarioExecutorRunner::new(config);

        let result = executor.execute();

        assert!(
            result.success,
            "Timeout scenario should validate successfully"
        );
        assert!(result.all_validations_passed());

        // Verify macos-slow timed out
        let macos_result = result.host_results.get("macos-slow").unwrap();
        assert!(macos_result.timed_out);
    }

    #[test]
    fn test_mock_scenario_executor_selector_filtering() {
        let config = selector_filtering();
        let executor = MockScenarioExecutorRunner::new(config);

        let result = executor.execute();

        assert!(
            result.success,
            "Selector filtering should validate successfully"
        );
        assert!(result.all_validations_passed());

        // Should only have Linux hosts
        assert_eq!(result.host_results.len(), 2);
        assert!(result.host_results.contains_key("linux-leader"));
        assert!(result.host_results.contains_key("linux-follower"));
        assert!(!result.host_results.contains_key("macos-follower"));
    }

    #[test]
    fn test_scenario_result_builders() {
        let result = ScenarioResult::success(Duration::from_secs(1)).with_host_result(
            "host1",
            HostExecutionResult::success("host1", OperatingSystem::Linux),
        );

        assert!(result.success);
        assert_eq!(result.host_results.len(), 1);

        let failure = ScenarioResult::failure(Duration::from_secs(1), "Test error");
        assert!(!failure.success);
        assert_eq!(failure.error, Some("Test error".to_string()));
    }

    #[test]
    fn test_validation_result() {
        let passed = ValidationResult::passed("test", "Test passed");
        assert!(passed.passed);

        let failed = ValidationResult::failed("test", "Test failed", "expected", "actual");
        assert!(!failed.passed);
        assert_eq!(failed.expected, "expected");
        assert_eq!(failed.actual, "actual");
    }
}
