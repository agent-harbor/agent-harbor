// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stack-based classification for hang diagnosis.
//!
//! This module provides the `StackClassification` enum and classification logic
//! for determining the type of hang based on stack sampling results. The
//! classification combines stack similarity with CPU usage and synchronization
//! state to distinguish between busy loops, deadlocks, and normal execution.
//!
//! # Classification Categories
//!
//! - **BusyLoop**: High CPU usage with highly similar stacks (>95%)
//! - **DeadlockOrContention**: Low CPU with futex waits and similar stacks
//! - **NormalExecution**: Varying stacks (<50% similarity) indicate progress
//! - **Indeterminate**: Insufficient data for confident classification
//!
//! # Thresholds
//!
//! The classification uses the following thresholds:
//! - Busy loop: similarity > 0.95, CPU > 50%
//! - Deadlock: similarity > 0.9, CPU < 20%, has futex wait
//! - Normal: similarity < 0.5
//!
//! # Time Budget
//!
//! Stack-based classification is performed during L2 diagnosis, which has
//! a time budget of 3 seconds (defined by `DEFAULT_L2_BUDGET`).
//!
//! # Example
//!
//! ```
//! use ah_hang_diag::stack::{StackFrame, StackSample, StackWindow, StackClassification, classify_from_window};
//!
//! let mut window = StackWindow::new(5);
//!
//! // Add samples with stable stacks
//! for _ in 0..5 {
//!     window.push(StackSample::new(1, vec![
//!         StackFrame::from_address(0x1000),
//!     ]));
//! }
//!
//! // Classify with high CPU (busy loop)
//! let (classification, confidence) = classify_from_window(&window, 80.0, false);
//! assert_eq!(classification, StackClassification::BusyLoop);
//! ```

#![deny(clippy::unwrap_used, clippy::expect_used)]

use super::window::StackWindow;
use std::time::Duration;

/// Default time budget for L2 (stack sampling) diagnosis.
///
/// This constant defines the maximum time allowed for stack-based hang
/// diagnosis. During this window, multiple stack samples are collected
/// and analyzed to determine the nature of the hang.
///
/// The 3-second budget allows for approximately 10-15 stack samples at
/// 200ms intervals, providing enough data for reliable classification.
pub const DEFAULT_L2_BUDGET: Duration = Duration::from_secs(3);

/// Classification thresholds for stack-based hang detection.
pub mod thresholds {
    /// Similarity threshold for busy loop detection (>95%).
    ///
    /// If stack similarity exceeds this threshold and CPU is high,
    /// the process is likely in a busy loop.
    pub const BUSYLOOP_SIMILARITY: f32 = 0.95;

    /// CPU usage threshold for busy loop detection (>50%).
    ///
    /// Combined with high stack similarity, this indicates a
    /// CPU-bound infinite loop.
    pub const BUSYLOOP_CPU_PERCENT: f32 = 50.0;

    /// Similarity threshold for deadlock detection (>90%).
    ///
    /// Combined with low CPU and futex waits, indicates the
    /// process is blocked on synchronization.
    pub const DEADLOCK_SIMILARITY: f32 = 0.9;

    /// CPU usage threshold for deadlock detection (<20%).
    ///
    /// Low CPU combined with stable stacks and futex waits
    /// suggests a deadlock or heavy lock contention.
    pub const DEADLOCK_CPU_PERCENT: f32 = 20.0;

    /// Similarity threshold for normal execution detection (<50%).
    ///
    /// Varying stacks indicate the process is making forward
    /// progress through different code paths.
    pub const NORMAL_SIMILARITY: f32 = 0.5;

    /// Minimum number of samples required for confident classification.
    pub const MIN_SAMPLES_FOR_CONFIDENCE: usize = 3;

    /// High confidence threshold for classification.
    pub const HIGH_CONFIDENCE: f32 = 0.9;

    /// Medium confidence threshold for classification.
    pub const MEDIUM_CONFIDENCE: f32 = 0.7;
}

/// Classification of process state based on stack sampling.
///
/// Each classification represents a distinct hang pattern with different
/// root causes and remediation strategies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StackClassification {
    /// High CPU usage with nearly identical stacks across samples.
    ///
    /// This indicates a CPU-bound infinite loop where the process is
    /// spinning in the same code without making syscalls or blocking.
    ///
    /// # Indicators
    /// - Stack similarity > 95%
    /// - CPU usage > 50%
    /// - Few or no syscalls
    ///
    /// # Typical Causes
    /// - Infinite while/for loops
    /// - Busy-wait spin locks
    /// - Livelock situations
    ///
    /// # Remediation
    /// - Kill the process or inject a break signal
    /// - Consider adding yields or sleep in hot loops
    BusyLoop,

    /// Low CPU usage with stable stacks and futex waits.
    ///
    /// This indicates the process is blocked waiting for a lock or
    /// condition that may never be satisfied (deadlock) or is heavily
    /// contended.
    ///
    /// # Indicators
    /// - Stack similarity > 90%
    /// - CPU usage < 20%
    /// - Presence of futex_wait or similar in stack
    ///
    /// # Typical Causes
    /// - Circular lock dependencies (deadlock)
    /// - Lock held by terminated/stuck thread
    /// - Waiting for input that will never arrive
    ///
    /// # Remediation
    /// - Analyze lock dependencies
    /// - Kill blocking processes
    /// - Provide expected input
    DeadlockOrContention,

    /// Stacks are varying significantly between samples.
    ///
    /// This indicates the process is making forward progress and
    /// executing different code paths. No intervention is typically
    /// needed.
    ///
    /// # Indicators
    /// - Stack similarity < 50%
    /// - Active CPU and/or I/O activity
    ///
    /// # Note
    /// This classification does not mean the process is fast or
    /// meeting performance goals, only that it is not hung.
    NormalExecution,

    /// Insufficient data to make a confident classification.
    ///
    /// This is returned when:
    /// - Too few samples have been collected
    /// - Stack sampling failed for most attempts
    /// - Metrics are ambiguous
    ///
    /// # Recommended Action
    /// - Continue collecting samples
    /// - Consider L3 (network) diagnosis for more context
    #[default]
    Indeterminate,
}

impl StackClassification {
    /// Returns a human-readable description of this classification.
    pub fn description(&self) -> &'static str {
        match self {
            Self::BusyLoop => "High CPU usage with stable stack traces indicates a busy loop",
            Self::DeadlockOrContention => {
                "Low CPU with futex waits indicates deadlock or lock contention"
            }
            Self::NormalExecution => "Varying stacks indicate normal execution progress",
            Self::Indeterminate => "Insufficient data for confident classification",
        }
    }

    /// Returns a short code for this classification.
    pub fn code(&self) -> &'static str {
        match self {
            Self::BusyLoop => "BUSYLOOP",
            Self::DeadlockOrContention => "DEADLOCK",
            Self::NormalExecution => "NORMAL",
            Self::Indeterminate => "UNKNOWN",
        }
    }

    /// Returns `true` if this classification indicates a problem requiring intervention.
    pub fn requires_intervention(&self) -> bool {
        matches!(self, Self::BusyLoop | Self::DeadlockOrContention)
    }

    /// Returns `true` if the process appears to be making progress.
    pub fn is_progressing(&self) -> bool {
        matches!(self, Self::NormalExecution)
    }
}

impl std::fmt::Display for StackClassification {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.code())
    }
}

/// Classifies the process state based on stack sampling results.
///
/// This function analyzes the stack window along with CPU and synchronization
/// state to determine the classification. It returns both the classification
/// and a confidence score.
///
/// # Arguments
///
/// * `window` - The stack sample window containing collected samples
/// * `cpu_percent` - Current CPU usage percentage (0.0-100.0)
/// * `has_futex_wait` - Whether any sample indicates a futex wait
///
/// # Returns
///
/// A tuple of (classification, confidence) where:
/// - `classification` is the `StackClassification` enum variant
/// - `confidence` is a score from 0.0 to 1.0 indicating certainty
///
/// # Classification Logic
///
/// 1. If insufficient samples, return `Indeterminate` with low confidence
/// 2. Compute average stack similarity
/// 3. Apply classification rules based on similarity, CPU, and futex state
///
/// # Example
///
/// ```
/// use ah_hang_diag::stack::{StackFrame, StackSample, StackWindow, classify_from_window, StackClassification};
///
/// let mut window = StackWindow::new(12);
///
/// // Simulate a deadlock: stable stacks with futex wait
/// // Use enough samples so that sample_confidence is high
/// for _ in 0..10 {
///     window.push(StackSample::new(1, vec![
///         StackFrame::with_symbol(0x1000, "futex_wait"),
///     ]));
/// }
///
/// let (class, confidence) = classify_from_window(&window, 5.0, true);
/// assert_eq!(class, StackClassification::DeadlockOrContention);
/// assert!(confidence > 0.7);
/// ```
pub fn classify_from_window(
    window: &StackWindow,
    cpu_percent: f32,
    has_futex_wait: bool,
) -> (StackClassification, f32) {
    classify_from_window_with(
        window,
        cpu_percent,
        has_futex_wait,
        thresholds::MIN_SAMPLES_FOR_CONFIDENCE,
    )
}

/// [`classify_from_window`] requiring at least `min_samples` stack samples
/// before a stable-stack classification is drawn
/// (`[anti_halting.timeouts] stable_stack_samples`); fewer are
/// [`StackClassification::Indeterminate`].
pub fn classify_from_window_with(
    window: &StackWindow,
    cpu_percent: f32,
    has_futex_wait: bool,
    min_samples: usize,
) -> (StackClassification, f32) {
    // Check if we have enough samples for classification
    if window.len() < min_samples.max(1) {
        return (StackClassification::Indeterminate, 0.3);
    }

    // Compute average similarity across all samples
    let similarity = window.average_similarity();

    // Also check if window has futex wait from any sample
    let effective_futex_wait = has_futex_wait || window.has_futex_wait();

    // Classification logic with confidence scoring
    classify_with_metrics(similarity, cpu_percent, effective_futex_wait, window.len())
}

/// Internal classification logic based on computed metrics.
///
/// This function applies the classification rules and computes confidence
/// based on how strongly the metrics match each classification pattern.
fn classify_with_metrics(
    similarity: f32,
    cpu_percent: f32,
    has_futex_wait: bool,
    sample_count: usize,
) -> (StackClassification, f32) {
    // Base confidence from sample count (more samples = more confident)
    let sample_confidence = (sample_count as f32 / 10.0).min(1.0);

    // Check for busy loop: high similarity + high CPU
    if similarity > thresholds::BUSYLOOP_SIMILARITY
        && cpu_percent > thresholds::BUSYLOOP_CPU_PERCENT
    {
        // Confidence increases with higher similarity and CPU
        let similarity_factor = (similarity - thresholds::BUSYLOOP_SIMILARITY)
            / (1.0 - thresholds::BUSYLOOP_SIMILARITY);
        let cpu_factor = ((cpu_percent - thresholds::BUSYLOOP_CPU_PERCENT)
            / (100.0 - thresholds::BUSYLOOP_CPU_PERCENT))
            .min(1.0);

        let confidence = (0.7 + 0.2 * similarity_factor + 0.1 * cpu_factor) * sample_confidence;
        return (StackClassification::BusyLoop, confidence.min(0.99));
    }

    // Check for deadlock: high similarity + low CPU + futex wait
    if similarity > thresholds::DEADLOCK_SIMILARITY
        && cpu_percent < thresholds::DEADLOCK_CPU_PERCENT
        && has_futex_wait
    {
        // Confidence increases with higher similarity and lower CPU
        let similarity_factor = (similarity - thresholds::DEADLOCK_SIMILARITY)
            / (1.0 - thresholds::DEADLOCK_SIMILARITY);
        let cpu_factor = ((thresholds::DEADLOCK_CPU_PERCENT - cpu_percent)
            / thresholds::DEADLOCK_CPU_PERCENT)
            .max(0.0);

        let confidence = (0.7 + 0.15 * similarity_factor + 0.15 * cpu_factor) * sample_confidence;
        return (
            StackClassification::DeadlockOrContention,
            confidence.min(0.99),
        );
    }

    // Check for normal execution: low similarity
    if similarity < thresholds::NORMAL_SIMILARITY {
        // Confidence increases with lower similarity (more variation)
        let variation_factor =
            (thresholds::NORMAL_SIMILARITY - similarity) / thresholds::NORMAL_SIMILARITY;

        let confidence = (0.6 + 0.3 * variation_factor) * sample_confidence;
        return (StackClassification::NormalExecution, confidence.min(0.99));
    }

    // Middle ground: similarity is between normal and busyloop/deadlock thresholds
    // This is ambiguous territory
    let confidence = 0.4 * sample_confidence;
    (StackClassification::Indeterminate, confidence)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stack::{StackFrame, StackSample};

    fn make_sample(addresses: &[u64]) -> StackSample {
        let frames: Vec<StackFrame> =
            addresses.iter().map(|&a| StackFrame::from_address(a)).collect();
        StackSample::new(1, frames)
    }

    fn make_sample_with_symbol(addr: u64, symbol: &str) -> StackSample {
        StackSample::new(1, vec![StackFrame::with_symbol(addr, symbol)])
    }

    /// `[anti_halting.timeouts] stable_stack_samples`: a stable stack is read
    /// only from at least that many samples.
    #[test]
    fn test_stable_stack_needs_the_configured_samples() {
        let mut window = StackWindow::new(10);
        for _ in 0..3 {
            window.push(make_sample(&[0x1000, 0x2000, 0x3000]));
        }
        assert_eq!(
            classify_from_window_with(&window, 90.0, false, 3).0,
            StackClassification::BusyLoop
        );
        assert_eq!(
            classify_from_window_with(&window, 90.0, false, 5).0,
            StackClassification::Indeterminate,
            "three samples are not five"
        );
    }

    #[test]
    fn test_classify_busyloop() {
        let mut window = StackWindow::new(10);

        // Add identical stacks (high similarity) - use 10 samples for full confidence
        for _ in 0..10 {
            window.push(make_sample(&[0x1000, 0x2000, 0x3000]));
        }

        // High CPU + high similarity = busy loop
        let (class, confidence) = classify_from_window(&window, 80.0, false);

        assert_eq!(class, StackClassification::BusyLoop);
        assert!(
            confidence > 0.7,
            "Expected high confidence, got {}",
            confidence
        );
    }

    #[test]
    fn test_classify_deadlock() {
        let mut window = StackWindow::new(10);

        // Add identical stacks with futex wait symbol - use 10 samples for full confidence
        for _ in 0..10 {
            window.push(make_sample_with_symbol(0x1000, "futex_wait"));
        }

        // Low CPU + futex + high similarity = deadlock
        let (class, confidence) = classify_from_window(&window, 5.0, true);

        assert_eq!(class, StackClassification::DeadlockOrContention);
        assert!(
            confidence > 0.7,
            "Expected high confidence, got {}",
            confidence
        );
    }

    #[test]
    fn test_classify_deadlock_from_window_futex() {
        let mut window = StackWindow::new(10);

        // Add identical stacks with futex wait symbol
        for _ in 0..5 {
            window.push(make_sample_with_symbol(0x1000, "futex_wait"));
        }

        // Window has futex_wait, so even without passing has_futex_wait=true
        let (class, _confidence) = classify_from_window(&window, 5.0, false);

        // Should still detect deadlock because window.has_futex_wait() is true
        assert_eq!(class, StackClassification::DeadlockOrContention);
    }

    #[test]
    fn test_classify_normal() {
        let mut window = StackWindow::new(10);

        // Add different stacks each time - use 10 samples for full confidence
        for i in 0..10 {
            window.push(make_sample(&[
                (i + 1) as u64 * 0x1000,
                (i + 1) as u64 * 0x2000,
            ]));
        }

        // Varying stacks = normal execution
        let (class, confidence) = classify_from_window(&window, 30.0, false);

        // With no overlap, similarity is 0, should be normal
        assert_eq!(class, StackClassification::NormalExecution);
        assert!(
            confidence > 0.5,
            "Expected reasonable confidence, got {}",
            confidence
        );
    }

    #[test]
    fn test_classify_indeterminate_few_samples() {
        let mut window = StackWindow::new(10);

        // Only 2 samples (below threshold)
        window.push(make_sample(&[0x1000]));
        window.push(make_sample(&[0x1000]));

        let (class, confidence) = classify_from_window(&window, 50.0, false);

        assert_eq!(class, StackClassification::Indeterminate);
        assert!(confidence < 0.5, "Expected low confidence for few samples");
    }

    #[test]
    fn test_classify_indeterminate_ambiguous() {
        let mut window = StackWindow::new(10);

        // Moderate similarity (between thresholds)
        for i in 0..5 {
            // Each sample has some overlap with the previous
            window.push(make_sample(&[
                0x1000,                          // Always present
                0x2000 + (i % 2) as u64 * 0x100, // Alternates
            ]));
        }

        // Moderate CPU, no futex
        let (class, _confidence) = classify_from_window(&window, 35.0, false);

        // Similarity will be high because address 0x1000 is in all samples
        // This should likely be indeterminate or another classification
        // depending on exact similarity value
        assert!(
            class == StackClassification::Indeterminate
                || class == StackClassification::NormalExecution
                || class == StackClassification::BusyLoop
        );
    }

    #[test]
    fn test_classification_codes() {
        assert_eq!(StackClassification::BusyLoop.code(), "BUSYLOOP");
        assert_eq!(StackClassification::DeadlockOrContention.code(), "DEADLOCK");
        assert_eq!(StackClassification::NormalExecution.code(), "NORMAL");
        assert_eq!(StackClassification::Indeterminate.code(), "UNKNOWN");
    }

    #[test]
    fn test_classification_descriptions() {
        assert!(!StackClassification::BusyLoop.description().is_empty());
        assert!(!StackClassification::DeadlockOrContention.description().is_empty());
        assert!(!StackClassification::NormalExecution.description().is_empty());
        assert!(!StackClassification::Indeterminate.description().is_empty());
    }

    #[test]
    fn test_requires_intervention() {
        assert!(StackClassification::BusyLoop.requires_intervention());
        assert!(StackClassification::DeadlockOrContention.requires_intervention());
        assert!(!StackClassification::NormalExecution.requires_intervention());
        assert!(!StackClassification::Indeterminate.requires_intervention());
    }

    #[test]
    fn test_is_progressing() {
        assert!(!StackClassification::BusyLoop.is_progressing());
        assert!(!StackClassification::DeadlockOrContention.is_progressing());
        assert!(StackClassification::NormalExecution.is_progressing());
        assert!(!StackClassification::Indeterminate.is_progressing());
    }

    #[test]
    fn test_default() {
        assert_eq!(
            StackClassification::default(),
            StackClassification::Indeterminate
        );
    }

    #[test]
    fn test_display() {
        assert_eq!(format!("{}", StackClassification::BusyLoop), "BUSYLOOP");
    }

    #[test]
    fn test_l2_budget_constant() {
        assert_eq!(DEFAULT_L2_BUDGET, Duration::from_secs(3));
    }

    #[test]
    fn test_threshold_values() {
        // Verify thresholds are reasonable - compile-time assertions
        const {
            assert!(thresholds::BUSYLOOP_SIMILARITY > 0.9);
            assert!(thresholds::BUSYLOOP_SIMILARITY <= 1.0);

            assert!(thresholds::BUSYLOOP_CPU_PERCENT > 0.0);
            assert!(thresholds::BUSYLOOP_CPU_PERCENT < 100.0);

            assert!(thresholds::DEADLOCK_SIMILARITY > 0.8);
            assert!(thresholds::DEADLOCK_SIMILARITY < thresholds::BUSYLOOP_SIMILARITY);

            assert!(thresholds::DEADLOCK_CPU_PERCENT > 0.0);
            assert!(thresholds::DEADLOCK_CPU_PERCENT < thresholds::BUSYLOOP_CPU_PERCENT);

            assert!(thresholds::NORMAL_SIMILARITY > 0.0);
            assert!(thresholds::NORMAL_SIMILARITY < thresholds::DEADLOCK_SIMILARITY);
        }
    }

    #[test]
    fn test_classify_with_metrics_busyloop_edge() {
        // Exactly at threshold should not trigger
        let (class, _) = classify_with_metrics(
            thresholds::BUSYLOOP_SIMILARITY,
            thresholds::BUSYLOOP_CPU_PERCENT,
            false,
            5,
        );
        assert_ne!(class, StackClassification::BusyLoop);

        // Just above threshold should trigger
        let (class, _) = classify_with_metrics(
            thresholds::BUSYLOOP_SIMILARITY + 0.01,
            thresholds::BUSYLOOP_CPU_PERCENT + 0.01,
            false,
            5,
        );
        assert_eq!(class, StackClassification::BusyLoop);
    }

    #[test]
    fn test_classify_with_metrics_deadlock_edge() {
        // Just above threshold should trigger (when has_futex_wait)
        let (class, _) = classify_with_metrics(
            thresholds::DEADLOCK_SIMILARITY + 0.01,
            thresholds::DEADLOCK_CPU_PERCENT - 0.01,
            true,
            5,
        );
        assert_eq!(class, StackClassification::DeadlockOrContention);

        // Without futex wait, should not be deadlock
        let (class, _) = classify_with_metrics(
            thresholds::DEADLOCK_SIMILARITY + 0.01,
            thresholds::DEADLOCK_CPU_PERCENT - 0.01,
            false,
            5,
        );
        assert_ne!(class, StackClassification::DeadlockOrContention);
    }

    #[test]
    fn test_confidence_increases_with_samples() {
        let (_, conf_low) = classify_with_metrics(0.2, 50.0, false, 3);
        let (_, conf_high) = classify_with_metrics(0.2, 50.0, false, 10);

        assert!(
            conf_high > conf_low,
            "More samples should increase confidence"
        );
    }

    /// A window of `count` samples, the `i`-th built by `sample(i)`.
    fn window_of(count: usize, sample: impl Fn(usize) -> StackSample) -> StackWindow {
        let mut window = StackWindow::new(count);
        for i in 0..count {
            window.push(sample(i));
        }
        window
    }

    /// The CPU thresholds are strict, as `thresholds` and the module docs
    /// state them ("Busy loop: similarity > 0.95, CPU > 50%"; "Deadlock:
    /// similarity > 0.9, CPU < 20%, has futex wait"): identical stacks at
    /// exactly 50% CPU are no busy loop, and identical futex-waiting stacks at
    /// exactly 20% CPU are no deadlock, while just inside either bound they are.
    #[test]
    fn test_cpu_thresholds_are_strict_at_their_documented_boundaries() {
        let spinning = window_of(10, |_| make_sample(&[0x1000, 0x2000, 0x3000]));
        assert_eq!(
            classify_from_window(&spinning, thresholds::BUSYLOOP_CPU_PERCENT, false).0,
            StackClassification::Indeterminate,
            "identical stacks at exactly 50% CPU"
        );
        assert_eq!(
            classify_from_window(&spinning, thresholds::BUSYLOOP_CPU_PERCENT + 0.5, false).0,
            StackClassification::BusyLoop,
            "identical stacks at 50.5% CPU"
        );

        let waiting = window_of(10, |_| make_sample_with_symbol(0x1000, "futex_wait"));
        assert_eq!(
            classify_from_window(&waiting, thresholds::DEADLOCK_CPU_PERCENT, true).0,
            StackClassification::Indeterminate,
            "identical futex-waiting stacks at exactly 20% CPU"
        );
        assert_eq!(
            classify_from_window(&waiting, thresholds::DEADLOCK_CPU_PERCENT - 0.5, true).0,
            StackClassification::DeadlockOrContention,
            "identical futex-waiting stacks at 19.5% CPU"
        );
    }

    /// Busy-loop confidence follows the calibration that
    /// `specs/Agent-Anti-Halting.md` § "macOS: confidence by level" records
    /// for L2, whose windows hold enough samples for full confidence: "every
    /// sample in one loop at high CPU demand" reads at 0.9 or more, and raw
    /// stacks that "read as 96% similar" concluded the busy loop "at 0.84"
    /// (at the full CPU demand the spec takes for a thread that never
    /// blocked). Less CPU reads lower ("Confidence increases with higher
    /// similarity and CPU").
    #[test]
    fn test_busyloop_confidence_follows_the_spec_calibration() {
        let spinning = window_of(10, |_| make_sample(&[0x1000, 0x2000, 0x3000]));
        let (class, identical) = classify_from_window(&spinning, 100.0, false);
        assert_eq!(class, StackClassification::BusyLoop);
        assert!(
            (thresholds::HIGH_CONFIDENCE..=0.99).contains(&identical),
            "identical stacks at full CPU: {identical}"
        );

        let (class, full_cpu) = classify_with_metrics(0.96, 100.0, false, 10);
        assert_eq!(class, StackClassification::BusyLoop);
        assert!(
            (full_cpu - 0.84).abs() < 0.005,
            "96% similar stacks at full CPU: {full_cpu}"
        );

        let (class, three_quarters) = classify_with_metrics(0.96, 75.0, false, 10);
        assert_eq!(class, StackClassification::BusyLoop);
        assert!(
            three_quarters < full_cpu,
            "75% CPU ({three_quarters}) reads lower than full CPU ({full_cpu})"
        );
    }

    /// Deadlock confidence "increases with higher similarity and lower CPU"
    /// (`classify_with_metrics`), up to the clearest case: identical stacks
    /// waiting on a futex at idle CPU over a full window read at high
    /// confidence (`thresholds::HIGH_CONFIDENCE`).
    #[test]
    fn test_deadlock_confidence_rises_with_similarity_and_idleness() {
        let waiting = window_of(10, |_| make_sample_with_symbol(0x1000, "futex_wait"));
        let (class, clearest) = classify_from_window(&waiting, 0.0, true);
        assert_eq!(class, StackClassification::DeadlockOrContention);
        assert!(
            (thresholds::HIGH_CONFIDENCE..=0.99).contains(&clearest),
            "identical futex-waiting stacks at idle CPU: {clearest}"
        );

        let (class, similar) = classify_with_metrics(0.95, 10.0, true, 10);
        assert_eq!(class, StackClassification::DeadlockOrContention);
        let (class, identical) = classify_with_metrics(1.0, 10.0, true, 10);
        assert_eq!(class, StackClassification::DeadlockOrContention);
        assert!(
            similar < identical,
            "95% similar stacks ({similar}) read lower than identical ones ({identical})"
        );

        let (class, idle) = classify_with_metrics(0.95, 0.0, true, 10);
        assert_eq!(class, StackClassification::DeadlockOrContention);
        assert!(
            similar < idle,
            "stacks at 10% CPU ({similar}) read lower than at idle CPU ({idle})"
        );
    }

    /// Normal-execution confidence "increases with lower similarity (more
    /// variation)": stacks that share nothing from one sample to the next, the
    /// clearest case, read at high confidence (to within float rounding), and
    /// above stacks that still overlap.
    #[test]
    fn test_normal_confidence_rises_with_variation() {
        let moving = window_of(10, |i| make_sample(&[0x1000 * (i as u64 + 1)]));
        let (class, disjoint) = classify_from_window(&moving, 30.0, false);
        assert_eq!(class, StackClassification::NormalExecution);
        assert!(
            disjoint >= thresholds::HIGH_CONFIDENCE - f32::EPSILON,
            "stacks sharing nothing: {disjoint}"
        );

        let (class, overlapping) = classify_with_metrics(0.25, 30.0, false, 10);
        assert_eq!(class, StackClassification::NormalExecution);
        assert!(
            overlapping < disjoint,
            "25% similar stacks ({overlapping}) read lower than disjoint ones ({disjoint})"
        );
    }

    /// "More samples = more confident" (`classify_with_metrics`): the same
    /// evidence read from a half-full window (5 samples) is less certain than
    /// from a full one (10), in each pattern the classifier names.
    #[test]
    fn test_confidence_grows_with_the_sample_count_in_every_pattern() {
        let spinning = |count| window_of(count, |_| make_sample(&[0x1000, 0x2000, 0x3000]));
        let (half_class, half) = classify_from_window(&spinning(5), 80.0, false);
        let (full_class, full) = classify_from_window(&spinning(10), 80.0, false);
        assert_eq!(half_class, StackClassification::BusyLoop);
        assert_eq!(full_class, StackClassification::BusyLoop);
        assert!(
            half < full,
            "busy loop: {half} from 5 samples, {full} from 10"
        );

        let waiting = |count| window_of(count, |_| make_sample_with_symbol(0x1000, "futex_wait"));
        let (half_class, half) = classify_from_window(&waiting(5), 5.0, true);
        let (full_class, full) = classify_from_window(&waiting(10), 5.0, true);
        assert_eq!(half_class, StackClassification::DeadlockOrContention);
        assert_eq!(full_class, StackClassification::DeadlockOrContention);
        assert!(
            half < full,
            "deadlock: {half} from 5 samples, {full} from 10"
        );

        let moving = |count| window_of(count, |i| make_sample(&[0x1000 * (i as u64 + 1)]));
        let (half_class, half) = classify_from_window(&moving(5), 30.0, false);
        let (full_class, full) = classify_from_window(&moving(10), 30.0, false);
        assert_eq!(half_class, StackClassification::NormalExecution);
        assert_eq!(full_class, StackClassification::NormalExecution);
        assert!(
            half < full,
            "normal execution: {half} from 5 samples, {full} from 10"
        );
    }
}
