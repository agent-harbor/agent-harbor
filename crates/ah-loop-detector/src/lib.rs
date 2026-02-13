// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent loop detection for the anti-halting system.
//!
//! This crate detects when an agent is stuck in a repetitive loop, such as
//! repeatedly running the same command, reading the same file, or executing
//! the same failing test. When a loop is detected, it generates human-readable
//! intervention messages to help break the cycle.
//!
//! # Overview
//!
//! Agents can get stuck in various types of loops:
//!
//! - **Command loops**: Repeating the same command multiple times (e.g., `git status` 5x)
//! - **Read loops**: Reading the same file repeatedly
//! - **Test loops**: Running the same failing test over and over
//! - **Oscillation patterns**: Alternating between commands (A→B→A→B)
//!
//! This crate monitors agent actions and detects these patterns early,
//! allowing the system to intervene before resources are wasted.
//!
//! # Architecture
//!
//! The crate is organized into several modules:
//!
//! - [`history`]: Action history tracking with configurable depth
//! - [`patterns`]: Loop pattern definitions and types
//! - [`similarity`]: Command similarity algorithms (Levenshtein distance)
//! - [`detection`]: Main loop detector implementation
//! - [`intervention`]: Human-readable intervention message generation
//!
//! # Quick Start
//!
//! ```
//! use ah_loop_detector::{LoopDetector, LoopDetectorConfig, AgentAction};
//!
//! // Create a detector with default configuration
//! let mut detector = LoopDetector::new(LoopDetectorConfig::default());
//!
//! // Record agent actions as they occur
//! detector.record_action(AgentAction::command("git status"));
//! detector.record_action(AgentAction::command("git status"));
//! detector.record_action(AgentAction::command("git status"));
//!
//! // Check for loop detection
//! if let Some(pattern) = detector.detect() {
//!     let message = pattern.intervention_message();
//!     println!("Loop detected! {}", message);
//! }
//! ```
//!
//! # Configuration
//!
//! The detector is highly configurable:
//!
//! ```
//! use ah_loop_detector::LoopDetectorConfig;
//!
//! let config = LoopDetectorConfig::default()
//!     .with_history_depth(30)           // Track last 30 actions
//!     .with_command_loop_threshold(5)   // 5 repeats triggers command loop
//!     .with_oscillation_cycles(3)       // 3 cycles triggers oscillation
//!     .with_similarity_threshold(0.95); // 95% similarity = same command
//! ```
//!
//! # Similarity Detection
//!
//! Commands are compared using Levenshtein distance to handle minor variations:
//!
//! ```
//! use ah_loop_detector::command_similarity;
//!
//! // Commands are normalized before comparison, so whitespace variations match
//! let similarity = command_similarity("git status", "git  status");
//! assert!(similarity > 0.95);  // After normalization, these are identical
//! ```
//!
//! # Intervention Messages
//!
//! When a loop is detected, the crate generates helpful intervention messages
//! that include:
//!
//! - The type of loop detected
//! - The specific pattern observed
//! - Suggested remediation actions
//!
//! # Safety
//!
//! This crate denies the use of `unwrap` and `expect` to ensure robust
//! error handling throughout the codebase.

// Deny unsafe unwrap/expect patterns for safety
#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod detection;
pub mod history;
pub mod intervention;
pub mod patterns;
pub mod similarity;

// Re-export commonly used types for convenience
pub use detection::{LoopDetector, LoopDetectorConfig};
pub use history::{ActionHistory, AgentAction, TestResult};
pub use intervention::InterventionMessage;
pub use patterns::LoopPattern;
pub use similarity::{command_similarity, normalize_command, normalized_levenshtein};

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that detects a simple command loop (same command repeated N times).
    #[test]
    fn test_command_loop() {
        let mut detector = LoopDetector::new(LoopDetectorConfig::default());

        // Record the same command 5 times (default threshold is 3)
        for _ in 0..5 {
            detector.record_action(AgentAction::command("git status"));
        }

        let pattern = detector.detect();
        assert!(pattern.is_some(), "Should detect command loop");

        if let Some(LoopPattern::CommandLoop { command, count }) = pattern {
            assert_eq!(command, "git status");
            assert_eq!(count, 5);
        } else {
            panic!("Expected CommandLoop pattern");
        }
    }

    /// Test that detects repeated file reads.
    #[test]
    fn test_read_loop() {
        let mut detector = LoopDetector::new(LoopDetectorConfig::default());

        // Read the same file 4 times
        for _ in 0..4 {
            detector.record_action(AgentAction::file_read("/home/user/config.toml"));
        }

        let pattern = detector.detect();
        assert!(pattern.is_some(), "Should detect read loop");

        if let Some(LoopPattern::ReadLoop { path, count }) = pattern {
            assert_eq!(path.to_string_lossy(), "/home/user/config.toml");
            assert_eq!(count, 4);
        } else {
            panic!("Expected ReadLoop pattern");
        }
    }

    /// Test that detects repeated test failures.
    #[test]
    fn test_test_loop() {
        let mut detector = LoopDetector::new(LoopDetectorConfig::default());

        // Run the same failing test 4 times
        for _ in 0..4 {
            detector.record_action(AgentAction::test_run(
                "test_authentication",
                TestResult::Failed {
                    message: "assertion failed".to_string(),
                },
            ));
        }

        let pattern = detector.detect();
        assert!(pattern.is_some(), "Should detect test loop");

        if let Some(LoopPattern::TestLoop {
            test_name,
            count,
            last_result,
        }) = pattern
        {
            assert_eq!(test_name, "test_authentication");
            assert_eq!(count, 4);
            assert!(matches!(last_result, TestResult::Failed { .. }));
        } else {
            panic!("Expected TestLoop pattern");
        }
    }

    /// Test that detects oscillation patterns (A→B→A→B).
    #[test]
    fn test_oscillation() {
        let mut detector = LoopDetector::new(
            LoopDetectorConfig::default().with_oscillation_cycles(2), // Detect after 2 cycles
        );

        // Oscillate between two commands: A→B→A→B
        detector.record_action(AgentAction::command("make build"));
        detector.record_action(AgentAction::command("make test"));
        detector.record_action(AgentAction::command("make build"));
        detector.record_action(AgentAction::command("make test"));

        let pattern = detector.detect();
        assert!(pattern.is_some(), "Should detect oscillation");

        if let Some(LoopPattern::Oscillation { pattern, cycles }) = pattern {
            assert_eq!(pattern.len(), 2);
            assert!(pattern.contains(&"make build".to_string()));
            assert!(pattern.contains(&"make test".to_string()));
            assert_eq!(cycles, 2);
        } else {
            panic!("Expected Oscillation pattern");
        }
    }

    /// Test that commands with <5% difference are considered the same.
    #[test]
    fn test_similarity_threshold() {
        // Test with default 95% threshold (5% difference allowed)
        let sim1 = command_similarity("git status", "git  status");
        assert!(
            sim1 >= 0.95,
            "Commands with extra space should be very similar"
        );

        let sim2 = command_similarity("ls -la", "ls -la");
        assert_eq!(sim2, 1.0, "Identical commands should have similarity 1.0");

        let sim3 = command_similarity("cat file.txt", "cat other.txt");
        assert!(
            sim3 < 0.95,
            "Different filenames should have lower similarity"
        );

        // Test near-threshold cases
        let sim4 = command_similarity("git status --short", "git status --short ");
        assert!(
            sim4 >= 0.95,
            "Trailing space should be within threshold after normalization"
        );
    }

    /// Test that varied commands don't trigger loop detection.
    #[test]
    fn test_no_loop_varied_commands() {
        let mut detector = LoopDetector::new(LoopDetectorConfig::default());

        // Run different commands
        detector.record_action(AgentAction::command("git status"));
        detector.record_action(AgentAction::command("cargo build"));
        detector.record_action(AgentAction::command("cargo test"));
        detector.record_action(AgentAction::command("ls -la"));
        detector.record_action(AgentAction::command("cat README.md"));

        let pattern = detector.detect();
        assert!(
            pattern.is_none(),
            "Varied commands should not trigger loop detection"
        );
    }

    /// Test that intervention messages are human-readable.
    #[test]
    fn test_intervention_message() {
        let pattern = LoopPattern::CommandLoop {
            command: "git status".to_string(),
            count: 5,
        };

        let message = pattern.intervention_message();

        // The message should be informative
        assert!(!message.summary().is_empty());
        assert!(message.summary().contains("git status"));
        assert!(!message.suggestions().is_empty());

        // Test other pattern types
        let read_pattern = LoopPattern::ReadLoop {
            path: "/home/user/file.txt".into(),
            count: 4,
        };
        let read_message = read_pattern.intervention_message();
        assert!(read_message.summary().contains("file.txt"));

        let oscillation = LoopPattern::Oscillation {
            pattern: vec!["A".to_string(), "B".to_string()],
            cycles: 3,
        };
        let osc_message = oscillation.intervention_message();
        assert!(osc_message.summary().contains("oscillating"));
    }

    /// Integration test for the complete workflow.
    #[test]
    fn test_complete_workflow() {
        let config = LoopDetectorConfig::default()
            .with_history_depth(10)
            .with_command_loop_threshold(3);

        let mut detector = LoopDetector::new(config);

        // No loop initially
        assert!(detector.detect().is_none());

        // Add some varied actions
        detector.record_action(AgentAction::command("cargo check"));
        detector.record_action(AgentAction::file_read("/Cargo.toml"));
        assert!(detector.detect().is_none());

        // Now add repeated commands
        detector.record_action(AgentAction::command("cargo test"));
        detector.record_action(AgentAction::command("cargo test"));
        detector.record_action(AgentAction::command("cargo test"));

        // Should detect the loop
        let pattern = detector.detect();
        assert!(pattern.is_some());

        // Generate intervention
        let message = pattern.as_ref().map(|p| p.intervention_message());
        assert!(message.is_some());

        // Clear history and verify no loop
        detector.clear();
        assert!(detector.detect().is_none());
    }

    /// Test serialization of patterns.
    #[test]
    fn test_pattern_serialization() {
        let pattern = LoopPattern::CommandLoop {
            command: "test".to_string(),
            count: 3,
        };
        let json = serde_json::to_string(&pattern);
        assert!(json.is_ok());

        let test_pattern = LoopPattern::TestLoop {
            test_name: "test_foo".to_string(),
            count: 2,
            last_result: TestResult::Failed {
                message: "error".to_string(),
            },
        };
        let json = serde_json::to_string(&test_pattern);
        assert!(json.is_ok());
    }

    /// Test that history respects depth limits.
    #[test]
    fn test_history_depth_limit() {
        let config = LoopDetectorConfig::default().with_history_depth(5);
        let mut detector = LoopDetector::new(config);

        // Add more actions than the depth limit
        for i in 0..10 {
            detector.record_action(AgentAction::command(format!("command_{i}")));
        }

        // History should only contain the last 5 actions
        assert_eq!(detector.history_len(), 5);
    }

    /// Test re-exports are accessible.
    #[test]
    fn test_reexports() {
        // LoopDetector
        let _ = LoopDetector::new(LoopDetectorConfig::default());

        // LoopDetectorConfig
        let _ = LoopDetectorConfig::default();

        // ActionHistory
        let _ = ActionHistory::new(10);

        // AgentAction
        let _ = AgentAction::command("test");
        let _ = AgentAction::file_read("/test");
        let _ = AgentAction::test_run("test", TestResult::Passed);

        // TestResult
        let _ = TestResult::Passed;
        let _ = TestResult::Failed {
            message: "err".to_string(),
        };

        // LoopPattern
        let _ = LoopPattern::CommandLoop {
            command: "test".to_string(),
            count: 1,
        };

        // InterventionMessage
        let pattern = LoopPattern::CommandLoop {
            command: "test".to_string(),
            count: 1,
        };
        let _ = pattern.intervention_message();

        // Similarity functions
        let _ = normalized_levenshtein("a", "b");
        let _ = command_similarity("a", "b");
        let _ = normalize_command("  Test  ");
    }
}
