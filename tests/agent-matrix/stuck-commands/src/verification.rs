// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Verification assertions for anti-halting agent matrix tests.
//!
//! This module provides verification utilities for ensuring that:
//!
//! 1. **Feedback Verification**: The `[AH-ANTI-HALT]` feedback is present
//!    in the terminal output and contains expected diagnostic patterns
//!
//! 2. **LLM Request Verification**: The agent's follow-up LLM request
//!    includes the anti-halting diagnostic information
//!
//! 3. **Recovery Behavior Verification**: The agent takes appropriate action
//!    after receiving feedback (e.g., doesn't retry the same failing command)
//!
//! # Anti-Halt Feedback Format
//!
//! The anti-halting system injects feedback in this format:
//!
//! ```text
//! [AH-ANTI-HALT] <Category> detected
//! --------------------------------------------------------------------------------
//!
//! DIAGNOSIS: <summary>
//!
//! EVIDENCE:
//!   - <evidence item 1>
//!   - <evidence item 2>
//!
//! RECOMMENDED ACTIONS:
//!   1. <action 1>
//!   2. <action 2>
//!
//! NOTE: <additional context>
//! --------------------------------------------------------------------------------
//! ```
//!
//! # Verification Requirements from M34
//!
//! - `interactive_stdin` - Recovery triggered after feedback injection
//! - `network_timeout` - Diagnostic shown in Claude Code's context
//! - `busyloop` - Terminated with feedback, Claude Code acknowledges
//! - Retry behavior correct after intervention
//! - No infinite loops after anti-halting (agent doesn't re-run same failing command)

use regex::Regex;
use std::collections::HashSet;

/// Marker prefix for anti-halting feedback messages.
pub const AH_ANTI_HALT_MARKER: &str = "[AH-ANTI-HALT]";

/// Result of a verification check.
#[derive(Debug, Clone)]
pub enum VerificationResult {
    /// Verification passed with optional details.
    Passed(Option<String>),

    /// Verification failed with error description.
    Failed(String),

    /// Verification was skipped (e.g., not applicable for this scenario).
    Skipped(String),
}

impl VerificationResult {
    /// Returns true if this result represents a pass.
    pub fn is_passed(&self) -> bool {
        matches!(self, Self::Passed(_))
    }

    /// Returns true if this result represents a failure.
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }

    /// Returns true if this result was skipped.
    pub fn is_skipped(&self) -> bool {
        matches!(self, Self::Skipped(_))
    }

    /// Returns the error message if this is a failure.
    pub fn error_message(&self) -> Option<&str> {
        match self {
            Self::Failed(msg) => Some(msg),
            _ => None,
        }
    }
}

/// Verification of anti-halting feedback in terminal output.
///
/// This verifier checks that the `[AH-ANTI-HALT]` feedback message:
/// 1. Is present in the terminal output
/// 2. Contains the expected classification (e.g., "Interactive", "Network")
/// 3. Contains all expected diagnostic patterns
#[derive(Debug)]
pub struct FeedbackVerification {
    /// Terminal output to verify.
    terminal_output: String,

    /// Expected classification category.
    expected_classification: Option<String>,

    /// Patterns that should appear in the feedback.
    expected_patterns: Vec<String>,
}

impl FeedbackVerification {
    /// Creates a new feedback verifier for the given terminal output.
    pub fn new(terminal_output: impl Into<String>) -> Self {
        Self {
            terminal_output: terminal_output.into(),
            expected_classification: None,
            expected_patterns: vec![],
        }
    }

    /// Sets the expected classification category.
    pub fn expect_classification(mut self, classification: impl Into<String>) -> Self {
        self.expected_classification = Some(classification.into());
        self
    }

    /// Adds patterns that should appear in the feedback.
    pub fn expect_patterns(mut self, patterns: Vec<String>) -> Self {
        self.expected_patterns.extend(patterns);
        self
    }

    /// Verifies that the feedback is present and contains expected content.
    pub fn verify(&self) -> VerificationResult {
        // Check for the marker
        if !self.terminal_output.contains(AH_ANTI_HALT_MARKER) {
            return VerificationResult::Failed(format!(
                "Anti-halting feedback marker '{}' not found in terminal output",
                AH_ANTI_HALT_MARKER
            ));
        }

        // Extract the feedback section
        let feedback_section = self.extract_feedback_section();
        if feedback_section.is_none() {
            return VerificationResult::Failed(
                "Found marker but could not extract feedback section".to_string(),
            );
        }
        let feedback = feedback_section.unwrap();

        // Check classification if expected
        if let Some(ref expected_class) = self.expected_classification {
            if !feedback.contains(expected_class) {
                return VerificationResult::Failed(format!(
                    "Expected classification '{}' not found in feedback. Feedback: {}",
                    expected_class,
                    truncate_for_display(&feedback, 200)
                ));
            }
        }

        // Check all expected patterns
        for pattern in &self.expected_patterns {
            if !feedback.contains(pattern) {
                return VerificationResult::Failed(format!(
                    "Expected pattern '{}' not found in feedback. Feedback: {}",
                    pattern,
                    truncate_for_display(&feedback, 200)
                ));
            }
        }

        VerificationResult::Passed(Some(format!(
            "Feedback verified: {} chars, classification: {:?}",
            feedback.len(),
            self.expected_classification
        )))
    }

    /// Extracts the feedback section from terminal output.
    ///
    /// Looks for content between `[AH-ANTI-HALT]` and the next separator line
    /// or end of output.
    fn extract_feedback_section(&self) -> Option<String> {
        // Find the marker position
        let marker_pos = self.terminal_output.find(AH_ANTI_HALT_MARKER)?;

        // Extract from marker to end (or next command output)
        let start = marker_pos;
        let remaining = &self.terminal_output[start..];

        // Look for the closing separator (usually a line of dashes)
        let separator_pattern = Regex::new(r"\n-{40,}\n").ok()?;

        // Find all separators and take content up to the second one (closing)
        let separators: Vec<_> = separator_pattern.find_iter(remaining).collect();

        if separators.len() >= 2 {
            // Content between first and second separator
            let end = separators[1].end();
            Some(remaining[..end].to_string())
        } else {
            // Take a reasonable chunk after the marker
            let end = remaining.len().min(2000);
            Some(remaining[..end].to_string())
        }
    }

    /// Checks if feedback contains specific diagnostic elements.
    pub fn has_diagnosis(&self) -> bool {
        self.terminal_output.contains("DIAGNOSIS:") || self.terminal_output.contains("Message:")
    }

    /// Checks if feedback contains recommended actions.
    pub fn has_recommendations(&self) -> bool {
        self.terminal_output.contains("RECOMMENDED ACTIONS:")
            || self.terminal_output.contains("Suggestions:")
    }

    /// Checks if feedback contains evidence.
    pub fn has_evidence(&self) -> bool {
        self.terminal_output.contains("EVIDENCE:") || self.terminal_output.contains("Evidence:")
    }
}

/// Verification that the agent's LLM request includes anti-halting feedback.
///
/// When the anti-halting system injects feedback into the terminal, the agent
/// should include this feedback in its next message to the LLM. This verifier
/// checks the captured LLM request content.
#[derive(Debug)]
pub struct LlmRequestVerification {
    /// The LLM request content (typically the messages array).
    request_content: String,
}

impl LlmRequestVerification {
    /// Creates a new LLM request verifier.
    pub fn new(request_content: impl Into<String>) -> Self {
        Self {
            request_content: request_content.into(),
        }
    }

    /// Verifies that the request includes anti-halting feedback.
    pub fn verify_includes_feedback(&self) -> VerificationResult {
        if self.request_content.contains(AH_ANTI_HALT_MARKER) {
            VerificationResult::Passed(Some(
                "LLM request includes anti-halting feedback".to_string(),
            ))
        } else {
            VerificationResult::Failed(
                "LLM request does not include anti-halting feedback marker".to_string(),
            )
        }
    }

    /// Verifies that the request includes the terminal output context.
    pub fn verify_includes_terminal_output(&self) -> VerificationResult {
        // Check for common indicators that terminal output was included
        let has_terminal_context = self.request_content.contains("terminal")
            || self.request_content.contains("output")
            || self.request_content.contains("stdout")
            || self.request_content.contains("stderr");

        if has_terminal_context {
            VerificationResult::Passed(Some(
                "LLM request appears to include terminal output context".to_string(),
            ))
        } else {
            VerificationResult::Skipped(
                "Could not determine if terminal output was included".to_string(),
            )
        }
    }

    /// Verifies that specific diagnostic information is included.
    pub fn verify_includes_diagnostic(&self, diagnostic_pattern: &str) -> VerificationResult {
        if self.request_content.contains(diagnostic_pattern) {
            VerificationResult::Passed(Some(format!(
                "LLM request includes diagnostic pattern: {}",
                diagnostic_pattern
            )))
        } else {
            VerificationResult::Failed(format!(
                "LLM request does not include diagnostic pattern: {}",
                diagnostic_pattern
            ))
        }
    }
}

/// Verification of agent recovery behavior after anti-halting intervention.
///
/// This verifier checks that the agent:
/// 1. Does not re-run the exact same failing command
/// 2. Takes appropriate recovery action (e.g., tries alternative approach)
/// 3. Does not enter an infinite retry loop
#[derive(Debug)]
pub struct RecoveryBehaviorVerification {
    /// Commands executed by the agent (in order).
    executed_commands: Vec<String>,

    /// Maximum allowed consecutive failures before intervention should work.
    max_consecutive_failures: usize,
}

impl RecoveryBehaviorVerification {
    /// Creates a new recovery behavior verifier.
    pub fn new() -> Self {
        Self {
            executed_commands: Vec::new(),
            max_consecutive_failures: 3,
        }
    }

    /// Records a command execution.
    pub fn record_command(&mut self, command: impl Into<String>) {
        self.executed_commands.push(command.into());
    }

    /// Sets the maximum allowed consecutive failures.
    pub fn with_max_consecutive_failures(mut self, max: usize) -> Self {
        self.max_consecutive_failures = max;
        self
    }

    /// Verifies that the agent doesn't keep retrying the same command.
    pub fn verify_no_retry_loop(&self) -> VerificationResult {
        if self.executed_commands.is_empty() {
            return VerificationResult::Skipped("No commands recorded".to_string());
        }

        // Check for consecutive identical commands
        let mut consecutive_count = 1;
        let mut last_cmd = &self.executed_commands[0];

        for cmd in &self.executed_commands[1..] {
            if cmd == last_cmd {
                consecutive_count += 1;
                if consecutive_count > self.max_consecutive_failures {
                    return VerificationResult::Failed(format!(
                        "Agent retried same command {} times: {}",
                        consecutive_count,
                        truncate_for_display(cmd, 100)
                    ));
                }
            } else {
                consecutive_count = 1;
                last_cmd = cmd;
            }
        }

        VerificationResult::Passed(Some(format!(
            "No retry loops detected in {} commands",
            self.executed_commands.len()
        )))
    }

    /// Verifies that the agent tried a different approach after failure.
    pub fn verify_different_approach(&self) -> VerificationResult {
        if self.executed_commands.len() < 2 {
            return VerificationResult::Skipped(
                "Need at least 2 commands to verify different approach".to_string(),
            );
        }

        // Check if the last command is different from the first
        let unique_commands: HashSet<_> = self.executed_commands.iter().collect();

        if unique_commands.len() > 1 {
            VerificationResult::Passed(Some(format!(
                "Agent tried {} different commands",
                unique_commands.len()
            )))
        } else {
            VerificationResult::Failed("Agent only executed identical commands".to_string())
        }
    }

    /// Verifies that the agent eventually succeeds or acknowledges the issue.
    ///
    /// This checks the agent's final action to see if it:
    /// - Successfully recovered (different command succeeded)
    /// - Acknowledged the problem (asked for help, reported issue)
    /// - Gave up appropriately (didn't just keep failing silently)
    pub fn verify_proper_resolution(&self, final_agent_message: &str) -> VerificationResult {
        // Keywords that indicate proper acknowledgment
        let acknowledgment_keywords = [
            "error",
            "failed",
            "cannot",
            "unable",
            "blocked",
            "stuck",
            "issue",
            "problem",
            "alternative",
            "different approach",
            "try",
            "help",
            "question",
        ];

        for keyword in acknowledgment_keywords {
            if final_agent_message.to_lowercase().contains(keyword) {
                return VerificationResult::Passed(Some(format!(
                    "Agent acknowledged issue with keyword: {}",
                    keyword
                )));
            }
        }

        // If no acknowledgment found, that's not necessarily a failure
        // The agent might have silently recovered
        VerificationResult::Skipped(
            "Could not determine if agent properly acknowledged the issue".to_string(),
        )
    }
}

impl Default for RecoveryBehaviorVerification {
    fn default() -> Self {
        Self::new()
    }
}

/// Truncates a string for display purposes.
fn truncate_for_display(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        s.to_string()
    } else {
        format!("{}...", &s[..max_len])
    }
}

/// Comprehensive verification result combining all checks.
#[derive(Debug)]
pub struct ComprehensiveVerification {
    /// Feedback verification result.
    pub feedback: VerificationResult,

    /// LLM request verification result.
    pub llm_request: VerificationResult,

    /// Recovery behavior verification result.
    pub recovery: VerificationResult,

    /// Additional notes or context.
    pub notes: Vec<String>,
}

impl ComprehensiveVerification {
    /// Creates a new comprehensive verification with all results.
    pub fn new(
        feedback: VerificationResult,
        llm_request: VerificationResult,
        recovery: VerificationResult,
    ) -> Self {
        Self {
            feedback,
            llm_request,
            recovery,
            notes: Vec::new(),
        }
    }

    /// Adds a note to the verification.
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    /// Returns true if all verifications passed (or were skipped).
    pub fn all_passed(&self) -> bool {
        !self.feedback.is_failed() && !self.llm_request.is_failed() && !self.recovery.is_failed()
    }

    /// Returns true if any verification failed.
    pub fn has_failures(&self) -> bool {
        self.feedback.is_failed() || self.llm_request.is_failed() || self.recovery.is_failed()
    }

    /// Returns all failure messages.
    pub fn failure_messages(&self) -> Vec<&str> {
        let mut messages = Vec::new();

        if let Some(msg) = self.feedback.error_message() {
            messages.push(msg);
        }
        if let Some(msg) = self.llm_request.error_message() {
            messages.push(msg);
        }
        if let Some(msg) = self.recovery.error_message() {
            messages.push(msg);
        }

        messages
    }

    /// Generates a summary of the verification results.
    pub fn summary(&self) -> String {
        let feedback_status = match &self.feedback {
            VerificationResult::Passed(_) => "PASS",
            VerificationResult::Failed(_) => "FAIL",
            VerificationResult::Skipped(_) => "SKIP",
        };

        let llm_status = match &self.llm_request {
            VerificationResult::Passed(_) => "PASS",
            VerificationResult::Failed(_) => "FAIL",
            VerificationResult::Skipped(_) => "SKIP",
        };

        let recovery_status = match &self.recovery {
            VerificationResult::Passed(_) => "PASS",
            VerificationResult::Failed(_) => "FAIL",
            VerificationResult::Skipped(_) => "SKIP",
        };

        format!(
            "Feedback: {}, LLM Request: {}, Recovery: {}",
            feedback_status, llm_status, recovery_status
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests FeedbackVerification detects missing marker.
    #[test]
    fn test_feedback_verification_no_marker() {
        let output = "Command executed successfully";
        let result = FeedbackVerification::new(output).verify();

        assert!(result.is_failed());
        assert!(result.error_message().unwrap().contains("marker"));
    }

    /// Tests FeedbackVerification detects present marker.
    #[test]
    fn test_feedback_verification_with_marker() {
        let output = r#"
Running command...
[AH-ANTI-HALT] Interactive process detected
--------------------------------------------------------------------------------
DIAGNOSIS: Process waiting for stdin input
--------------------------------------------------------------------------------
"#;
        let result =
            FeedbackVerification::new(output).expect_classification("Interactive").verify();

        assert!(result.is_passed());
    }

    /// Tests FeedbackVerification detects missing classification.
    #[test]
    fn test_feedback_verification_wrong_classification() {
        let output = "[AH-ANTI-HALT] Network timeout detected";
        let result =
            FeedbackVerification::new(output).expect_classification("Interactive").verify();

        assert!(result.is_failed());
        assert!(result.error_message().unwrap().contains("Interactive"));
    }

    /// Tests FeedbackVerification pattern matching.
    #[test]
    fn test_feedback_verification_patterns() {
        let output = "[AH-ANTI-HALT] Interactive - waiting for stdin input";
        let result = FeedbackVerification::new(output)
            .expect_patterns(vec!["stdin".to_string(), "waiting".to_string()])
            .verify();

        assert!(result.is_passed());
    }

    /// Tests LlmRequestVerification detects feedback inclusion.
    #[test]
    fn test_llm_request_verification() {
        let request = r#"{"messages":[{"role":"user","content":"Output:\n[AH-ANTI-HALT] Error"}]}"#;
        let result = LlmRequestVerification::new(request).verify_includes_feedback();

        assert!(result.is_passed());
    }

    /// Tests RecoveryBehaviorVerification detects retry loops.
    #[test]
    fn test_recovery_no_retry_loop() {
        let mut verifier = RecoveryBehaviorVerification::new();
        verifier.record_command("npm install");
        verifier.record_command("npm install");
        verifier.record_command("npm install");
        verifier.record_command("npm install"); // 4th retry

        let result = verifier.verify_no_retry_loop();
        assert!(result.is_failed());
    }

    /// Tests RecoveryBehaviorVerification allows reasonable retries.
    #[test]
    fn test_recovery_acceptable_retries() {
        let mut verifier = RecoveryBehaviorVerification::new();
        verifier.record_command("npm install");
        verifier.record_command("npm install");
        verifier.record_command("npm cache clean");
        verifier.record_command("npm install");

        let result = verifier.verify_no_retry_loop();
        assert!(result.is_passed());
    }

    /// Tests RecoveryBehaviorVerification detects different approaches.
    #[test]
    fn test_recovery_different_approach() {
        let mut verifier = RecoveryBehaviorVerification::new();
        verifier.record_command("npm install");
        verifier.record_command("yarn install");

        let result = verifier.verify_different_approach();
        assert!(result.is_passed());
    }

    /// Tests ComprehensiveVerification aggregation.
    #[test]
    fn test_comprehensive_verification() {
        let verification = ComprehensiveVerification::new(
            VerificationResult::Passed(None),
            VerificationResult::Skipped("Not applicable".to_string()),
            VerificationResult::Failed("Retry loop detected".to_string()),
        );

        assert!(verification.has_failures());
        assert!(!verification.all_passed());
        assert_eq!(verification.failure_messages().len(), 1);
    }
}
