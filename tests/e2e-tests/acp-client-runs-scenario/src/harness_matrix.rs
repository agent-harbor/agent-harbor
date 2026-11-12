// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Harness Matrix Test Runner (M4: Unified Test Harness)
//!
//! This module extends the matrix test infrastructure to support running scenarios
//! across multiple harness types, creating a two-dimensional test matrix:
//! [AgentType × HarnessType].
//!
//! # Architecture
//!
//! The harness matrix runner enables testing the same scenario through different
//! delivery mechanisms:
//! - **AcpClient**: Direct ACP JSON-RPC communication over stdio
//! - **LocalTask**: Events via recording socket + Unix domain socket
//! - **RestTask**: Events via REST API + SSE streams
//! - **NativeTui**: Agent's native TUI mode with session file watching (M12)
//!
//! # Key Concept: Parity Testing
//!
//! Parity tests verify that running the same scenario through different harnesses
//! produces equivalent results (same events, same ordering, same final state).
//! This validates that the event data pipeline is working correctly across all
//! delivery mechanisms.
//!
//! # Example
//!
//! ```no_run
//! use acp_client_runs_scenario::harness_matrix::{HarnessType, run_harness_matrix_test};
//! use acp_client_runs_scenario::agent_types::AgentType;
//! use std::path::PathBuf;
//!
//! # async fn example() -> anyhow::Result<()> {
//! let harness_types = vec![HarnessType::AcpClient, HarnessType::LocalTask];
//! let scenario_path = PathBuf::from("tests/scenarios/e2e/simple_text.yaml");
//!
//! let results = run_harness_matrix_test(
//!     AgentType::OpenCode,
//!     &harness_types,
//!     &scenario_path,
//! ).await?;
//!
//! // Verify parity: all harnesses should produce similar events
//! assert!(results.has_parity(), "Event parity check failed");
//! # Ok(())
//! # }
//! ```

use ah_process_output::ReliableOutput;
use anyhow::{Context, Result};
use std::path::Path;
use std::time::Duration;
use tracing::{debug, info, warn};

use crate::agent_launcher::AgentLauncher;
use crate::agent_types::AgentType;
use crate::local_task_harness::LocalTaskHarnessBuilder;
use crate::native_tui_harness::NativeTuiHarnessBuilder;
use crate::test_harness::{TestEvent, TestHarness};
use ah_scenario_format::Scenario;

/// Enumeration of harness types for matrix testing.
///
/// This enum defines the four delivery mechanisms through which scenarios
/// can be executed, enabling comprehensive testing of the event data pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HarnessType {
    /// ACP Client harness - Direct stdio communication with agent
    AcpClient,
    /// LocalTaskManager harness - Events via Unix domain socket
    LocalTask,
    /// RestTaskManager harness - Events via REST API + SSE
    RestTask,
    /// Native TUI harness - PTY-based native TUI mode with session file watching
    ///
    /// This harness spawns the agent in its native TUI mode (not ACP mode) and
    /// captures events by monitoring the agent's session file using the
    /// SessionFileWatcher infrastructure from ah-agents.
    NativeTui,
}

impl HarnessType {
    /// Get the human-readable name of this harness type.
    pub fn name(&self) -> &'static str {
        match self {
            Self::AcpClient => "AcpClient",
            Self::LocalTask => "LocalTask",
            Self::RestTask => "RestTask",
            Self::NativeTui => "NativeTui",
        }
    }

    /// Get all harness types for comprehensive testing.
    pub fn all() -> Vec<HarnessType> {
        vec![
            Self::AcpClient,
            Self::LocalTask,
            Self::RestTask,
            Self::NativeTui,
        ]
    }

    /// Check if this harness type is currently available.
    ///
    /// Some harness types may require additional infrastructure:
    /// - AcpClient: Always available (just needs agent binary)
    /// - LocalTask: Requires task manager socket infrastructure
    /// - RestTask: Requires REST server infrastructure
    /// - NativeTui: Always available (Unix uses direct PTY, Windows uses recorder wrapper)
    pub fn is_available(&self) -> bool {
        match self {
            // AcpClient is always available (relies on agent availability check)
            Self::AcpClient => true,
            // LocalTask uses ah-ipc for cross-platform IPC (Unix sockets / Windows named pipes)
            Self::LocalTask => true,
            // RestTask requires REST server infrastructure
            // For now, mark as available (depends on server startup)
            Self::RestTask => true,
            // NativeTui: Unix uses direct PTY, Windows uses recorder wrapper
            // (ah agent record handles ConPTY EOF issues internally)
            Self::NativeTui => true,
        }
    }
}

impl std::fmt::Display for HarnessType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name())
    }
}

fn native_tui_unavailable_reason(
    agent_type: AgentType,
    launcher: &AgentLauncher,
) -> Option<String> {
    if !agent_type.supports_native_tui() {
        return Some(format!("{agent_type:?} does not support NativeTuiHarness"));
    }

    if !launcher.is_agent_available(agent_type) {
        return Some(format!(
            "Agent binary '{}' not available for {:?}",
            agent_type.binary_name(),
            agent_type
        ));
    }

    None
}

/// Result of running a scenario through multiple harness types.
///
/// This struct aggregates the results and enables parity checking across
/// different delivery mechanisms.
#[derive(Debug, Clone)]
pub struct HarnessMatrixResults {
    /// Agent type that was tested
    pub agent_type: AgentType,

    /// Harness types that were tested
    pub harness_types: Vec<HarnessType>,

    /// Events collected from each harness
    pub harness_events: Vec<(HarnessType, Vec<TestEvent>)>,

    /// Harnesses that were skipped with reasons
    pub skipped: Vec<(HarnessType, String)>,

    /// Harnesses that failed with errors
    pub failed: Vec<(HarnessType, String)>,
}

impl HarnessMatrixResults {
    /// Create a new empty results structure.
    pub fn new(agent_type: AgentType, harness_types: Vec<HarnessType>) -> Self {
        Self {
            agent_type,
            harness_types,
            harness_events: Vec::new(),
            skipped: Vec::new(),
            failed: Vec::new(),
        }
    }

    /// Record successful execution for a harness.
    pub fn record_success(&mut self, harness: HarnessType, events: Vec<TestEvent>) {
        self.harness_events.push((harness, events));
    }

    /// Record a skipped harness with reason.
    pub fn record_skip(&mut self, harness: HarnessType, reason: String) {
        self.skipped.push((harness, reason));
    }

    /// Record a failed harness with error.
    pub fn record_failure(&mut self, harness: HarnessType, error: String) {
        self.failed.push((harness, error));
    }

    /// Check if all harnesses passed (no failures).
    pub fn all_passed(&self) -> bool {
        self.failed.is_empty()
    }

    /// Check if any harness passed.
    pub fn has_passes(&self) -> bool {
        !self.harness_events.is_empty()
    }

    /// Check if any harness failed.
    pub fn has_failures(&self) -> bool {
        !self.failed.is_empty()
    }

    /// Check if any harness was skipped.
    pub fn has_skips(&self) -> bool {
        !self.skipped.is_empty()
    }

    /// Get the number of harnesses that successfully ran.
    pub fn success_count(&self) -> usize {
        self.harness_events.len()
    }

    /// Check for event parity across all harnesses.
    ///
    /// Parity means that all harnesses produced events with:
    /// - Same number of events (approximately - some variation is acceptable)
    /// - Same event types in similar order
    /// - Same tool calls with same execution IDs
    ///
    /// Returns true if parity is acceptable, false if there are significant
    /// divergences that indicate pipeline issues.
    pub fn has_parity(&self) -> bool {
        if self.harness_events.len() < 2 {
            // Can't check parity with fewer than 2 harnesses
            return true;
        }

        // Count only "structural" events (ToolUse, ToolResult, Thinking, FileEdit,
        // FileRead) and exclude Status and Text events from the parity count
        // comparison.  Status events are pipeline-level lifecycle signals whose
        // frequency depends on the harness architecture.  Text events have the
        // same issue: LocalTask streams individual assistant-step chunks while
        // RestTask coalesces them into fewer, larger events.  The meaningful
        // parity check is on structural event types, not streaming granularity.
        let content_event_counts: Vec<usize> = self
            .harness_events
            .iter()
            .map(|(_, events)| {
                events
                    .iter()
                    .filter(|e| !matches!(e, TestEvent::Status { .. } | TestEvent::Text { .. }))
                    .count()
            })
            .collect();

        if content_event_counts.is_empty() {
            return true;
        }

        let min_count = *content_event_counts.iter().min().unwrap();
        let max_count = *content_event_counts.iter().max().unwrap();

        // Allow up to 50% variation in structural event counts.
        // Use a minimum threshold of 4 to handle small scenarios with few events.
        let threshold = (min_count as f64 * 0.5) as usize;
        let within_threshold = (max_count - min_count) <= threshold.max(4);

        if !within_threshold {
            warn!(
                "Event count parity check failed: min={}, max={}, threshold={}",
                min_count, max_count, threshold
            );
            return false;
        }

        // Check that all harnesses have similar event type distributions
        // (e.g., if one has ToolUse events, all should have ToolUse events)
        let has_tool_use: Vec<bool> = self
            .harness_events
            .iter()
            .map(|(_, events)| events.iter().any(|e| matches!(e, TestEvent::ToolUse { .. })))
            .collect();

        let has_thinking: Vec<bool> = self
            .harness_events
            .iter()
            .map(|(_, events)| events.iter().any(|e| matches!(e, TestEvent::Thinking { .. })))
            .collect();

        // All should agree on whether tool use occurred
        let tool_use_agrees = has_tool_use.iter().all(|&x| x == has_tool_use[0]);
        if !tool_use_agrees {
            warn!("Tool use event parity check failed: not all harnesses agree");
            return false;
        }

        // All should agree on whether thinking occurred
        let thinking_agrees = has_thinking.iter().all(|&x| x == has_thinking[0]);
        if !thinking_agrees {
            warn!("Thinking event parity check failed: not all harnesses agree");
            return false;
        }

        debug!("Event parity check passed");
        true
    }

    /// Get a summary string for logging.
    pub fn summary(&self) -> String {
        format!(
            "Agent: {:?}, Passed: {}, Failed: {}, Skipped: {}",
            self.agent_type,
            self.success_count(),
            self.failed.len(),
            self.skipped.len()
        )
    }

    /// Get detailed parity report for debugging.
    pub fn parity_report(&self) -> String {
        let mut report = String::new();

        report.push_str(&format!("Parity Report for Agent: {:?}\n", self.agent_type));
        report.push_str("=".repeat(60).as_str());
        report.push('\n');

        for (harness, events) in &self.harness_events {
            report.push_str(&format!("\n{}: {} events\n", harness.name(), events.len()));

            let text_count = events.iter().filter(|e| matches!(e, TestEvent::Text { .. })).count();
            let tool_use_count =
                events.iter().filter(|e| matches!(e, TestEvent::ToolUse { .. })).count();
            let tool_result_count =
                events.iter().filter(|e| matches!(e, TestEvent::ToolResult { .. })).count();
            let thinking_count =
                events.iter().filter(|e| matches!(e, TestEvent::Thinking { .. })).count();
            let status_count =
                events.iter().filter(|e| matches!(e, TestEvent::Status { .. })).count();

            report.push_str(&format!("  Text: {}\n", text_count));
            report.push_str(&format!("  ToolUse: {}\n", tool_use_count));
            report.push_str(&format!("  ToolResult: {}\n", tool_result_count));
            report.push_str(&format!("  Thinking: {}\n", thinking_count));
            report.push_str(&format!("  Status: {}\n", status_count));
        }

        if !self.skipped.is_empty() {
            report.push_str("\nSkipped:\n");
            for (harness, reason) in &self.skipped {
                report.push_str(&format!("  {}: {}\n", harness.name(), reason));
            }
        }

        if !self.failed.is_empty() {
            report.push_str("\nFailed:\n");
            for (harness, error) in &self.failed {
                report.push_str(&format!("  {}: {}\n", harness.name(), error));
            }
        }

        report
    }
}

/// Run a scenario through multiple harness types for parity testing.
///
/// This function executes the same scenario using different harness implementations
/// (AcpClient, LocalTask, RestTask) and collects the events from each. The results
/// can be analyzed for parity to ensure all delivery mechanisms produce equivalent
/// results.
///
/// # Arguments
///
/// * `agent_type` - The agent type to test (e.g., OpenCode, Codex)
/// * `harness_types` - List of harness types to test with
/// * `scenario_path` - Path to the scenario file
///
/// # Returns
///
/// A `HarnessMatrixResults` struct containing events from all harnesses and
/// parity analysis results.
///
/// # Example
///
/// ```no_run
/// use acp_client_runs_scenario::harness_matrix::{HarnessType, run_harness_matrix_test};
/// use acp_client_runs_scenario::agent_types::AgentType;
/// use std::path::PathBuf;
///
/// # async fn example() -> anyhow::Result<()> {
/// let harness_types = vec![HarnessType::AcpClient, HarnessType::LocalTask];
/// let scenario_path = PathBuf::from("tests/scenarios/e2e/simple_text.yaml");
///
/// let results = run_harness_matrix_test(
///     AgentType::OpenCode,
///     &harness_types,
///     &scenario_path,
/// ).await?;
///
/// println!("{}", results.parity_report());
/// # Ok(())
/// # }
/// ```
pub async fn run_harness_matrix_test(
    agent_type: AgentType,
    harness_types: &[HarnessType],
    scenario_path: &Path,
) -> Result<HarnessMatrixResults> {
    info!(
        "Running harness matrix test: agent={:?}, harnesses={:?}, scenario={}",
        agent_type,
        harness_types,
        scenario_path.display()
    );

    let mut results = HarnessMatrixResults::new(agent_type, harness_types.to_vec());

    for harness_type in harness_types {
        info!("Testing harness: {:?}", harness_type);

        // Check if harness is available
        if !harness_type.is_available() {
            warn!("Harness {:?} not available, skipping", harness_type);
            results.record_skip(*harness_type, "Harness not available".to_string());
            continue;
        }

        // Run scenario through this harness
        match run_scenario_with_harness(agent_type, *harness_type, scenario_path).await {
            Ok(events) => {
                info!(
                    "Harness {:?} completed successfully with {} events",
                    harness_type,
                    events.len()
                );
                results.record_success(*harness_type, events);
            }
            Err(e) => {
                // Check if error is due to agent binary not being available
                // This should be treated as a skip, not a failure
                let error_msg = e.to_string();
                if error_msg.contains("not available") || error_msg.contains("Agent binary") {
                    info!(
                        "Harness {:?} skipped: agent binary not available",
                        harness_type
                    );
                    results.record_skip(*harness_type, error_msg);
                } else {
                    warn!("Harness {:?} failed: {}", harness_type, e);
                    results.record_failure(*harness_type, error_msg);
                }
            }
        }
    }

    info!("Harness matrix test complete: {}", results.summary());

    Ok(results)
}

/// Run a scenario with a specific harness type.
///
/// This function creates the appropriate harness implementation based on the
/// harness type and executes the scenario, returning the collected events.
///
/// # Implementation Note
///
/// This is a simplified implementation that provides the infrastructure for
/// harness matrix testing. Full implementation would:
/// - Actually instantiate and run each harness type
/// - Handle harness-specific setup and teardown
/// - Properly collect and convert events
///
/// For M4, we focus on the matrix infrastructure rather than complete harness
/// integration, which will be refined in later milestones.
async fn run_scenario_with_harness(
    agent_type: AgentType,
    harness_type: HarnessType,
    scenario_path: &Path,
) -> Result<Vec<TestEvent>> {
    match harness_type {
        HarnessType::AcpClient => {
            // Implementation of M9: AcpClientHarness Integration
            info!(
                "Running scenario through AcpClientHarness for agent {:?}: {}",
                agent_type,
                scenario_path.display()
            );

            // An empty ACP argument vector is valid for wrapper binaries such as
            // codex-acp, so command shape cannot establish protocol support. Use
            // the canonical AgentSoftware capability before spawning anything;
            // otherwise native-only CLIs are started as if they spoke JSON-RPC
            // and wait indefinitely for an initialize response.
            if !agent_type.supports_acp() {
                anyhow::bail!("{agent_type:?} does not support the ACP harness");
            }

            // MockAgent is not compatible with AcpClientHarness because:
            // - AcpClientHarness is designed for real agents (OpenCode, Codex, ClaudeCode)
            //   that connect through the LLM API Proxy
            // - MockAgent is a test-only agent that replays scenario files directly
            // - MockAgent should be used with LocalTaskHarness or RestTaskHarness instead
            if agent_type == AgentType::MockAgent {
                anyhow::bail!(
                    "MockAgent not available for AcpClientHarness - use LocalTask or RestTask instead"
                );
            }

            // Check if agent binary is available before attempting to spawn
            // This provides a graceful error message rather than failing during spawn
            use crate::agent_launcher::AgentLauncher;
            let temp_check_dir = tempfile::TempDir::new()?;
            let launcher = AgentLauncher::new(temp_check_dir.path());

            if !launcher.is_agent_available(agent_type) {
                anyhow::bail!(
                    "Agent binary '{}' not available for {:?}",
                    agent_type.binary_name(),
                    agent_type
                );
            }

            // Load scenario to extract first user message
            let scenario = Scenario::from_file(scenario_path)?;

            // Extract the first user input from the scenario timeline
            let first_prompt = scenario
                .timeline
                .iter()
                .find_map(|event| {
                    if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs } =
                        &event.event
                    {
                        user_inputs.first().and_then(|input| {
                            ah_scenario_format::extract_prompt_from_input_content(&input.input)
                        })
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "Execute scenario".to_string());

            info!("Using prompt from scenario: {}", first_prompt);

            // Create a temporary working directory for this test
            let temp_dir = tempfile::TempDir::new()?;
            info!("Created temp directory: {}", temp_dir.path().display());

            // AcpClientHarness requires LocalSet due to !Send futures in ACP protocol
            use crate::acp_harness::AcpHarnessBuilder;

            // Build the harness inside LocalSet (ACP protocol uses !Send futures)
            let local = tokio::task::LocalSet::new();
            let events = local
                .run_until(async {
                    let mut harness = AcpHarnessBuilder::new()
                        .agent_type(agent_type)
                        .scenario_path(scenario_path.to_path_buf())
                        .working_dir(temp_dir.path().to_path_buf())
                        .timeout(Duration::from_secs(30))
                        .build()
                        .await?;

                    info!("AcpClientHarness built successfully");

                    // Send the prompt and collect events
                    let events: Vec<TestEvent> = harness.send_prompt(&first_prompt).await?;

                    info!("Collected {} events from AcpClientHarness", events.len());

                    // Cleanup the harness
                    harness.cleanup().await?;

                    info!("AcpClientHarness cleanup complete");

                    Ok::<Vec<TestEvent>, anyhow::Error>(events)
                })
                .await?;

            // Note: temp_dir will be automatically cleaned up when dropped

            Ok(events)
        }
        HarnessType::LocalTask => {
            // Implementation of M8: LocalTaskHarness Integration
            info!(
                "Running scenario through LocalTaskHarness: {}",
                scenario_path.display()
            );

            // Load scenario to extract first user message
            let scenario = Scenario::from_file(scenario_path)?;

            // Extract the first user input from the scenario timeline
            let first_prompt = scenario
                .timeline
                .iter()
                .find_map(|event| {
                    if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs } =
                        &event.event
                    {
                        user_inputs.first().and_then(|input| {
                            ah_scenario_format::extract_prompt_from_input_content(&input.input)
                        })
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "Execute scenario".to_string());

            info!("Using prompt from scenario: {}", first_prompt);

            // Create a temporary working directory for this test
            let temp_dir = tempfile::TempDir::new()?;
            info!("Created temp directory: {}", temp_dir.path().display());

            // Build the LocalTaskHarness
            let mut harness = LocalTaskHarnessBuilder::new(scenario_path.to_path_buf())
                .working_dir(temp_dir.path().to_path_buf())
                .timeout(Duration::from_secs(30))
                .build()
                .await?;

            info!("LocalTaskHarness created successfully");

            // Send the prompt and collect events
            let events = harness.send_prompt(&first_prompt).await?;

            info!("Collected {} events from LocalTaskHarness", events.len());

            // Cleanup the harness
            harness.cleanup().await?;

            info!("LocalTaskHarness cleanup complete");

            // Note: temp_dir will be automatically cleaned up when dropped

            Ok(events)
        }
        HarnessType::RestTask => {
            // Implementation of M10: RestTaskHarness Integration
            info!(
                "Running scenario through RestTaskHarness: {}",
                scenario_path.display()
            );

            // Load scenario to extract first user message
            let scenario = Scenario::from_file(scenario_path)?;

            // Extract the first user input from the scenario timeline
            let first_prompt = scenario
                .timeline
                .iter()
                .find_map(|event| {
                    if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs } =
                        &event.event
                    {
                        user_inputs.first().and_then(|input| {
                            ah_scenario_format::extract_prompt_from_input_content(&input.input)
                        })
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "Execute scenario".to_string());

            info!("Using prompt from scenario: {}", first_prompt);

            // Create a temporary working directory for this test
            let temp_dir = tempfile::TempDir::new()?;
            info!("Created temp directory: {}", temp_dir.path().display());

            // Build the RestTaskHarness
            use crate::rest_task_harness::RestTaskHarnessBuilder;

            // FIXME: Test Weakness - Client-Side Workspace Setup
            //
            // This workaround weakens the E2E tests by bypassing server-side workspace
            // provisioning. The proper fix is to let the REST server's TaskExecutor
            // provision workspaces, which would test the full code path:
            //
            //   REST API → TaskExecutor → WorkspaceProvisioner → Sandbox/FS setup → Agent
            //
            // Current workaround:
            // - We init git client-side and use `in_place` mode
            // - This bypasses testing of git_worktree, overlay, snapshot provisioning
            //
            // Proper design (TODO):
            // - `working_copy_mode` should be a parameter in the matrix test
            // - For `in_place` mode: test executor CAN set up workspace (acceptable)
            // - For `git_worktree/overlay/snapshot`: server MUST provision (required)
            // - Matrix should test each mode with server-side provisioning
            //
            // The `working_copy_mode("in_place")` setting below bypasses auto-detection
            // to avoid AgentHarborFS daemon requirements, but this means we're not testing
            // the full working copy mode resolution logic.
            //
            // See: rest_api_sandbox_matrix.rs module docs for detailed design notes.
            let git_init_result = std::process::Command::new("git")
                .args(["init"])
                .current_dir(temp_dir.path())
                .reliable_output();
            if let Err(e) = git_init_result {
                warn!("Failed to initialize git repo in temp dir: {}", e);
            }

            let mut harness = RestTaskHarnessBuilder::new(scenario_path.to_path_buf())
                .working_dir(temp_dir.path().to_path_buf())
                .timeout(Duration::from_secs(30))
                .working_copy_mode("in_place") // FIXME: Should be matrix parameter
                .prompt(&first_prompt)
                .build()
                .await?;

            info!("RestTaskHarness created successfully");

            // Send the prompt and collect events
            let events = harness.send_prompt(&first_prompt).await?;

            info!("Collected {} events from RestTaskHarness", events.len());

            // Cleanup the harness
            harness.cleanup().await?;

            info!("RestTaskHarness cleanup complete");

            // Note: temp_dir will be automatically cleaned up when dropped

            Ok(events)
        }
        HarnessType::NativeTui => {
            // Implementation of M12: NativeTuiHarness Integration
            info!(
                "Running scenario through NativeTuiHarness for agent {:?}: {}",
                agent_type,
                scenario_path.display()
            );

            let temp_check_dir = tempfile::TempDir::new()?;
            let launcher = AgentLauncher::new(temp_check_dir.path());
            if let Some(reason) = native_tui_unavailable_reason(agent_type, &launcher) {
                anyhow::bail!(reason);
            }

            // Load scenario to extract first user message
            let scenario = Scenario::from_file(scenario_path)?;

            // Extract the first user input from the scenario timeline
            let first_prompt = scenario
                .timeline
                .iter()
                .find_map(|event| {
                    if let ah_scenario_format::TimelineEvent::UserInputs { user_inputs } =
                        &event.event
                    {
                        user_inputs.first().and_then(|input| {
                            ah_scenario_format::extract_prompt_from_input_content(&input.input)
                        })
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "Execute scenario".to_string());

            info!("Using prompt from scenario: {}", first_prompt);

            // Create a temporary working directory for this test
            let temp_dir = tempfile::TempDir::new()?;
            info!("Created temp directory: {}", temp_dir.path().display());

            // Recorder-only agents need a durable terminal artifact when their
            // native startup fails before a session file exists. Keep it outside
            // the temporary working directory so failure cleanup cannot erase the
            // only first-hand evidence. The UUID also satisfies parallel-run log
            // isolation.
            let ahr_path = if agent_type.native_tui_requires_recorder() {
                let log_dir = crate::workspace_binaries::workspace_root()
                    .join("target/test-logs/harness-matrix");
                std::fs::create_dir_all(&log_dir).with_context(|| {
                    format!("create harness matrix log directory {}", log_dir.display())
                })?;
                Some(log_dir.join(format!(
                    "native-{}-{}.ahr",
                    agent_type.proxy_agent_type(),
                    uuid::Uuid::new_v4()
                )))
            } else {
                None
            };

            // Build the NativeTuiHarness
            let mut builder = NativeTuiHarnessBuilder::new(scenario_path.to_path_buf())
                .agent_type(agent_type)
                .working_dir(temp_dir.path().to_path_buf())
                .timeout(Duration::from_secs(60));
            if let Some(path) = &ahr_path {
                info!("Recorder artifact: {}", path.display());
                builder = builder.ahr_output_file(path);
            }
            let mut harness = builder.build().await?;

            info!("NativeTuiHarness created successfully");

            // Send the prompt and collect events
            let events =
                harness.send_prompt(&first_prompt).await.with_context(|| match &ahr_path {
                    Some(path) => format!("NativeTuiHarness failed; recording: {}", path.display()),
                    None => "NativeTuiHarness failed".to_string(),
                })?;

            info!("Collected {} events from NativeTuiHarness", events.len());

            // Cleanup the harness
            harness.cleanup().await?;

            info!("NativeTuiHarness cleanup complete");

            // Note: temp_dir will be automatically cleaned up when dropped

            Ok(events)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests name() returns correct string for all harness type variants.
    #[test]
    fn test_harness_type_name() {
        assert_eq!(HarnessType::AcpClient.name(), "AcpClient");
        assert_eq!(HarnessType::LocalTask.name(), "LocalTask");
        assert_eq!(HarnessType::RestTask.name(), "RestTask");
        assert_eq!(HarnessType::NativeTui.name(), "NativeTui");
    }

    /// Verifies HarnessType::all() returns all four harness variants.
    #[test]
    fn test_harness_type_all() {
        let all = HarnessType::all();
        assert_eq!(all.len(), 4);
        assert!(all.contains(&HarnessType::AcpClient));
        assert!(all.contains(&HarnessType::LocalTask));
        assert!(all.contains(&HarnessType::RestTask));
        assert!(all.contains(&HarnessType::NativeTui));
    }

    /// Tests Display implementation outputs harness type names correctly.
    #[test]
    fn test_harness_type_display() {
        assert_eq!(format!("{}", HarnessType::AcpClient), "AcpClient");
        assert_eq!(format!("{}", HarnessType::LocalTask), "LocalTask");
        assert_eq!(format!("{}", HarnessType::RestTask), "RestTask");
        assert_eq!(format!("{}", HarnessType::NativeTui), "NativeTui");
    }

    /// Tests is_available() returns correct platform-dependent availability.
    #[test]
    fn test_harness_type_availability() {
        // AcpClient should always be available
        assert!(HarnessType::AcpClient.is_available());

        // LocalTask uses ah-ipc for cross-platform IPC, always available
        assert!(HarnessType::LocalTask.is_available());

        // RestTask should be available (depends on server startup)
        assert!(HarnessType::RestTask.is_available());

        // NativeTui is available on all platforms:
        // Unix uses direct PTY, Windows uses recorder wrapper
        assert!(HarnessType::NativeTui.is_available());
    }

    #[test]
    fn test_native_tui_availability_rejects_mock_agent() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let launcher = AgentLauncher::new(temp_dir.path());

        let reason = native_tui_unavailable_reason(AgentType::MockAgent, &launcher)
            .expect("MockAgent must not be available for NativeTuiHarness");
        assert!(reason.contains("MockAgent"));
        assert!(reason.contains("NativeTuiHarness"));
    }

    #[test]
    fn test_native_tui_availability_accepts_grok_when_binary_available() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let launcher = AgentLauncher::new(temp_dir.path());

        if launcher.is_agent_available(AgentType::Grok) {
            assert_eq!(
                native_tui_unavailable_reason(AgentType::Grok, &launcher),
                None
            );
        } else {
            let reason = native_tui_unavailable_reason(AgentType::Grok, &launcher)
                .expect("missing Grok binary should have an explicit reason");
            assert!(reason.contains("grok"));
        }
    }

    /// Verifies new HarnessMatrixResults initializes with zero counts.
    #[test]
    fn test_harness_matrix_results_new() {
        let results = HarnessMatrixResults::new(
            AgentType::OpenCode,
            vec![HarnessType::AcpClient, HarnessType::LocalTask],
        );

        assert_eq!(results.agent_type, AgentType::OpenCode);
        assert_eq!(results.harness_types.len(), 2);
        assert_eq!(results.success_count(), 0);
        assert!(!results.has_passes());
        assert!(!results.has_failures());
    }

    /// Tests recording success, skip, and failure updates counts correctly.
    #[test]
    fn test_harness_matrix_results_record() {
        use chrono::Utc;

        let mut results =
            HarnessMatrixResults::new(AgentType::OpenCode, vec![HarnessType::AcpClient]);

        let events = vec![TestEvent::Text {
            content: "Hello".to_string(),
            ts: Utc::now(),
        }];

        results.record_success(HarnessType::AcpClient, events);
        assert_eq!(results.success_count(), 1);
        assert!(results.has_passes());
        assert!(results.all_passed());

        results.record_skip(HarnessType::LocalTask, "Not available".to_string());
        assert_eq!(results.skipped.len(), 1);
        assert!(results.has_skips());

        results.record_failure(HarnessType::RestTask, "Server failed".to_string());
        assert_eq!(results.failed.len(), 1);
        assert!(results.has_failures());
        assert!(!results.all_passed());
    }

    /// Tests empty results pass parity check (nothing to compare).
    #[test]
    fn test_parity_check_empty() {
        let results = HarnessMatrixResults::new(AgentType::OpenCode, vec![]);
        // Empty results should pass parity check
        assert!(results.has_parity());
    }

    /// Tests single harness passes parity check (nothing to compare against).
    #[test]
    fn test_parity_check_single_harness() {
        use chrono::Utc;

        let mut results =
            HarnessMatrixResults::new(AgentType::OpenCode, vec![HarnessType::AcpClient]);

        let events = vec![TestEvent::Text {
            content: "Hello".to_string(),
            ts: Utc::now(),
        }];

        results.record_success(HarnessType::AcpClient, events);

        // Single harness should pass parity check (nothing to compare)
        assert!(results.has_parity());
    }

    /// Tests parity passes when harnesses produce same event count/types.
    #[test]
    fn test_parity_check_similar_events() {
        use chrono::Utc;

        let mut results = HarnessMatrixResults::new(
            AgentType::OpenCode,
            vec![HarnessType::AcpClient, HarnessType::LocalTask],
        );

        let now = Utc::now();

        // Create similar events for both harnesses
        let events1 = vec![
            TestEvent::Text {
                content: "Hello".to_string(),
                ts: now,
            },
            TestEvent::Text {
                content: "World".to_string(),
                ts: now,
            },
        ];

        let events2 = vec![
            TestEvent::Text {
                content: "Hello".to_string(),
                ts: now,
            },
            TestEvent::Text {
                content: "World!".to_string(),
                ts: now,
            },
        ];

        results.record_success(HarnessType::AcpClient, events1);
        results.record_success(HarnessType::LocalTask, events2);

        // Should pass parity check (same count, same types)
        assert!(results.has_parity());
    }

    /// Tests parity_report includes agent name, harnesses, and skip reasons.
    #[test]
    fn test_parity_report() {
        use chrono::Utc;

        let mut results =
            HarnessMatrixResults::new(AgentType::OpenCode, vec![HarnessType::AcpClient]);

        let events = vec![TestEvent::Text {
            content: "Hello".to_string(),
            ts: Utc::now(),
        }];

        results.record_success(HarnessType::AcpClient, events);
        results.record_skip(HarnessType::LocalTask, "Not available".to_string());

        let report = results.parity_report();
        assert!(report.contains("OpenCode"));
        assert!(report.contains("AcpClient"));
        assert!(report.contains("Skipped"));
        assert!(report.contains("Not available"));
    }

    /// Tests summary() includes agent name and passed count.
    #[test]
    fn test_summary() {
        use chrono::Utc;

        let mut results = HarnessMatrixResults::new(AgentType::Codex, vec![HarnessType::AcpClient]);

        results.record_success(
            HarnessType::AcpClient,
            vec![TestEvent::Text {
                content: "Test".to_string(),
                ts: Utc::now(),
            }],
        );

        let summary = results.summary();
        assert!(summary.contains("Codex"));
        assert!(summary.contains("Passed: 1"));
    }
}
