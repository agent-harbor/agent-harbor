// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Intervention message generation for detected loops.
//!
//! When a loop pattern is detected, this module generates human-readable
//! intervention messages that describe the problem and suggest remediation
//! actions.
//!
//! # Message Structure
//!
//! An intervention message includes:
//!
//! - **Summary**: A clear description of the detected loop pattern
//! - **Pattern Details**: Specific information about what was repeated
//! - **Suggestions**: Actionable remediation steps
//!
//! # Example
//!
//! ```
//! use ah_loop_detector::{LoopPattern, InterventionMessage};
//!
//! let pattern = LoopPattern::CommandLoop {
//!     command: "git status".to_string(),
//!     count: 5,
//! };
//!
//! let message = pattern.intervention_message();
//!
//! println!("Summary: {}", message.summary());
//! for suggestion in message.suggestions() {
//!     println!("- {}", suggestion);
//! }
//! ```

use crate::history::TestResult;
use crate::patterns::LoopPattern;
use serde::{Deserialize, Serialize};

/// A human-readable intervention message for a detected loop.
///
/// This struct provides all the information needed to communicate
/// the loop detection to a user or agent, including actionable
/// suggestions for breaking the loop.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InterventionMessage {
    /// Brief summary of the detected pattern.
    summary: String,

    /// Detailed description of the pattern.
    details: String,

    /// Suggested remediation actions.
    suggestions: Vec<String>,

    /// Severity level (1-3).
    severity: u8,
}

impl InterventionMessage {
    /// Creates an intervention message for the given loop pattern.
    ///
    /// This is the primary constructor that analyzes the pattern
    /// and generates appropriate messaging.
    #[must_use]
    pub fn for_pattern(pattern: &LoopPattern) -> Self {
        match pattern {
            LoopPattern::CommandLoop { command, count } => Self::for_command_loop(command, *count),
            LoopPattern::ReadLoop { path, count } => {
                let path_str = path.to_string_lossy().to_string();
                Self::for_read_loop(&path_str, *count)
            }
            LoopPattern::TestLoop {
                test_name,
                count,
                last_result,
            } => Self::for_test_loop(test_name, *count, last_result),
            LoopPattern::Oscillation { pattern, cycles } => Self::for_oscillation(pattern, *cycles),
        }
    }

    /// Creates a message for a command loop.
    fn for_command_loop(command: &str, count: usize) -> Self {
        let truncated_cmd = if command.len() > 50 {
            format!("{}...", &command[..47])
        } else {
            command.to_string()
        };

        let severity = if count >= 10 {
            3
        } else if count >= 5 {
            2
        } else {
            1
        };

        let suggestions = vec![
            "Consider why this command is being repeated. Is its output changing?".to_string(),
            "If waiting for a change, specify what you're waiting for and check less frequently."
                .to_string(),
            "If the command isn't producing useful information, try a different approach."
                .to_string(),
            format!(
                "You've run this command {} times. Take a step back and reassess.",
                count
            ),
        ];

        Self {
            summary: format!(
                "Loop detected: command '{}' has been executed {} times in a row",
                truncated_cmd, count
            ),
            details: format!(
                "The agent has repeatedly executed the same command without making progress. \
                 Command: '{}' (executed {} times)",
                command, count
            ),
            suggestions,
            severity,
        }
    }

    /// Creates a message for a read loop.
    fn for_read_loop(path: &str, count: usize) -> Self {
        let filename = std::path::Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string());

        let severity = if count >= 8 {
            3
        } else if count >= 4 {
            2
        } else {
            1
        };

        let suggestions = vec![
            format!(
                "File '{}' has been read {} times. The content likely hasn't changed.",
                filename, count
            ),
            "Consider caching the file contents if you need to reference them multiple times."
                .to_string(),
            "If you're checking for changes, consider using file watching instead of polling."
                .to_string(),
            "Take note of the file contents and avoid re-reading unless you expect changes."
                .to_string(),
        ];

        Self {
            summary: format!(
                "Loop detected: file '{}' has been read {} times",
                filename, count
            ),
            details: format!(
                "The agent has repeatedly read the same file. \
                 Path: '{}' (read {} times)",
                path, count
            ),
            suggestions,
            severity,
        }
    }

    /// Creates a message for a test loop.
    fn for_test_loop(test_name: &str, count: usize, last_result: &TestResult) -> Self {
        let result_str = match last_result {
            TestResult::Passed => "passing",
            TestResult::Failed { .. } => "failing",
            TestResult::Skipped { .. } => "being skipped",
        };

        let severity = match (count, last_result.is_failed()) {
            (c, true) if c >= 6 => 3,
            (c, true) if c >= 3 => 3,
            (c, false) if c >= 6 => 2,
            _ => 1,
        };

        let mut suggestions = vec![format!(
            "Test '{}' has been run {} times and is still {}.",
            test_name, count, result_str
        )];

        if last_result.is_failed() {
            suggestions.extend([
                "Running the same failing test repeatedly won't fix the underlying issue.".to_string(),
                "Analyze the failure message carefully and modify the code to address the root cause.".to_string(),
                "Consider adding debug logging or stepping through the code to understand the failure.".to_string(),
            ]);

            if let Some(msg) = last_result.failure_message() {
                let truncated_msg = if msg.len() > 100 {
                    format!("{}...", &msg[..97])
                } else {
                    msg.to_string()
                };
                suggestions.push(format!("Last failure: {}", truncated_msg));
            }
        } else {
            suggestions.extend([
                "If the test is passing, there's no need to run it repeatedly.".to_string(),
                "Move on to other work or run the full test suite if needed.".to_string(),
            ]);
        }

        Self {
            summary: format!(
                "Loop detected: test '{}' has been run {} times ({})",
                test_name, count, result_str
            ),
            details: format!(
                "The agent has repeatedly run the same test. \
                 Test: '{}', Result: {}, Runs: {}",
                test_name, last_result, count
            ),
            suggestions,
            severity,
        }
    }

    /// Creates a message for an oscillation pattern.
    fn for_oscillation(pattern: &[String], cycles: usize) -> Self {
        let pattern_str = pattern.join(" -> ");
        let truncated_pattern = if pattern_str.len() > 60 {
            format!("{}...", &pattern_str[..57])
        } else {
            pattern_str.clone()
        };

        let severity = if cycles >= 5 {
            3
        } else if cycles >= 3 {
            2
        } else {
            1
        };

        let suggestions = vec![
            format!(
                "Detected oscillating pattern [{}] repeated {} times.",
                truncated_pattern, cycles
            ),
            "This often indicates that fixing one issue causes another, leading to endless back-and-forth.".to_string(),
            "Step back and consider the root cause that's creating this cycle.".to_string(),
            "Try a different approach that addresses both issues simultaneously.".to_string(),
            "Consider if there's a dependency or ordering issue causing the oscillation.".to_string(),
        ];

        Self {
            summary: format!(
                "Loop detected: oscillating between actions [{}] for {} cycles",
                truncated_pattern, cycles
            ),
            details: format!(
                "The agent is alternating between the same actions repeatedly. \
                 Pattern: [{}], Cycles: {}",
                pattern_str, cycles
            ),
            suggestions,
            severity,
        }
    }

    /// Returns the summary of the detected loop.
    #[must_use]
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// Returns detailed description of the detected loop.
    #[must_use]
    pub fn details(&self) -> &str {
        &self.details
    }

    /// Returns suggested remediation actions.
    #[must_use]
    pub fn suggestions(&self) -> &[String] {
        &self.suggestions
    }

    /// Returns the severity level (1-3).
    #[must_use]
    pub fn severity(&self) -> u8 {
        self.severity
    }

    /// Formats the message for display to a human or agent.
    ///
    /// Returns a multi-line string with the summary, details, and suggestions.
    #[must_use]
    pub fn format_for_display(&self) -> String {
        let mut output = String::new();

        // Header with severity indicator
        let severity_indicator = match self.severity {
            1 => "[NOTICE]",
            2 => "[WARNING]",
            _ => "[CRITICAL]",
        };

        output.push_str(&format!("{} {}\n\n", severity_indicator, self.summary));
        output.push_str(&format!("{}\n\n", self.details));
        output.push_str("Suggestions:\n");

        for (i, suggestion) in self.suggestions.iter().enumerate() {
            output.push_str(&format!("{}. {}\n", i + 1, suggestion));
        }

        output
    }

    /// Returns a brief, single-line message suitable for logging.
    #[must_use]
    pub fn brief(&self) -> String {
        format!(
            "[{}] {}",
            match self.severity {
                1 => "NOTICE",
                2 => "WARNING",
                _ => "CRITICAL",
            },
            self.summary
        )
    }
}

impl std::fmt::Display for InterventionMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.format_for_display())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_command_loop_message() {
        let pattern = LoopPattern::CommandLoop {
            command: "git status".to_string(),
            count: 5,
        };

        let message = InterventionMessage::for_pattern(&pattern);

        assert!(message.summary().contains("git status"));
        assert!(message.summary().contains("5"));
        assert!(!message.suggestions().is_empty());
        assert!(message.severity() >= 1);
    }

    #[test]
    fn test_read_loop_message() {
        let pattern = LoopPattern::ReadLoop {
            path: PathBuf::from("/home/user/config.toml"),
            count: 4,
        };

        let message = InterventionMessage::for_pattern(&pattern);

        assert!(message.summary().contains("config.toml"));
        assert!(message.summary().contains("4"));
        assert!(!message.suggestions().is_empty());
    }

    #[test]
    fn test_test_loop_message_failed() {
        let pattern = LoopPattern::TestLoop {
            test_name: "test_auth".to_string(),
            count: 3,
            last_result: TestResult::Failed {
                message: "assertion failed: expected true, got false".to_string(),
            },
        };

        let message = InterventionMessage::for_pattern(&pattern);

        assert!(message.summary().contains("test_auth"));
        assert!(message.summary().contains("failing"));
        // Should include failure-specific advice
        assert!(
            message
                .suggestions()
                .iter()
                .any(|s| s.contains("failing") || s.contains("failure"))
        );
    }

    #[test]
    fn test_test_loop_message_passed() {
        let pattern = LoopPattern::TestLoop {
            test_name: "test_auth".to_string(),
            count: 3,
            last_result: TestResult::Passed,
        };

        let message = InterventionMessage::for_pattern(&pattern);

        assert!(message.summary().contains("passing"));
        // Should suggest moving on since test is passing
        assert!(
            message
                .suggestions()
                .iter()
                .any(|s| s.contains("passing") || s.contains("Move on"))
        );
    }

    #[test]
    fn test_oscillation_message() {
        let pattern = LoopPattern::Oscillation {
            pattern: vec!["make build".to_string(), "make test".to_string()],
            cycles: 3,
        };

        let message = InterventionMessage::for_pattern(&pattern);

        assert!(message.summary().contains("oscillating"));
        assert!(message.summary().contains("make build"));
        assert!(message.summary().contains("make test"));
        assert!(!message.suggestions().is_empty());
    }

    #[test]
    fn test_severity_levels() {
        let low = LoopPattern::CommandLoop {
            command: "test".to_string(),
            count: 3,
        };
        assert_eq!(InterventionMessage::for_pattern(&low).severity(), 1);

        let medium = LoopPattern::CommandLoop {
            command: "test".to_string(),
            count: 5,
        };
        assert_eq!(InterventionMessage::for_pattern(&medium).severity(), 2);

        let high = LoopPattern::CommandLoop {
            command: "test".to_string(),
            count: 10,
        };
        assert_eq!(InterventionMessage::for_pattern(&high).severity(), 3);
    }

    #[test]
    fn test_format_for_display() {
        let pattern = LoopPattern::CommandLoop {
            command: "git status".to_string(),
            count: 5,
        };

        let message = InterventionMessage::for_pattern(&pattern);
        let display = message.format_for_display();

        assert!(display.contains("[WARNING]"));
        assert!(display.contains("git status"));
        assert!(display.contains("Suggestions:"));
        assert!(display.contains("1."));
    }

    #[test]
    fn test_brief_message() {
        let pattern = LoopPattern::CommandLoop {
            command: "git status".to_string(),
            count: 10,
        };

        let message = InterventionMessage::for_pattern(&pattern);
        let brief = message.brief();

        assert!(brief.contains("[CRITICAL]"));
        assert!(brief.contains("git status"));
        assert!(!brief.contains('\n'));
    }

    #[test]
    fn test_long_command_truncation() {
        let long_cmd =
            "this is a very long command that exceeds the truncation limit and should be shortened";
        let pattern = LoopPattern::CommandLoop {
            command: long_cmd.to_string(),
            count: 3,
        };

        let message = InterventionMessage::for_pattern(&pattern);
        assert!(message.summary().contains("..."));
        assert!(message.summary().len() < long_cmd.len() + 100);
    }

    #[test]
    fn test_serialization() {
        let pattern = LoopPattern::CommandLoop {
            command: "test".to_string(),
            count: 3,
        };

        let message = InterventionMessage::for_pattern(&pattern);
        let json = serde_json::to_string(&message);
        assert!(json.is_ok());

        let json_str = json.as_ref().map(|s| s.as_str()).unwrap_or("");
        assert!(json_str.contains("summary"));
        assert!(json_str.contains("suggestions"));
    }

    #[test]
    fn test_display_trait() {
        let pattern = LoopPattern::CommandLoop {
            command: "test".to_string(),
            count: 3,
        };

        let message = InterventionMessage::for_pattern(&pattern);
        let display = format!("{}", message);

        assert!(!display.is_empty());
        assert!(display.contains("test"));
    }
}
