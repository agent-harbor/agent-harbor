// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Timeout decision logic for progress-aware timeouts.
//!
//! This module provides the `TimeoutDecision` enum and `should_timeout()` function
//! that analyze a `ProgressWindow` to determine the appropriate action when a
//! process timeout is approaching.
//!
//! # Decision Types
//!
//! - **Continue**: Keep waiting, no action needed
//! - **ExtendDeadline**: Progress detected, extend the timeout
//! - **TriggerDiagnosis**: No progress, run diagnostics
//! - **KillImmediately**: Definite hang detected (busy loop, deadlock)
//!
//! # Example
//!
//! ```
//! use ah_hang_diag::progress::{
//!     ProgressWindow, ProgressSample, ScoringConfig, TimeoutDecision, should_timeout,
//! };
//!
//! let config = ScoringConfig::default();
//! let mut window = ProgressWindow::new(config);
//!
//! // Simulate samples
//! window.push(ProgressSample::builder().io_bytes(1000).build());
//! window.push(ProgressSample::builder().io_bytes(5000).build());
//!
//! match should_timeout(&window) {
//!     TimeoutDecision::Continue => println!("Keep waiting"),
//!     TimeoutDecision::ExtendDeadline(d) => println!("Extend by {:?}", d),
//!     TimeoutDecision::TriggerDiagnosis => println!("Run diagnostics"),
//!     TimeoutDecision::KillImmediately => println!("Kill process"),
//! }
//! ```

#![deny(clippy::unwrap_used, clippy::expect_used)]

use super::window::ProgressWindow;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The decision to make when a process timeout is approaching.
///
/// This enum represents the possible actions the anti-halting system can
/// take based on the progress analysis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimeoutDecision {
    /// Continue waiting, no immediate action needed.
    ///
    /// This is returned when there are insufficient samples to make a
    /// decision, or when the situation is unclear.
    Continue,

    /// Progress detected, extend the deadline by the specified duration.
    ///
    /// This is returned when the process is making forward progress and
    /// should be given more time to complete.
    ExtendDeadline(Duration),

    /// No progress detected, trigger diagnostic investigation.
    ///
    /// This is returned when the process appears stuck but the cause
    /// is not immediately clear. The diagnostic system should investigate.
    TriggerDiagnosis,

    /// Definite hang detected, kill the process immediately.
    ///
    /// This is returned when a clear pathological pattern is detected
    /// (busy loop, complete stall with stable stacks) and continuing
    /// would be futile.
    KillImmediately,
}

impl TimeoutDecision {
    /// Returns true if this decision indicates the process should continue.
    pub fn should_continue(&self) -> bool {
        matches!(
            self,
            TimeoutDecision::Continue | TimeoutDecision::ExtendDeadline(_)
        )
    }

    /// Returns true if this decision indicates intervention is needed.
    pub fn needs_intervention(&self) -> bool {
        matches!(
            self,
            TimeoutDecision::TriggerDiagnosis | TimeoutDecision::KillImmediately
        )
    }

    /// Returns true if the process should be killed.
    pub fn should_kill(&self) -> bool {
        matches!(self, TimeoutDecision::KillImmediately)
    }

    /// Returns the extension duration, if any.
    pub fn extension(&self) -> Option<Duration> {
        match self {
            TimeoutDecision::ExtendDeadline(d) => Some(*d),
            _ => None,
        }
    }

    /// Returns a human-readable description of the decision.
    pub fn description(&self) -> &'static str {
        match self {
            TimeoutDecision::Continue => "continue waiting",
            TimeoutDecision::ExtendDeadline(_) => "extend deadline due to progress",
            TimeoutDecision::TriggerDiagnosis => "trigger diagnostic investigation",
            TimeoutDecision::KillImmediately => "kill process immediately",
        }
    }
}

/// Default extension duration when progress is detected.
#[allow(dead_code)] // Used in DecisionConfig::default()
const DEFAULT_EXTENSION_SECS: u64 = 30;

/// Minimum extension duration.
const MIN_EXTENSION_SECS: u64 = 5;

/// Maximum extension duration.
const MAX_EXTENSION_SECS: u64 = 60;

/// Minimum number of samples required to make a decision.
const MIN_SAMPLES_FOR_DECISION: usize = 2;

/// Analyzes a progress window and returns the appropriate timeout decision.
///
/// This function examines the progress window's EWMA values and detection
/// flags to determine whether the process should be allowed to continue,
/// given more time, investigated, or killed.
///
/// # Decision Logic
///
/// 1. If there are insufficient samples, return `Continue`
/// 2. If a busy loop is detected, return `KillImmediately`
/// 3. If a stall is detected with stable stacks, return `KillImmediately`
/// 4. If a stall is detected without stable stacks, return `TriggerDiagnosis`
/// 5. If progress is detected, return `ExtendDeadline` with scaled duration
/// 6. If the output is unknown and the last interval shows the tree working
///    ([`works_while_output_unknown`]), return `ExtendDeadline` with the
///    minimum duration, as for any progress
/// 7. Otherwise, return `TriggerDiagnosis`
///
/// # Example
///
/// ```
/// use ah_hang_diag::progress::{
///     ProgressWindow, ProgressSample, ScoringConfig, TimeoutDecision, should_timeout,
/// };
///
/// let mut window = ProgressWindow::new(ScoringConfig::default());
///
/// // Not enough samples yet
/// window.push(ProgressSample::builder().build());
/// assert!(matches!(should_timeout(&window), TimeoutDecision::Continue));
///
/// // Now with a second sample showing progress
/// window.push(ProgressSample::builder().io_bytes(10000).build());
/// let decision = should_timeout(&window);
/// // Should extend deadline due to I/O progress
/// ```
pub fn should_timeout(window: &ProgressWindow) -> TimeoutDecision {
    // Need enough samples to make a decision
    if window.len() < MIN_SAMPLES_FOR_DECISION {
        return TimeoutDecision::Continue;
    }

    let score = window.compute_score();
    let config = window.config();

    // 1. Check for definite hangs first
    if score.is_busyloop {
        return TimeoutDecision::KillImmediately;
    }

    // 2. Check for complete stall
    if score.is_stalled {
        if score.has_stable_stack {
            // Stalled with stable stack = definitely stuck
            return TimeoutDecision::KillImmediately;
        } else {
            // Stalled but stack is changing = investigate
            return TimeoutDecision::TriggerDiagnosis;
        }
    }

    // 3. Check if making progress
    if score.is_progressing(config.progress_threshold) {
        // Calculate extension based on progress score
        let extension = calculate_extension(score.total);
        return TimeoutDecision::ExtendDeadline(extension);
    }

    // 4. Output unknown: a process of the tree stopped reporting, so its
    //    output is not counted. A command that computes and prints was
    //    extended through its output alone (CPU with system calls weighs too
    //    little to extend by itself); without it, that command would read as
    //    stuck exactly when its reports end. A tree that demonstrably works
    //    is progressing on that evidence instead, like any other progressing
    //    command, which is never concluded however often it is extended
    //    (`specs/Agent-Anti-Halting.md`, "Output unknown"). With the output
    //    known nothing here applies.
    if score.output_unknown && works_while_output_unknown(window) {
        return TimeoutDecision::ExtendDeadline(Duration::from_secs(MIN_EXTENSION_SECS));
    }

    // 5. Low score but not zero - investigate
    if score.total > 0.0 {
        // Some activity but below threshold - might be slow progress
        // Give it a bit more time before diagnosing
        let stuck_threshold = config.stuck_threshold.unwrap_or(config.progress_threshold * 0.5);
        if score.total > stuck_threshold {
            // Marginal progress - extend with minimum duration
            return TimeoutDecision::ExtendDeadline(Duration::from_secs(MIN_EXTENSION_SECS));
        }
        return TimeoutDecision::TriggerDiagnosis;
    }

    // 6. Zero activity - need to investigate
    TimeoutDecision::TriggerDiagnosis
}

/// Whether the last interval of `window` shows the tree working, by the
/// evidence that remains while its output is unknown: any output that is
/// still seen (unknown output is at least what was seen, from the processes
/// that still report), any file change, file I/O or network traffic, or any
/// busy call
/// ([`ProgressSample::busy_calls`](super::ProgressSample::busy_calls)), a
/// system call made by a thread (or, where only processes are counted, a
/// process) over an interval in which that same unit used at least 5% of a
/// core.
///
/// A busy loop that makes no system call uses a core and no such call, and
/// an idle tree makes calls with almost no CPU, so neither passes; nor does a
/// tree in which one thread spins and another, a runtime's timer thread,
/// makes the calls. A loop that spins on a read or write that fails at once
/// (`EAGAIN`) does pass: it cannot be told from work by these counters
/// (`specs/Agent-Anti-Halting.md`, "Output unknown", the limits).
pub fn works_while_output_unknown(window: &ProgressWindow) -> bool {
    window.latest_delta().is_some_and(|delta| {
        delta.output_bytes > 0
            || delta.file_changes_count > 0
            || delta.io_bytes > 0
            || delta.network_bytes > 0
            || delta.busy_calls.is_some_and(|calls| calls > 0)
    })
}

/// Calculates the extension duration based on progress score.
///
/// Higher scores get longer extensions, scaled between MIN and MAX.
fn calculate_extension(score: f64) -> Duration {
    let score_clamped = score.clamp(0.0, 1.0);

    // Linear scaling between min and max
    let range = MAX_EXTENSION_SECS - MIN_EXTENSION_SECS;
    let extension_secs = MIN_EXTENSION_SECS + (score_clamped * range as f64) as u64;

    Duration::from_secs(extension_secs.clamp(MIN_EXTENSION_SECS, MAX_EXTENSION_SECS))
}

/// Configuration for timeout decision thresholds.
///
/// This struct allows customizing the thresholds used by `should_timeout()`.
/// Currently uses the thresholds from `ScoringConfig`, but this struct
/// provides a place for decision-specific configuration in the future.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(dead_code)] // Future use for configurable decision making
pub struct DecisionConfig {
    /// Extension duration for detected progress (seconds).
    pub extension_base_secs: u64,

    /// Minimum extension duration (seconds).
    pub min_extension_secs: u64,

    /// Maximum extension duration (seconds).
    pub max_extension_secs: u64,

    /// Minimum samples needed before making a non-Continue decision.
    pub min_samples: usize,
}

impl Default for DecisionConfig {
    fn default() -> Self {
        Self {
            extension_base_secs: DEFAULT_EXTENSION_SECS,
            min_extension_secs: MIN_EXTENSION_SECS,
            max_extension_secs: MAX_EXTENSION_SECS,
            min_samples: MIN_SAMPLES_FOR_DECISION,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::{ProgressSample, ScoringConfig};

    /// `[anti_halting.timeouts] stuck_threshold`: below it, a command short
    /// of progress is diagnosed; between it and `progress_threshold`, it is
    /// given a short extension. Unset, it is half of `progress_threshold`.
    #[test]
    fn test_stuck_threshold_separates_marginal_progress_from_a_stall() {
        let decide = |stuck: Option<f64>| {
            let mut window = ProgressWindow::new(ScoringConfig {
                progress_threshold: 1.0,
                stuck_threshold: stuck,
                ..ScoringConfig::default()
            });
            window.push(ProgressSample::builder().io_bytes(0).build());
            window.push(ProgressSample::builder().io_bytes(4096).build());
            assert!(window.compute_score().total > 0.0, "some activity");
            should_timeout(&window)
        };
        assert_eq!(
            decide(Some(0.0)),
            TimeoutDecision::ExtendDeadline(Duration::from_secs(MIN_EXTENSION_SECS)),
            "above the stuck threshold: marginal progress"
        );
        assert_eq!(
            decide(Some(1.0)),
            TimeoutDecision::TriggerDiagnosis,
            "below it: diagnose"
        );
        assert_eq!(
            decide(None),
            TimeoutDecision::TriggerDiagnosis,
            "half of 1.0 is above the score"
        );
    }

    /// Two samples with the cumulative counters the closure sets on the
    /// second, both taken while the output is unknown.
    fn unknown_output_interval(
        later: impl Fn(
            crate::progress::sample::ProgressSampleBuilder,
        ) -> crate::progress::sample::ProgressSampleBuilder,
    ) -> ProgressWindow {
        let mut window = ProgressWindow::new(ScoringConfig::default());
        window.push(
            ProgressSample::builder()
                .busy_calls(Some(0))
                .syscall_count(Some(0))
                .output_unknown(true)
                .build(),
        );
        window.push(later(ProgressSample::builder().output_unknown(true)).build());
        window
    }

    /// While the output is unknown, busy calls extend the deadline on their
    /// own, although the score would not; CPU without them (a busy loop, or
    /// a spinning thread beside a timer thread, which the sampler judged
    /// apart) does not.
    #[test]
    fn unknown_output_busy_calls_are_work() {
        let extended = TimeoutDecision::ExtendDeadline(Duration::from_secs(MIN_EXTENSION_SECS));
        let working = unknown_output_interval(|sample| {
            sample.cpu_time_us(600_000).busy_calls(Some(8)).syscall_count(Some(1))
        });
        assert!(working.compute_score().output_unknown);
        assert!(
            working.compute_score().total < 0.05,
            "the score alone would not extend it"
        );
        assert_eq!(should_timeout(&working), extended);

        let spinning = unknown_output_interval(|sample| {
            sample.cpu_time_us(1_000_000).busy_calls(Some(0)).syscall_count(Some(400))
        });
        assert_eq!(should_timeout(&spinning), TimeoutDecision::TriggerDiagnosis);
    }

    /// While the output is unknown any output still seen, and any file, I/O
    /// or network activity, is work, however little; with no activity at all
    /// it is still a stall.
    #[test]
    fn unknown_output_any_seen_output_file_io_or_network_activity_is_work() {
        let extended = TimeoutDecision::ExtendDeadline(Duration::from_secs(MIN_EXTENSION_SECS));
        for (what, window) in [
            (
                "a file change",
                unknown_output_interval(|s| s.file_changes_count(1)),
            ),
            ("file I/O", unknown_output_interval(|s| s.io_bytes(1))),
            ("network", unknown_output_interval(|s| s.network_bytes(1))),
            // Printed by a process that still reports: the output is at
            // least that, and a byte of it scores nothing while it is
            // unknown.
            (
                "seen output",
                unknown_output_interval(|s| s.output_bytes(1)),
            ),
        ] {
            assert_eq!(should_timeout(&window), extended, "{what}");
        }
        let nothing = unknown_output_interval(|s| s);
        assert_eq!(should_timeout(&nothing), TimeoutDecision::TriggerDiagnosis);
    }

    /// The rule is for unknown output only: with the output known, the same
    /// busy calls are judged by the score, as before.
    #[test]
    fn known_output_busy_calls_are_judged_by_the_score() {
        let mut window = ProgressWindow::new(ScoringConfig::default());
        window.push(ProgressSample::builder().busy_calls(Some(0)).build());
        window.push(ProgressSample::builder().cpu_time_us(600_000).busy_calls(Some(8)).build());
        assert!(works_while_output_unknown(&window), "the evidence is there");
        assert_eq!(should_timeout(&window), TimeoutDecision::TriggerDiagnosis);
    }

    /// A busy loop recognised as one (high CPU, hardly any system calls, a
    /// stable stack) is still killed while the output is unknown.
    #[test]
    fn unknown_output_does_not_excuse_a_recognised_busy_loop() {
        let mut window = ProgressWindow::new(ScoringConfig::default());
        for i in 0..5u64 {
            window.push(
                ProgressSample::builder()
                    .cpu_time_us(1_000_000 * (i + 1))
                    .syscall_count(Some(5))
                    .busy_calls(Some(i))
                    .stack_hash(Some(0xDEAD_BEEF))
                    .output_unknown(true)
                    .build(),
            );
        }
        assert_eq!(should_timeout(&window), TimeoutDecision::KillImmediately);
    }

    #[test]
    fn test_insufficient_samples() {
        let mut window = ProgressWindow::new(ScoringConfig::default());

        // Zero samples
        assert!(matches!(should_timeout(&window), TimeoutDecision::Continue));

        // One sample
        window.push(ProgressSample::builder().io_bytes(1000).build());
        assert!(matches!(should_timeout(&window), TimeoutDecision::Continue));
    }

    #[test]
    fn test_busyloop_detection() {
        let mut window = ProgressWindow::new(ScoringConfig::default());

        let stack_hash = 0xDEADBEEF;

        // Push busy loop pattern: high CPU, low syscalls, stable stack
        for i in 0..5 {
            let sample = ProgressSample::builder()
                .cpu_time_us(1_000_000 * (i + 1) as u64)
                .syscall_count(Some(5))
                .stack_hash(Some(stack_hash))
                .build();
            window.push(sample);
        }

        let decision = should_timeout(&window);
        assert!(
            matches!(decision, TimeoutDecision::KillImmediately),
            "Expected KillImmediately for busy loop, got {:?}",
            decision
        );
    }

    #[test]
    fn test_stall_with_stable_stack() {
        let mut window = ProgressWindow::new(ScoringConfig::default());

        let stack_hash = 0xCAFEBABE;

        // First sample with some activity
        window.push(
            ProgressSample::builder()
                .cpu_time_us(1000)
                .syscall_count(Some(100))
                .io_bytes(1000)
                .stack_hash(Some(stack_hash))
                .build(),
        );

        // Then stalled samples with same stack
        for _ in 0..5 {
            window.push(
                ProgressSample::builder()
                    .cpu_time_us(1000) // No change
                    .syscall_count(Some(100)) // No change
                    .io_bytes(1000) // No change
                    .stack_hash(Some(stack_hash))
                    .build(),
            );
        }

        let decision = should_timeout(&window);
        assert!(
            matches!(decision, TimeoutDecision::KillImmediately),
            "Expected KillImmediately for stall with stable stack, got {:?}",
            decision
        );
    }

    #[test]
    fn test_stall_without_stable_stack() {
        let mut window = ProgressWindow::new(ScoringConfig::default());

        // First sample with activity
        window.push(ProgressSample::builder().cpu_time_us(1000).io_bytes(1000).build());

        // Then stalled samples without stack info
        for _ in 0..5 {
            window.push(
                ProgressSample::builder()
                    .cpu_time_us(1000) // No change
                    .io_bytes(1000) // No change
                    .build(),
            );
        }

        let decision = should_timeout(&window);
        assert!(
            matches!(decision, TimeoutDecision::TriggerDiagnosis),
            "Expected TriggerDiagnosis for stall without stable stack, got {:?}",
            decision
        );
    }

    #[test]
    fn test_progress_extends_deadline() {
        let mut window = ProgressWindow::new(ScoringConfig::default());

        // Active progress pattern
        for i in 0..5 {
            let sample = ProgressSample::builder()
                .io_bytes((i + 1) as u64 * 100_000)
                .file_changes_count((i + 1) as u64 * 10)
                .build();
            window.push(sample);
        }

        let decision = should_timeout(&window);
        assert!(
            matches!(decision, TimeoutDecision::ExtendDeadline(_)),
            "Expected ExtendDeadline for progress, got {:?}",
            decision
        );

        if let TimeoutDecision::ExtendDeadline(duration) = decision {
            assert!(duration >= Duration::from_secs(MIN_EXTENSION_SECS));
            assert!(duration <= Duration::from_secs(MAX_EXTENSION_SECS));
        }
    }

    #[test]
    fn test_low_progress_triggers_diagnosis() {
        let mut window = ProgressWindow::new(ScoringConfig::default());

        // Very low activity
        window.push(ProgressSample::builder().io_bytes(0).build());
        window.push(ProgressSample::builder().io_bytes(10).build()); // Tiny change

        let decision = should_timeout(&window);
        // Could be TriggerDiagnosis or ExtendDeadline with minimum
        assert!(
            matches!(
                decision,
                TimeoutDecision::TriggerDiagnosis | TimeoutDecision::ExtendDeadline(_)
            ),
            "Expected TriggerDiagnosis or ExtendDeadline for low progress, got {:?}",
            decision
        );
    }

    #[test]
    fn test_decision_methods() {
        let continue_d = TimeoutDecision::Continue;
        assert!(continue_d.should_continue());
        assert!(!continue_d.needs_intervention());
        assert!(!continue_d.should_kill());
        assert!(continue_d.extension().is_none());

        let extend = TimeoutDecision::ExtendDeadline(Duration::from_secs(30));
        assert!(extend.should_continue());
        assert!(!extend.needs_intervention());
        assert!(!extend.should_kill());
        assert_eq!(extend.extension(), Some(Duration::from_secs(30)));

        let diagnose = TimeoutDecision::TriggerDiagnosis;
        assert!(!diagnose.should_continue());
        assert!(diagnose.needs_intervention());
        assert!(!diagnose.should_kill());
        assert!(diagnose.extension().is_none());

        let kill = TimeoutDecision::KillImmediately;
        assert!(!kill.should_continue());
        assert!(kill.needs_intervention());
        assert!(kill.should_kill());
        assert!(kill.extension().is_none());
    }

    #[test]
    fn test_decision_descriptions() {
        assert!(!TimeoutDecision::Continue.description().is_empty());
        assert!(
            !TimeoutDecision::ExtendDeadline(Duration::from_secs(10))
                .description()
                .is_empty()
        );
        assert!(!TimeoutDecision::TriggerDiagnosis.description().is_empty());
        assert!(!TimeoutDecision::KillImmediately.description().is_empty());
    }

    #[test]
    fn test_extension_calculation() {
        // Zero score -> minimum extension
        let min = calculate_extension(0.0);
        assert_eq!(min.as_secs(), MIN_EXTENSION_SECS);

        // Full score -> maximum extension
        let max = calculate_extension(1.0);
        assert_eq!(max.as_secs(), MAX_EXTENSION_SECS);

        // Mid score -> mid extension
        let mid = calculate_extension(0.5);
        assert!(mid.as_secs() > MIN_EXTENSION_SECS);
        assert!(mid.as_secs() < MAX_EXTENSION_SECS);

        // Clamping
        assert_eq!(calculate_extension(-0.5).as_secs(), MIN_EXTENSION_SECS);
        assert_eq!(calculate_extension(1.5).as_secs(), MAX_EXTENSION_SECS);
    }

    #[test]
    fn test_decision_serialization() {
        let decisions = vec![
            TimeoutDecision::Continue,
            TimeoutDecision::ExtendDeadline(Duration::from_secs(30)),
            TimeoutDecision::TriggerDiagnosis,
            TimeoutDecision::KillImmediately,
        ];

        for decision in decisions {
            let json = serde_json::to_string(&decision);
            assert!(json.is_ok(), "Failed to serialize {:?}", decision);

            if let Ok(json_str) = json {
                let restored: Result<TimeoutDecision, _> = serde_json::from_str(&json_str);
                assert!(restored.is_ok(), "Failed to deserialize {:?}", decision);

                if let Ok(d) = restored {
                    assert_eq!(d, decision);
                }
            }
        }
    }

    #[test]
    fn test_early_diagnose_pattern() {
        // Test that stuck pattern without clear cause triggers diagnosis
        let mut window = ProgressWindow::new(ScoringConfig::default());

        // Some initial activity
        window.push(
            ProgressSample::builder()
                .cpu_time_us(10000)
                .syscall_count(Some(1000))
                .io_bytes(50000)
                .build(),
        );

        // Then stuck but with some minimal CPU (not zero, but no I/O)
        for i in 0..3 {
            window.push(
                ProgressSample::builder()
                    .cpu_time_us(10000 + (i as u64 * 100)) // Tiny CPU increase
                    .syscall_count(Some(1000 + i as u64)) // Tiny syscall increase
                    .io_bytes(50000) // No I/O change
                    .build(),
            );
        }

        let decision = should_timeout(&window);
        // This ambiguous case should trigger diagnosis or extend with minimum
        assert!(
            matches!(
                decision,
                TimeoutDecision::TriggerDiagnosis | TimeoutDecision::ExtendDeadline(_)
            ),
            "Ambiguous stuck pattern should trigger diagnosis or minimal extend, got {:?}",
            decision
        );
    }
}
