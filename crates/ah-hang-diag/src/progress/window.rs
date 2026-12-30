// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Progress window with EWMA smoothing.
//!
//! This module provides the `ProgressWindow` struct which maintains a rolling
//! window of progress samples and computes EWMA-smoothed metrics. The window
//! is used to detect patterns like stalls, busy loops, and normal progress.
//!
//! # EWMA Smoothing
//!
//! Exponentially Weighted Moving Average (EWMA) smooths out short-term
//! fluctuations while remaining responsive to recent changes. The formula is:
//!
//! ```text
//! smoothed_n = α × value_n + (1 - α) × smoothed_{n-1}
//! ```
//!
//! Where α is the smoothing factor (default 0.3). Higher α values make the
//! average more responsive; lower values provide more stability.
//!
//! # Example
//!
//! ```
//! use ah_hang_diag::progress::{ProgressWindow, ProgressSample, ScoringConfig};
//!
//! let config = ScoringConfig::default();
//! let mut window = ProgressWindow::new(config);
//!
//! // Push samples over time
//! window.push(ProgressSample::builder().io_bytes(1000).build());
//! window.push(ProgressSample::builder().io_bytes(5000).build());
//! window.push(ProgressSample::builder().io_bytes(10000).build());
//!
//! // Check progress score
//! let score = window.compute_score();
//! println!("Progress score: {}", score.total);
//! ```

#![deny(clippy::unwrap_used, clippy::expect_used)]

use super::sample::ProgressSample;
use super::scoring::{ProgressScore, ScoringConfig, normalize_metric, scales};
use std::collections::VecDeque;

/// Default maximum number of samples to retain in the window.
const DEFAULT_MAX_SAMPLES: usize = 10;

/// A rolling window of progress samples with EWMA smoothing.
///
/// This struct maintains a history of progress samples and computes
/// EWMA-smoothed metrics for each activity type. It also tracks patterns
/// like stable stacks and zero-activity sequences.
///
/// # Window Size
///
/// The window maintains up to `max_samples` samples (default 10). When full,
/// the oldest sample is discarded when a new one is pushed.
///
/// # Example
///
/// ```
/// use ah_hang_diag::progress::{ProgressWindow, ProgressSample, ScoringConfig};
///
/// let mut window = ProgressWindow::new(ScoringConfig::default());
///
/// for i in 0..5 {
///     let sample = ProgressSample::builder()
///         .io_bytes((i + 1) * 1000)
///         .build();
///     window.push(sample);
/// }
///
/// assert_eq!(window.len(), 5);
/// ```
#[derive(Debug)]
pub struct ProgressWindow {
    /// The scoring configuration.
    config: ScoringConfig,

    /// The sample history, newest at back.
    samples: VecDeque<ProgressSample>,

    /// Maximum number of samples to retain.
    max_samples: usize,

    /// EWMA-smoothed file changes delta.
    ewma_file_changes: f64,

    /// EWMA-smoothed I/O bytes delta.
    ewma_io_bytes: f64,

    /// EWMA-smoothed network bytes delta.
    ewma_network_bytes: f64,

    /// EWMA-smoothed output bytes delta.
    ewma_output_bytes: f64,

    /// EWMA-smoothed CPU time delta.
    ewma_cpu_time: f64,

    /// EWMA-smoothed syscall delta.
    ewma_syscalls: f64,

    /// Count of consecutive samples with the same stack hash.
    consecutive_stable_stacks: usize,

    /// Count of consecutive samples with zero activity delta.
    consecutive_zero_activity: usize,

    /// The last observed stack hash, if any.
    last_stack_hash: Option<u64>,
}

impl ProgressWindow {
    /// Creates a new window with the given scoring configuration.
    pub fn new(config: ScoringConfig) -> Self {
        Self {
            config,
            samples: VecDeque::with_capacity(DEFAULT_MAX_SAMPLES),
            max_samples: DEFAULT_MAX_SAMPLES,
            ewma_file_changes: 0.0,
            ewma_io_bytes: 0.0,
            ewma_network_bytes: 0.0,
            ewma_output_bytes: 0.0,
            ewma_cpu_time: 0.0,
            ewma_syscalls: 0.0,
            consecutive_stable_stacks: 0,
            consecutive_zero_activity: 0,
            last_stack_hash: None,
        }
    }

    /// Creates a new window with custom maximum sample count.
    pub fn with_max_samples(config: ScoringConfig, max_samples: usize) -> Self {
        let mut window = Self::new(config);
        window.max_samples = max_samples.max(2); // Need at least 2 for deltas
        window.samples.reserve(window.max_samples.saturating_sub(DEFAULT_MAX_SAMPLES));
        window
    }

    /// Pushes a new sample into the window.
    ///
    /// This updates the EWMA values and tracks pattern detection state.
    /// If the window is full, the oldest sample is removed.
    pub fn push(&mut self, sample: ProgressSample) {
        // Compute delta from previous sample if we have one
        let delta = if let Some(prev) = self.samples.back() {
            sample.delta_from(prev)
        } else {
            // First sample, no delta yet
            ProgressSample::default()
        };

        // Update EWMA values
        let alpha = self.config.ewma_alpha;
        self.ewma_file_changes = ewma(
            self.ewma_file_changes,
            delta.file_changes_count as f64,
            alpha,
        );
        self.ewma_io_bytes = ewma(self.ewma_io_bytes, delta.io_bytes as f64, alpha);
        self.ewma_network_bytes = ewma(self.ewma_network_bytes, delta.network_bytes as f64, alpha);
        // While the output is unknown its average is held where it was: the
        // bytes not counted are not "no output", and the signal leaves the
        // score until the output is known again (`compute_score`).
        if !delta.output_unknown {
            self.ewma_output_bytes = ewma(self.ewma_output_bytes, delta.output_bytes as f64, alpha);
        }
        self.ewma_cpu_time = ewma(self.ewma_cpu_time, delta.cpu_time_us as f64, alpha);

        if let Some(syscalls) = delta.syscall_count {
            self.ewma_syscalls = ewma(self.ewma_syscalls, syscalls as f64, alpha);
        }

        // Track stable stacks
        if let Some(hash) = sample.stack_hash {
            if self.last_stack_hash == Some(hash) {
                self.consecutive_stable_stacks += 1;
            } else {
                self.consecutive_stable_stacks = 1;
                self.last_stack_hash = Some(hash);
            }
        } else {
            // No stack info, reset counter
            self.consecutive_stable_stacks = 0;
            self.last_stack_hash = None;
        }

        // Track zero activity
        if delta.is_zero_activity() && !self.samples.is_empty() {
            self.consecutive_zero_activity += 1;
        } else {
            self.consecutive_zero_activity = 0;
        }

        // Add sample to window
        self.samples.push_back(sample);

        // Trim if over capacity
        while self.samples.len() > self.max_samples {
            self.samples.pop_front();
        }
    }

    /// Returns the number of samples in the window.
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Returns true if the window is empty.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Returns the scoring configuration.
    pub fn config(&self) -> &ScoringConfig {
        &self.config
    }

    /// Returns the most recent sample, if any.
    pub fn latest(&self) -> Option<&ProgressSample> {
        self.samples.back()
    }

    /// Returns the oldest sample in the window, if any.
    pub fn oldest(&self) -> Option<&ProgressSample> {
        self.samples.front()
    }

    /// Returns an iterator over samples from oldest to newest.
    pub fn iter(&self) -> impl Iterator<Item = &ProgressSample> {
        self.samples.iter()
    }

    /// What changed between the last two samples; `None` before two
    /// samples.
    pub fn latest_delta(&self) -> Option<ProgressSample> {
        let mut recent = self.samples.iter().rev();
        let (latest, previous) = (recent.next()?, recent.next()?);
        Some(latest.delta_from(previous))
    }

    /// Computes the current progress score based on EWMA values.
    ///
    /// This combines all metrics using the configured weights to produce
    /// an overall progress score, along with detection flags for
    /// problematic patterns.
    pub fn compute_score(&self) -> ProgressScore {
        if self.samples.len() < 2 {
            // Need at least 2 samples to compute meaningful deltas
            return ProgressScore::zero();
        }

        let config = &self.config;

        // Normalize EWMA values to 0-1 range
        // These are EWMAs and are normalized as such: truncating one to an
        // integer drops the whole signal for a small-count metric. See
        // `normalize_metric`.
        let file_changes_norm =
            normalize_metric(self.ewma_file_changes, scales::FILE_CHANGES_SCALE);
        let io_bytes_norm = normalize_metric(self.ewma_io_bytes, scales::BYTES_SCALE);
        let network_bytes_norm = normalize_metric(self.ewma_network_bytes, scales::BYTES_SCALE);
        let output_bytes_norm =
            normalize_metric(self.ewma_output_bytes, scales::OUTPUT_BYTES_SCALE);

        // CPU component is only counted if there are syscalls
        // This prevents pure CPU usage without syscalls from being counted as progress
        let cpu_syscall_norm = if self.ewma_syscalls > 0.0 {
            let cpu_norm = normalize_metric(self.ewma_cpu_time, scales::CPU_TIME_SCALE_US);
            let syscall_norm = normalize_metric(self.ewma_syscalls, scales::SYSCALL_SCALE);
            // Geometric mean gives credit only when both are present
            (cpu_norm * syscall_norm).sqrt()
        } else {
            0.0
        };

        // Compute weighted components
        let file_changes_component = file_changes_norm * config.file_changes_weight;
        let io_bytes_component = io_bytes_norm * config.io_bytes_weight;
        let network_bytes_component = network_bytes_norm * config.network_bytes_weight;
        let cpu_syscall_component = cpu_syscall_norm * config.cpu_syscall_weight;

        // Total score is sum of weighted components. Unknown output (a
        // process of the tree stopped reporting) leaves the score rather than
        // counting as none: the other components are scaled up to the full
        // weight, so losing the signal neither lowers nor raises the score by
        // itself (`specs/Agent-Anti-Halting.md`, "Output unknown").
        let output_unknown = self.samples.back().is_some_and(|sample| sample.output_unknown);
        let others = file_changes_component
            + io_bytes_component
            + network_bytes_component
            + cpu_syscall_component;
        let (output_bytes_component, total) = if output_unknown {
            let full = config.weight_sum();
            let remaining = full - config.output_bytes_weight;
            let scaled = if remaining > f64::EPSILON {
                others * full / remaining
            } else {
                // Output was the only weighted signal: nothing is left to
                // judge progress by.
                0.0
            };
            (0.0, scaled)
        } else {
            let output = output_bytes_norm * config.output_bytes_weight;
            (output, others + output)
        };

        // Detect problematic patterns
        let is_busyloop = self.detect_busyloop();
        let is_stalled = self.detect_stall();
        let has_stable_stack = self.consecutive_stable_stacks >= config.stable_stack_threshold;

        ProgressScore {
            total: total.clamp(0.0, 1.0),
            file_changes_component,
            io_bytes_component,
            network_bytes_component,
            output_bytes_component,
            output_unknown,
            cpu_syscall_component,
            is_busyloop,
            is_stalled,
            has_stable_stack,
        }
    }

    /// Detects if the process appears to be in a busy loop.
    ///
    /// A busy loop is characterized by:
    /// - High CPU time delta
    /// - Low or zero syscall delta
    /// - Stable stack hash (same code path)
    fn detect_busyloop(&self) -> bool {
        let config = &self.config;

        // Need CPU info
        let high_cpu = self.ewma_cpu_time >= config.busyloop_cpu_threshold_us as f64;
        let low_syscalls = self.ewma_syscalls <= config.busyloop_syscall_threshold as f64;

        // Busy loop requires high CPU, low syscalls, and stable stack
        high_cpu && low_syscalls && self.consecutive_stable_stacks >= config.stable_stack_threshold
    }

    /// Detects if the process appears to be completely stalled.
    ///
    /// A stall is characterized by zero activity across all metrics for
    /// several consecutive samples.
    fn detect_stall(&self) -> bool {
        self.consecutive_zero_activity >= self.config.stall_sample_threshold
    }

    /// Returns the number of consecutive samples with stable stack hashes.
    pub fn stable_stack_count(&self) -> usize {
        self.consecutive_stable_stacks
    }

    /// Returns the number of consecutive samples with zero activity.
    pub fn zero_activity_count(&self) -> usize {
        self.consecutive_zero_activity
    }

    /// Returns the current EWMA values for debugging.
    pub fn ewma_values(&self) -> EwmaValues {
        EwmaValues {
            file_changes: self.ewma_file_changes,
            io_bytes: self.ewma_io_bytes,
            network_bytes: self.ewma_network_bytes,
            output_bytes: self.ewma_output_bytes,
            cpu_time: self.ewma_cpu_time,
            syscalls: self.ewma_syscalls,
        }
    }

    /// Clears all samples and resets EWMA values.
    pub fn clear(&mut self) {
        self.samples.clear();
        self.ewma_file_changes = 0.0;
        self.ewma_io_bytes = 0.0;
        self.ewma_network_bytes = 0.0;
        self.ewma_output_bytes = 0.0;
        self.ewma_cpu_time = 0.0;
        self.ewma_syscalls = 0.0;
        self.consecutive_stable_stacks = 0;
        self.consecutive_zero_activity = 0;
        self.last_stack_hash = None;
    }
}

/// EWMA values for debugging and inspection.
#[derive(Debug, Clone, Copy)]
pub struct EwmaValues {
    /// EWMA of file changes delta.
    pub file_changes: f64,
    /// EWMA of I/O bytes delta.
    pub io_bytes: f64,
    /// EWMA of network bytes delta.
    pub network_bytes: f64,
    /// EWMA of output bytes delta.
    pub output_bytes: f64,
    /// EWMA of CPU time delta (microseconds).
    pub cpu_time: f64,
    /// EWMA of syscall count delta.
    pub syscalls: f64,
}

/// Computes the EWMA value.
///
/// Formula: `new = α × current + (1 - α) × previous`
///
/// # Arguments
///
/// * `previous` - The previous EWMA value
/// * `current` - The current raw value
/// * `alpha` - The smoothing factor (0 < α <= 1)
///
/// # Returns
///
/// The new EWMA value
fn ewma(previous: f64, current: f64, alpha: f64) -> f64 {
    alpha * current + (1.0 - alpha) * previous
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `count` cumulative samples whose file I/O grows by `io_step` per
    /// sample and the output by `output_step`, with the output unknown from
    /// sample `unknown_from` on: from then the output counter sees nothing
    /// more, as when a process stopped reporting.
    fn window_of(count: u64, io_step: u64, output_step: u64, unknown_from: u64) -> ProgressWindow {
        let mut window = ProgressWindow::new(ScoringConfig::default());
        for index in 0..count {
            window.push(
                ProgressSample::builder()
                    .io_bytes(io_step * index)
                    .output_bytes(output_step * index.min(unknown_from.saturating_sub(1)))
                    .output_unknown(index >= unknown_from)
                    .build(),
            );
        }
        window
    }

    /// Unknown output leaves the score instead of counting as none: the
    /// output component is 0 and the others are scaled up to the full
    /// weight, so the score of a tree that only does file I/O is what that
    /// I/O is worth among the signals that are known.
    #[test]
    fn unknown_output_leaves_the_score_and_the_rest_is_scaled_up() {
        let config = ScoringConfig::default();
        let known_silent = window_of(6, 100_000, 0, u64::MAX).compute_score();
        let unknown = window_of(6, 100_000, 0, 3).compute_score();
        assert!(!known_silent.output_unknown);
        assert!(unknown.output_unknown);
        assert_eq!(unknown.output_bytes_component, 0.0);
        assert!(known_silent.io_bytes_component > 0.0, "{known_silent:?}");
        let full = config.weight_sum();
        let expected = known_silent.total * full / (full - config.output_bytes_weight);
        assert!(
            (unknown.total - expected).abs() < 1e-9,
            "the known signals are scaled to the full weight: {unknown:?} vs {known_silent:?}"
        );
        assert!(unknown.total > known_silent.total);
    }

    /// Output seen before the reports stopped is not lost and not decayed:
    /// while the output is unknown its average is held where it was, it
    /// leaves the score, and with no other signal the score is 0 rather
    /// than the old output's.
    #[test]
    fn unknown_output_holds_its_average_and_gives_no_score_of_its_own() {
        let before = window_of(3, 0, 5_000, u64::MAX);
        let unknown = window_of(6, 0, 5_000, 3);
        assert!(before.compute_score().output_bytes_component > 0.0);
        assert_eq!(
            unknown.ewma_values().output_bytes,
            before.ewma_values().output_bytes,
            "the average from before the output became unknown is held, not decayed"
        );
        let score = unknown.compute_score();
        assert_eq!(score.total, 0.0, "{score:?}");
    }

    /// A tree with no activity at all is still stalled when its output is
    /// unknown: the stall is concluded from the other signals.
    #[test]
    fn no_activity_with_unknown_output_is_still_a_stall() {
        let score = window_of(6, 0, 0, 0).compute_score();
        assert!(score.output_unknown);
        assert!(score.is_stalled, "{score:?}");
        assert_eq!(score.total, 0.0);
    }

    #[test]
    fn test_ewma_calculation() {
        // Test EWMA with known values
        let alpha = 0.3;

        // Start with 0, add 100
        let v1 = ewma(0.0, 100.0, alpha);
        assert!((v1 - 30.0).abs() < f64::EPSILON); // 0.3 * 100 + 0.7 * 0

        // Continue from 30, add 100
        let v2 = ewma(v1, 100.0, alpha);
        assert!((v2 - 51.0).abs() < f64::EPSILON); // 0.3 * 100 + 0.7 * 30

        // Continue from 51, add 100
        let v3 = ewma(v2, 100.0, alpha);
        assert!((v3 - 65.7).abs() < 0.001); // 0.3 * 100 + 0.7 * 51
    }

    #[test]
    fn test_ewma_convergence() {
        // With constant input, EWMA should converge to that value
        let alpha = 0.3;
        let mut value = 0.0;
        for _ in 0..100 {
            value = ewma(value, 100.0, alpha);
        }
        assert!((value - 100.0).abs() < 0.1);
    }

    #[test]
    fn test_window_push_and_len() {
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        assert!(window.is_empty());
        assert_eq!(window.len(), 0);

        window.push(ProgressSample::builder().io_bytes(100).build());
        assert_eq!(window.len(), 1);

        window.push(ProgressSample::builder().io_bytes(200).build());
        assert_eq!(window.len(), 2);
    }

    #[test]
    fn test_window_max_samples() {
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::with_max_samples(config, 3);

        for i in 0..5 {
            window.push(ProgressSample::builder().io_bytes((i + 1) * 100).build());
        }

        // Should only retain last 3
        assert_eq!(window.len(), 3);

        // Oldest should be the 3rd sample
        if let Some(oldest) = window.oldest() {
            assert_eq!(oldest.io_bytes, 300);
        }
    }

    #[test]
    fn test_scoring_weights() {
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        // Push samples with only file changes
        window.push(ProgressSample::builder().file_changes_count(0).build());
        window.push(ProgressSample::builder().file_changes_count(50).build());

        let score = window.compute_score();

        // File changes component should be non-zero
        assert!(score.file_changes_component > 0.0);

        // Other components should be zero or very small
        assert!(score.io_bytes_component < 0.01);
        assert!(score.network_bytes_component < 0.01);
        assert!(score.output_bytes_component < 0.01);
    }

    #[test]
    fn test_busyloop_signal() {
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        let stack_hash = 0xDEADBEEF;

        // Push samples with high CPU, low syscalls, same stack
        for i in 0..5 {
            let sample = ProgressSample::builder()
                .cpu_time_us(1_000_000 * (i + 1) as u64) // 1 second CPU per sample
                .syscall_count(Some(5)) // Very few syscalls
                .stack_hash(Some(stack_hash)) // Same stack
                .build();
            window.push(sample);
        }

        let score = window.compute_score();
        assert!(
            score.is_busyloop,
            "Should detect busy loop pattern, stable_stacks={}, ewma_cpu={}, ewma_syscalls={}",
            window.stable_stack_count(),
            window.ewma_values().cpu_time,
            window.ewma_values().syscalls
        );
        assert!(score.has_stable_stack);
    }

    #[test]
    fn test_stall_signal() {
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        // First sample with some activity
        window.push(ProgressSample::builder().cpu_time_us(1000).io_bytes(1000).build());

        // Then multiple samples with no change (stalled)
        for _ in 0..5 {
            window.push(
                ProgressSample::builder()
                    .cpu_time_us(1000) // Same values = zero delta
                    .io_bytes(1000)
                    .build(),
            );
        }

        let score = window.compute_score();
        assert!(
            score.is_stalled,
            "Should detect stall pattern, zero_activity_count={}",
            window.zero_activity_count()
        );
    }

    #[test]
    fn one_changed_file_per_sample_still_scores_on_the_file_component() {
        // The regression: `compute_score` normalized `ewma_file_changes` through
        // `as u64`. With the default alpha of 0.3 and a steady ONE changed file
        // per sample the EWMA runs 0.3, 0.51, 0.657, 0.76 ... converging on 1.0
        // without reaching it, so the cast was 0 at every sample and the
        // heaviest-weighted component (0.40) contributed nothing for a process
        // that was demonstrably writing.
        //
        // `test_extend_on_progress` above does not catch this because it steps
        // its counts by 10, giving an EWMA near 10 that survives truncation.
        // Small counts are the case that broke, and they are the common one.
        let mut window = ProgressWindow::new(ScoringConfig::default());
        for i in 0..6 {
            window.push(
                ProgressSample::builder()
                    // Cumulative, so each delta is exactly one changed file.
                    .file_changes_count(i + 1)
                    .build(),
            );
        }

        let score = window.compute_score();
        assert!(
            score.file_changes_component > 0.0,
            "a steady one changed file per sample must score on the file component; \
             got {} (ewma {})",
            score.file_changes_component,
            window.ewma_values().file_changes
        );
        assert!(
            window.ewma_values().file_changes < 1.0,
            "precondition: the EWMA must still be below 1.0, which is what made the \
             integer cast read zero (got {})",
            window.ewma_values().file_changes
        );
        assert!(
            !score.is_stalled,
            "a process changing a file every sample is not stalled"
        );
    }

    #[test]
    fn test_extend_on_progress() {
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        // Push samples with increasing activity
        for i in 0..5 {
            let sample = ProgressSample::builder()
                .io_bytes((i + 1) as u64 * 100_000)
                .network_bytes((i + 1) as u64 * 50_000)
                .file_changes_count((i + 1) as u64 * 10)
                .build();
            window.push(sample);
        }

        let score = window.compute_score();
        assert!(
            score.is_progressing(0.1),
            "Should detect progress, score={}",
            score.total
        );
        assert!(!score.is_busyloop);
        assert!(!score.is_stalled);
    }

    #[test]
    fn test_stable_stack_detection() {
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        let stack_hash = 0xCAFEBABE;

        // Push samples with same stack hash
        for i in 0..5 {
            let sample = ProgressSample::builder()
                .cpu_time_us(i as u64 * 1000) // Some CPU activity
                .syscall_count(Some(i as u64 * 100)) // Some syscalls (not a busy loop)
                .stack_hash(Some(stack_hash))
                .build();
            window.push(sample);
        }

        let score = window.compute_score();
        assert!(score.has_stable_stack);
        assert_eq!(window.stable_stack_count(), 5);
    }

    #[test]
    fn test_stable_stack_detection_different_hashes() {
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        // Push samples with different stack hashes
        for i in 0..5 {
            let sample = ProgressSample::builder()
                .cpu_time_us(i as u64 * 1000)
                .stack_hash(Some(i as u64)) // Different hash each time
                .build();
            window.push(sample);
        }

        let score = window.compute_score();
        assert!(!score.has_stable_stack);
        assert_eq!(window.stable_stack_count(), 1); // Only counts current
    }

    #[test]
    fn test_window_clear() {
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        for i in 0..5 {
            window.push(ProgressSample::builder().io_bytes(i as u64 * 1000).build());
        }

        assert!(!window.is_empty());
        let ewma = window.ewma_values();
        assert!(ewma.io_bytes > 0.0);

        window.clear();

        assert!(window.is_empty());
        let ewma = window.ewma_values();
        assert!((ewma.io_bytes - 0.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_window_latest_oldest() {
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        window.push(ProgressSample::builder().io_bytes(100).build());
        window.push(ProgressSample::builder().io_bytes(200).build());
        window.push(ProgressSample::builder().io_bytes(300).build());

        assert_eq!(window.oldest().map(|s| s.io_bytes), Some(100));
        assert_eq!(window.latest().map(|s| s.io_bytes), Some(300));
    }

    #[test]
    fn test_cpu_only_no_progress() {
        // CPU without syscalls should not count as progress
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        // Push samples with CPU but no syscalls (and no syscall info)
        window.push(ProgressSample::builder().cpu_time_us(0).build());
        window.push(ProgressSample::builder().cpu_time_us(1_000_000).build());

        let score = window.compute_score();
        // CPU component should be zero without syscalls
        assert!(
            score.cpu_syscall_component < 0.01,
            "CPU without syscalls should not contribute, got {}",
            score.cpu_syscall_component
        );
    }

    #[test]
    fn test_cpu_with_syscalls_progress() {
        // CPU with syscalls should count as progress
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        window.push(ProgressSample::builder().cpu_time_us(0).syscall_count(Some(0)).build());
        window
            .push(ProgressSample::builder().cpu_time_us(500_000).syscall_count(Some(5000)).build());

        let score = window.compute_score();
        assert!(
            score.cpu_syscall_component > 0.0,
            "CPU with syscalls should contribute"
        );
    }
}
