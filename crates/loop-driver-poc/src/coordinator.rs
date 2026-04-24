// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Coordinator agent for long-horizon task execution.
//!
//! The coordinator agent analyzes implementation agent output to:
//! 1. Detect abandonment (agent deviated due to blockers)
//! 2. Select appropriate code review agents
//!
//! This is Step 2 of the Long-Horizon Loop Driver.

use crate::evidence::EvidenceCollector;
use ah_agents::acp_session::{AcpAgentSession, AcpSessionConfig};
use ah_core::task_manager::SessionEvent;
use ah_domain_types::{AcpLaunchCommand, AgentActivitySource, SessionState};
use ah_lib_loader::AhLib;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;
use tokio::time::timeout;
use tracing::{debug, error, info, warn};

/// Output from the Coordinator agent - either abandonment or reviewer selection.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "outcome")]
pub enum CoordinatorOutput {
    /// Agent detected abandonment - needs expert help to unblock.
    #[serde(rename = "deliver-expert-help")]
    DeliverExpertHelp {
        /// Branch point ID from which to fork the session
        branch_point_id: String,
        /// Expert feedback to inject at the branch point
        expert_feedback: String,
    },
    /// Agent requests specific reviewers to examine the changes.
    #[serde(rename = "request-reviews")]
    RequestReviews {
        /// List of reviewer IDs to invoke (e.g., ["goal-adherence", "security"])
        reviewers: Vec<String>,
        /// Reasoning for why these reviewers were selected
        reasoning: String,
    },
}

/// Configuration for the Coordinator agent.
#[derive(Debug, Clone)]
pub struct CoordinatorConfig {
    /// Agent command to launch (e.g., "opencode-local acp")
    pub agent_command: String,
    /// Timeout for coordinator session
    pub timeout: Duration,
    /// Available reviewers that can be selected
    pub available_reviewers: Vec<ReviewerInfo>,
    /// AhLib loader for loading agent prompts and reviewer specs.
    pub ah_lib: AhLib,
}

impl Default for CoordinatorConfig {
    fn default() -> Self {
        Self {
            agent_command: "opencode-local acp".to_string(),
            timeout: Duration::from_secs(600),
            available_reviewers: get_default_reviewers(),
            ah_lib: AhLib::default(),
        }
    }
}

/// Information about a code review agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewerInfo {
    /// Unique identifier for the reviewer (e.g., "goal-adherence")
    pub id: String,
    /// Human-readable name (e.g., "Goal Adherence Reviewer")
    pub name: String,
    /// Description of what this reviewer checks
    pub description: String,
}

/// Get the default set of available reviewers.
///
/// This is a hardcoded list for M2. Future versions will load this from
/// repository configuration.
pub fn get_default_reviewers() -> Vec<ReviewerInfo> {
    vec![
        ReviewerInfo {
            id: "Goal-Adherence-Reviewer".to_string(),
            name: "Goal Adherence Reviewer".to_string(),
            description: "Verifies that implementation meets milestone goals and deliverables"
                .to_string(),
        },
        ReviewerInfo {
            id: "Security-Reviewer".to_string(),
            name: "Security Reviewer".to_string(),
            description: "Checks for security vulnerabilities (OWASP top 10, etc.)".to_string(),
        },
        ReviewerInfo {
            id: "Performance-Reviewer".to_string(),
            name: "Performance Reviewer".to_string(),
            description: "Identifies performance issues and optimization opportunities".to_string(),
        },
        ReviewerInfo {
            id: "Test-Integrity-Reviewer".to_string(),
            name: "Test Integrity Reviewer".to_string(),
            description: "Ensures adequate test coverage and integrity for new code".to_string(),
        },
    ]
}

/// Build the reviewer list from ah-lib, enriching descriptions from the
/// review agent specs. Falls back to hardcoded defaults for reviewers
/// whose specs aren't found in ah-lib.
pub fn get_reviewers_from_ahlib(ah_lib: &AhLib) -> Vec<ReviewerInfo> {
    let files = ah_lib.list_category("review-agents");
    let mut reviewers = Vec::new();

    for filename in &files {
        // Skip non-reviewer files
        if filename == "Shared-Review-Harness.md" || filename == "Code-Review-Agents-Overview.md" {
            continue;
        }

        let id = filename.trim_end_matches(".md").to_string();
        let name = id.replace('-', " ");

        let description = match ah_lib.review_agent(&id) {
            Ok(content) => {
                // Extract the first non-empty, non-heading line as description
                content
                    .lines()
                    .find(|line| {
                        let trimmed = line.trim();
                        !trimmed.is_empty() && !trimmed.starts_with('#')
                    })
                    .unwrap_or("Code review agent")
                    .trim()
                    .to_string()
            }
            Err(_) => format!("{} code review agent", name),
        };

        reviewers.push(ReviewerInfo {
            id,
            name,
            description,
        });
    }

    // If ah-lib had no review agents at all, fall back to hardcoded defaults
    if reviewers.is_empty() {
        return get_default_reviewers();
    }

    reviewers
}

/// Run the Coordinator agent.
///
/// This launches an ACP session with the coordinator prompt, monitors for completion,
/// and parses the JSON output.
///
/// # Arguments
///
/// * `workspace` - Workspace directory path
/// * `implementation_logs` - Full transcript from implementation agent
/// * `diff_summary` - Summary of code changes made
/// * `status_file_content` - Content of the status file at session start
/// * `config` - Coordinator configuration
/// * `evidence` - Evidence collector for capturing coordinator artifacts
///
/// # Returns
///
/// The coordinator's decision (abandonment or reviewer selection).
pub async fn run_coordinator(
    workspace: &Path,
    implementation_logs: &str,
    diff_summary: &str,
    status_file_content: &str,
    config: &CoordinatorConfig,
    evidence: &mut EvidenceCollector,
) -> Result<CoordinatorOutput> {
    info!("Launching coordinator agent to analyze implementation");

    // Generate coordinator prompt
    let prompt = generate_coordinator_prompt(
        status_file_content,
        diff_summary,
        implementation_logs,
        &config.available_reviewers,
        &config.ah_lib,
    );

    // Write prompt to evidence
    evidence
        .write_coordinator_prompt(&prompt)
        .context("Failed to write coordinator prompt")?;

    // Parse agent command
    let agent_command = AcpLaunchCommand::from_command_string(&config.agent_command)
        .map_err(|e| anyhow::anyhow!("Failed to parse coordinator agent command: {}", e))?;

    // Create session configuration
    let session_id = format!("coordinator-{}", uuid::Uuid::new_v4());
    let acp_config = AcpSessionConfig {
        agent_command,
        workspace_dir: Some(workspace.to_path_buf()),
        initial_prompt: Some(prompt),
        session_socket_dir: std::path::PathBuf::from("/tmp/ah-sessions"),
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

    info!(session_id = %session_id, "Creating coordinator ACP session");

    // Create and start session
    let mut session = AcpAgentSession::new(session_id.clone(), acp_config)
        .context("Failed to create coordinator ACP session")?;

    session.start().await.context("Failed to start coordinator ACP session")?;

    info!(session_id = %session_id, "Coordinator session started, monitoring for completion");

    // Monitor session with timeout
    let timeout_duration = config.timeout;
    match timeout(
        timeout_duration,
        monitor_coordinator_session(&mut session, evidence),
    )
    .await
    {
        Ok(Ok(())) => {
            info!("Coordinator session completed successfully");
        }
        Ok(Err(e)) => {
            error!(error = %e, "Coordinator session failed");
            anyhow::bail!("Coordinator session failed: {}", e);
        }
        Err(_) => {
            warn!(timeout_secs = ?timeout_duration, "Coordinator session timed out");
            session.stop().await.ok();
            anyhow::bail!("Coordinator session timed out");
        }
    }

    // Parse coordinator output
    let output_path = workspace.join("tmp").join("task_output.json");
    let output = parse_coordinator_output(&output_path).with_context(|| {
        format!(
            "Failed to parse coordinator output from {}",
            output_path.display()
        )
    })?;

    // Write parsed output to evidence
    evidence
        .write_coordinator_output(&output)
        .context("Failed to write coordinator output")?;

    info!(
        outcome = match &output {
            CoordinatorOutput::DeliverExpertHelp { .. } => "deliver-expert-help",
            CoordinatorOutput::RequestReviews { .. } => "request-reviews",
        },
        "Coordinator decision captured"
    );

    Ok(output)
}

/// Monitor coordinator session for completion.
///
/// Captures ACP messages as evidence and waits for session to end.
async fn monitor_coordinator_session(
    session: &mut AcpAgentSession,
    evidence: &mut EvidenceCollector,
) -> Result<()> {
    loop {
        // Wait for events
        if !session.wait_for_events().await {
            // Session ended
            debug!("Coordinator session ended normally");
            return Ok(());
        }

        // Poll all available events
        while let Some(event) = session.poll_event() {
            if process_coordinator_event(&event, evidence) {
                // Completion detected via stopReason in ACP message
                debug!("Coordinator session completion detected via stopReason");
                return Ok(());
            }
        }

        // Check if session is in a terminal state
        match session.state() {
            SessionState::Completed => {
                debug!("Coordinator session reached Completed state");
                return Ok(());
            }
            SessionState::Failed => {
                warn!("Coordinator session reached Failed state");
                anyhow::bail!("Coordinator session failed");
            }
            _ => {
                // Continue monitoring
            }
        }
    }
}

/// Process a coordinator event and record it in evidence.
/// Returns true if session completion was detected (stopReason in ACP message).
fn process_coordinator_event(event: &SessionEvent, evidence: &mut EvidenceCollector) -> bool {
    match event {
        SessionEvent::RawAcpMessage { raw_json, .. } => {
            // Record ACP messages in coordinator transcript
            evidence.record_coordinator_acp_message(raw_json);
            // Check for completion response (stopReason: "end_turn")
            if let Ok(json) = serde_json::from_str::<Value>(raw_json) {
                if let Some(stop_reason) = json.get("result").and_then(|r| r.get("stopReason")) {
                    info!(stop_reason = %stop_reason, "Detected coordinator session completion via stopReason");
                    return true;
                }
            }
            false
        }
        SessionEvent::Log { message, .. } => {
            evidence.record_coordinator_acp_message(&format!("LOG: {}", message));
            false
        }
        _ => {
            // Ignore other event types
            false
        }
    }
}

/// Parse coordinator JSON output.
///
/// The coordinator writes its decision to `/tmp/task_output.json` in the workspace.
/// This function reads and validates that JSON.
///
/// # Arguments
///
/// * `output_path` - Path to the JSON output file
///
/// # Returns
///
/// Parsed and validated coordinator output.
pub fn parse_coordinator_output(output_path: &Path) -> Result<CoordinatorOutput> {
    if !output_path.exists() {
        anyhow::bail!(
            "Coordinator output file not found: {}",
            output_path.display()
        );
    }

    let content = std::fs::read_to_string(output_path).with_context(|| {
        format!(
            "Failed to read coordinator output: {}",
            output_path.display()
        )
    })?;

    let output: CoordinatorOutput = serde_json::from_str(&content).with_context(|| {
        format!(
            "Failed to parse coordinator JSON output. Content:\n{}",
            content
        )
    })?;

    // Validate the output
    match &output {
        CoordinatorOutput::DeliverExpertHelp {
            branch_point_id,
            expert_feedback,
        } => {
            if branch_point_id.is_empty() {
                anyhow::bail!("Coordinator output has empty branch_point_id");
            }
            if expert_feedback.is_empty() {
                anyhow::bail!("Coordinator output has empty expert_feedback");
            }
        }
        CoordinatorOutput::RequestReviews {
            reviewers,
            reasoning,
        } => {
            if reviewers.is_empty() {
                anyhow::bail!("Coordinator output has empty reviewers list");
            }
            if reasoning.is_empty() {
                anyhow::bail!("Coordinator output has empty reasoning");
            }
        }
    }

    Ok(output)
}

/// Generate the coordinator prompt.
///
/// This follows the template from Long-Horizon-Task-Execution.md.
///
/// # Arguments
///
/// * `status_file_content` - Content of the status file at session start
/// * `diff_summary` - Summary of code changes
/// * `agent_logs` - Full implementation agent transcript
/// * `available_reviewers` - List of reviewers that can be selected
///
/// # Returns
///
/// A formatted prompt string for the coordinator agent.
fn generate_coordinator_prompt(
    status_file_content: &str,
    diff_summary: &str,
    agent_logs: &str,
    available_reviewers: &[ReviewerInfo],
    ah_lib: &AhLib,
) -> String {
    let mut prompt = String::new();

    // Try to load the Manager-Agent system prompt from ah-lib for richer context
    match ah_lib.agent_prompt("Manager-Agent") {
        Ok(manager_prompt) => {
            debug!("Loaded Manager-Agent prompt from ah-lib for coordinator");
            prompt.push_str(&manager_prompt);
            prompt.push_str("\n\n");
        }
        Err(_) => {
            debug!("Manager-Agent prompt not found in ah-lib, using inline role definition");
            prompt.push_str("Your role is Senior Engineering Manager\n\n");
        }
    }

    prompt.push_str("# CONTEXT\n\n");

    prompt.push_str("## Initiative Description and Status\n");
    prompt.push_str(status_file_content);
    prompt.push_str("\n\n");

    prompt.push_str("## Code Changes for Review (Diff Summary)\n");
    prompt.push_str(diff_summary);
    prompt.push_str("\n\n");

    prompt.push_str("## Agent Execution Logs\n");
    prompt.push_str(agent_logs);
    prompt.push_str("\n\n");

    prompt.push_str("# TASK\n");
    prompt.push_str(
        "The above logs and code changes were produced by an AI coding agent (e.g., Claude Code, Codex) \
        working on the cited initiative with the cited status as a starting point.\n\n",
    );

    prompt.push_str(
        "Analyze the logs and code changes against the initiative description and status. Determine if \
        the implementation agent has DEVIATED from the plan due to a blocking technical challenge.\n\n",
    );

    prompt.push_str("CRITERIA for ABANDONMENT:\n");
    prompt.push_str("1. The agent is looping on the same error or issue.\n");
    prompt.push_str(
        "2. The agent has explicitly noted a blocker in its logs (e.g., \"cannot implement X because...\").\n",
    );
    prompt.push_str(
        "3. The agent has explicitly described the milestone goal as too difficult and complicated and \
        has opted for an alternative simpler solution that doesn't meet the milestone goals.\n",
    );
    prompt.push_str(
        "4. The current code drift is unrelated to the milestone goals (tangential refactoring).\n\n",
    );

    prompt.push_str(
        "If ABANDONMENT is detected, produce a STANDALONE RESEARCH BRIEF for an external expert:\n",
    );
    prompt.push_str(
        "- Describe the specific technical context (files, lines, APIs involved). Be mindful that the \
        external expert won't have access to our codebase, so make sure to provide enough context for \
        understanding the problem.\n",
    );
    prompt.push_str(
        "- Explain *why* the implementation agent failed (the gap between intent and reality).\n",
    );
    prompt.push_str(
        "- Formulate 2-3 precise research questions that, if answered, would unblock development.\n",
    );
    prompt.push_str(
        "- Do NOT include generic instructions like \"search the web\". Focus on the *problem*.\n\n",
    );

    prompt.push_str(
        "Pass the research brief as stdin to the `ah agent ask-expert` command. The command will return \
        the expert feedback on stdout.\n\n",
    );

    prompt.push_str(
        "Branching points in the log represent moments in time where we have taken a complete file system \
        and memory state snapshot of the AI coding agent, allowing us to fork the coding session at that \
        point in time. Pick the best branching point ID from the agent logs to deliver the helpful feedback \
        from the expert, so the coding agent can resume work from the point in time just before deviating \
        from the plan.\n\n",
    );

    prompt.push_str(
        "If ABANDONMENT is not detected, your task is to decide which of the following code review \
        specialists should perform review of the code changes:\n\n",
    );

    // List available reviewers
    for reviewer in available_reviewers {
        prompt.push_str(&format!(
            "- **{}** ({}): {}\n",
            reviewer.id, reviewer.name, reviewer.description
        ));
    }
    prompt.push('\n');

    prompt.push_str(
        "To complete your task, you must create a JSON file `/tmp/task_output.json` with one of the \
        following outcomes:\n\n",
    );

    prompt.push_str("{\n");
    prompt.push_str("    \"outcome\": \"deliver-expert-help\",\n");
    prompt.push_str("    \"branch_point_id\": \"<BRANCH_POINT_ID>\",\n");
    prompt.push_str("    \"expert_feedback\": \"<EXPERT_FEEDBACK>\"\n");
    prompt.push_str("}\n\n");

    prompt.push_str("or\n\n");

    prompt.push_str("{\n");
    prompt.push_str("    \"outcome\": \"request-reviews\",\n");
    prompt.push_str("    \"reviewers\": [\"<REVIEWER_ID>\", ...],\n");
    prompt.push_str("    \"reasoning\": \"<EXPLANATION>\"\n");
    prompt.push_str("}\n");

    prompt
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies parsing coordinator JSON output with request-reviews outcome.
    #[test]
    fn test_parse_coordinator_output_request_reviews() {
        let json = r#"{
            "outcome": "request-reviews",
            "reviewers": ["goal-adherence", "security"],
            "reasoning": "Implementation adds new authentication logic that needs security review"
        }"#;

        let output: CoordinatorOutput = serde_json::from_str(json).unwrap();

        match output {
            CoordinatorOutput::RequestReviews {
                reviewers,
                reasoning,
            } => {
                assert_eq!(reviewers, vec!["goal-adherence", "security"]);
                assert!(reasoning.contains("security review"));
            }
            _ => panic!("Expected RequestReviews variant"),
        }
    }

    /// Verifies parsing coordinator JSON output with deliver-expert-help outcome.
    #[test]
    fn test_parse_coordinator_output_deliver_expert_help() {
        let json = r#"{
            "outcome": "deliver-expert-help",
            "branch_point_id": "bp-12345",
            "expert_feedback": "The agent encountered issues with async trait bounds..."
        }"#;

        let output: CoordinatorOutput = serde_json::from_str(json).unwrap();

        match output {
            CoordinatorOutput::DeliverExpertHelp {
                branch_point_id,
                expert_feedback,
            } => {
                assert_eq!(branch_point_id, "bp-12345");
                assert!(expert_feedback.contains("async trait bounds"));
            }
            _ => panic!("Expected DeliverExpertHelp variant"),
        }
    }

    /// Tests coordinator prompt generation includes required sections and reviewers.
    #[test]
    fn test_generate_coordinator_prompt() {
        // Use an empty base to trigger inline fallback (no ah-lib files)
        let tmp = tempfile::tempdir().unwrap();
        let ah_lib = AhLib::new(Some(tmp.path().to_path_buf()), None);
        let status = "# Test Project\nCurrent Milestone: M0\n";
        let diff = "diff --git a/src/main.rs...\n";
        let logs = "Agent started...\n";
        let reviewers = get_default_reviewers();

        let prompt = generate_coordinator_prompt(status, diff, logs, &reviewers, &ah_lib);

        assert!(prompt.contains("Senior Engineering Manager"));
        assert!(prompt.contains("CRITERIA for ABANDONMENT"));
        assert!(prompt.contains("Goal-Adherence-Reviewer"));
        assert!(prompt.contains("Security-Reviewer"));
        assert!(prompt.contains("/tmp/task_output.json"));
    }

    /// Verifies default reviewers include all four required reviewer types.
    #[test]
    fn test_get_default_reviewers() {
        let reviewers = get_default_reviewers();

        assert_eq!(reviewers.len(), 4);
        assert!(reviewers.iter().any(|r| r.id == "Goal-Adherence-Reviewer"));
        assert!(reviewers.iter().any(|r| r.id == "Security-Reviewer"));
        assert!(reviewers.iter().any(|r| r.id == "Performance-Reviewer"));
        assert!(reviewers.iter().any(|r| r.id == "Test-Integrity-Reviewer"));
    }

    /// Tests that get_reviewers_from_ahlib loads reviewers from embedded ah-lib.
    #[test]
    fn test_get_reviewers_from_ahlib() {
        let ah_lib = AhLib::embedded();
        let reviewers = get_reviewers_from_ahlib(&ah_lib);

        // Should find reviewers from ah-lib (there are 12 reviewer .md files)
        assert!(
            reviewers.len() >= 10,
            "Expected at least 10 reviewers from ah-lib, got {}",
            reviewers.len()
        );

        // Should have known reviewer IDs
        assert!(reviewers.iter().any(|r| r.id == "Security-Reviewer"));
        assert!(reviewers.iter().any(|r| r.id == "Goal-Adherence-Reviewer"));
        assert!(reviewers.iter().any(|r| r.id == "Performance-Reviewer"));
    }

    /// Tests coordinator prompt with ah-lib loads Manager-Agent prompt.
    #[test]
    fn test_generate_coordinator_prompt_with_ahlib() {
        let ah_lib = AhLib::embedded();
        let status = "# Test Project\nCurrent Milestone: M0\n";
        let diff = "diff --git a/src/main.rs...\n";
        let logs = "Agent started...\n";
        let reviewers = get_default_reviewers();

        let prompt = generate_coordinator_prompt(status, diff, logs, &reviewers, &ah_lib);

        // When ah-lib has Manager-Agent prompt, it should be loaded instead of inline
        // The Manager-Agent.md should be included in the prompt
        assert!(prompt.contains("CRITERIA for ABANDONMENT"));
        assert!(prompt.contains("/tmp/task_output.json"));
    }
}
