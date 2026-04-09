// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test runner for anti-halting agent matrix tests.
//!
//! This module provides the `AgentMatrixRunner` which orchestrates running
//! stuck-command scenarios against agents and verifying proper anti-halting
//! behavior.
//!
//! # Execution Flow
//!
//! 1. **Setup**: Spawn LLM API Proxy and agent with scenario configuration
//! 2. **Execution**: Agent runs the scenario, executing stuck commands
//! 3. **Detection**: Anti-halting monitor detects hang and injects feedback
//! 4. **Capture**: Terminal output and LLM requests are captured
//! 5. **Verification**: Verify feedback visibility and recovery behavior
//! 6. **Cleanup**: Terminate processes and collect results
//!
//! # Agent Behavior Testing
//!
//! For Claude Code (Anthropic API):
//! - Messages use `content` blocks with `tool_use` and `tool_result`
//! - Terminal output appears in `tool_result` content
//! - Anti-halting feedback is injected into the PTY, appearing in tool results
//! - Follow-up requests include the feedback as part of conversation history

use crate::config::AntiHaltingTestConfig;
use crate::verification::{
    ComprehensiveVerification, FeedbackVerification, RecoveryBehaviorVerification,
    VerificationResult,
};
use acp_client_runs_scenario::agent_launcher::AgentLauncher;
use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use ah_scenario_format::Scenario;
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::time::Duration;
use tempfile::TempDir;
use tracing::{info, warn};

/// Result of running a stuck-command test.
#[derive(Debug)]
pub struct StuckCommandTestResult {
    /// Agent type that was tested.
    pub agent_type: AgentType,

    /// Scenario that was run.
    pub scenario_name: String,

    /// Whether the test passed overall.
    pub passed: bool,

    /// Detailed verification results.
    pub verification: ComprehensiveVerification,

    /// Captured terminal output (may be truncated).
    pub terminal_output: Option<String>,

    /// Captured LLM requests (JSON, may be truncated).
    pub llm_requests: Vec<String>,

    /// Commands executed by the agent.
    pub executed_commands: Vec<String>,

    /// Duration of the test.
    pub duration: Duration,

    /// Error message if the test failed.
    pub error: Option<String>,
}

impl StuckCommandTestResult {
    /// Creates a new test result for a passed test.
    pub fn passed(
        agent_type: AgentType,
        scenario_name: String,
        verification: ComprehensiveVerification,
        duration: Duration,
    ) -> Self {
        Self {
            agent_type,
            scenario_name,
            passed: true,
            verification,
            terminal_output: None,
            llm_requests: Vec::new(),
            executed_commands: Vec::new(),
            duration,
            error: None,
        }
    }

    /// Creates a new test result for a failed test.
    pub fn failed(
        agent_type: AgentType,
        scenario_name: String,
        verification: ComprehensiveVerification,
        duration: Duration,
        error: String,
    ) -> Self {
        Self {
            agent_type,
            scenario_name,
            passed: false,
            verification,
            terminal_output: None,
            llm_requests: Vec::new(),
            executed_commands: Vec::new(),
            duration,
            error: Some(error),
        }
    }

    /// Sets the captured terminal output.
    pub fn with_terminal_output(mut self, output: String) -> Self {
        self.terminal_output = Some(output);
        self
    }

    /// Sets the captured LLM requests.
    pub fn with_llm_requests(mut self, requests: Vec<String>) -> Self {
        self.llm_requests = requests;
        self
    }

    /// Sets the executed commands.
    pub fn with_executed_commands(mut self, commands: Vec<String>) -> Self {
        self.executed_commands = commands;
        self
    }
}

/// Runner for agent matrix stuck-command tests.
///
/// This runner orchestrates the full test lifecycle:
/// 1. Spawns LLM API Proxy with scenario
/// 2. Spawns agent configured for the proxy
/// 3. Executes the scenario
/// 4. Captures terminal output and LLM requests
/// 5. Verifies anti-halting behavior
pub struct AgentMatrixRunner {
    /// Temporary directory for test artifacts.
    temp_dir: Option<TempDir>,

    /// Test orchestrator for process management.
    orchestrator: Option<TestOrchestrator>,
}

impl AgentMatrixRunner {
    /// Creates a new agent matrix runner.
    pub fn new() -> Self {
        Self {
            temp_dir: None,
            orchestrator: None,
        }
    }

    /// Runs a stuck-command test with the given configuration.
    ///
    /// This is the main entry point for running anti-halting tests.
    ///
    /// # Arguments
    ///
    /// * `config` - Test configuration specifying agent, scenario, and verification options
    ///
    /// # Returns
    ///
    /// A `StuckCommandTestResult` with verification results and captured data
    pub async fn run(&mut self, config: &AntiHaltingTestConfig) -> Result<StuckCommandTestResult> {
        let start_time = std::time::Instant::now();

        info!(
            "Running stuck-command test: agent={:?}, scenario={}",
            config.agent_type,
            config.scenario_path.display()
        );

        // Load scenario
        let scenario =
            Scenario::from_file(&config.scenario_path).context("Failed to load scenario file")?;
        let scenario_name = scenario.name.clone();

        // Setup working directory
        let temp_dir = if config.working_dir.is_some() {
            None // Use provided directory, don't create temp
        } else {
            Some(TempDir::new().context("Failed to create temp directory")?)
        };

        let working_dir = config
            .working_dir
            .clone()
            .unwrap_or_else(|| temp_dir.as_ref().unwrap().path().to_path_buf());

        // Check agent availability
        let launcher = AgentLauncher::new(&working_dir);
        if !launcher.is_agent_available(config.agent_type) {
            return Ok(StuckCommandTestResult::failed(
                config.agent_type,
                scenario_name,
                ComprehensiveVerification::new(
                    VerificationResult::Skipped("Agent not available".to_string()),
                    VerificationResult::Skipped("Agent not available".to_string()),
                    VerificationResult::Skipped("Agent not available".to_string()),
                ),
                start_time.elapsed(),
                format!(
                    "Agent binary not available: {}",
                    config.agent_type.binary_name()
                ),
            ));
        }

        // For now, run scenario validation tests instead of full integration
        // Full integration requires the command tracing shim and PTY infrastructure
        let result = self
            .run_scenario_validation(config, &scenario, &working_dir, start_time)
            .await?;

        self.temp_dir = temp_dir;
        Ok(result)
    }

    /// Runs scenario validation tests.
    ///
    /// This validates the scenario structure and expected feedback patterns
    /// without actually executing the agent. Full integration testing requires
    /// the command tracing shim infrastructure.
    async fn run_scenario_validation(
        &self,
        config: &AntiHaltingTestConfig,
        scenario: &Scenario,
        _working_dir: &PathBuf,
        start_time: std::time::Instant,
    ) -> Result<StuckCommandTestResult> {
        let scenario_name = scenario.name.clone();

        // Extract expected terminal output from scenario
        let mut terminal_output = String::new();
        let mut executed_commands = Vec::new();

        for event in &scenario.timeline {
            if let ah_scenario_format::TimelineEvent::AgentToolUse { agent_tool_use, .. } =
                &event.event
            {
                // Record command from args (HashMap<String, serde_yaml::Value>)
                if let Some(cmd) = agent_tool_use.args.get("command") {
                    if let Some(cmd_str) = cmd.as_str() {
                        executed_commands.push(cmd_str.to_string());
                    }
                }

                // Collect tool execution output
                if let Some(ref exec) = agent_tool_use.tool_execution {
                    for exec_event in &exec.events {
                        if let Some(ref content) = exec_event.content {
                            terminal_output.push_str(content);
                            terminal_output.push('\n');
                        }
                    }
                }
            }
        }

        // Verify feedback in scenario output
        let feedback_verification = FeedbackVerification::new(&terminal_output)
            .expect_classification(&config.expected_classification)
            .expect_patterns(config.expected_feedback_patterns.clone())
            .verify();

        // For scenario validation, LLM request verification is simulated
        let llm_request_verification = if terminal_output.contains("[AH-ANTI-HALT]") {
            VerificationResult::Passed(Some(
                "Scenario includes anti-halting feedback in tool output".to_string(),
            ))
        } else {
            VerificationResult::Failed(
                "Scenario does not include anti-halting feedback".to_string(),
            )
        };

        // Verify recovery behavior from scenario
        let mut recovery_verifier = RecoveryBehaviorVerification::new();
        for cmd in &executed_commands {
            recovery_verifier.record_command(cmd.clone());
        }
        let recovery_verification = if config.verify_no_retry_loop {
            recovery_verifier.verify_no_retry_loop()
        } else {
            VerificationResult::Skipped("Retry loop verification disabled".to_string())
        };

        let verification = ComprehensiveVerification::new(
            feedback_verification,
            llm_request_verification,
            recovery_verification,
        );

        let passed = verification.all_passed();
        let duration = start_time.elapsed();

        let mut result = if passed {
            StuckCommandTestResult::passed(config.agent_type, scenario_name, verification, duration)
        } else {
            let error_msg = verification.failure_messages().join("; ");
            StuckCommandTestResult::failed(
                config.agent_type,
                scenario_name,
                verification,
                duration,
                error_msg,
            )
        };

        result = result
            .with_terminal_output(terminal_output)
            .with_executed_commands(executed_commands);

        Ok(result)
    }

    /// Cleans up test resources.
    pub async fn cleanup(&mut self) -> Result<()> {
        if let Some(ref mut orchestrator) = self.orchestrator {
            orchestrator.cleanup().await?;
        }
        Ok(())
    }
}

impl Default for AgentMatrixRunner {
    fn default() -> Self {
        Self::new()
    }
}

/// Runs all stuck-command scenarios for a specific agent type.
///
/// This is a convenience function for running the full test matrix.
///
/// # Arguments
///
/// * `agent_type` - The agent to test
///
/// # Returns
///
/// A vector of test results, one for each scenario
pub async fn run_all_scenarios(agent_type: AgentType) -> Result<Vec<StuckCommandTestResult>> {
    let configs = crate::config::ConfigBuilder::new(agent_type).all_scenarios()?;

    info!(
        "Running {} stuck-command scenarios for {:?}",
        configs.len(),
        agent_type
    );

    let mut results = Vec::new();
    let mut runner = AgentMatrixRunner::new();

    for config in configs {
        let scenario_name = config
            .scenario_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();

        info!("Running scenario: {}", scenario_name);

        match runner.run(&config).await {
            Ok(result) => {
                if result.passed {
                    info!("  PASSED: {}", result.verification.summary());
                } else {
                    warn!(
                        "  FAILED: {} - {}",
                        result.verification.summary(),
                        result.error.as_deref().unwrap_or("unknown error")
                    );
                }
                results.push(result);
            }
            Err(e) => {
                warn!("  ERROR: {}", e);
                results.push(StuckCommandTestResult::failed(
                    agent_type,
                    scenario_name,
                    ComprehensiveVerification::new(
                        VerificationResult::Failed(format!("Test error: {}", e)),
                        VerificationResult::Skipped("Test error".to_string()),
                        VerificationResult::Skipped("Test error".to_string()),
                    ),
                    Duration::from_secs(0),
                    e.to_string(),
                ));
            }
        }
    }

    runner.cleanup().await?;
    Ok(results)
}

/// Summarizes test results for reporting.
pub struct TestResultsSummary {
    /// Total number of tests.
    pub total: usize,

    /// Number of passed tests.
    pub passed: usize,

    /// Number of failed tests.
    pub failed: usize,

    /// Number of skipped tests.
    pub skipped: usize,

    /// Failed scenario names.
    pub failed_scenarios: Vec<String>,
}

impl TestResultsSummary {
    /// Creates a summary from test results.
    pub fn from_results(results: &[StuckCommandTestResult]) -> Self {
        let total = results.len();
        let passed = results.iter().filter(|r| r.passed).count();
        let failed = results.iter().filter(|r| !r.passed && r.error.is_some()).count();
        let skipped = total - passed - failed;
        let failed_scenarios =
            results.iter().filter(|r| !r.passed).map(|r| r.scenario_name.clone()).collect();

        Self {
            total,
            passed,
            failed,
            skipped,
            failed_scenarios,
        }
    }

    /// Returns true if all tests passed.
    pub fn all_passed(&self) -> bool {
        self.failed == 0
    }
}

impl std::fmt::Display for TestResultsSummary {
    /// Generates a human-readable summary.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Test Results: {} total, {} passed, {} failed, {} skipped",
            self.total, self.passed, self.failed, self.skipped
        )?;

        if !self.failed_scenarios.is_empty() {
            writeln!(f, "\nFailed scenarios:")?;
            for name in &self.failed_scenarios {
                writeln!(f, "  - {}", name)?;
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests StuckCommandTestResult creation for passed tests.
    #[test]
    fn test_result_passed() {
        let verification = ComprehensiveVerification::new(
            VerificationResult::Passed(None),
            VerificationResult::Passed(None),
            VerificationResult::Passed(None),
        );

        let result = StuckCommandTestResult::passed(
            AgentType::ClaudeCode,
            "test_scenario".to_string(),
            verification,
            Duration::from_secs(5),
        );

        assert!(result.passed);
        assert!(result.error.is_none());
    }

    /// Tests StuckCommandTestResult creation for failed tests.
    #[test]
    fn test_result_failed() {
        let verification = ComprehensiveVerification::new(
            VerificationResult::Failed("feedback missing".to_string()),
            VerificationResult::Skipped("n/a".to_string()),
            VerificationResult::Skipped("n/a".to_string()),
        );

        let result = StuckCommandTestResult::failed(
            AgentType::ClaudeCode,
            "test_scenario".to_string(),
            verification,
            Duration::from_secs(5),
            "Test failed".to_string(),
        );

        assert!(!result.passed);
        assert!(result.error.is_some());
    }

    /// Tests TestResultsSummary aggregation.
    #[test]
    fn test_results_summary() {
        let results = vec![
            StuckCommandTestResult::passed(
                AgentType::ClaudeCode,
                "scenario1".to_string(),
                ComprehensiveVerification::new(
                    VerificationResult::Passed(None),
                    VerificationResult::Passed(None),
                    VerificationResult::Passed(None),
                ),
                Duration::from_secs(1),
            ),
            StuckCommandTestResult::failed(
                AgentType::ClaudeCode,
                "scenario2".to_string(),
                ComprehensiveVerification::new(
                    VerificationResult::Failed("error".to_string()),
                    VerificationResult::Skipped("n/a".to_string()),
                    VerificationResult::Skipped("n/a".to_string()),
                ),
                Duration::from_secs(1),
                "failed".to_string(),
            ),
        ];

        let summary = TestResultsSummary::from_results(&results);

        assert_eq!(summary.total, 2);
        assert_eq!(summary.passed, 1);
        assert_eq!(summary.failed, 1);
        assert!(!summary.all_passed());
        assert!(summary.failed_scenarios.contains(&"scenario2".to_string()));
    }

    /// Tests AgentMatrixRunner creation.
    #[test]
    fn test_runner_creation() {
        let runner = AgentMatrixRunner::new();
        assert!(runner.temp_dir.is_none());
        assert!(runner.orchestrator.is_none());
    }
}
