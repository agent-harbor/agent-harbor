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
// The display text quotes arbitrary agent text; see [`shorten_for_display`].
#![cfg_attr(not(test), deny(clippy::string_slice))]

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

/// `text` as display text of at most `max_chars` characters: whole when it
/// fits, otherwise its first `max_chars - 3` characters and `...`.
///
/// The text is what the agent ran — a command, a test's failure message —
/// so it is arbitrary UTF-8, and the limit is counted in `char`s. A byte
/// offset (`&text[..47]`) panics when it lands inside a multi-byte character
/// (an em dash spans three bytes), and the live Anti-Halting Monitor builds
/// this text on the session's own path, where a release build aborts on a
/// panic (`specs/Agent-Anti-Halting.md` § "Safety Invariants" 1).
pub(crate) fn shorten_for_display(text: &str, max_chars: usize) -> String {
    if text.chars().nth(max_chars).is_none() {
        return text.to_string();
    }
    let kept: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{kept}...")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A healthy edit-and-build cycle is not a loop.
    ///
    /// `edit → cargo build` three times over is three builds, and the agent
    /// changed the code before every one of them. Counting them as a
    /// `command_loop` was the shipped behaviour before Agent Notification
    /// Channel M12's review; the line it publishes is `trust: substrate`
    /// class 1, injected into the agent's own context, so a false positive
    /// there is worse than silence.
    #[test]
    fn an_edit_between_repeats_is_not_a_command_loop() {
        let mut detector = LoopDetector::new(LoopDetectorConfig::default());
        for _ in 0..3 {
            detector.record_action(AgentAction::file_write("/work/src/lib.rs"));
            detector.record_action(AgentAction::command("cargo build"));
        }
        assert_eq!(
            detector.detect().map(|pattern| pattern.pattern_type()),
            None,
            "the agent changed the code before every build: {:?}",
            detector.detect()
        );

        // The same three builds with nothing changed between them are the
        // loop this detector exists for.
        detector.clear();
        detector.record_action(AgentAction::file_write("/work/src/lib.rs"));
        for _ in 0..3 {
            detector.record_action(AgentAction::command("cargo build"));
        }
        assert!(
            matches!(
                detector.detect(),
                Some(LoopPattern::CommandLoop { count: 3, .. })
            ),
            "three builds and nothing changed is a loop: {:?}",
            detector.detect()
        );
    }

    /// Two commands alternating is not an oscillation at the shipped
    /// default.
    ///
    /// `cargo build → cargo test → cargo build → cargo test` is what a
    /// working session looks like. The spec's threshold is "A→B→A→B pattern
    /// **>2 cycles**", which [`DEFAULT_OSCILLATION_CYCLES`] now matches; and
    /// an edit anywhere in the run ends it whatever the threshold.
    #[test]
    fn two_cycles_and_a_cycle_with_an_edit_are_not_oscillations() {
        let mut detector = LoopDetector::new(LoopDetectorConfig::default());
        for _ in 0..2 {
            detector.record_action(AgentAction::command("cargo build"));
            detector.record_action(AgentAction::command("cargo test"));
        }
        assert_eq!(
            detector.detect().map(|pattern| pattern.pattern_type()),
            None,
            "two cycles is under the threshold: {:?}",
            detector.detect()
        );

        // Three cycles, nothing changed: the pattern the spec names.
        detector.record_action(AgentAction::command("cargo build"));
        detector.record_action(AgentAction::command("cargo test"));
        assert!(
            matches!(detector.detect(), Some(LoopPattern::Oscillation { .. })),
            "three cycles and nothing changed is an oscillation: {:?}",
            detector.detect()
        );

        // The same three cycles with an edit in the middle are not.
        detector.clear();
        for cycle in 0..3 {
            if cycle == 1 {
                detector.record_action(AgentAction::file_write("/work/src/lib.rs"));
            }
            detector.record_action(AgentAction::command("cargo build"));
            detector.record_action(AgentAction::command("cargo test"));
        }
        assert_eq!(
            detector.detect().map(|pattern| pattern.pattern_type()),
            None,
            "the agent changed the code mid-run: {:?}",
            detector.detect()
        );
    }

    /// The read-before-edit contract is not a read loop.
    ///
    /// Claude Code's Edit tool refuses to run until the file has been read,
    /// so `read X → edit X → read X → edit X → read X` is the shape its
    /// own contract forces on every multi-edit. The spec already says a
    /// `read_loop` is the same file read "without edits"; this is that
    /// sentence, tested.
    #[test]
    fn the_read_before_edit_contract_is_not_a_read_loop() {
        let mut detector = LoopDetector::new(LoopDetectorConfig::default());
        for index in 0..3 {
            detector.record_action(AgentAction::file_read("/work/src/lib.rs"));
            if index < 2 {
                detector.record_action(AgentAction::file_write("/work/src/lib.rs"));
            }
        }
        assert_eq!(
            detector.detect().map(|pattern| pattern.pattern_type()),
            None,
            "the agent edited the file between the reads: {:?}",
            detector.detect()
        );

        // Reading the same file three times and changing nothing is the
        // loop.
        detector.clear();
        for _ in 0..3 {
            detector.record_action(AgentAction::file_read("/work/src/lib.rs"));
        }
        assert!(
            matches!(
                detector.detect(),
                Some(LoopPattern::ReadLoop { count: 3, .. })
            ),
            "three reads and nothing changed is a loop: {:?}",
            detector.detect()
        );
    }

    /// Re-running a failing test **after** changing the code is the right
    /// thing to do, and is not a test loop.
    #[test]
    fn an_edit_between_failing_test_runs_is_not_a_test_loop() {
        let failed = || TestResult::Failed {
            message: "assertion failed".to_string(),
        };
        let mut detector = LoopDetector::new(
            // A command threshold out of reach, so only the test rule can
            // fire here.
            LoopDetectorConfig::default().with_command_loop_threshold(50),
        );
        for _ in 0..4 {
            detector.record_action(AgentAction::file_write("/work/src/auth.rs"));
            detector.record_action(AgentAction::test_run("cargo test -p auth", failed()));
        }
        assert_eq!(
            detector.detect().map(|pattern| pattern.pattern_type()),
            None,
            "the agent changed the code before every run: {:?}",
            detector.detect()
        );

        detector.clear();
        for _ in 0..4 {
            detector.record_action(AgentAction::test_run("cargo test -p auth", failed()));
        }
        assert!(
            matches!(detector.detect(), Some(LoopPattern::TestLoop { .. })),
            "four identical failures and nothing changed is a loop: {:?}",
            detector.detect()
        );
    }

    /// The window itself: what [`ActionHistory::since_last_change`] returns.
    #[test]
    fn the_window_is_everything_since_the_last_change() {
        let mut history = ActionHistory::new(20);
        history.push(AgentAction::command("a"));
        history.push(AgentAction::file_read("/x"));
        // No change yet: the window is the whole history.
        assert_eq!(history.since_last_change().len(), 2);
        assert_eq!(history.commands_since_change(), vec!["a"]);

        history.push(AgentAction::file_write("/x"));
        assert!(
            history.since_last_change().is_empty(),
            "a change ends the window, and nothing has happened since"
        );
        assert!(history.commands_since_change().is_empty());
        assert!(history.file_reads_since_change().is_empty());
        assert!(history.test_runs_since_change().is_empty());
        // …while the unscoped projections still see everything.
        assert_eq!(history.commands(), vec!["a"]);
        assert_eq!(history.file_reads().len(), 1);

        history.push(AgentAction::command("b"));
        history.push(AgentAction::test_run("t", TestResult::Passed));
        assert_eq!(history.since_last_change().len(), 2);
        assert_eq!(history.commands_since_change(), vec!["b"]);
        assert_eq!(history.test_runs_since_change().len(), 1);
    }

    /// A write is an action like any other: it is in the history, it has a
    /// type and a description, and it is the only one that is a change.
    #[test]
    fn a_write_is_an_action_and_the_only_change() {
        let write = AgentAction::file_write("/work/src/lib.rs");
        assert_eq!(write.action_type(), "file_write");
        assert_eq!(write.brief_description(), "lib.rs");
        assert_eq!(
            write.as_file_write().map(std::path::PathBuf::as_path),
            Some(std::path::Path::new("/work/src/lib.rs"))
        );
        assert!(write.timestamp().is_some());
        assert!(write.is_change());
        for other in [
            AgentAction::command("cargo build"),
            AgentAction::file_read("/work/src/lib.rs"),
            AgentAction::test_run("t", TestResult::Passed),
        ] {
            assert!(!other.is_change(), "{other} is not a change");
        }
    }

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

/// The detector's display text quotes what the agent ran: its commands and
/// its tests' failure messages. Both are arbitrary UTF-8, and the live
/// Anti-Halting Monitor builds this text on the session's own path
/// (`check_loop_detection`), where a panic in a release build
/// (`panic = "abort"`) ends `ah` and the agent with it.
#[cfg(test)]
mod multi_byte_tests {
    use super::*;

    /// Multi-byte characters of every width: an em dash (3 bytes), a CJK
    /// ideograph (3), an emoji (4), and a letter with a combining acute
    /// accent (1 + 2, two `char`s).
    const MULTI_BYTE: [&str; 4] = ["—", "中", "😀", "e\u{301}"];

    /// Long text with `ch` at every byte offset from 0 to 110 in ASCII
    /// padding, so that it straddles every cut the display text makes (after
    /// 27, 37, 47, 57 and 97 characters).
    fn every_placement(ch: &str) -> impl Iterator<Item = String> + '_ {
        (0..=110).map(move |offset| format!("{}{ch}{}", "x".repeat(offset), "y".repeat(120)))
    }

    #[test]
    fn command_loop_text_survives_multi_byte_commands() {
        for ch in MULTI_BYTE {
            for command in every_placement(ch) {
                let pattern = LoopPattern::CommandLoop {
                    command: command.clone(),
                    count: 3,
                };
                let message = pattern.intervention_message();
                assert!(
                    message.summary().ends_with("' has been executed 3 times in a row"),
                    "{command:?}"
                );
                assert!(message.summary().contains("..."), "{command:?}");
                assert!(pattern.brief_description().contains("..."), "{command:?}");
                assert!(
                    AgentAction::command(command.clone()).brief_description().ends_with("..."),
                    "{command:?}"
                );
            }
        }
    }

    #[test]
    fn oscillation_text_survives_multi_byte_commands() {
        for ch in MULTI_BYTE {
            for command in every_placement(ch) {
                let pattern = LoopPattern::Oscillation {
                    pattern: vec![command.clone(), "make test".to_string()],
                    cycles: 3,
                };
                assert!(
                    pattern.intervention_message().summary().contains("..."),
                    "{command:?}"
                );
                assert!(pattern.brief_description().contains("..."), "{command:?}");
            }
        }
    }

    #[test]
    fn test_loop_text_survives_multi_byte_failure_messages() {
        for ch in MULTI_BYTE {
            for failure in every_placement(ch) {
                let pattern = LoopPattern::TestLoop {
                    test_name: "test_auth".to_string(),
                    count: 3,
                    last_result: TestResult::Failed {
                        message: failure.clone(),
                    },
                };
                let message = pattern.intervention_message();
                assert!(
                    message
                        .suggestions()
                        .iter()
                        .any(|line| line.starts_with("Last failure: ") && line.ends_with("...")),
                    "{failure:?}"
                );
            }
        }
    }

    /// The limits are counted in characters: a short command made of
    /// multi-byte characters is quoted whole, and a long one is cut to as
    /// many characters as an ASCII one.
    #[test]
    fn display_limits_are_counted_in_characters() {
        let short = "—".repeat(30);
        assert_eq!(
            AgentAction::command(short.clone()).brief_description(),
            short,
            "thirty em dashes are 90 bytes but only 30 characters"
        );
        assert_eq!(
            AgentAction::command("中".repeat(60)).brief_description(),
            format!("{}...", "中".repeat(47))
        );
        assert_eq!(
            AgentAction::command("a".repeat(60)).brief_description(),
            format!("{}...", "a".repeat(47))
        );
    }
}
