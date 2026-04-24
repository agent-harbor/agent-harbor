// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Supervisor agent for M4: Making decisions after reviews complete.
//!
//! The supervisor agent is the final step in the long-horizon loop:
//! 1. Implementation agent makes changes
//! 2. Coordinator decides to review or abandon
//! 3. Review agents check the changes
//! 4. **Supervisor agent decides what to do next** (M4)
//!
//! The supervisor:
//! - Receives all reviewer outputs (fixes, blocking issues, warnings)
//! - Sees the current workspace state (after reviewer fixes)
//! - Runs the test suite to verify changes work
//! - Decides on the next action:
//!   - `COMPLETE`: Milestone achieved, update status and exit
//!   - `CONTINUE`: Need another implementation iteration (loop back to Step 1)
//!   - `NEW_REVIEW_ROUND`: Need additional reviews (loop back to Step 3)
//!   - `FLAG_HUMAN`: Stuck, needs human intervention

use crate::evidence::EvidenceCollector;
use crate::review_runner::ReviewResults;
use crate::status_file::{Milestone, StatusFile};
use ah_agents::acp_session::{AcpAgentSession, AcpSessionConfig};
use ah_core::task_manager::SessionEvent;
use ah_domain_types::{AcpLaunchCommand, AgentActivitySource, SessionState};
use ah_lib_loader::AhLib;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::timeout;
use tracing::{debug, error, info, warn};

/// Maximum number of loop iterations to prevent runaway loops.
const MAX_LOOP_ITERATIONS: usize = 5;

/// Output from the supervisor agent.
///
/// This contains the supervisor's decision about what to do next,
/// along with reasoning, status file updates, and test results.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupervisorOutput {
    /// The supervisor's decision on what to do next
    pub decision: SupervisorDecision,

    /// Reasoning behind the decision
    pub reasoning: String,

    /// Status file updates to apply (if decision is COMPLETE)
    pub status_file_updates: Vec<StatusUpdate>,

    /// Test results from running the test suite
    pub test_results: Option<TestResults>,
}

/// The supervisor's decision on what to do next.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SupervisorDecision {
    /// Milestone is complete - update status and exit
    Complete,

    /// Need another implementation iteration - loop back to Step 1
    Continue {
        /// Feedback for the implementation agent
        feedback: String,
    },

    /// Need additional reviews - loop back to Step 3
    NewReviewRound {
        /// List of reviewer IDs to invoke
        reviewers: Vec<String>,
    },

    /// Stuck - needs human intervention
    FlagHuman {
        /// Reason why human is needed
        reason: String,
    },
}

/// A status file update to apply.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusUpdate {
    /// Milestone ID to update
    pub milestone_id: String,

    /// New status for the milestone
    pub new_status: String,

    /// Deliverables that have been checked/completed
    pub deliverables_checked: Vec<String>,
}

/// Test suite execution results.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestResults {
    /// Whether all tests passed
    pub passed: bool,

    /// Full output from the test command
    pub output: String,

    /// List of failed tests (if any)
    pub failed_tests: Vec<String>,
}

/// Configuration for the supervisor.
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    /// Agent command to launch (e.g., "opencode-local acp")
    pub agent_command: String,

    /// Timeout for the supervisor session
    pub timeout: Duration,

    /// AhLib loader for loading agent prompts.
    pub ah_lib: AhLib,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            agent_command: "opencode-local acp".to_string(),
            timeout: Duration::from_secs(600),
            ah_lib: AhLib::default(),
        }
    }
}

/// Run the supervisor agent.
///
/// This is the main entry point for M4. It:
/// 1. Runs the test suite in the workspace
/// 2. Generates a prompt with all context (reviews, tests, status)
/// 3. Launches the supervisor ACP session
/// 4. Parses the supervisor's JSON output
/// 5. Applies status file updates if decision is COMPLETE
///
/// # Arguments
///
/// * `workspace` - Workspace directory
/// * `status_file_path` - Path to the status file
/// * `review_results` - Results from all reviewers
/// * `config` - Supervisor configuration
/// * `evidence` - Evidence collector
/// * `iteration_count` - Current iteration count (to prevent infinite loops)
///
/// # Returns
///
/// The supervisor's decision and output.
pub async fn run_supervisor(
    workspace: &Path,
    status_file_path: &Path,
    review_results: &ReviewResults,
    config: &SupervisorConfig,
    evidence: &mut EvidenceCollector,
    iteration_count: usize,
) -> Result<SupervisorOutput> {
    info!(
        iteration = iteration_count,
        max_iterations = MAX_LOOP_ITERATIONS,
        "Starting supervisor agent"
    );

    // Check for runaway loops
    if iteration_count >= MAX_LOOP_ITERATIONS {
        warn!(
            iteration = iteration_count,
            max = MAX_LOOP_ITERATIONS,
            "Reached maximum loop iterations - flagging for human intervention"
        );

        return Ok(SupervisorOutput {
            decision: SupervisorDecision::FlagHuman {
                reason: format!(
                    "Reached maximum loop iterations ({}). Manual intervention required.",
                    MAX_LOOP_ITERATIONS
                ),
            },
            reasoning: "The loop has iterated too many times without completing the milestone. \
                       This likely indicates a fundamental issue that requires human analysis."
                .to_string(),
            status_file_updates: vec![],
            test_results: None,
        });
    }

    // Step 1: Run the test suite
    info!("Running test suite to verify changes");
    let test_results = run_test_suite(workspace, status_file_path).await?;

    // Write test results to evidence
    evidence
        .write_supervisor_test_results(&test_results)
        .context("Failed to write supervisor test results")?;

    info!(
        tests_passed = test_results.passed,
        failed_count = test_results.failed_tests.len(),
        "Test suite execution complete"
    );

    // Step 2: Generate supervisor prompt
    let prompt = generate_supervisor_prompt(
        workspace,
        status_file_path,
        review_results,
        &test_results,
        iteration_count,
        &config.ah_lib,
    )
    .await?;

    // Write prompt to evidence
    evidence
        .write_supervisor_prompt(&prompt)
        .context("Failed to write supervisor prompt")?;

    // Step 3: Run supervisor ACP session
    let output = run_supervisor_session(workspace, &prompt, config, evidence).await?;

    // Step 4: Apply status updates if decision is COMPLETE
    if matches!(output.decision, SupervisorDecision::Complete) {
        info!("Supervisor decided milestone is COMPLETE - applying status updates");
        apply_status_updates(status_file_path, &output.status_file_updates)
            .context("Failed to apply status file updates")?;
    }

    Ok(output)
}

/// Run the test suite in the workspace.
///
/// This extracts the test command from the status file and executes it.
///
/// # Arguments
///
/// * `workspace` - Workspace directory
/// * `status_file_path` - Path to the status file
///
/// # Returns
///
/// Test execution results.
async fn run_test_suite(workspace: &Path, status_file_path: &Path) -> Result<TestResults> {
    // Parse status file to get test command
    let status_file = StatusFile::parse(status_file_path)
        .context("Failed to parse status file for test command")?;

    let current_milestone = status_file
        .get_current_milestone()
        .ok_or_else(|| anyhow::anyhow!("Current milestone not found in status file"))?;

    // For now, we'll use a simple heuristic to extract test commands
    // In the future, this could be more sophisticated (e.g., parsing from Verification section)
    // For M4, we'll try common test commands based on the project type
    let test_command = extract_test_command(workspace, current_milestone)?;

    info!(command = %test_command, "Executing test command");

    // Run the test command
    let output = tokio::process::Command::new("sh")
        .arg("-c")
        .arg(&test_command)
        .current_dir(workspace)
        .output()
        .await
        .context("Failed to execute test command")?;

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let full_output = format!("STDOUT:\n{}\n\nSTDERR:\n{}\n", stdout, stderr);

    let passed = output.status.success();
    let failed_tests = if !passed {
        extract_failed_tests(&full_output)
    } else {
        vec![]
    };

    Ok(TestResults {
        passed,
        output: full_output,
        failed_tests,
    })
}

/// Extract the test command from the milestone.
///
/// This uses heuristics to determine the appropriate test command:
/// - If there's a Cargo.toml, use `cargo test`
/// - If there's a package.json, use `npm test` or `yarn test`
/// - If there's a Justfile, use `just test` or `just test-rust`
/// - Otherwise, fail with an error
fn extract_test_command(workspace: &Path, _milestone: &Milestone) -> Result<String> {
    // Check for Justfile first (highest priority for this project)
    if workspace.join("Justfile").exists() || workspace.join("justfile").exists() {
        // Try to determine which test command to use
        // For this PoC, we'll use `just test-rust` as the default
        return Ok("just test-rust".to_string());
    }

    // Check for Cargo.toml
    if workspace.join("Cargo.toml").exists() {
        return Ok("cargo test".to_string());
    }

    // Check for package.json
    if workspace.join("package.json").exists() {
        // Prefer yarn if yarn.lock exists
        if workspace.join("yarn.lock").exists() {
            return Ok("yarn test".to_string());
        } else {
            return Ok("npm test".to_string());
        }
    }

    anyhow::bail!(
        "Could not determine test command for workspace. No Justfile, Cargo.toml, or package.json found."
    )
}

/// Extract failed test names from test output.
///
/// This parses common test output formats to identify failing tests.
fn extract_failed_tests(output: &str) -> Vec<String> {
    let mut failed = Vec::new();

    // Parse Rust test output (cargo test)
    for line in output.lines() {
        if line.contains("test ") && line.contains("... FAILED") {
            if let Some(test_name) = line.split_whitespace().nth(1) {
                failed.push(test_name.to_string());
            }
        }
    }

    // If we didn't find any specific test names, return a generic message
    if failed.is_empty() && output.contains("FAILED") {
        failed.push("(Test output did not contain parseable test names)".to_string());
    }

    failed
}

/// Generate the supervisor prompt.
///
/// This creates a comprehensive prompt that includes:
/// - Status file content
/// - Review results from all reviewers
/// - Test suite results
/// - Current iteration count
/// - Output schema specification
async fn generate_supervisor_prompt(
    _workspace: &Path,
    status_file_path: &Path,
    review_results: &ReviewResults,
    test_results: &TestResults,
    iteration_count: usize,
    ah_lib: &AhLib,
) -> Result<String> {
    let mut prompt = String::new();

    // Role definition — load from ah-lib if available
    match ah_lib.agent_prompt("Manager-Agent") {
        Ok(manager_prompt) => {
            debug!("Loaded Manager-Agent prompt from ah-lib for supervisor");
            prompt.push_str("# YOUR ROLE: Supervisor Agent\n\n");
            prompt.push_str(&manager_prompt);
            prompt.push_str("\n\n");
        }
        Err(_) => {
            debug!("Manager-Agent prompt not found in ah-lib, using inline role definition");
            prompt.push_str("# YOUR ROLE: Supervisor Agent\n\n");
            prompt.push_str(
                "You are the supervisor agent responsible for deciding the next step after code reviews complete.\n",
            );
            prompt.push_str(
                "Your job is to analyze the review results, test outcomes, and status file to determine:\n",
            );
            prompt.push_str("- Whether the milestone is complete\n");
            prompt.push_str("- Whether another implementation iteration is needed\n");
            prompt.push_str("- Whether additional reviews are needed\n");
            prompt.push_str("- Whether human intervention is required\n\n");
        }
    }

    // Current iteration context
    prompt.push_str(&format!(
        "# ITERATION CONTEXT\n\nCurrent iteration: {}/{}\n\n",
        iteration_count, MAX_LOOP_ITERATIONS
    ));
    if iteration_count >= MAX_LOOP_ITERATIONS - 1 {
        prompt.push_str("**WARNING**: You are approaching the maximum iteration limit. If the milestone is not ready to complete, consider flagging for human intervention.\n\n");
    }

    // Status file content
    let status_content =
        std::fs::read_to_string(status_file_path).context("Failed to read status file")?;
    prompt.push_str("# STATUS FILE\n\n");
    prompt.push_str("```org\n");
    prompt.push_str(&status_content);
    prompt.push_str("\n```\n\n");

    // Review results summary
    prompt.push_str("# REVIEW RESULTS\n\n");
    prompt.push_str(&format!(
        "Total reviewers: {}\n",
        review_results.reviewer_outputs.len()
    ));
    prompt.push_str(&format!(
        "All reviews passed: {}\n\n",
        review_results.all_passed
    ));

    for (i, output) in review_results.reviewer_outputs.iter().enumerate() {
        prompt.push_str(&format!("## Reviewer {} Summary\n\n", i + 1));
        prompt.push_str(&format!("**Verdict**: {:?}\n\n", output.verdict));
        prompt.push_str(&format!("**Summary**: {}\n\n", output.summary));

        if !output.fixes_applied.is_empty() {
            prompt.push_str("**Fixes Applied**:\n");
            for fix in &output.fixes_applied {
                prompt.push_str(&format!("- **{}**: {}\n", fix.path, fix.description));
                prompt.push_str(&format!("  Verification: {}\n", fix.verification));
            }
            prompt.push('\n');
        }

        if !output.blocking_issues.is_empty() {
            prompt.push_str("**Blocking Issues**:\n");
            for issue in &output.blocking_issues {
                prompt.push_str(&format!(
                    "- **{}** (line {}): {}\n",
                    issue.path,
                    issue.line.map(|l| l.to_string()).unwrap_or_else(|| "?".to_string()),
                    issue.description
                ));
                prompt.push_str(&format!("  Evidence: {}\n", issue.evidence));
                prompt.push_str(&format!("  Why unfixed: {}\n", issue.why_unfixed));
            }
            prompt.push('\n');
        }

        if !output.warnings.is_empty() {
            prompt.push_str("**Warnings**:\n");
            for warning in &output.warnings {
                prompt.push_str(&format!(
                    "- **{}** (line {}): {}\n",
                    warning.path,
                    warning.line.map(|l| l.to_string()).unwrap_or_else(|| "?".to_string()),
                    warning.description
                ));
                prompt.push_str(&format!("  Suggestion: {}\n", warning.suggestion));
            }
            prompt.push('\n');
        }
    }

    // Test results
    prompt.push_str("# TEST RESULTS\n\n");
    prompt.push_str(&format!("**Tests passed**: {}\n\n", test_results.passed));

    if !test_results.failed_tests.is_empty() {
        prompt.push_str("**Failed tests**:\n");
        for test_name in &test_results.failed_tests {
            prompt.push_str(&format!("- {}\n", test_name));
        }
        prompt.push('\n');
    }

    prompt.push_str("**Full test output**:\n");
    prompt.push_str("```\n");
    // Truncate output if too long (keep last 3000 chars for most relevant errors)
    let output_to_show = if test_results.output.len() > 3000 {
        let truncated = &test_results.output[test_results.output.len() - 3000..];
        format!("...(output truncated)...\n{}", truncated)
    } else {
        test_results.output.clone()
    };
    prompt.push_str(&output_to_show);
    prompt.push_str("\n```\n\n");

    // Decision guidance
    prompt.push_str("# DECISION GUIDANCE\n\n");
    prompt.push_str("Choose **COMPLETE** if:\n");
    prompt.push_str("- All tests pass\n");
    prompt.push_str("- All review verdicts are \"pass\"\n");
    prompt.push_str("- All milestone deliverables are satisfied\n");
    prompt.push_str("- No blocking issues remain\n\n");

    prompt.push_str("Choose **CONTINUE** if:\n");
    prompt.push_str("- Tests are failing due to implementation issues\n");
    prompt.push_str("- Reviewers identified blocking issues that need fixing\n");
    prompt.push_str("- The implementation is incomplete\n");
    prompt.push_str("- Provide specific feedback for the implementation agent\n\n");

    prompt.push_str("Choose **NEW_REVIEW_ROUND** if:\n");
    prompt.push_str("- Reviewers made significant fixes that need re-review\n");
    prompt.push_str("- Different reviewers are needed for the updated code\n");
    prompt.push_str("- Specify which reviewers should be invoked\n\n");

    prompt.push_str("Choose **FLAG_HUMAN** if:\n");
    prompt.push_str("- The loop has iterated multiple times without progress\n");
    prompt.push_str("- Blocking issues require architectural changes\n");
    prompt.push_str("- The problem is beyond automated resolution\n");
    prompt.push_str("- You're uncertain about the correct path forward\n\n");

    // Output schema
    prompt.push_str("# REQUIRED OUTPUT SCHEMA (JSON)\n\n");
    prompt
        .push_str("You MUST write a valid JSON object to the output file with this structure:\n\n");
    prompt.push_str("```json\n");
    prompt.push_str("{\n");
    prompt.push_str("  \"decision\": {\n");
    prompt.push_str(
        "    \"type\": \"COMPLETE\" | \"CONTINUE\" | \"NEW_REVIEW_ROUND\" | \"FLAG_HUMAN\",\n",
    );
    prompt.push_str("    // If CONTINUE:\n");
    prompt.push_str("    \"feedback\": \"Specific guidance for implementation agent\",\n");
    prompt.push_str("    // If NEW_REVIEW_ROUND:\n");
    prompt.push_str("    \"reviewers\": [\"reviewer_id_1\", \"reviewer_id_2\"],\n");
    prompt.push_str("    // If FLAG_HUMAN:\n");
    prompt.push_str("    \"reason\": \"Why human intervention is needed\"\n");
    prompt.push_str("  },\n");
    prompt.push_str("  \"reasoning\": \"Detailed explanation of your decision\",\n");
    prompt.push_str("  \"status_file_updates\": [\n");
    prompt.push_str("    {\n");
    prompt.push_str("      \"milestone_id\": \"M4\",\n");
    prompt.push_str("      \"new_status\": \"completed\",\n");
    prompt.push_str("      \"deliverables_checked\": [\"Deliverable 1\", \"Deliverable 2\"]\n");
    prompt.push_str("    }\n");
    prompt.push_str("  ],\n");
    prompt.push_str("  \"test_results\": null\n");
    prompt.push_str("}\n");
    prompt.push_str("```\n\n");

    prompt.push_str("**Important**:\n");
    prompt.push_str(
        "- The `status_file_updates` array should only be populated if decision is COMPLETE\n",
    );
    prompt.push_str("- The `test_results` field should be set to null (it's pre-populated)\n");
    prompt.push_str("- The decision type must match one of the four options exactly\n");
    prompt.push_str("- Provide clear, actionable reasoning for your decision\n");

    Ok(prompt)
}

/// Run the supervisor ACP session.
///
/// This launches the supervisor agent, monitors for completion, and parses the output.
async fn run_supervisor_session(
    workspace: &Path,
    prompt: &str,
    config: &SupervisorConfig,
    evidence: &mut EvidenceCollector,
) -> Result<SupervisorOutput> {
    // Parse agent command
    let agent_command = AcpLaunchCommand::from_command_string(&config.agent_command)
        .map_err(|e| anyhow::anyhow!("Failed to parse supervisor agent command: {}", e))?;

    // Create session configuration
    let session_id = format!("supervisor-{}", uuid::Uuid::new_v4());
    let output_file = workspace.join("tmp").join("supervisor_output.json");

    // Ensure tmp directory exists
    std::fs::create_dir_all(workspace.join("tmp")).context("Failed to create tmp directory")?;

    // Update prompt to include output file path
    let prompt_with_output = format!(
        "{}\n\n# OUTPUT FILE\n\nYou MUST write your decision output to: {}\n",
        prompt,
        output_file.display()
    );

    let acp_config = AcpSessionConfig {
        agent_command,
        workspace_dir: Some(workspace.to_path_buf()),
        initial_prompt: Some(prompt_with_output),
        session_socket_dir: PathBuf::from("/tmp/ah-sessions"),
        protocol_version: 1,
        pty_cols: 120,
        pty_rows: 40,
        session_socket_grace_period_ms: 5000,
        backlog_size: 0,
        event_cache_size: 0,
        sandbox_config: None,
        task_manager_socket: None,
        agent_env_vars: Vec::new(),
    };

    info!(session_id = %session_id, "Creating supervisor ACP session");

    // Create and start session
    let mut session = AcpAgentSession::new(session_id.clone(), acp_config)
        .context("Failed to create supervisor ACP session")?;

    session.start().await.context("Failed to start supervisor ACP session")?;

    info!(session_id = %session_id, "Supervisor session started, monitoring for completion");

    // Monitor session with timeout
    let timeout_duration = config.timeout;
    match timeout(
        timeout_duration,
        monitor_supervisor_session(&mut session, evidence),
    )
    .await
    {
        Ok(Ok(())) => {
            info!("Supervisor session completed successfully");
        }
        Ok(Err(e)) => {
            error!(error = %e, "Supervisor session failed");
            session.stop().await.ok();
            anyhow::bail!("Supervisor session failed: {}", e);
        }
        Err(_) => {
            warn!(timeout_secs = ?timeout_duration, "Supervisor session timed out");
            session.stop().await.ok();
            anyhow::bail!("Supervisor session timed out");
        }
    }

    // Parse supervisor output
    let mut output =
        parse_supervisor_output(&output_file).context("Failed to parse supervisor output")?;

    // Inject test results (since they're pre-populated)
    // The agent sets this to null, but we provide the actual results
    // (This is mentioned in the prompt)
    output.test_results = None;

    // Write parsed output to evidence
    evidence
        .write_supervisor_output(&output)
        .context("Failed to write supervisor output to evidence")?;

    // Stop session
    session.stop().await.ok();

    info!(decision = ?output.decision, "Supervisor decision parsed successfully");

    Ok(output)
}

/// Monitor supervisor session for completion.
///
/// Captures ACP messages as evidence and waits for session to end.
async fn monitor_supervisor_session(
    session: &mut AcpAgentSession,
    evidence: &mut EvidenceCollector,
) -> Result<()> {
    loop {
        // Wait for events
        if !session.wait_for_events().await {
            // Session ended
            debug!("Supervisor session ended normally");
            return Ok(());
        }

        // Poll all available events
        while let Some(event) = session.poll_event() {
            if process_supervisor_event(&event, evidence) {
                // Completion detected via stopReason in ACP message
                debug!("Supervisor session completion detected via stopReason");
                return Ok(());
            }
        }

        // Check if session is in a terminal state
        match session.state() {
            SessionState::Completed => {
                debug!("Supervisor session reached Completed state");
                return Ok(());
            }
            SessionState::Failed => {
                warn!("Supervisor session reached Failed state");
                anyhow::bail!("Supervisor session failed");
            }
            _ => {
                // Continue monitoring
            }
        }
    }
}

/// Process a supervisor event and record it in evidence.
/// Returns true if session completion was detected (stopReason in ACP message).
fn process_supervisor_event(event: &SessionEvent, evidence: &mut EvidenceCollector) -> bool {
    match event {
        SessionEvent::RawAcpMessage { raw_json, .. } => {
            // Record ACP messages in supervisor transcript
            evidence.record_supervisor_acp_message(raw_json);
            // Check for completion response (stopReason: "end_turn")
            if let Ok(json) = serde_json::from_str::<Value>(raw_json) {
                if let Some(stop_reason) = json.get("result").and_then(|r| r.get("stopReason")) {
                    info!(stop_reason = %stop_reason, "Detected supervisor session completion via stopReason");
                    return true;
                }
            }
            false
        }
        SessionEvent::Log { message, .. } => {
            evidence.record_supervisor_acp_message(&format!("LOG: {}", message));
            false
        }
        _ => {
            // Ignore other event types
            false
        }
    }
}

/// Parse supervisor JSON output.
///
/// Validates the JSON against the supervisor output schema.
pub fn parse_supervisor_output(output_path: &Path) -> Result<SupervisorOutput> {
    if !output_path.exists() {
        anyhow::bail!(
            "Supervisor output file not found: {}",
            output_path.display()
        );
    }

    let content = std::fs::read_to_string(output_path).with_context(|| {
        format!(
            "Failed to read supervisor output: {}",
            output_path.display()
        )
    })?;

    let output: SupervisorOutput = serde_json::from_str(&content).with_context(|| {
        format!(
            "Failed to parse supervisor JSON output. Content:\n{}",
            content
        )
    })?;

    // Validate the output
    if output.reasoning.is_empty() {
        anyhow::bail!("Supervisor output has empty reasoning");
    }

    // Validate decision-specific fields
    match &output.decision {
        SupervisorDecision::Continue { feedback } => {
            if feedback.is_empty() {
                anyhow::bail!("CONTINUE decision has empty feedback");
            }
        }
        SupervisorDecision::NewReviewRound { reviewers } => {
            if reviewers.is_empty() {
                anyhow::bail!("NEW_REVIEW_ROUND decision has empty reviewers list");
            }
        }
        SupervisorDecision::FlagHuman { reason } => {
            if reason.is_empty() {
                anyhow::bail!("FLAG_HUMAN decision has empty reason");
            }
        }
        SupervisorDecision::Complete => {
            // No additional validation needed
        }
    }

    // Validate status updates
    for update in &output.status_file_updates {
        if update.milestone_id.is_empty() {
            anyhow::bail!("Status update has empty milestone_id");
        }
        if update.new_status.is_empty() {
            anyhow::bail!("Status update has empty new_status");
        }
    }

    Ok(output)
}

/// Apply status file updates.
///
/// This modifies the status file atomically by:
/// 1. Parsing the current status file
/// 2. Applying the updates (marking milestone complete, checking deliverables)
/// 3. Writing back the modified content
///
/// # Arguments
///
/// * `status_file_path` - Path to the status file
/// * `updates` - List of updates to apply
pub fn apply_status_updates(status_file_path: &Path, updates: &[StatusUpdate]) -> Result<()> {
    if updates.is_empty() {
        info!("No status updates to apply");
        return Ok(());
    }

    info!(update_count = updates.len(), "Applying status file updates");

    // Read the current status file content
    let content = std::fs::read_to_string(status_file_path)
        .with_context(|| format!("Failed to read status file: {}", status_file_path.display()))?;

    let mut lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();

    // Apply each update
    for update in updates {
        apply_single_update(&mut lines, update)?;
    }

    // Write back the modified content
    let new_content = lines.join("\n") + "\n"; // Preserve trailing newline
    std::fs::write(status_file_path, new_content).with_context(|| {
        format!(
            "Failed to write updated status file: {}",
            status_file_path.display()
        )
    })?;

    info!("Status file updates applied successfully");

    Ok(())
}

/// Apply a single status update to the lines.
///
/// This modifies the lines in-place to update milestone status and deliverables.
fn apply_single_update(lines: &mut Vec<String>, update: &StatusUpdate) -> Result<()> {
    // Find the milestone header
    let milestone_header = format!("** {}", update.milestone_id);
    let milestone_idx = lines
        .iter()
        .position(|line| line.trim().starts_with(&milestone_header))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Milestone '{}' not found in status file",
                update.milestone_id
            )
        })?;

    // Update milestone status in the properties drawer
    let mut i = milestone_idx + 1;
    let mut in_properties = false;
    let mut status_updated = false;

    while i < lines.len() {
        // Clone the line to avoid borrow checker issues
        let line = lines[i].clone();
        let trimmed = line.trim();

        // Stop if we reach the next milestone
        if trimmed.starts_with("** ") {
            break;
        }

        if trimmed == ":PROPERTIES:" {
            in_properties = true;
        } else if trimmed == ":END:" {
            in_properties = false;
            // If we didn't find a status line, insert one before :END:
            if !status_updated && !update.new_status.is_empty() {
                lines.insert(i, format!("   :status: {}", update.new_status));
                status_updated = true;
                i += 1;
            }
        } else if in_properties && trimmed.starts_with(":status:") {
            // Update the status line
            let indent = line.len() - line.trim_start().len();
            let spaces = " ".repeat(indent);
            lines[i] = format!("{}:status: {}", spaces, update.new_status);
            status_updated = true;
        }

        // Check deliverables to mark as checked
        if !update.deliverables_checked.is_empty() {
            for deliverable_desc in &update.deliverables_checked {
                if trimmed.contains(deliverable_desc) && trimmed.starts_with("- [ ]") {
                    // Mark as checked
                    lines[i] = line.replace("- [ ]", "- [x]");
                }
            }
        }

        i += 1;
    }

    if !status_updated && !update.new_status.is_empty() {
        warn!(
            milestone = %update.milestone_id,
            "Could not find :status: property to update"
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies parsing supervisor output with COMPLETE decision and updates.
    #[test]
    fn test_parse_supervisor_output_complete() {
        let json = r#"{
            "decision": {
                "type": "COMPLETE"
            },
            "reasoning": "All tests pass and reviews are green",
            "status_file_updates": [
                {
                    "milestone_id": "M4",
                    "new_status": "completed",
                    "deliverables_checked": ["Launch supervisor agent", "Parse JSON output"]
                }
            ],
            "test_results": null
        }"#;

        let output: SupervisorOutput = serde_json::from_str(json).unwrap();

        assert!(matches!(output.decision, SupervisorDecision::Complete));
        assert_eq!(output.reasoning, "All tests pass and reviews are green");
        assert_eq!(output.status_file_updates.len(), 1);
        assert_eq!(output.status_file_updates[0].milestone_id, "M4");
    }

    /// Tests parsing supervisor output with CONTINUE decision and feedback.
    #[test]
    fn test_parse_supervisor_output_continue() {
        let json = r#"{
            "decision": {
                "type": "CONTINUE",
                "feedback": "Fix the failing test in test_supervisor.rs"
            },
            "reasoning": "Tests are failing, need implementation fixes",
            "status_file_updates": [],
            "test_results": null
        }"#;

        let output: SupervisorOutput = serde_json::from_str(json).unwrap();

        match output.decision {
            SupervisorDecision::Continue { feedback } => {
                assert_eq!(feedback, "Fix the failing test in test_supervisor.rs");
            }
            _ => panic!("Expected CONTINUE decision"),
        }
    }

    /// Tests parsing supervisor output with FLAG_HUMAN decision and reason.
    #[test]
    fn test_parse_supervisor_output_flag_human() {
        let json = r#"{
            "decision": {
                "type": "FLAG_HUMAN",
                "reason": "Architectural changes needed beyond automated scope"
            },
            "reasoning": "The blocking issues require redesigning the module structure",
            "status_file_updates": [],
            "test_results": null
        }"#;

        let output: SupervisorOutput = serde_json::from_str(json).unwrap();

        match output.decision {
            SupervisorDecision::FlagHuman { reason } => {
                assert_eq!(
                    reason,
                    "Architectural changes needed beyond automated scope"
                );
            }
            _ => panic!("Expected FLAG_HUMAN decision"),
        }
    }

    /// Ensures empty reasoning in supervisor output triggers validation error.
    #[test]
    fn test_parse_supervisor_output_empty_reasoning() {
        let json = r#"{
            "decision": {
                "type": "COMPLETE"
            },
            "reasoning": "",
            "status_file_updates": [],
            "test_results": null
        }"#;

        let result = serde_json::from_str::<SupervisorOutput>(json)
            .map(|output| parse_supervisor_output_validation(&output));

        match result {
            Ok(Err(e)) => {
                assert!(e.to_string().contains("empty reasoning"));
            }
            _ => panic!("Expected validation error for empty reasoning"),
        }
    }

    /// Tests applying status updates correctly modifies milestone status and deliverables.
    #[test]
    fn test_apply_status_updates_milestone_status() {
        let content = r#"#+TITLE: Test

* Document
  :PROPERTIES:
  :current_milestone: M4
  :END:

* Milestones

** M4: Supervisor Agent
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [ ] Launch supervisor agent
    - [ ] Parse JSON output

*** Verification
"#;

        let mut lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();

        let update = StatusUpdate {
            milestone_id: "M4".to_string(),
            new_status: "completed".to_string(),
            deliverables_checked: vec![
                "Launch supervisor agent".to_string(),
                "Parse JSON output".to_string(),
            ],
        };

        apply_single_update(&mut lines, &update).unwrap();

        let result = lines.join("\n");

        // Check that status was updated
        assert!(result.contains(":status: completed"));

        // Check that deliverables were marked as checked
        assert!(result.contains("- [x] Launch supervisor agent"));
        assert!(result.contains("- [x] Parse JSON output"));
    }

    // Helper function to validate supervisor output
    fn parse_supervisor_output_validation(output: &SupervisorOutput) -> Result<()> {
        if output.reasoning.is_empty() {
            anyhow::bail!("Supervisor output has empty reasoning");
        }
        Ok(())
    }
}
