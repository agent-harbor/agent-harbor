// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Loop pattern definitions and types.
//!
//! This module defines the various loop patterns that can be detected by the
//! loop detector. Each pattern represents a different type of repetitive
//! behavior that indicates an agent might be stuck.
//!
//! # Pattern Types
//!
//! - [`LoopPattern::CommandLoop`]: Same command repeated N times
//! - [`LoopPattern::ReadLoop`]: Same file read repeatedly
//! - [`LoopPattern::TestLoop`]: Same test executed repeatedly
//! - [`LoopPattern::Oscillation`]: Alternating pattern (A→B→A→B)
//!
//! # Example
//!
//! ```
//! use ah_loop_detector::LoopPattern;
//! use std::path::PathBuf;
//!
//! let pattern = LoopPattern::CommandLoop {
//!     command: "git status".to_string(),
//!     count: 5,
//! };
//!
//! let message = pattern.intervention_message();
//! println!("{}", message.summary());
//! ```

use crate::history::TestResult;
use crate::intervention::InterventionMessage;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Represents a detected loop pattern in agent behavior.
///
/// When the loop detector identifies repetitive behavior, it returns one
/// of these patterns describing what type of loop was detected and the
/// details of the pattern.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoopPattern {
    /// Same command repeated N times in a row.
    ///
    /// This pattern indicates the agent is repeatedly executing the same
    /// command, which is usually a sign of getting stuck.
    ///
    /// # Example
    ///
    /// Detected when:
    /// 1. `git status`
    /// 2. `git status`
    /// 3. `git status`
    /// 4. `git status`
    /// 5. `git status`
    CommandLoop {
        /// The command that was repeated.
        command: String,
        /// Number of times the command was executed.
        count: usize,
    },

    /// Same file read repeatedly.
    ///
    /// This pattern indicates the agent is reading the same file multiple
    /// times, possibly hoping for different content or missing that it
    /// already has the information.
    ReadLoop {
        /// Path to the file that was read repeatedly.
        path: PathBuf,
        /// Number of times the file was read.
        count: usize,
    },

    /// Same test executed repeatedly (often with same failure).
    ///
    /// This pattern indicates the agent is running the same test over and
    /// over, usually without making progress on fixing the underlying issue.
    TestLoop {
        /// Name of the test that was run repeatedly.
        test_name: String,
        /// Number of times the test was executed.
        count: usize,
        /// Result of the most recent test execution.
        last_result: TestResult,
    },

    /// Alternating pattern: A→B→A→B.
    ///
    /// This pattern indicates the agent is oscillating between two or more
    /// actions, which often happens when trying to fix an issue causes
    /// another issue, leading to an endless back-and-forth.
    ///
    /// # Example
    ///
    /// Detected when:
    /// 1. `make build`
    /// 2. `make test`
    /// 3. `make build`
    /// 4. `make test`
    Oscillation {
        /// The sequence of commands that form the oscillation pattern.
        /// For example, `["make build", "make test"]` for A→B→A→B.
        pattern: Vec<String>,
        /// Number of complete cycles detected.
        cycles: usize,
    },
}

impl LoopPattern {
    /// Returns the type of loop pattern as a string.
    #[must_use]
    pub fn pattern_type(&self) -> &'static str {
        match self {
            Self::CommandLoop { .. } => "command_loop",
            Self::ReadLoop { .. } => "read_loop",
            Self::TestLoop { .. } => "test_loop",
            Self::Oscillation { .. } => "oscillation",
        }
    }

    /// Returns the repetition count or cycle count for the pattern.
    #[must_use]
    pub fn count(&self) -> usize {
        match self {
            Self::CommandLoop { count, .. } => *count,
            Self::ReadLoop { count, .. } => *count,
            Self::TestLoop { count, .. } => *count,
            Self::Oscillation { cycles, .. } => *cycles,
        }
    }

    /// Returns a brief description of the pattern.
    #[must_use]
    pub fn brief_description(&self) -> String {
        match self {
            Self::CommandLoop { command, count } => {
                let truncated = if command.len() > 30 {
                    format!("{}...", &command[..27])
                } else {
                    command.clone()
                };
                format!("Command '{}' repeated {} times", truncated, count)
            }
            Self::ReadLoop { path, count } => {
                let filename = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.to_string_lossy().to_string());
                format!("File '{}' read {} times", filename, count)
            }
            Self::TestLoop {
                test_name,
                count,
                last_result,
            } => {
                let result_str = if last_result.is_passed() {
                    "passing"
                } else if last_result.is_failed() {
                    "failing"
                } else {
                    "skipped"
                };
                format!("Test '{}' run {} times ({})", test_name, count, result_str)
            }
            Self::Oscillation { pattern, cycles } => {
                let pattern_str = pattern.join(" -> ");
                let truncated = if pattern_str.len() > 40 {
                    format!("{}...", &pattern_str[..37])
                } else {
                    pattern_str
                };
                format!("Oscillating [{}] for {} cycles", truncated, cycles)
            }
        }
    }

    /// Generates an intervention message for this pattern.
    ///
    /// The message includes:
    /// - A summary of the detected pattern
    /// - Suggested remediation actions
    ///
    /// # Returns
    ///
    /// An [`InterventionMessage`] with details about the loop and suggestions.
    #[must_use]
    pub fn intervention_message(&self) -> InterventionMessage {
        InterventionMessage::for_pattern(self)
    }

    /// Returns the severity level of the loop pattern.
    ///
    /// Higher values indicate more severe loops that require more urgent
    /// intervention.
    ///
    /// - Low (1): Minor repetition, might be intentional
    /// - Medium (2): Concerning repetition, likely stuck
    /// - High (3): Severe repetition, definitely stuck
    #[must_use]
    pub fn severity(&self) -> u8 {
        match self {
            Self::CommandLoop { count, .. } => {
                if *count >= 10 {
                    3
                } else if *count >= 5 {
                    2
                } else {
                    1
                }
            }
            Self::ReadLoop { count, .. } => {
                if *count >= 8 {
                    3
                } else if *count >= 4 {
                    2
                } else {
                    1
                }
            }
            Self::TestLoop {
                count, last_result, ..
            } => {
                // Failing tests repeated many times are more severe
                let base = if last_result.is_failed() { 1 } else { 0 };
                if *count >= 6 {
                    3
                } else if *count >= 3 {
                    2 + base
                } else {
                    1 + base
                }
            }
            Self::Oscillation { cycles, .. } => {
                if *cycles >= 5 {
                    3
                } else if *cycles >= 3 {
                    2
                } else {
                    1
                }
            }
        }
    }

    /// Returns true if this pattern indicates the agent is definitely stuck.
    ///
    /// High severity patterns (severity >= 3) are considered definite loops.
    #[must_use]
    pub fn is_definite_loop(&self) -> bool {
        self.severity() >= 3
    }
}

impl std::fmt::Display for LoopPattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.brief_description())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_command_loop() {
        let pattern = LoopPattern::CommandLoop {
            command: "git status".to_string(),
            count: 5,
        };

        assert_eq!(pattern.pattern_type(), "command_loop");
        assert_eq!(pattern.count(), 5);
        assert!(pattern.brief_description().contains("git status"));
        assert!(pattern.brief_description().contains("5"));
    }

    #[test]
    fn test_read_loop() {
        let pattern = LoopPattern::ReadLoop {
            path: PathBuf::from("/home/user/config.toml"),
            count: 4,
        };

        assert_eq!(pattern.pattern_type(), "read_loop");
        assert_eq!(pattern.count(), 4);
        assert!(pattern.brief_description().contains("config.toml"));
    }

    #[test]
    fn test_test_loop() {
        let pattern = LoopPattern::TestLoop {
            test_name: "test_auth".to_string(),
            count: 3,
            last_result: TestResult::Failed {
                message: "error".to_string(),
            },
        };

        assert_eq!(pattern.pattern_type(), "test_loop");
        assert_eq!(pattern.count(), 3);
        assert!(pattern.brief_description().contains("test_auth"));
        assert!(pattern.brief_description().contains("failing"));
    }

    #[test]
    fn test_oscillation() {
        let pattern = LoopPattern::Oscillation {
            pattern: vec!["make build".to_string(), "make test".to_string()],
            cycles: 3,
        };

        assert_eq!(pattern.pattern_type(), "oscillation");
        assert_eq!(pattern.count(), 3);
        assert!(pattern.brief_description().contains("make build"));
        assert!(pattern.brief_description().contains("make test"));
    }

    #[test]
    fn test_severity_command_loop() {
        let low = LoopPattern::CommandLoop {
            command: "test".to_string(),
            count: 3,
        };
        assert_eq!(low.severity(), 1);

        let medium = LoopPattern::CommandLoop {
            command: "test".to_string(),
            count: 5,
        };
        assert_eq!(medium.severity(), 2);

        let high = LoopPattern::CommandLoop {
            command: "test".to_string(),
            count: 10,
        };
        assert_eq!(high.severity(), 3);
        assert!(high.is_definite_loop());
    }

    #[test]
    fn test_severity_test_loop_failed() {
        let failing = LoopPattern::TestLoop {
            test_name: "test".to_string(),
            count: 4,
            last_result: TestResult::Failed {
                message: "error".to_string(),
            },
        };
        // count=4 -> base severity 2, + 1 for failing = 3
        assert_eq!(failing.severity(), 3);

        let passing = LoopPattern::TestLoop {
            test_name: "test".to_string(),
            count: 4,
            last_result: TestResult::Passed,
        };
        // count=4 -> base severity 2, + 0 for passing = 2
        assert_eq!(passing.severity(), 2);
    }

    #[test]
    fn test_display() {
        let pattern = LoopPattern::CommandLoop {
            command: "git status".to_string(),
            count: 5,
        };
        let display = format!("{}", pattern);
        assert!(display.contains("git status"));
        assert!(display.contains("5"));
    }

    #[test]
    fn test_truncation_long_command() {
        let long_command = "this is a very long command that should be truncated for display";
        let pattern = LoopPattern::CommandLoop {
            command: long_command.to_string(),
            count: 3,
        };
        let desc = pattern.brief_description();
        assert!(desc.contains("..."));
        assert!(desc.len() < long_command.len() + 50);
    }

    #[test]
    fn test_serialization() {
        let pattern = LoopPattern::CommandLoop {
            command: "test".to_string(),
            count: 3,
        };
        let json = serde_json::to_string(&pattern);
        assert!(json.is_ok());

        let json_str = json.as_ref().map(|s| s.as_str()).unwrap_or("");
        assert!(json_str.contains("CommandLoop"));
        assert!(json_str.contains("test"));
    }
}
