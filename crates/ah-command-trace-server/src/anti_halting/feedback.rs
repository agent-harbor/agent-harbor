// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent feedback generation for the anti-halting system.
//!
//! This module provides [`AgentFeedback`] and [`FeedbackKind`], which structure
//! the feedback that should be injected into the agent's context when the
//! anti-halting system detects a problem or takes an action.
//!
//! # Feedback Types
//!
//! The system can generate several types of feedback:
//!
//! - **StuckProcess**: Process appears to be stuck and may need interaction
//! - **ExtendingTimeout**: Process is making progress, timeout extended
//! - **ProcessError**: Process terminated with an error
//! - **OutputTruncated**: Output exceeded limits and was truncated
//! - **LoopDetected**: Agent appears stuck in a repetitive command loop
//! - **ThinkingStall**: Agent appears stuck in analysis paralysis
//!
//! # Usage
//!
//! ```
//! use ah_command_trace_server::anti_halting::{AgentFeedback, FeedbackKind};
//!
//! // Create feedback for a stuck process
//! let feedback = AgentFeedback::new(
//!     FeedbackKind::StuckProcess,
//!     "Process appears to be waiting for user input".to_string(),
//! )
//! .with_evidence("Detected 'Password:' prompt in output".to_string())
//! .with_suggestion("Try sending the password or pressing Ctrl-C to cancel".to_string());
//!
//! // Format for agent context
//! let message = feedback.format_for_agent();
//! ```

use serde::{Deserialize, Serialize};

/// The kind of feedback being provided to the agent.
///
/// Each variant represents a different situation that the anti-halting
/// system has detected and needs to communicate to the agent.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackKind {
    /// Process appears stuck and may need interaction.
    ///
    /// This is generated when the hang diagnosis system determines that
    /// a process is blocked waiting for input (e.g., password prompt,
    /// confirmation dialog).
    StuckProcess,

    /// Process is making progress, timeout extended.
    ///
    /// This is generated when progress sampling detects that a process
    /// is still actively working (CPU usage, I/O activity, etc.) and
    /// the timeout has been extended to allow it to complete.
    ExtendingTimeout,

    /// Process terminated with an error.
    ///
    /// This is generated when a process exits with a non-zero exit code
    /// and provides context about the failure.
    ProcessError,

    /// Output limit reached, content was truncated.
    ///
    /// This is generated when command output exceeds the configured
    /// limits and has been truncated to prevent context overflow.
    /// The feedback includes information about what was preserved.
    OutputTruncated,

    /// Detected repeated command pattern (loop).
    ///
    /// This is generated when the loop detector identifies that the
    /// agent is executing the same or similar commands repeatedly,
    /// suggesting it may be stuck in a loop.
    LoopDetected,

    /// Agent thinking stall detected.
    ///
    /// This is generated when the stall detector identifies patterns
    /// like analysis paralysis (many API calls but no changes) or
    /// research loops (reading files but not modifying them).
    ThinkingStall,

    /// Process moved to background for async interaction.
    ///
    /// This is generated when an interactive process is backgrounded
    /// to allow the agent to continue with other work or to handle
    /// the interaction asynchronously.
    ProcessBackgrounded,

    /// Diagnostic information available.
    ///
    /// This is generated when the diagnostic system has collected
    /// detailed information about a process state that may help
    /// the agent understand what's happening.
    DiagnosticInfo,

    /// Progress update (informational).
    ///
    /// This is a non-critical update about process progress,
    /// useful for keeping the agent informed during long operations.
    ProgressUpdate,
}

impl FeedbackKind {
    /// Returns a human-readable description of this feedback kind.
    #[must_use]
    pub fn description(&self) -> &'static str {
        match self {
            Self::StuckProcess => "Process appears to be stuck",
            Self::ExtendingTimeout => "Timeout extended due to progress",
            Self::ProcessError => "Process terminated with error",
            Self::OutputTruncated => "Output was truncated",
            Self::LoopDetected => "Repetitive command pattern detected",
            Self::ThinkingStall => "Agent thinking stall detected",
            Self::ProcessBackgrounded => "Process moved to background",
            Self::DiagnosticInfo => "Diagnostic information available",
            Self::ProgressUpdate => "Progress update",
        }
    }

    /// Returns true if this feedback kind indicates an error or problem.
    #[must_use]
    pub fn is_error(&self) -> bool {
        matches!(
            self,
            Self::StuckProcess | Self::ProcessError | Self::LoopDetected | Self::ThinkingStall
        )
    }

    /// Returns true if this feedback kind is informational only.
    #[must_use]
    pub fn is_informational(&self) -> bool {
        matches!(
            self,
            Self::ExtendingTimeout | Self::ProgressUpdate | Self::DiagnosticInfo
        )
    }

    /// Returns true if this feedback requires agent action.
    #[must_use]
    pub fn requires_action(&self) -> bool {
        matches!(
            self,
            Self::StuckProcess
                | Self::LoopDetected
                | Self::ThinkingStall
                | Self::ProcessBackgrounded
        )
    }
}

impl std::fmt::Display for FeedbackKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.description())
    }
}

/// Structured feedback to inject into the agent's context.
///
/// This struct contains all the information needed for an agent to understand
/// what the anti-halting system has detected and what actions might be
/// appropriate.
///
/// # Example
///
/// ```
/// use ah_command_trace_server::anti_halting::{AgentFeedback, FeedbackKind};
///
/// let feedback = AgentFeedback::new(
///     FeedbackKind::LoopDetected,
///     "You have run 'git status' 5 times in a row".to_string(),
/// )
/// .with_suggestion("Consider a different approach or check if you're waiting for something".to_string())
/// .with_suggestion("The command output hasn't changed between runs".to_string());
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentFeedback {
    /// The kind of feedback.
    pub kind: FeedbackKind,

    /// Primary message describing the situation.
    pub message: String,

    /// Optional evidence supporting the feedback.
    ///
    /// This might include diagnostic output, detected patterns,
    /// or other relevant data that helps explain why the feedback
    /// was generated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,

    /// Suggested actions the agent might take.
    ///
    /// These are recommendations based on the detected situation,
    /// not commands. The agent should evaluate them in context.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<String>,

    /// Process ID this feedback relates to, if applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,

    /// Command that triggered this feedback, if applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,

    /// Confidence level (0.0 to 1.0) in the diagnosis, if applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,

    /// Unix timestamp when this feedback was generated.
    pub timestamp_secs: u64,
}

impl AgentFeedback {
    /// Creates new agent feedback with the given kind and message.
    #[must_use]
    pub fn new(kind: FeedbackKind, message: String) -> Self {
        Self {
            kind,
            message,
            evidence: None,
            suggestions: Vec::new(),
            pid: None,
            command: None,
            confidence: None,
            timestamp_secs: current_timestamp(),
        }
    }

    /// Creates feedback for a stuck process.
    #[must_use]
    pub fn stuck_process(message: impl Into<String>) -> Self {
        Self::new(FeedbackKind::StuckProcess, message.into())
    }

    /// Creates feedback for a timeout extension.
    #[must_use]
    pub fn extending_timeout(message: impl Into<String>) -> Self {
        Self::new(FeedbackKind::ExtendingTimeout, message.into())
    }

    /// Creates feedback for a process error.
    #[must_use]
    pub fn process_error(message: impl Into<String>) -> Self {
        Self::new(FeedbackKind::ProcessError, message.into())
    }

    /// Creates feedback for output truncation.
    #[must_use]
    pub fn output_truncated(message: impl Into<String>) -> Self {
        Self::new(FeedbackKind::OutputTruncated, message.into())
    }

    /// Creates feedback for a detected loop.
    #[must_use]
    pub fn loop_detected(message: impl Into<String>) -> Self {
        Self::new(FeedbackKind::LoopDetected, message.into())
    }

    /// Creates feedback for a thinking stall.
    #[must_use]
    pub fn thinking_stall(message: impl Into<String>) -> Self {
        Self::new(FeedbackKind::ThinkingStall, message.into())
    }

    /// Adds evidence to the feedback.
    #[must_use]
    pub fn with_evidence(mut self, evidence: String) -> Self {
        self.evidence = Some(evidence);
        self
    }

    /// Adds a suggestion to the feedback.
    #[must_use]
    pub fn with_suggestion(mut self, suggestion: String) -> Self {
        self.suggestions.push(suggestion);
        self
    }

    /// Adds multiple suggestions to the feedback.
    #[must_use]
    pub fn with_suggestions(mut self, suggestions: Vec<String>) -> Self {
        self.suggestions.extend(suggestions);
        self
    }

    /// Sets the process ID.
    #[must_use]
    pub fn with_pid(mut self, pid: u32) -> Self {
        self.pid = Some(pid);
        self
    }

    /// Sets the command.
    #[must_use]
    pub fn with_command(mut self, command: impl Into<String>) -> Self {
        self.command = Some(command.into());
        self
    }

    /// Sets the confidence level.
    #[must_use]
    pub fn with_confidence(mut self, confidence: f32) -> Self {
        self.confidence = Some(confidence.clamp(0.0, 1.0));
        self
    }

    /// Formats this feedback for injection into the agent's context.
    ///
    /// The format is designed to be clear and actionable:
    ///
    /// ```text
    /// [ANTI-HALT] Process appears to be stuck
    ///
    /// Message: The process has not produced output for 30 seconds
    ///
    /// Evidence:
    ///   Last output was "Password: "
    ///
    /// Suggestions:
    ///   - Try sending the password
    ///   - Press Ctrl-C to cancel
    /// ```
    #[must_use]
    pub fn format_for_agent(&self) -> String {
        let mut output = String::new();

        // Header
        let severity = if self.kind.is_error() {
            "WARNING"
        } else {
            "INFO"
        };
        output.push_str(&format!("[ANTI-HALT {}] {}\n", severity, self.kind));
        output.push('\n');

        // Message
        output.push_str(&format!("Message: {}\n", self.message));

        // Process info
        if let Some(pid) = self.pid {
            output.push_str(&format!("Process ID: {pid}\n"));
        }
        if let Some(ref cmd) = self.command {
            output.push_str(&format!("Command: {cmd}\n"));
        }
        if let Some(confidence) = self.confidence {
            output.push_str(&format!("Confidence: {:.0}%\n", confidence * 100.0));
        }

        // Evidence
        if let Some(ref evidence) = self.evidence {
            output.push_str("\nEvidence:\n");
            for line in evidence.lines() {
                output.push_str(&format!("  {line}\n"));
            }
        }

        // Suggestions
        if !self.suggestions.is_empty() {
            output.push_str("\nSuggestions:\n");
            for suggestion in &self.suggestions {
                output.push_str(&format!("  - {suggestion}\n"));
            }
        }

        output
    }

    /// Returns true if this feedback indicates a problem requiring attention.
    #[must_use]
    pub fn requires_attention(&self) -> bool {
        self.kind.requires_action()
    }
}

/// Creates feedback from a hang diagnosis classification.
///
/// This converts the detailed classification from `ah-hang-diag` into
/// agent-friendly feedback with appropriate suggestions.
#[must_use]
pub fn feedback_from_classification(
    classification: &ah_hang_diag::Classification,
    pid: u32,
) -> AgentFeedback {
    use ah_hang_diag::BlockedCategory;

    let message = classification.summary();
    let mut feedback = AgentFeedback::stuck_process(&message)
        .with_pid(pid)
        .with_confidence(classification.confidence);

    // Add evidence
    if !classification.evidence.is_empty() {
        feedback = feedback.with_evidence(classification.evidence.join("\n"));
    }

    // Add suggestions based on category
    match classification.category {
        BlockedCategory::Interactive => {
            feedback = feedback
                .with_suggestion("The process may be waiting for user input".to_string())
                .with_suggestion(
                    "Check if there's a prompt requiring a response (y/n, password, etc.)"
                        .to_string(),
                )
                .with_suggestion(
                    "Consider using Ctrl-C to cancel or providing the expected input".to_string(),
                );
        }
        BlockedCategory::DeadlockOrContention => {
            feedback = feedback
                .with_suggestion("The process may be deadlocked or waiting for a lock".to_string())
                .with_suggestion("Consider terminating the process and retrying".to_string())
                .with_suggestion("Check if another process holds a required resource".to_string());
        }
        BlockedCategory::Network => {
            feedback = feedback
                .with_suggestion("The process is waiting for network I/O".to_string())
                .with_suggestion("Check network connectivity and target availability".to_string())
                .with_suggestion("Consider adding a timeout to the operation".to_string());
        }
        BlockedCategory::FileIO => {
            feedback = feedback
                .with_suggestion("The process is blocked on file I/O".to_string())
                .with_suggestion(
                    "Check if a file is locked by another process or on slow storage".to_string(),
                );
        }
        BlockedCategory::BusyLoop => {
            feedback = feedback
                .with_suggestion("The process appears to be in an infinite loop".to_string())
                .with_suggestion("Terminate the process with Ctrl-C or kill".to_string())
                .with_suggestion(
                    "Review the command or code for potential infinite loops".to_string(),
                );
        }
        BlockedCategory::WaitingForEvent | BlockedCategory::ResourceWait => {
            feedback = feedback
                .with_suggestion("The process is waiting for an external event".to_string())
                .with_suggestion("This may be normal behavior for some commands".to_string());
        }
        BlockedCategory::Unknown => {
            feedback = feedback
                .with_suggestion("Unable to determine the exact cause of the hang".to_string())
                .with_suggestion("Consider terminating and retrying the command".to_string());
        }
    }

    feedback
}

/// Creates feedback from a loop pattern detection.
#[must_use]
pub fn feedback_from_loop_pattern(pattern: &ah_loop_detector::LoopPattern) -> AgentFeedback {
    let intervention = pattern.intervention_message();

    AgentFeedback::loop_detected(intervention.summary())
        .with_suggestions(intervention.suggestions().to_vec())
}

/// Creates feedback from a stall detection.
#[must_use]
pub fn feedback_from_stall(stall: &ah_stall_detector::StallType) -> AgentFeedback {
    let message = ah_stall_detector::ReanchorMessage::from_stall(stall);

    let mut feedback = AgentFeedback::thinking_stall(message.summary())
        .with_suggestions(message.suggestions().to_vec());

    if let Some(context) = message.context() {
        feedback = feedback.with_evidence(context.to_string());
    }

    feedback
}

/// Creates feedback from output truncation.
#[must_use]
pub fn feedback_from_output_summary(summary: &ah_output_guard::OutputSummary) -> AgentFeedback {
    let message = format!(
        "Command output was truncated: {} total lines, {} bytes",
        summary.total_lines, summary.total_bytes
    );

    let mut feedback = AgentFeedback::output_truncated(message);

    if let Some(ref path) = summary.redirect_path {
        feedback = feedback
            .with_evidence(format!("Full output saved to: {}", path.display()))
            .with_suggestion(format!(
                "Review the full output at {} if needed",
                path.display()
            ));
    }

    feedback = feedback.with_suggestion(format!(
        "First {} lines and last {} lines are shown below",
        summary.head_lines.len(),
        summary.tail_lines.len()
    ));

    feedback
}

/// Returns the current Unix timestamp in seconds.
fn current_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_feedback_kind_properties() {
        assert!(FeedbackKind::StuckProcess.is_error());
        assert!(FeedbackKind::ProcessError.is_error());
        assert!(FeedbackKind::LoopDetected.is_error());
        assert!(FeedbackKind::ThinkingStall.is_error());

        assert!(FeedbackKind::ExtendingTimeout.is_informational());
        assert!(FeedbackKind::ProgressUpdate.is_informational());

        assert!(FeedbackKind::StuckProcess.requires_action());
        assert!(FeedbackKind::LoopDetected.requires_action());
        assert!(!FeedbackKind::ExtendingTimeout.requires_action());
    }

    #[test]
    fn test_feedback_creation() {
        let feedback = AgentFeedback::new(FeedbackKind::StuckProcess, "Test message".to_string());

        assert_eq!(feedback.kind, FeedbackKind::StuckProcess);
        assert_eq!(feedback.message, "Test message");
        assert!(feedback.evidence.is_none());
        assert!(feedback.suggestions.is_empty());
        assert!(feedback.timestamp_secs > 0);
    }

    #[test]
    fn test_feedback_builder() {
        let feedback = AgentFeedback::stuck_process("Process stuck")
            .with_evidence("Detected password prompt".to_string())
            .with_suggestion("Enter password".to_string())
            .with_suggestion("Press Ctrl-C".to_string())
            .with_pid(12345)
            .with_command("ssh user@host")
            .with_confidence(0.95);

        assert_eq!(feedback.message, "Process stuck");
        assert_eq!(
            feedback.evidence,
            Some("Detected password prompt".to_string())
        );
        assert_eq!(feedback.suggestions.len(), 2);
        assert_eq!(feedback.pid, Some(12345));
        assert_eq!(feedback.command, Some("ssh user@host".to_string()));
        assert!((feedback.confidence.unwrap_or(0.0) - 0.95).abs() < 0.001);
    }

    #[test]
    fn test_feedback_convenience_constructors() {
        let _ = AgentFeedback::stuck_process("test");
        let _ = AgentFeedback::extending_timeout("test");
        let _ = AgentFeedback::process_error("test");
        let _ = AgentFeedback::output_truncated("test");
        let _ = AgentFeedback::loop_detected("test");
        let _ = AgentFeedback::thinking_stall("test");
    }

    #[test]
    fn test_feedback_formatting() {
        let feedback = AgentFeedback::stuck_process("Process appears to be waiting for input")
            .with_evidence("Last output: 'Password: '".to_string())
            .with_suggestion("Enter the password".to_string())
            .with_pid(12345)
            .with_confidence(0.9);

        let formatted = feedback.format_for_agent();

        assert!(formatted.contains("[ANTI-HALT WARNING]"));
        assert!(formatted.contains("Process appears to be stuck"));
        assert!(formatted.contains("Process appears to be waiting for input"));
        assert!(formatted.contains("Password:"));
        assert!(formatted.contains("Enter the password"));
        assert!(formatted.contains("12345"));
        assert!(formatted.contains("90%"));
    }

    #[test]
    fn test_feedback_requires_attention() {
        assert!(AgentFeedback::stuck_process("test").requires_attention());
        assert!(AgentFeedback::loop_detected("test").requires_attention());
        assert!(!AgentFeedback::extending_timeout("test").requires_attention());
    }

    #[test]
    fn test_confidence_clamping() {
        let high =
            AgentFeedback::new(FeedbackKind::StuckProcess, "test".to_string()).with_confidence(1.5);
        assert_eq!(high.confidence, Some(1.0));

        let low = AgentFeedback::new(FeedbackKind::StuckProcess, "test".to_string())
            .with_confidence(-0.5);
        assert_eq!(low.confidence, Some(0.0));
    }

    #[test]
    fn test_feedback_serialization() {
        let feedback = AgentFeedback::stuck_process("Test")
            .with_evidence("Evidence".to_string())
            .with_suggestion("Suggestion".to_string())
            .with_pid(123);

        let json = serde_json::to_string(&feedback);
        assert!(json.is_ok());

        let json_str = json.unwrap_or_default();
        let restored: Result<AgentFeedback, _> = serde_json::from_str(&json_str);
        assert!(restored.is_ok());

        if let Ok(r) = restored {
            assert_eq!(r.kind, FeedbackKind::StuckProcess);
            assert_eq!(r.message, "Test");
            assert_eq!(r.evidence, Some("Evidence".to_string()));
            assert_eq!(r.pid, Some(123));
        }
    }

    #[test]
    fn test_feedback_kind_display() {
        assert_eq!(
            FeedbackKind::StuckProcess.to_string(),
            "Process appears to be stuck"
        );
        assert_eq!(
            FeedbackKind::OutputTruncated.to_string(),
            "Output was truncated"
        );
    }
}
