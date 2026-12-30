// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Progress scoring with configurable weights.
//!
//! This module provides the scoring system for evaluating process forward
//! progress. Multiple activity metrics are combined using configurable weights
//! to produce a single progress score.
//!
//! # Scoring Philosophy
//!
//! Different types of activity indicate different levels of "usefulness":
//!
//! - **File changes** (40%): Creating, modifying, or deleting files is usually
//!   the most meaningful indication of work being done.
//! - **I/O bytes** (25%): Reading/writing data shows active processing.
//! - **Network bytes** (20%): Network activity suggests external communication.
//! - **Output bytes** (10%): stdout/stderr output shows visible progress.
//! - **CPU with syscalls** (5%): CPU usage is only meaningful when accompanied
//!   by syscalls; pure CPU without syscalls may indicate a busy loop.
//!
//! # EWMA Smoothing
//!
//! The scoring system uses Exponentially Weighted Moving Average (EWMA) to
//! smooth out short-term fluctuations. The formula is:
//!
//! ```text
//! smoothed = α × current + (1 - α) × previous
//! ```
//!
//! Where α (alpha) is the smoothing factor. Higher α values make the average
//! more responsive to recent changes; lower values provide more stability.
//! The default α is 0.3.

#![deny(clippy::unwrap_used, clippy::expect_used)]

use serde::{Deserialize, Serialize};

/// Configuration for the progress scoring system.
///
/// This struct holds all configurable parameters including metric weights,
/// EWMA smoothing factor, and detection thresholds.
///
/// # Default Weights
///
/// The default weights sum to 1.0 and reflect the relative importance of
/// each metric in determining forward progress:
///
/// | Metric | Weight | Rationale |
/// |--------|--------|-----------|
/// | File changes | 0.40 | Most meaningful indicator of work |
/// | I/O bytes | 0.25 | Shows active data processing |
/// | Network bytes | 0.20 | Indicates external communication |
/// | Output bytes | 0.10 | Visible progress to user |
/// | CPU + syscalls | 0.05 | Only meaningful with syscalls |
///
/// # Example
///
/// ```
/// use ah_hang_diag::progress::ScoringConfig;
///
/// // Use defaults
/// let config = ScoringConfig::default();
///
/// // Or customize
/// let custom = ScoringConfig {
///     file_changes_weight: 0.5,
///     io_bytes_weight: 0.3,
///     network_bytes_weight: 0.1,
///     output_bytes_weight: 0.05,
///     cpu_syscall_weight: 0.05,
///     ..Default::default()
/// };
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoringConfig {
    /// Weight for file changes metric (0.0 to 1.0).
    ///
    /// File operations (create, modify, delete) are typically the most
    /// meaningful indicator that work is being done.
    pub file_changes_weight: f64,

    /// Weight for I/O bytes metric (0.0 to 1.0).
    ///
    /// Total bytes read from and written to files indicates active
    /// data processing.
    pub io_bytes_weight: f64,

    /// Weight for network bytes metric (0.0 to 1.0).
    ///
    /// Network I/O indicates the process is communicating with external
    /// services, which often represents meaningful work.
    pub network_bytes_weight: f64,

    /// Weight for output bytes metric (0.0 to 1.0).
    ///
    /// Output to stdout/stderr shows the process is producing visible
    /// results.
    pub output_bytes_weight: f64,

    /// Weight for CPU time combined with syscall count (0.0 to 1.0).
    ///
    /// CPU time is only counted as progress when accompanied by syscalls.
    /// High CPU with no syscalls may indicate a busy loop.
    pub cpu_syscall_weight: f64,

    /// EWMA smoothing factor (0.0 to 1.0).
    ///
    /// Higher values make the average more responsive to recent changes.
    /// Lower values provide more stability. Default is 0.3.
    ///
    /// Formula: `smoothed = α × current + (1 - α) × previous`
    pub ewma_alpha: f64,

    /// Minimum score threshold for "making progress" (0.0 to 1.0).
    ///
    /// Scores below this threshold indicate the process is not making
    /// meaningful progress.
    pub progress_threshold: f64,

    /// CPU time threshold (microseconds) for busy loop detection.
    ///
    /// If CPU delta exceeds this threshold with low syscalls, the process
    /// may be in a busy loop.
    pub busyloop_cpu_threshold_us: u64,

    /// Syscall count threshold for busy loop detection.
    ///
    /// If syscall delta is below this threshold with high CPU, the process
    /// may be in a busy loop.
    pub busyloop_syscall_threshold: u64,

    /// Number of consecutive identical stack hashes to indicate stability.
    ///
    /// If the stack hash remains the same for this many samples, the
    /// process is likely stuck.
    pub stable_stack_threshold: usize,

    /// Number of consecutive zero-activity samples to indicate a stall.
    pub stall_sample_threshold: usize,

    /// Progress score below which a command is diagnosed rather than given
    /// a short extension (`[anti_halting.timeouts] stuck_threshold`). `None`
    /// is half of [`Self::progress_threshold`], the decision's calibrated
    /// band; scores between this and `progress_threshold` are marginal
    /// progress.
    #[serde(default)]
    pub stuck_threshold: Option<f64>,
}

impl Default for ScoringConfig {
    fn default() -> Self {
        Self {
            file_changes_weight: 0.40,
            io_bytes_weight: 0.25,
            network_bytes_weight: 0.20,
            output_bytes_weight: 0.10,
            cpu_syscall_weight: 0.05,
            ewma_alpha: 0.3,
            progress_threshold: 0.1,
            busyloop_cpu_threshold_us: 100_000, // 100ms of CPU
            busyloop_syscall_threshold: 100,
            stable_stack_threshold: 3,
            stall_sample_threshold: 3,
            stuck_threshold: None,
        }
    }
}

impl ScoringConfig {
    /// Creates a new config with default values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a config optimized for I/O-heavy workloads.
    ///
    /// Increases weight of I/O metrics and decreases CPU weight.
    pub fn io_heavy() -> Self {
        Self {
            file_changes_weight: 0.30,
            io_bytes_weight: 0.40,
            network_bytes_weight: 0.20,
            output_bytes_weight: 0.05,
            cpu_syscall_weight: 0.05,
            ..Default::default()
        }
    }

    /// Creates a config optimized for network-heavy workloads.
    ///
    /// Increases weight of network metrics.
    pub fn network_heavy() -> Self {
        Self {
            file_changes_weight: 0.20,
            io_bytes_weight: 0.20,
            network_bytes_weight: 0.40,
            output_bytes_weight: 0.15,
            cpu_syscall_weight: 0.05,
            ..Default::default()
        }
    }

    /// Creates a config optimized for CPU-heavy workloads.
    ///
    /// Increases weight of CPU metric and adjusts thresholds.
    pub fn cpu_heavy() -> Self {
        Self {
            file_changes_weight: 0.25,
            io_bytes_weight: 0.25,
            network_bytes_weight: 0.15,
            output_bytes_weight: 0.15,
            cpu_syscall_weight: 0.20,
            busyloop_cpu_threshold_us: 500_000, // Higher threshold for CPU-heavy
            busyloop_syscall_threshold: 50,     // Lower syscall requirement
            ..Default::default()
        }
    }

    /// Creates a config with stricter thresholds for faster detection.
    ///
    /// Useful when quick timeout decisions are needed.
    pub fn strict() -> Self {
        Self {
            progress_threshold: 0.2,
            stable_stack_threshold: 2,
            stall_sample_threshold: 2,
            ..Default::default()
        }
    }

    /// Creates a config with lenient thresholds for patient monitoring.
    ///
    /// Useful for long-running processes that may have variable activity.
    pub fn lenient() -> Self {
        Self {
            progress_threshold: 0.05,
            stable_stack_threshold: 5,
            stall_sample_threshold: 5,
            ..Default::default()
        }
    }

    /// Validates that the config weights sum to approximately 1.0.
    ///
    /// Returns `true` if valid, `false` otherwise.
    pub fn validate(&self) -> bool {
        let sum = self.file_changes_weight
            + self.io_bytes_weight
            + self.network_bytes_weight
            + self.output_bytes_weight
            + self.cpu_syscall_weight;

        // Allow small floating point error
        (sum - 1.0).abs() < 0.01
            && self.ewma_alpha > 0.0
            && self.ewma_alpha <= 1.0
            && self.progress_threshold >= 0.0
            && self.progress_threshold <= 1.0
    }

    /// Returns the sum of all weights.
    pub fn weight_sum(&self) -> f64 {
        self.file_changes_weight
            + self.io_bytes_weight
            + self.network_bytes_weight
            + self.output_bytes_weight
            + self.cpu_syscall_weight
    }
}

/// A computed progress score with component breakdown.
///
/// This struct contains the overall score and individual component scores,
/// useful for debugging and understanding why a particular score was computed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressScore {
    /// The overall progress score (0.0 to 1.0).
    ///
    /// Higher values indicate more forward progress. A score of 0.0 means
    /// no progress; 1.0 means maximum activity.
    pub total: f64,

    /// Contribution from file changes.
    pub file_changes_component: f64,

    /// Contribution from I/O bytes.
    pub io_bytes_component: f64,

    /// Contribution from network bytes.
    pub network_bytes_component: f64,

    /// Contribution from output bytes: 0 while the output is unknown
    /// ([`Self::output_unknown`]).
    pub output_bytes_component: f64,

    /// Whether the output was unknown at the latest sample
    /// ([`crate::progress::ProgressSample::output_unknown`]). The output
    /// signal then left the score, and [`Self::total`] is the other
    /// components scaled up to the full weight.
    #[serde(default)]
    pub output_unknown: bool,

    /// Contribution from CPU time with syscalls.
    pub cpu_syscall_component: f64,

    /// Whether the process appears to be in a busy loop.
    pub is_busyloop: bool,

    /// Whether the process appears to be completely stalled.
    pub is_stalled: bool,

    /// Whether the stack trace appears stable (stuck in same code path).
    pub has_stable_stack: bool,
}

impl ProgressScore {
    /// Creates a new score with all components set to zero.
    pub fn zero() -> Self {
        Self {
            total: 0.0,
            file_changes_component: 0.0,
            io_bytes_component: 0.0,
            network_bytes_component: 0.0,
            output_bytes_component: 0.0,
            output_unknown: false,
            cpu_syscall_component: 0.0,
            is_busyloop: false,
            is_stalled: false,
            has_stable_stack: false,
        }
    }

    /// Returns true if the score indicates meaningful progress.
    pub fn is_progressing(&self, threshold: f64) -> bool {
        self.total >= threshold && !self.is_busyloop && !self.is_stalled
    }

    /// Returns true if any problematic pattern was detected.
    pub fn has_problems(&self) -> bool {
        self.is_busyloop || self.is_stalled
    }
}

impl Default for ProgressScore {
    fn default() -> Self {
        Self::zero()
    }
}

/// Normalizes a raw delta value to a 0.0-1.0 range using a logarithmic scale.
///
/// This function maps raw metric deltas (which can vary wildly in scale) to
/// a normalized range suitable for weighted combination.
///
/// # Arguments
///
/// * `value` - The raw delta value (e.g., bytes transferred, file changes)
/// * `scale` - The scale factor; values >= scale map to 1.0
///
/// # Returns
///
/// A normalized value between 0.0 and 1.0
///
/// # Examples
///
/// ```ignore
/// // 0 maps to 0
/// assert_eq!(normalize_metric(0.0, 1000), 0.0);
///
/// // scale value maps to 1.0
/// assert_eq!(normalize_metric(1000.0, 1000), 1.0);
///
/// // Values between use logarithmic scaling
/// let mid = normalize_metric(100.0, 1000);
/// assert!(mid > 0.0 && mid < 1.0);
/// ```
/// Takes `f64` because every caller passes an EWMA. Truncating one to an
/// integer first discards the entire signal for a metric whose deltas are
/// small counts: `ewma_file_changes` with the default alpha of 0.3 and a
/// steady one changed file per sample runs 0.3, 0.51, 0.657, 0.76 ...
/// approaching 1.0 without ever reaching it, so an `as u64` was 0 at every
/// sample and this returned 0.0 for a process that was demonstrably writing.
/// The file-changes component carries the heaviest weight (0.40), so that zero
/// decided `Progressing` against a concluded stall -- the opposite of what the
/// progress-aware diagnosis exists for.
#[must_use]
pub fn normalize_metric(value: f64, scale: u64) -> f64 {
    // A NaN or negative EWMA is not evidence of progress; treat it as none
    // rather than letting it propagate into the weighted total.
    if !value.is_finite() || value <= 0.0 {
        return 0.0;
    }
    if scale == 0 {
        return 1.0;
    }
    let scale = scale as f64;
    if value >= scale {
        return 1.0;
    }

    // Use logarithmic scaling for smoother transitions
    // log(1 + value) / log(1 + scale) provides values in [0, 1]
    let log_value = (1.0 + value).ln();
    let log_scale = (1.0 + scale).ln();
    (log_value / log_scale).clamp(0.0, 1.0)
}

/// Scale factors for normalizing different metrics.
///
/// These determine the "full scale" value for each metric type,
/// above which the metric is considered at maximum activity.
pub mod scales {
    /// Bytes scale: 1 MB of I/O is considered "full activity"
    pub const BYTES_SCALE: u64 = 1_000_000;

    /// File changes scale: 100 changes is considered "full activity"
    pub const FILE_CHANGES_SCALE: u64 = 100;

    /// Output bytes scale: 10 KB of output is considered "full activity"
    pub const OUTPUT_BYTES_SCALE: u64 = 10_000;

    /// CPU time scale: 1 second of CPU is considered "full activity"
    pub const CPU_TIME_SCALE_US: u64 = 1_000_000;

    /// Syscall scale: 10000 syscalls is considered "full activity"
    pub const SYSCALL_SCALE: u64 = 10_000;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config_valid() {
        let config = ScoringConfig::default();
        assert!(config.validate());
    }

    #[test]
    fn test_weights_sum_to_one() {
        let config = ScoringConfig::default();
        let sum = config.weight_sum();
        assert!(
            (sum - 1.0).abs() < 0.001,
            "Weights should sum to 1.0, got {}",
            sum
        );
    }

    #[test]
    fn test_preset_configs_valid() {
        assert!(ScoringConfig::io_heavy().validate());
        assert!(ScoringConfig::network_heavy().validate());
        assert!(ScoringConfig::cpu_heavy().validate());
        assert!(ScoringConfig::strict().validate());
        assert!(ScoringConfig::lenient().validate());
    }

    #[test]
    fn test_normalize_metric() {
        // Zero maps to zero
        assert!((normalize_metric(0.0, 1000) - 0.0).abs() < f64::EPSILON);

        // Scale value maps to 1.0
        assert!((normalize_metric(1000.0, 1000) - 1.0).abs() < f64::EPSILON);

        // Above scale maps to 1.0
        assert!((normalize_metric(2000.0, 1000) - 1.0).abs() < f64::EPSILON);

        // Mid values are between 0 and 1
        let mid = normalize_metric(100.0, 1000);
        assert!(mid > 0.0 && mid < 1.0);

        // Increasing values give increasing normalized values
        let low = normalize_metric(10.0, 1000);
        let high = normalize_metric(500.0, 1000);
        assert!(high > low);
    }

    #[test]
    fn a_steady_one_file_per_sample_ewma_is_not_normalized_to_zero() {
        // The regression this guards: `ewma_file_changes as u64`. With the
        // default alpha of 0.3 and one changed file per sample the EWMA runs
        // 0.3, 0.51, 0.657, 0.76 ... approaching 1.0 without reaching it, so
        // the integer cast was 0 forever and the heaviest-weighted component
        // of the score contributed nothing for a process that was writing.
        let alpha = ScoringConfig::default().ewma_alpha;
        let mut value = 0.0_f64;
        for sample in 1..=8 {
            value = alpha * 1.0 + (1.0 - alpha) * value;
            assert!(
                value < 1.0,
                "sample {sample}: a steady one-per-sample EWMA must stay below 1.0, \
                 which is why truncating it to an integer yielded zero (got {value})"
            );
            assert!(
                normalize_metric(value, scales::FILE_CHANGES_SCALE) > 0.0,
                "sample {sample}: a fractional EWMA must normalize above zero (ewma {value})"
            );
            assert!(
                (normalize_metric(value.trunc(), scales::FILE_CHANGES_SCALE) - 0.0).abs()
                    < f64::EPSILON,
                "sample {sample}: truncating first is the defect and must still read zero, \
                 so this test fails if a cast is ever reintroduced upstream of here"
            );
        }
    }

    #[test]
    fn normalize_metric_rejects_non_finite_and_negative_values() {
        assert!((normalize_metric(f64::NAN, 100) - 0.0).abs() < f64::EPSILON);
        // Infinity is not finite, so it is treated as no evidence rather than
        // as saturation -- an infinite EWMA means the accounting broke.
        assert!((normalize_metric(f64::INFINITY, 100) - 0.0).abs() < f64::EPSILON);
        assert!((normalize_metric(f64::NEG_INFINITY, 100) - 0.0).abs() < f64::EPSILON);
        assert!((normalize_metric(-1.0, 100) - 0.0).abs() < f64::EPSILON);
        assert!((normalize_metric(0.0, 100) - 0.0).abs() < f64::EPSILON);
        // At and above the scale the value saturates, as for the integer path.
        assert!((normalize_metric(100.0, 100) - 1.0).abs() < f64::EPSILON);
        assert!((normalize_metric(1000.0, 100) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_normalize_metric_edge_cases() {
        // Zero scale
        assert!((normalize_metric(100.0, 0) - 1.0).abs() < f64::EPSILON);

        // Very large values
        assert!((normalize_metric(u64::MAX as f64, 1000) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_progress_score_zero() {
        let score = ProgressScore::zero();
        assert!((score.total - 0.0).abs() < f64::EPSILON);
        assert!(!score.is_progressing(0.1));
        assert!(!score.has_problems());
    }

    #[test]
    fn test_progress_score_is_progressing() {
        let mut score = ProgressScore::zero();
        score.total = 0.5;
        assert!(score.is_progressing(0.1));

        // But not if it's a busy loop
        score.is_busyloop = true;
        assert!(!score.is_progressing(0.1));

        // Or stalled
        score.is_busyloop = false;
        score.is_stalled = true;
        assert!(!score.is_progressing(0.1));
    }

    #[test]
    fn test_progress_score_has_problems() {
        let mut score = ProgressScore::zero();
        assert!(!score.has_problems());

        score.is_busyloop = true;
        assert!(score.has_problems());

        score.is_busyloop = false;
        score.is_stalled = true;
        assert!(score.has_problems());
    }

    #[test]
    fn test_config_serialization() {
        let config = ScoringConfig::default();
        let json = serde_json::to_string(&config);
        assert!(json.is_ok());

        if let Ok(json_str) = json {
            let deserialized: Result<ScoringConfig, _> = serde_json::from_str(&json_str);
            assert!(deserialized.is_ok());

            if let Ok(restored) = deserialized {
                assert!((restored.ewma_alpha - config.ewma_alpha).abs() < f64::EPSILON);
                assert!(
                    (restored.file_changes_weight - config.file_changes_weight).abs()
                        < f64::EPSILON
                );
            }
        }
    }

    #[test]
    fn test_invalid_configs() {
        // Weights don't sum to 1.0
        let config = ScoringConfig {
            file_changes_weight: 0.5,
            ..Default::default()
        }; // Now sums to > 1.0
        assert!(!config.validate());

        // Invalid alpha
        let config = ScoringConfig {
            ewma_alpha: 0.0,
            ..Default::default()
        };
        assert!(!config.validate());

        let config = ScoringConfig {
            ewma_alpha: 1.5,
            ..Default::default()
        };
        assert!(!config.validate());
    }
}
