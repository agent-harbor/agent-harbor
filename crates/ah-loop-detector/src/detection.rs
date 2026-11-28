// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Loop detection implementation.
//!
//! This module provides the main [`LoopDetector`] struct which monitors
//! agent actions and detects repetitive patterns that indicate the agent
//! might be stuck in a loop.
//!
//! # Detection Algorithm
//!
//! The detector uses several strategies to identify loops:
//!
//! 1. **Command Loops**: Scans recent commands for consecutive identical
//!    (or near-identical) commands.
//!
//! 2. **Read Loops**: Tracks file read operations and detects when the
//!    same file is read multiple times in a row.
//!
//! 3. **Test Loops**: Monitors test executions and detects when the same
//!    test is run repeatedly, especially with failing results.
//!
//! 4. **Oscillation**: Detects alternating patterns where the agent
//!    switches between two or more actions repeatedly.
//!
//! # Configuration
//!
//! The detector is highly configurable via [`LoopDetectorConfig`]:
//!
//! - `history_depth`: How many actions to track (default: 20)
//! - `command_loop_threshold`: How many repeated commands trigger detection (default: 3)
//! - `read_loop_threshold`: How many repeated reads trigger detection (default: 3)
//! - `test_loop_threshold`: How many repeated tests trigger detection (default: 3)
//! - `oscillation_cycles`: How many A→B cycles trigger detection (default: 2)
//! - `similarity_threshold`: Minimum similarity for "same" command (default: 0.95)
//!
//! # Example
//!
//! ```
//! use ah_loop_detector::{LoopDetector, LoopDetectorConfig, AgentAction};
//!
//! let config = LoopDetectorConfig::default()
//!     .with_command_loop_threshold(4);
//!
//! let mut detector = LoopDetector::new(config);
//!
//! // No loop detected yet
//! detector.record_action(AgentAction::command("git status"));
//! detector.record_action(AgentAction::command("git status"));
//! detector.record_action(AgentAction::command("git status"));
//! assert!(detector.detect().is_none());
//!
//! // Fourth repetition triggers detection
//! detector.record_action(AgentAction::command("git status"));
//! assert!(detector.detect().is_some());
//! ```

use crate::history::{ActionHistory, AgentAction, TestResult};
use crate::patterns::LoopPattern;
use crate::similarity::{
    DEFAULT_SIMILARITY_THRESHOLD, normalized_chars, normalized_chars_are_same,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

/// Default number of actions to track in history.
pub const DEFAULT_HISTORY_DEPTH: usize = 20;

/// Default number of repeated commands to trigger loop detection.
pub const DEFAULT_COMMAND_LOOP_THRESHOLD: usize = 3;

/// Default number of repeated file reads to trigger loop detection.
pub const DEFAULT_READ_LOOP_THRESHOLD: usize = 3;

/// Default number of repeated test runs to trigger loop detection.
pub const DEFAULT_TEST_LOOP_THRESHOLD: usize = 3;

/// Default number of oscillation cycles to trigger loop detection.
pub const DEFAULT_OSCILLATION_CYCLES: usize = 3;

/// Configuration for the loop detector.
///
/// All thresholds and limits can be customized to tune detection sensitivity.
///
/// # Example
///
/// ```
/// use ah_loop_detector::LoopDetectorConfig;
///
/// let config = LoopDetectorConfig::default()
///     .with_history_depth(30)
///     .with_command_loop_threshold(5)
///     .with_similarity_threshold(0.90);
/// ```
#[derive(Debug, Clone)]
pub struct LoopDetectorConfig {
    /// Maximum number of actions to keep in history.
    pub history_depth: usize,

    /// Number of repeated commands to trigger loop detection.
    pub command_loop_threshold: usize,

    /// Number of repeated file reads to trigger loop detection.
    pub read_loop_threshold: usize,

    /// Number of repeated test runs to trigger loop detection.
    pub test_loop_threshold: usize,

    /// Number of oscillation cycles (A→B) to trigger detection.
    pub oscillation_cycles: usize,

    /// Minimum similarity score for commands to be considered "the same".
    /// Range: 0.0 to 1.0, where 1.0 means identical.
    pub similarity_threshold: f64,
}

impl Default for LoopDetectorConfig {
    fn default() -> Self {
        Self {
            history_depth: DEFAULT_HISTORY_DEPTH,
            command_loop_threshold: DEFAULT_COMMAND_LOOP_THRESHOLD,
            read_loop_threshold: DEFAULT_READ_LOOP_THRESHOLD,
            test_loop_threshold: DEFAULT_TEST_LOOP_THRESHOLD,
            oscillation_cycles: DEFAULT_OSCILLATION_CYCLES,
            similarity_threshold: DEFAULT_SIMILARITY_THRESHOLD,
        }
    }
}

impl LoopDetectorConfig {
    /// Creates a new configuration with default values.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the history depth.
    #[must_use]
    pub fn with_history_depth(mut self, depth: usize) -> Self {
        self.history_depth = depth;
        self
    }

    /// Sets the command loop detection threshold.
    #[must_use]
    pub fn with_command_loop_threshold(mut self, threshold: usize) -> Self {
        self.command_loop_threshold = threshold;
        self
    }

    /// Sets the read loop detection threshold.
    #[must_use]
    pub fn with_read_loop_threshold(mut self, threshold: usize) -> Self {
        self.read_loop_threshold = threshold;
        self
    }

    /// Sets the test loop detection threshold.
    #[must_use]
    pub fn with_test_loop_threshold(mut self, threshold: usize) -> Self {
        self.test_loop_threshold = threshold;
        self
    }

    /// Sets the oscillation cycle threshold.
    #[must_use]
    pub fn with_oscillation_cycles(mut self, cycles: usize) -> Self {
        self.oscillation_cycles = cycles;
        self
    }

    /// Sets the similarity threshold for command comparison.
    ///
    /// # Arguments
    ///
    /// * `threshold` - Minimum similarity (0.0 to 1.0). Default is 0.95 (5% difference allowed).
    #[must_use]
    pub fn with_similarity_threshold(mut self, threshold: f64) -> Self {
        self.similarity_threshold = threshold.clamp(0.0, 1.0);
        self
    }
}

/// Detects loop patterns in agent behavior.
///
/// The detector maintains a history of recent agent actions and analyzes
/// them to detect repetitive patterns that indicate the agent is stuck.
///
/// # Example
///
/// ```
/// use ah_loop_detector::{LoopDetector, LoopDetectorConfig, AgentAction};
///
/// let mut detector = LoopDetector::new(LoopDetectorConfig::default());
///
/// detector.record_action(AgentAction::command("cargo build"));
/// detector.record_action(AgentAction::command("cargo build"));
/// detector.record_action(AgentAction::command("cargo build"));
///
/// if let Some(pattern) = detector.detect() {
///     println!("Loop detected: {}", pattern);
/// }
/// ```
#[derive(Debug)]
pub struct LoopDetector {
    /// Action history buffer.
    history: ActionHistory,

    /// Detection configuration.
    config: LoopDetectorConfig,

    /// The answer of the last [`Self::detect`], valid until the history next
    /// changes. A monitor asks every sampling tick, and the answer is a pure
    /// function of the history, so an idle agent costs one lookup per tick
    /// instead of a pass over every command pair.
    memo: Mutex<Option<Option<LoopPattern>>>,

    /// How many times [`Self::detect`] analysed the history rather than
    /// answering from the memo.
    analyses: AtomicU64,
}

impl LoopDetector {
    /// Creates a new loop detector with the given configuration.
    ///
    /// # Arguments
    ///
    /// * `config` - Configuration for the detector.
    #[must_use]
    pub fn new(config: LoopDetectorConfig) -> Self {
        Self {
            history: ActionHistory::new(config.history_depth),
            config,
            memo: Mutex::new(None),
            analyses: AtomicU64::new(0),
        }
    }

    /// Creates a new loop detector with default configuration.
    #[must_use]
    pub fn with_defaults() -> Self {
        Self::new(LoopDetectorConfig::default())
    }

    /// Records an agent action.
    ///
    /// The action is added to the history for analysis.
    ///
    /// # Arguments
    ///
    /// * `action` - The action to record.
    pub fn record_action(&mut self, action: AgentAction) {
        self.history.push(action);
        self.forget_memo();
    }

    /// Drops the memoised answer; every change of the history calls this.
    fn forget_memo(&mut self) {
        *self.memo.get_mut().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// How many times [`Self::detect`] analysed the history, as opposed to
    /// answering from its memo. Lets a test pin that an unchanged history is
    /// not analysed again.
    #[must_use]
    pub fn analyses_run(&self) -> u64 {
        self.analyses.load(Ordering::Relaxed)
    }

    /// Detects if the agent is stuck in a loop.
    ///
    /// Analyzes the action history to find repetitive patterns. Returns
    /// the first (most severe) pattern detected, or `None` if no loop
    /// is detected.
    ///
    /// # Detection Order
    ///
    /// Patterns are checked in this order (returning the first match):
    /// 1. Command loops
    /// 2. Read loops
    /// 3. Test loops
    /// 4. Oscillation patterns
    ///
    /// # Returns
    ///
    /// The detected loop pattern, or `None` if no loop is found.
    /// # What a change does to a loop
    ///
    /// Every pattern below is counted over
    /// [`ActionHistory::since_last_change`] — the actions since the agent
    /// last wrote a file — because a loop is the agent getting **nowhere**
    /// and a write is the evidence that it got somewhere
    /// (`specs/Agent-Anti-Halting.md` § "Agent Loop Detector": a `read_loop`
    /// is the same file read repeatedly "without edits", and the
    /// `command_loop` evidence reads "No code changes between runs"). So
    /// `edit → cargo build` three times over is not a command loop,
    /// `build → test → build → test` with an edit in between is not an
    /// oscillation, and the read-before-edit contract
    /// (`read X → edit X → read X`) is not a read loop.
    #[must_use]
    pub fn detect(&self) -> Option<LoopPattern> {
        let mut memo = self.memo.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(answer) = memo.as_ref() {
            return answer.clone();
        }
        self.analyses.fetch_add(1, Ordering::Relaxed);
        let answer = self.analyse();
        *memo = Some(answer.clone());
        answer
    }

    fn analyse(&self) -> Option<LoopPattern> {
        // Check for command loop
        if let Some(pattern) = self.detect_command_loop() {
            return Some(pattern);
        }

        // Check for read loop
        if let Some(pattern) = self.detect_read_loop() {
            return Some(pattern);
        }

        // Check for test loop
        if let Some(pattern) = self.detect_test_loop() {
            return Some(pattern);
        }

        // Check for oscillation
        if let Some(pattern) = self.detect_oscillation() {
            return Some(pattern);
        }

        None
    }

    /// Clears the action history.
    ///
    /// This is useful after an intervention to reset the detector.
    pub fn clear(&mut self) {
        self.history.clear();
        self.forget_memo();
    }

    /// Returns the number of actions in the history.
    #[must_use]
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    /// Returns a reference to the action history.
    #[must_use]
    pub fn history(&self) -> &ActionHistory {
        &self.history
    }

    /// Returns a reference to the configuration.
    #[must_use]
    pub fn config(&self) -> &LoopDetectorConfig {
        &self.config
    }

    /// Detects command loops (same command repeated N times).
    fn detect_command_loop(&self) -> Option<LoopPattern> {
        let commands: Vec<&str> = self.history.commands_since_change();

        if commands.len() < self.config.command_loop_threshold {
            return None;
        }

        // Count consecutive similar commands from the end. Every command is
        // compared against the same `last`, so it is normalized once here
        // rather than again on each pair: for the pasted scripts this guards
        // against that is nearly all of the work (`normalized_chars`).
        let last = commands.last()?;
        let last_chars = normalized_chars(last);
        let mut count = 1;

        for cmd in commands.iter().rev().skip(1) {
            if normalized_chars_are_same(
                &normalized_chars(cmd),
                &last_chars,
                self.config.similarity_threshold,
            ) {
                count += 1;
            } else {
                break;
            }
        }

        if count >= self.config.command_loop_threshold {
            Some(LoopPattern::CommandLoop {
                command: (*last).to_string(),
                count,
            })
        } else {
            None
        }
    }

    /// Detects read loops (same file read repeatedly).
    fn detect_read_loop(&self) -> Option<LoopPattern> {
        let reads: Vec<&PathBuf> = self.history.file_reads_since_change();

        if reads.len() < self.config.read_loop_threshold {
            return None;
        }

        // Count consecutive identical paths from the end
        let last = reads.last()?;
        let mut count = 1;

        for path in reads.iter().rev().skip(1) {
            if *path == *last {
                count += 1;
            } else {
                break;
            }
        }

        if count >= self.config.read_loop_threshold {
            Some(LoopPattern::ReadLoop {
                path: (*last).clone(),
                count,
            })
        } else {
            None
        }
    }

    /// Detects test loops (same test run repeatedly).
    fn detect_test_loop(&self) -> Option<LoopPattern> {
        let tests: Vec<(&str, &TestResult)> = self.history.test_runs_since_change();

        if tests.len() < self.config.test_loop_threshold {
            return None;
        }

        // Count consecutive tests with same name from the end
        let (last_name, last_result) = tests.last()?;
        let mut count = 1;

        for (name, _) in tests.iter().rev().skip(1) {
            if *name == *last_name {
                count += 1;
            } else {
                break;
            }
        }

        if count >= self.config.test_loop_threshold {
            Some(LoopPattern::TestLoop {
                test_name: (*last_name).to_string(),
                count,
                last_result: (*last_result).clone(),
            })
        } else {
            None
        }
    }

    /// Detects oscillation patterns (A→B→A→B).
    fn detect_oscillation(&self) -> Option<LoopPattern> {
        let commands: Vec<&str> = self.history.commands_since_change();

        // Need at least 2 commands per cycle * cycles
        let min_commands = 2 * self.config.oscillation_cycles;
        if commands.len() < min_commands {
            return None;
        }

        // Check for 2-command oscillation (most common)
        if let Some(pattern) = self.detect_two_command_oscillation(&commands) {
            return Some(pattern);
        }

        // Could add detection for longer patterns here (A→B→C→A→B→C)

        None
    }

    /// Detects two-command oscillation patterns (A→B→A→B).
    fn detect_two_command_oscillation(&self, commands: &[&str]) -> Option<LoopPattern> {
        if commands.len() < 4 {
            return None;
        }

        // Get the last two commands as the potential pattern
        let len = commands.len();
        let cmd_a = commands[len - 2];
        let cmd_b = commands[len - 1];

        // The pattern's own two commands are compared against every earlier
        // pair, so they are normalized once here (as `detect_command_loop`
        // normalizes its `last`).
        let a_chars = normalized_chars(cmd_a);
        let b_chars = normalized_chars(cmd_b);

        // Commands must be different
        if normalized_chars_are_same(&a_chars, &b_chars, self.config.similarity_threshold) {
            return None;
        }

        // Count how many complete cycles we can find going backwards
        let mut cycles = 0;
        let mut pos = len - 2;

        while pos >= 2 {
            let check_a = commands[pos - 2];
            let check_b = commands[pos - 1];

            let a_matches = normalized_chars_are_same(
                &normalized_chars(check_a),
                &a_chars,
                self.config.similarity_threshold,
            );
            let b_matches = normalized_chars_are_same(
                &normalized_chars(check_b),
                &b_chars,
                self.config.similarity_threshold,
            );

            if a_matches && b_matches {
                cycles += 1;
                pos -= 2;
            } else {
                break;
            }
        }

        // The last pair counts as a cycle too
        cycles += 1;

        if cycles >= self.config.oscillation_cycles {
            Some(LoopPattern::Oscillation {
                pattern: vec![cmd_a.to_string(), cmd_b.to_string()],
                cycles,
            })
        } else {
            None
        }
    }
}

impl Default for LoopDetector {
    fn default() -> Self {
        Self::with_defaults()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detector_creation() {
        let detector = LoopDetector::with_defaults();
        assert_eq!(detector.history_len(), 0);
        assert!(detector.detect().is_none());
    }

    #[test]
    fn test_command_loop_detection() {
        let mut detector =
            LoopDetector::new(LoopDetectorConfig::default().with_command_loop_threshold(3));

        // Two commands - no loop
        detector.record_action(AgentAction::command("git status"));
        detector.record_action(AgentAction::command("git status"));
        assert!(detector.detect().is_none());

        // Third command - triggers loop
        detector.record_action(AgentAction::command("git status"));
        let pattern = detector.detect();
        assert!(pattern.is_some());

        if let Some(LoopPattern::CommandLoop { command, count }) = pattern {
            assert_eq!(command, "git status");
            assert_eq!(count, 3);
        } else {
            panic!("Expected CommandLoop pattern");
        }
    }

    #[test]
    fn test_similar_commands_detection() {
        let mut detector = LoopDetector::with_defaults();

        // Commands with minor differences should still be detected
        detector.record_action(AgentAction::command("git status"));
        detector.record_action(AgentAction::command("git  status")); // extra space
        detector.record_action(AgentAction::command("GIT STATUS")); // uppercase

        let pattern = detector.detect();
        assert!(pattern.is_some());
    }

    #[test]
    fn test_read_loop_detection() {
        let mut detector = LoopDetector::with_defaults();

        detector.record_action(AgentAction::file_read("/home/user/config.toml"));
        detector.record_action(AgentAction::file_read("/home/user/config.toml"));
        detector.record_action(AgentAction::file_read("/home/user/config.toml"));

        let pattern = detector.detect();
        assert!(pattern.is_some());

        if let Some(LoopPattern::ReadLoop { path, count }) = pattern {
            assert_eq!(path.to_string_lossy(), "/home/user/config.toml");
            assert_eq!(count, 3);
        } else {
            panic!("Expected ReadLoop pattern");
        }
    }

    #[test]
    fn test_test_loop_detection() {
        let mut detector = LoopDetector::with_defaults();

        for _ in 0..3 {
            detector.record_action(AgentAction::test_run(
                "test_auth",
                TestResult::Failed {
                    message: "assertion failed".to_string(),
                },
            ));
        }

        let pattern = detector.detect();
        assert!(pattern.is_some());

        if let Some(LoopPattern::TestLoop {
            test_name, count, ..
        }) = pattern
        {
            assert_eq!(test_name, "test_auth");
            assert_eq!(count, 3);
        } else {
            panic!("Expected TestLoop pattern");
        }
    }

    #[test]
    fn test_oscillation_detection() {
        let mut detector =
            LoopDetector::new(LoopDetectorConfig::default().with_oscillation_cycles(2));

        // A→B→A→B pattern
        detector.record_action(AgentAction::command("make build"));
        detector.record_action(AgentAction::command("make test"));
        detector.record_action(AgentAction::command("make build"));
        detector.record_action(AgentAction::command("make test"));

        let pattern = detector.detect();
        assert!(pattern.is_some());

        if let Some(LoopPattern::Oscillation { pattern, cycles }) = pattern {
            assert_eq!(pattern.len(), 2);
            assert_eq!(cycles, 2);
        } else {
            panic!("Expected Oscillation pattern");
        }
    }

    #[test]
    fn test_no_loop_varied_commands() {
        let mut detector = LoopDetector::with_defaults();

        detector.record_action(AgentAction::command("git status"));
        detector.record_action(AgentAction::command("cargo build"));
        detector.record_action(AgentAction::command("cargo test"));

        assert!(detector.detect().is_none());
    }

    #[test]
    fn test_clear_history() {
        let mut detector = LoopDetector::with_defaults();

        detector.record_action(AgentAction::command("git status"));
        detector.record_action(AgentAction::command("git status"));
        detector.record_action(AgentAction::command("git status"));

        assert!(detector.detect().is_some());

        detector.clear();
        assert_eq!(detector.history_len(), 0);
        assert!(detector.detect().is_none());
    }

    #[test]
    fn test_history_depth_limit() {
        let config = LoopDetectorConfig::default().with_history_depth(5);
        let mut detector = LoopDetector::new(config);

        for i in 0..10 {
            detector.record_action(AgentAction::command(format!("cmd{i}")));
        }

        assert_eq!(detector.history_len(), 5);
    }

    #[test]
    fn test_config_builder() {
        let config = LoopDetectorConfig::default()
            .with_history_depth(30)
            .with_command_loop_threshold(5)
            .with_read_loop_threshold(4)
            .with_test_loop_threshold(4)
            .with_oscillation_cycles(3)
            .with_similarity_threshold(0.90);

        assert_eq!(config.history_depth, 30);
        assert_eq!(config.command_loop_threshold, 5);
        assert_eq!(config.read_loop_threshold, 4);
        assert_eq!(config.test_loop_threshold, 4);
        assert_eq!(config.oscillation_cycles, 3);
        assert!((config.similarity_threshold - 0.90).abs() < 0.001);
    }

    #[test]
    fn test_similarity_threshold_clamping() {
        let config = LoopDetectorConfig::default().with_similarity_threshold(1.5); // Over 1.0

        assert_eq!(config.similarity_threshold, 1.0);

        let config = LoopDetectorConfig::default().with_similarity_threshold(-0.5); // Under 0.0

        assert_eq!(config.similarity_threshold, 0.0);
    }

    #[test]
    fn test_mixed_action_types_no_loop() {
        let mut detector = LoopDetector::with_defaults();

        // Variety of commands with other actions mixed in should not trigger loop
        detector.record_action(AgentAction::command("git status"));
        detector.record_action(AgentAction::file_read("/Cargo.toml"));
        detector.record_action(AgentAction::command("cargo build"));
        detector.record_action(AgentAction::test_run("test_foo", TestResult::Passed));
        detector.record_action(AgentAction::command("cargo test"));

        // Different commands interleaved with other actions shouldn't trigger detection
        assert!(detector.detect().is_none());
    }

    #[test]
    fn test_mixed_action_types_with_loop() {
        let mut detector = LoopDetector::with_defaults();

        // Same command repeated with other actions interspersed
        // The detector tracks commands separately, so this WILL detect a loop
        detector.record_action(AgentAction::command("git status"));
        detector.record_action(AgentAction::file_read("/Cargo.toml"));
        detector.record_action(AgentAction::command("git status"));
        detector.record_action(AgentAction::test_run("test_foo", TestResult::Passed));
        detector.record_action(AgentAction::command("git status"));

        // Since all 3 commands are the same "git status", it triggers detection
        // (The detector looks at consecutive COMMANDS, not consecutive ACTIONS)
        let pattern = detector.detect();
        assert!(pattern.is_some(), "Should detect command loop");
        assert!(matches!(pattern, Some(LoopPattern::CommandLoop { .. })));
    }

    #[test]
    fn test_command_loop_priority_over_oscillation() {
        let mut detector = LoopDetector::with_defaults();

        // If both patterns exist, command loop should be detected first
        detector.record_action(AgentAction::command("cmd1"));
        detector.record_action(AgentAction::command("cmd1"));
        detector.record_action(AgentAction::command("cmd1"));

        let pattern = detector.detect();
        assert!(matches!(pattern, Some(LoopPattern::CommandLoop { .. })));
    }

    #[test]
    fn test_an_unchanged_history_is_analysed_once() {
        let mut detector = LoopDetector::with_defaults();
        for _ in 0..3 {
            detector.record_action(AgentAction::command("cargo build"));
        }
        let first = detector.detect();
        assert!(first.is_some());
        for _ in 0..50 {
            assert_eq!(detector.detect(), first);
        }
        assert_eq!(
            detector.analyses_run(),
            1,
            "ticks over an idle history re-analysed it"
        );

        // A new action invalidates the answer.
        detector.record_action(AgentAction::command("ls"));
        assert_eq!(detector.detect(), None);
        assert_eq!(detector.analyses_run(), 2);
        detector.clear();
        assert_eq!(detector.detect(), None);
        assert_eq!(detector.analyses_run(), 3);
    }

    #[test]
    fn test_detecting_over_long_commands_is_fast() {
        let mut detector = LoopDetector::with_defaults();
        let script = "python - <<'EOF'\n".to_string() + &"print('x')\n".repeat(10_000);
        for n in 0..20 {
            detector.record_action(AgentAction::command(format!("{script}# run {n}")));
        }
        let started = std::time::Instant::now();
        assert!(
            detector.detect().is_some(),
            "twenty reruns of one script are a loop"
        );
        // What this bound discriminates, and why it is deliberately not
        // tight: the unbounded `O(m*n)` distance it replaced cost 3.3 s for
        // ONE pair of 30k characters (90a0fee791, release build), and this is
        // nineteen pairs of 100k, so without the bound it would run for many
        // minutes. The bounded path costs the length of the commands instead,
        // around a second. A tight budget therefore separates nothing a
        // generous one does not; it only adds sensitivity to how loaded the
        // host is, and CI -- which runs twelve jobs at once -- measured
        // 2.531 s against a 2 s budget (2026-11-13).
        assert!(
            started.elapsed() < std::time::Duration::from_secs(30),
            "detect over 20 commands of {} bytes took {:?}",
            script.len(),
            started.elapsed()
        );
    }
}
