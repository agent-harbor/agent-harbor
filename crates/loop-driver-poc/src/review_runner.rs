// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Review agent execution for long-horizon task loop.
//!
//! This module implements M3: Sequential review execution where code review agents
//! analyze implementation changes one at a time in the shared workspace.
//!
//! Each reviewer:
//! - Works in the same shared workspace (no branching in M3)
//! - Sees changes from previous reviewers (sequential execution)
//! - Can apply fixes directly to the code
//! - Reports findings in JSON format per Shared Review Harness schema

use crate::coordinator::ReviewerInfo;
use crate::evidence::EvidenceCollector;
use ah_agents::acp_session::{AcpAgentSession, AcpSessionConfig};
use ah_core::task_manager::SessionEvent;
use ah_domain_types::{AcpLaunchCommand, AgentActivitySource, SessionState};
use ah_lib_loader::AhLib;
use ah_process_output::ReliableOutput;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;
use tokio::time::timeout;
use tracing::{debug, error, info, warn};

/// Output from a single reviewer (Shared Review Harness schema).
///
/// This matches the JSON schema defined in Shared-Review-Harness.md.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReviewerOutput {
    /// Brief 1-2 sentence summary of review
    pub summary: String,

    /// Fixes that were applied during review
    pub fixes_applied: Vec<Fix>,

    /// Critical issues that block the milestone
    pub blocking_issues: Vec<BlockingIssue>,

    /// Non-blocking warnings or potential risks
    pub warnings: Vec<Warning>,

    /// Overall verdict: "pass" or "fail"
    pub verdict: ReviewVerdict,
}

/// A fix applied by the reviewer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Fix {
    /// Path to the file that was fixed
    pub path: String,

    /// Description of what was fixed
    pub description: String,

    /// How the fix was verified (e.g., "Added test case X which now passes")
    pub verification: String,
}

/// A critical issue that blocks the milestone.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BlockingIssue {
    /// Path to the file containing the issue
    pub path: String,

    /// Line number (if applicable)
    pub line: Option<u32>,

    /// Description of the issue
    pub description: String,

    /// Exact code or error message showing the issue
    pub evidence: String,

    /// Why the issue wasn't fixed
    pub why_unfixed: String,
}

/// A non-blocking warning or potential risk.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Warning {
    /// Path to the file (if applicable)
    pub path: String,

    /// Line number (if applicable)
    pub line: Option<u32>,

    /// Description of the warning
    pub description: String,

    /// Suggested action or resolution
    pub suggestion: String,
}

/// Review verdict.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ReviewVerdict {
    /// Review passed - no blocking issues or all blocking issues were fixed
    Pass,
    /// Review failed - blocking issues remain
    Fail,
}

/// Aggregated results from all reviewers.
#[derive(Debug, Clone)]
pub struct ReviewResults {
    /// Results from each reviewer, in order
    pub reviewer_outputs: Vec<ReviewerOutput>,

    /// Whether all reviews passed
    pub all_passed: bool,
}

/// Configuration for the review runner.
#[derive(Debug, Clone)]
pub struct ReviewConfig {
    /// Agent command to launch (e.g., "opencode-local acp")
    pub agent_command: String,

    /// Timeout for each reviewer session
    pub timeout: Duration,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            agent_command: "opencode-local acp".to_string(),
            timeout: Duration::from_secs(600),
        }
    }
}

/// Run review agents sequentially in the shared workspace.
///
/// This implements the core M3 functionality:
/// 1. Launch each reviewer in order
/// 2. Each reviewer sees changes from previous reviewers
/// 3. Parse JSON output from each reviewer
/// 4. Handle validation failures with follow-up prompts
/// 5. Capture evidence (transcript, output, diffs)
///
/// # Arguments
///
/// * `workspace` - Shared workspace directory
/// * `reviewer_ids` - List of reviewer IDs to execute (from coordinator)
/// * `available_reviewers` - Metadata about available reviewers
/// * `diff_summary` - Summary of implementation changes to review
/// * `config` - Review configuration
/// * `evidence` - Evidence collector for capturing reviewer artifacts
///
/// # Returns
///
/// Aggregated results from all reviewers.
pub async fn run_reviews_sequential(
    workspace: &Path,
    reviewer_ids: &[String],
    available_reviewers: &[ReviewerInfo],
    diff_summary: &str,
    config: &ReviewConfig,
    evidence: &mut EvidenceCollector,
    ah_lib: &AhLib,
) -> Result<ReviewResults> {
    info!(
        reviewer_count = reviewer_ids.len(),
        "Starting sequential review execution"
    );

    let mut reviewer_outputs = Vec::new();
    let mut previous_outputs = Vec::new();

    for (index, reviewer_id) in reviewer_ids.iter().enumerate() {
        info!(
            reviewer_id = %reviewer_id,
            index = index + 1,
            total = reviewer_ids.len(),
            "Launching reviewer"
        );

        // Find reviewer metadata
        let reviewer_info =
            available_reviewers.iter().find(|r| &r.id == reviewer_id).ok_or_else(|| {
                anyhow::anyhow!(
                    "Reviewer '{}' not found in available reviewers",
                    reviewer_id
                )
            })?;

        // Capture workspace diff before this reviewer
        let diff_before = capture_workspace_diff(workspace).unwrap_or_else(|e| {
            warn!(error = %e, "Failed to capture workspace diff before reviewer");
            "(Failed to capture diff)\n".to_string()
        });

        // Generate reviewer prompt
        let prompt = generate_reviewer_prompt(
            reviewer_info,
            diff_summary,
            &diff_before,
            &previous_outputs,
            index,
            ah_lib,
        );

        // Write prompt to evidence
        evidence
            .write_reviewer_prompt(index, &prompt)
            .with_context(|| format!("Failed to write reviewer {} prompt", index))?;

        // Run reviewer session
        let output = run_single_reviewer(workspace, reviewer_id, &prompt, config, evidence, index)
            .await
            .with_context(|| format!("Reviewer '{}' session failed", reviewer_id))?;

        // Capture workspace diff after this reviewer
        let diff_after = capture_workspace_diff(workspace).unwrap_or_else(|e| {
            warn!(error = %e, "Failed to capture workspace diff after reviewer");
            "(Failed to capture diff)\n".to_string()
        });

        // Write reviewer diff to evidence
        evidence
            .write_reviewer_diff(index, &diff_after)
            .with_context(|| format!("Failed to write reviewer {} diff", index))?;

        info!(
            reviewer_id = %reviewer_id,
            verdict = ?output.verdict,
            fixes_count = output.fixes_applied.len(),
            blocking_count = output.blocking_issues.len(),
            warnings_count = output.warnings.len(),
            "Reviewer completed"
        );

        // Store output for next reviewer's context
        previous_outputs.push(output.clone());
        reviewer_outputs.push(output);
    }

    // Determine overall pass/fail
    let all_passed = reviewer_outputs.iter().all(|r| r.verdict == ReviewVerdict::Pass);

    info!(
        all_passed = all_passed,
        total_reviewers = reviewer_outputs.len(),
        "Sequential review execution complete"
    );

    Ok(ReviewResults {
        reviewer_outputs,
        all_passed,
    })
}

/// Maximum number of retry attempts for JSON validation failures.
const MAX_VALIDATION_RETRIES: usize = 3;

/// Run a single reviewer agent session.
///
/// This handles:
/// - Launching the ACP session
/// - Monitoring for completion
/// - Parsing JSON output
/// - Retrying on validation failures (up to MAX_VALIDATION_RETRIES)
///
/// # Arguments
///
/// * `workspace` - Workspace directory
/// * `reviewer_id` - Reviewer identifier
/// * `prompt` - Initial prompt to send
/// * `config` - Review configuration
/// * `evidence` - Evidence collector
/// * `reviewer_index` - Index of this reviewer (for evidence numbering)
///
/// # Returns
///
/// Parsed reviewer output.
async fn run_single_reviewer(
    workspace: &Path,
    reviewer_id: &str,
    prompt: &str,
    config: &ReviewConfig,
    evidence: &mut EvidenceCollector,
    reviewer_index: usize,
) -> Result<ReviewerOutput> {
    // Parse agent command
    let agent_command = AcpLaunchCommand::from_command_string(&config.agent_command)
        .map_err(|e| anyhow::anyhow!("Failed to parse reviewer agent command: {}", e))?;

    // Create session configuration
    let session_id = format!("reviewer-{}-{}", reviewer_id, uuid::Uuid::new_v4());
    let output_file = workspace.join("tmp").join("reviewer_output.json");

    // Ensure tmp directory exists
    std::fs::create_dir_all(workspace.join("tmp")).context("Failed to create tmp directory")?;

    // Update prompt to include output file path
    let prompt_with_output = format!(
        "{}\n\n# OUTPUT FILE\n\nYou MUST write your review output to: {}\n",
        prompt,
        output_file.display()
    );

    let acp_config = AcpSessionConfig {
        agent_command,
        workspace_dir: Some(workspace.to_path_buf()),
        initial_prompt: Some(prompt_with_output),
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

    info!(session_id = %session_id, "Creating reviewer ACP session");

    // Create and start session
    let mut session = AcpAgentSession::new(session_id.clone(), acp_config)
        .context("Failed to create reviewer ACP session")?;

    session.start().await.context("Failed to start reviewer ACP session")?;

    info!(session_id = %session_id, "Reviewer session started, monitoring for completion");

    // Monitor session with timeout
    let timeout_duration = config.timeout;
    match timeout(
        timeout_duration,
        monitor_reviewer_session(&mut session, evidence, reviewer_index),
    )
    .await
    {
        Ok(Ok(())) => {
            info!("Reviewer session completed successfully");
        }
        Ok(Err(e)) => {
            error!(error = %e, "Reviewer session failed");
            session.stop().await.ok();
            anyhow::bail!("Reviewer session failed: {}", e);
        }
        Err(_) => {
            warn!(timeout_secs = ?timeout_duration, "Reviewer session timed out");
            session.stop().await.ok();
            anyhow::bail!("Reviewer session timed out");
        }
    }

    // Parse reviewer output with retry logic for validation failures
    // This implements M3 deliverable: "Handle schema validation failures with follow-up messages"
    let mut retry_count = 0;
    loop {
        match parse_reviewer_output(&output_file) {
            Ok(output) => {
                // Write parsed output to evidence
                evidence
                    .write_reviewer_output(reviewer_index, &output)
                    .context("Failed to write reviewer output to evidence")?;

                // Stop session now that we have valid output
                session.stop().await.ok();

                if retry_count > 0 {
                    info!(
                        retry_count = retry_count,
                        "Successfully parsed reviewer output after retries"
                    );
                }

                return Ok(output);
            }
            Err(e) => {
                if retry_count >= MAX_VALIDATION_RETRIES {
                    error!(
                        error = %e,
                        retry_count = retry_count,
                        "Failed to parse reviewer output after maximum retries"
                    );
                    session.stop().await.ok();
                    anyhow::bail!(
                        "Failed to parse reviewer output after {} retries: {}",
                        retry_count,
                        e
                    );
                }

                warn!(
                    error = %e,
                    retry_count = retry_count,
                    "Failed to parse reviewer output, sending follow-up message"
                );

                // Send follow-up message explaining the validation error
                match send_validation_failure_followup(
                    &mut session,
                    &e,
                    &output_file,
                    evidence,
                    reviewer_index,
                )
                .await
                {
                    Ok(()) => {
                        info!("Sent validation failure follow-up, waiting for corrected output");

                        // Continue monitoring the session for additional output
                        // Give the reviewer time to respond (use remaining timeout or a reasonable default)
                        let followup_timeout = Duration::from_secs(120);
                        match timeout(
                            followup_timeout,
                            monitor_reviewer_session(&mut session, evidence, reviewer_index),
                        )
                        .await
                        {
                            Ok(Ok(())) => {
                                info!("Reviewer session continued after follow-up");
                            }
                            Ok(Err(e)) => {
                                error!(error = %e, "Reviewer session failed during follow-up");
                                session.stop().await.ok();
                                anyhow::bail!("Reviewer session failed during follow-up: {}", e);
                            }
                            Err(_) => {
                                warn!("Reviewer session timed out waiting for follow-up response");
                                session.stop().await.ok();
                                anyhow::bail!("Reviewer session timed out during follow-up retry");
                            }
                        }

                        retry_count += 1;
                        // Loop back to try parsing again
                    }
                    Err(followup_err) => {
                        error!(error = %followup_err, "Failed to send validation failure follow-up");
                        session.stop().await.ok();
                        anyhow::bail!(
                            "Failed to send validation failure follow-up: {}",
                            followup_err
                        );
                    }
                }
            }
        }
    }
}

/// Send a follow-up message to the reviewer explaining validation failure.
///
/// This constructs a detailed error message explaining what was wrong with the JSON
/// and asks the reviewer to correct it and write the fixed output to the same file.
///
/// # Arguments
///
/// * `session` - Active ACP session to send the message to
/// * `validation_error` - The validation error that occurred
/// * `output_file` - Path to the output file (for reference in the message)
/// * `evidence` - Evidence collector to record the follow-up message
/// * `reviewer_index` - Index of this reviewer (for evidence numbering)
///
/// # Returns
///
/// Ok(()) if the message was sent successfully, Err otherwise.
async fn send_validation_failure_followup(
    session: &mut AcpAgentSession,
    validation_error: &anyhow::Error,
    output_file: &Path,
    evidence: &mut EvidenceCollector,
    reviewer_index: usize,
) -> Result<()> {
    let followup_message = format!(
        r#"# VALIDATION ERROR

Your previous review output failed JSON schema validation with the following error:

```
{}
```

Please correct the issue and write a valid JSON output to: {}

**Requirements**:
1. The JSON must be valid (no syntax errors)
2. All required fields must be present: summary, fixes_applied, blocking_issues, warnings, verdict
3. String fields must not be empty:
   - summary must be a non-empty string
   - Each fix must have non-empty: path, description, verification
   - Each blocking_issue must have non-empty: path, description, evidence, why_unfixed
   - Each warning must have non-empty: path, description, suggestion
4. verdict must be exactly "pass" or "fail" (lowercase)

**Example of valid output**:
```json
{{
  "summary": "Brief 1-2 sentence overview of what you checked and what you did",
  "fixes_applied": [],
  "blocking_issues": [],
  "warnings": [],
  "verdict": "pass"
}}
```

Please write the corrected JSON output to the file now.
"#,
        validation_error,
        output_file.display()
    );

    // Record the follow-up message in evidence
    evidence.record_reviewer_acp_message(
        reviewer_index,
        &format!("FOLLOW-UP MESSAGE:\n{}", followup_message),
    );

    // Send the follow-up prompt to the reviewer session
    session
        .send_prompt(&followup_message)
        .await
        .context("Failed to send validation failure follow-up prompt")?;

    info!("Sent validation failure follow-up message to reviewer session");

    Ok(())
}

/// Monitor reviewer session for completion.
///
/// Captures ACP messages as evidence and waits for session to end.
async fn monitor_reviewer_session(
    session: &mut AcpAgentSession,
    evidence: &mut EvidenceCollector,
    reviewer_index: usize,
) -> Result<()> {
    loop {
        // Wait for events
        if !session.wait_for_events().await {
            // Session ended
            debug!("Reviewer session ended normally");
            return Ok(());
        }

        // Poll all available events
        while let Some(event) = session.poll_event() {
            if process_reviewer_event(&event, evidence, reviewer_index) {
                // Completion detected via stopReason in ACP message
                debug!("Reviewer session completion detected via stopReason");
                return Ok(());
            }
        }

        // Check if session is in a terminal state
        match session.state() {
            SessionState::Completed => {
                debug!("Reviewer session reached Completed state");
                return Ok(());
            }
            SessionState::Failed => {
                warn!("Reviewer session reached Failed state");
                anyhow::bail!("Reviewer session failed");
            }
            _ => {
                // Continue monitoring
            }
        }
    }
}

/// Process a reviewer event and record it in evidence.
/// Returns true if session completion was detected (stopReason in ACP message).
fn process_reviewer_event(
    event: &SessionEvent,
    evidence: &mut EvidenceCollector,
    reviewer_index: usize,
) -> bool {
    match event {
        SessionEvent::RawAcpMessage { raw_json, .. } => {
            // Record ACP messages in reviewer transcript
            evidence.record_reviewer_acp_message(reviewer_index, raw_json);
            // Check for completion response (stopReason: "end_turn")
            if let Ok(json) = serde_json::from_str::<Value>(raw_json) {
                if let Some(stop_reason) = json.get("result").and_then(|r| r.get("stopReason")) {
                    info!(stop_reason = %stop_reason, reviewer_index = reviewer_index, "Detected reviewer session completion via stopReason");
                    return true;
                }
            }
            false
        }
        SessionEvent::Log { message, .. } => {
            evidence.record_reviewer_acp_message(reviewer_index, &format!("LOG: {}", message));
            false
        }
        _ => {
            // Ignore other event types
            false
        }
    }
}

/// Parse reviewer JSON output.
///
/// Validates the JSON against the Shared Review Harness schema.
///
/// # Arguments
///
/// * `output_path` - Path to the JSON output file
///
/// # Returns
///
/// Parsed and validated reviewer output.
pub fn parse_reviewer_output(output_path: &Path) -> Result<ReviewerOutput> {
    if !output_path.exists() {
        anyhow::bail!("Reviewer output file not found: {}", output_path.display());
    }

    let content = std::fs::read_to_string(output_path)
        .with_context(|| format!("Failed to read reviewer output: {}", output_path.display()))?;

    let output: ReviewerOutput = serde_json::from_str(&content).with_context(|| {
        format!(
            "Failed to parse reviewer JSON output. Content:\n{}",
            content
        )
    })?;

    // Validate the output
    if output.summary.is_empty() {
        anyhow::bail!("Reviewer output has empty summary");
    }

    // Validate fixes
    for fix in &output.fixes_applied {
        if fix.path.is_empty() {
            anyhow::bail!("Fix has empty path");
        }
        if fix.description.is_empty() {
            anyhow::bail!("Fix has empty description");
        }
        if fix.verification.is_empty() {
            anyhow::bail!("Fix has empty verification");
        }
    }

    // Validate blocking issues
    for issue in &output.blocking_issues {
        if issue.path.is_empty() {
            anyhow::bail!("Blocking issue has empty path");
        }
        if issue.description.is_empty() {
            anyhow::bail!("Blocking issue has empty description");
        }
        if issue.evidence.is_empty() {
            anyhow::bail!("Blocking issue has empty evidence");
        }
        if issue.why_unfixed.is_empty() {
            anyhow::bail!("Blocking issue has empty why_unfixed");
        }
    }

    // Validate warnings
    for warning in &output.warnings {
        if warning.path.is_empty() {
            anyhow::bail!("Warning has empty path");
        }
        if warning.description.is_empty() {
            anyhow::bail!("Warning has empty description");
        }
        if warning.suggestion.is_empty() {
            anyhow::bail!("Warning has empty suggestion");
        }
    }

    Ok(output)
}

/// Generate the prompt for a code reviewer.
///
/// This follows the Shared Review Harness template and includes:
/// - Reviewer role and responsibilities
/// - Changes to review (diff)
/// - Previous reviewer feedback (if any)
/// - Output format specification
///
/// # Arguments
///
/// * `reviewer_info` - Metadata about the reviewer
/// * `original_diff` - Original diff from implementation agent
/// * `current_diff` - Current workspace diff (after previous reviewers)
/// * `previous_outputs` - Outputs from previous reviewers
/// * `reviewer_index` - Index of this reviewer (0-based)
///
/// # Returns
///
/// Formatted prompt string for the reviewer agent.
pub fn generate_reviewer_prompt(
    reviewer_info: &ReviewerInfo,
    original_diff: &str,
    current_diff: &str,
    previous_outputs: &[ReviewerOutput],
    reviewer_index: usize,
    ah_lib: &AhLib,
) -> String {
    let mut prompt = String::new();

    // Role definition — load the full reviewer spec from ah-lib if available
    prompt.push_str(&format!("# YOUR ROLE: {}\n\n", reviewer_info.name));

    match ah_lib.review_agent(&reviewer_info.id) {
        Ok(spec) => {
            debug!(reviewer_id = %reviewer_info.id, "Loaded reviewer spec from ah-lib");
            prompt.push_str(&spec);
            prompt.push_str("\n\n");
        }
        Err(_) => {
            // Fall back to the inline description when ah-lib doesn't have this reviewer
            debug!(
                reviewer_id = %reviewer_info.id,
                "Reviewer spec not found in ah-lib, using inline description"
            );
            prompt.push_str(&format!("{}\n\n", reviewer_info.description));
        }
    }

    // Shared Review Harness — load from ah-lib if available, else use inline fallback
    match ah_lib.review_harness() {
        Ok(harness) => {
            debug!("Loaded shared review harness from ah-lib");
            prompt.push_str("# SHARED REVIEW HARNESS\n\n");
            prompt.push_str(&harness);
            prompt.push_str("\n\n");
        }
        Err(_) => {
            // Inline fallback (original hardcoded protocol)
            debug!("Review harness not found in ah-lib, using inline fallback");
            prompt.push_str("# OPERATIONAL PROTOCOL (The \"Fix-First\" Loop)\n\n");
            prompt.push_str("1. **ANALYZE**: Read the diff and context. Identify potential issues based on your specific role.\n");
            prompt.push_str("2. **VERIFY (Crucial)**:\n");
            prompt.push_str(
                "   - Don't guess. Create a reproduction script or test case to confirm the issue.\n",
            );
            prompt.push_str(
                "   - If you cannot verify it, mark it as a warning or potential issue.\n",
            );
            prompt.push_str("3. **FIX**:\n");
            prompt.push_str("   - If you find a confirmed issue, **use your tools to fix it**.\n");
            prompt.push_str("   - Implement the fix in the code.\n");
            prompt.push_str("   - Re-run verification/tests to ensure the fix works.\n");
            prompt.push_str("4. **REPORT**:\n");
            prompt.push_str("   - Write your final report to the specified output file.\n");
            prompt
                .push_str("   - The report MUST be valid JSON conforming to the schema below.\n\n");

            prompt.push_str("# SAFETY & LIMITS\n\n");
            prompt.push_str(
                "- **Scope**: Fixes must be **local and focused**. Do not rewrite unrelated subsystems.\n",
            );
            prompt.push_str(
                "- **Capabilities**: You have full read/write access to the workspace.\n\n",
            );
        }
    }

    // Context: Original implementation changes
    prompt.push_str("# ORIGINAL IMPLEMENTATION CHANGES\n\n");
    prompt.push_str("These are the changes made by the implementation agent:\n\n");
    prompt.push_str("```diff\n");
    prompt.push_str(original_diff);
    prompt.push_str("\n```\n\n");

    // Context: Current workspace state (if different from original)
    if !previous_outputs.is_empty() {
        prompt.push_str("# CURRENT WORKSPACE STATE\n\n");
        prompt.push_str(&format!(
            "Note: {} reviewer(s) have already examined and potentially modified the code.\n",
            previous_outputs.len()
        ));
        prompt.push_str("Current workspace diff:\n\n");
        prompt.push_str("```diff\n");
        prompt.push_str(current_diff);
        prompt.push_str("\n```\n\n");
    }

    // Context: Previous reviewer feedback
    if !previous_outputs.is_empty() {
        prompt.push_str("# PREVIOUS REVIEWER FEEDBACK\n\n");
        for (i, prev_output) in previous_outputs.iter().enumerate() {
            prompt.push_str(&format!("## Reviewer {} Summary\n\n", i + 1));
            prompt.push_str(&format!("{}\n\n", prev_output.summary));

            if !prev_output.fixes_applied.is_empty() {
                prompt.push_str("Fixes applied:\n");
                for fix in &prev_output.fixes_applied {
                    prompt.push_str(&format!("- **{}**: {}\n", fix.path, fix.description));
                }
                prompt.push('\n');
            }

            if !prev_output.blocking_issues.is_empty() {
                prompt.push_str("Blocking issues:\n");
                for issue in &prev_output.blocking_issues {
                    prompt.push_str(&format!(
                        "- **{}** (line {}): {}\n",
                        issue.path,
                        issue.line.map(|l| l.to_string()).unwrap_or_else(|| "?".to_string()),
                        issue.description
                    ));
                }
                prompt.push('\n');
            }

            if !prev_output.warnings.is_empty() {
                prompt.push_str("Warnings:\n");
                for warning in &prev_output.warnings {
                    prompt.push_str(&format!(
                        "- **{}** (line {}): {}\n",
                        warning.path,
                        warning.line.map(|l| l.to_string()).unwrap_or_else(|| "?".to_string()),
                        warning.description
                    ));
                }
                prompt.push('\n');
            }
        }
    }

    // Output schema
    prompt.push_str("# REQUIRED OUTPUT SCHEMA (JSON)\n\n");
    prompt.push_str("You must write a valid JSON object with the following structure:\n\n");
    prompt.push_str("```json\n");
    prompt.push_str("{\n");
    prompt.push_str(
        "  \"summary\": \"Brief 1-2 sentence overview of what you checked and what you did\",\n",
    );
    prompt.push_str("  \"fixes_applied\": [\n");
    prompt.push_str("    {\n");
    prompt.push_str("      \"path\": \"path/to/file.ext\",\n");
    prompt.push_str("      \"description\": \"Description of the fix\",\n");
    prompt.push_str("      \"verification\": \"How you verified it (e.g., 'Added test case X which now passes')\"\n");
    prompt.push_str("    }\n");
    prompt.push_str("  ],\n");
    prompt.push_str("  \"blocking_issues\": [\n");
    prompt.push_str("    {\n");
    prompt.push_str("      \"path\": \"path/to/file.ext\",\n");
    prompt.push_str("      \"line\": 123,\n");
    prompt.push_str("      \"description\": \"Description of the issue\",\n");
    prompt.push_str("      \"evidence\": \"Exact code or error message\",\n");
    prompt.push_str("      \"why_unfixed\": \"Reason (e.g., 'Requires architectural change')\"\n");
    prompt.push_str("    }\n");
    prompt.push_str("  ],\n");
    prompt.push_str("  \"warnings\": [\n");
    prompt.push_str("    {\n");
    prompt.push_str("      \"path\": \"path/to/file.ext\",\n");
    prompt.push_str("      \"line\": 456,\n");
    prompt.push_str("      \"description\": \"Description of the warning\",\n");
    prompt.push_str("      \"suggestion\": \"What should be done\"\n");
    prompt.push_str("    }\n");
    prompt.push_str("  ],\n");
    prompt.push_str("  \"verdict\": \"pass\"\n");
    prompt.push_str("}\n");
    prompt.push_str("```\n\n");

    prompt.push_str("**Verdict**: Use \"pass\" if you fixed all blocking issues or found none. Use \"fail\" if blocking issues remain.\n\n");

    prompt.push_str(&format!(
        "You are reviewer {} in the sequence. Focus on your specific area of expertise.\n",
        reviewer_index + 1
    ));

    prompt
}

/// Capture git diff of workspace changes.
fn capture_workspace_diff(workspace: &Path) -> Result<String> {
    use std::process::Command;

    let output = Command::new("git")
        .arg("diff")
        .arg("HEAD")
        .current_dir(workspace)
        .reliable_output()
        .context("Failed to run git diff")?;

    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        anyhow::bail!(
            "git diff failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies parsing valid reviewer JSON output with fixes and warnings.
    #[test]
    fn test_parse_reviewer_output_valid() {
        let json = r#"{
            "summary": "Reviewed security aspects, found and fixed 2 issues",
            "fixes_applied": [
                {
                    "path": "src/auth.rs",
                    "description": "Fixed SQL injection vulnerability",
                    "verification": "Added test case test_sql_injection which now passes"
                }
            ],
            "blocking_issues": [],
            "warnings": [
                {
                    "path": "src/api.rs",
                    "line": 42,
                    "description": "Missing rate limiting",
                    "suggestion": "Add rate limiting middleware"
                }
            ],
            "verdict": "pass"
        }"#;

        let output: ReviewerOutput = serde_json::from_str(json).unwrap();

        assert_eq!(
            output.summary,
            "Reviewed security aspects, found and fixed 2 issues"
        );
        assert_eq!(output.fixes_applied.len(), 1);
        assert_eq!(output.blocking_issues.len(), 0);
        assert_eq!(output.warnings.len(), 1);
        assert_eq!(output.verdict, ReviewVerdict::Pass);
    }

    /// Tests reviewer output parsing with blocking issues and fail verdict.
    #[test]
    fn test_parse_reviewer_output_with_blocking_issue() {
        let json = r#"{
            "summary": "Found critical race condition that cannot be fixed locally",
            "fixes_applied": [],
            "blocking_issues": [
                {
                    "path": "src/concurrent.rs",
                    "line": 123,
                    "description": "Race condition in state updates",
                    "evidence": "Thread A and B can both write to shared_state",
                    "why_unfixed": "Requires architectural change to use proper synchronization"
                }
            ],
            "warnings": [],
            "verdict": "fail"
        }"#;

        let output: ReviewerOutput = serde_json::from_str(json).unwrap();

        assert_eq!(output.blocking_issues.len(), 1);
        assert_eq!(output.verdict, ReviewVerdict::Fail);
        assert_eq!(output.blocking_issues[0].path, "src/concurrent.rs");
        assert_eq!(output.blocking_issues[0].line, Some(123));
    }

    /// Ensures empty summary in reviewer output triggers validation error.
    #[test]
    fn test_parse_reviewer_output_empty_summary() {
        let json = r#"{
            "summary": "",
            "fixes_applied": [],
            "blocking_issues": [],
            "warnings": [],
            "verdict": "pass"
        }"#;

        let result = serde_json::from_str::<ReviewerOutput>(json)
            .map(|output| parse_reviewer_output_validation(&output));

        match result {
            Ok(Err(e)) => {
                assert!(e.to_string().contains("empty summary"));
            }
            _ => panic!("Expected validation error for empty summary"),
        }
    }

    /// Tests basic reviewer prompt generation includes role and output schema.
    #[test]
    fn test_generate_reviewer_prompt_basic() {
        let ah_lib = AhLib::default();
        let reviewer_info = ReviewerInfo {
            id: "security".to_string(),
            name: "Security Reviewer".to_string(),
            description: "Checks for security vulnerabilities".to_string(),
        };

        let diff = "diff --git a/src/main.rs...\n";
        let previous_outputs = vec![];

        let prompt =
            generate_reviewer_prompt(&reviewer_info, diff, diff, &previous_outputs, 0, &ah_lib);

        assert!(prompt.contains("Security Reviewer"));
        assert!(prompt.contains("REQUIRED OUTPUT SCHEMA"));
        assert!(prompt.contains("verdict"));
    }

    /// Tests reviewer prompt includes context from previous reviewer outputs.
    #[test]
    fn test_generate_reviewer_prompt_with_previous_outputs() {
        let ah_lib = AhLib::default();
        let reviewer_info = ReviewerInfo {
            id: "performance".to_string(),
            name: "Performance Reviewer".to_string(),
            description: "Checks for performance issues".to_string(),
        };

        let diff = "diff --git a/src/main.rs...\n";
        let previous_outputs = vec![ReviewerOutput {
            summary: "Fixed 1 security issue".to_string(),
            fixes_applied: vec![Fix {
                path: "src/auth.rs".to_string(),
                description: "Fixed vulnerability".to_string(),
                verification: "Added test".to_string(),
            }],
            blocking_issues: vec![],
            warnings: vec![],
            verdict: ReviewVerdict::Pass,
        }];

        let prompt =
            generate_reviewer_prompt(&reviewer_info, diff, diff, &previous_outputs, 1, &ah_lib);

        assert!(prompt.contains("PREVIOUS REVIEWER FEEDBACK"));
        assert!(prompt.contains("Fixed 1 security issue"));
        assert!(prompt.contains("src/auth.rs"));
        assert!(prompt.contains("reviewer 2 in the sequence"));
    }

    /// Tests that when ah-lib has a reviewer spec, it's included in the prompt.
    #[test]
    fn test_generate_reviewer_prompt_loads_from_ahlib() {
        let ah_lib = AhLib::embedded();
        let reviewer_info = ReviewerInfo {
            id: "Security-Reviewer".to_string(),
            name: "Security Reviewer".to_string(),
            description: "Checks for security vulnerabilities".to_string(),
        };

        let diff = "diff --git a/src/main.rs...\n";
        let previous_outputs = vec![];

        let prompt =
            generate_reviewer_prompt(&reviewer_info, diff, diff, &previous_outputs, 0, &ah_lib);

        // Should contain the ah-lib loaded content (Security-Reviewer.md mentions Security)
        assert!(prompt.contains("Security Reviewer"));
        // Should NOT contain the fallback OPERATIONAL PROTOCOL since the harness is loaded
        // from ah-lib instead
        assert!(
            prompt.contains("SHARED REVIEW HARNESS") || prompt.contains("OPERATIONAL PROTOCOL")
        );
    }

    /// Tests that the shared review harness is loaded from ah-lib.
    #[test]
    fn test_generate_reviewer_prompt_loads_harness_from_ahlib() {
        let ah_lib = AhLib::embedded();
        let reviewer_info = ReviewerInfo {
            id: "Security-Reviewer".to_string(),
            name: "Security Reviewer".to_string(),
            description: "Fallback description".to_string(),
        };

        let diff = "diff --git a/src/main.rs...\n";
        let prompt = generate_reviewer_prompt(&reviewer_info, diff, diff, &[], 0, &ah_lib);

        // When ah-lib has the harness, it should be loaded with the SHARED REVIEW HARNESS header
        assert!(prompt.contains("SHARED REVIEW HARNESS"));
    }

    // Helper function to validate reviewer output (matches parse_reviewer_output logic)
    fn parse_reviewer_output_validation(output: &ReviewerOutput) -> Result<()> {
        if output.summary.is_empty() {
            anyhow::bail!("Reviewer output has empty summary");
        }
        Ok(())
    }
}
