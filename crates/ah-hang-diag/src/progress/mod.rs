// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Progress-aware timeout detection and scoring for hang diagnosis.
//!
//! This module provides a framework for monitoring process progress and making
//! intelligent timeout decisions. Instead of using simple fixed timeouts, it
//! tracks multiple activity metrics (CPU time, syscalls, I/O, network, output)
//! and uses exponentially weighted moving averages (EWMA) to detect when a
//! process has stalled versus when it's making slow but genuine progress.
//!
//! # Architecture
//!
//! The module is organized into several components:
//!
//! - [`sample`]: The `ProgressSample` struct containing point-in-time metrics.
//! - [`sampler`]: The `ProgressSampler` trait for dependency injection and `MockSampler`
//!   for deterministic testing.
//! - [`window`]: The `ProgressWindow` struct with EWMA-smoothed metrics over time.
//! - [`scoring`]: The scoring function and configurable weights for combining metrics.
//! - [`decision`]: The `TimeoutDecision` enum and `should_timeout()` function.
//!
//! # Metrics Tracked
//!
//! Each `ProgressSample` captures:
//!
//! - **CPU time**: User + system CPU time consumed
//! - **Syscall count**: Number of syscalls made (when available)
//! - **File changes**: Count of file operations
//! - **I/O bytes**: Total bytes read and written
//! - **Network bytes**: Total bytes sent and received
//! - **Output bytes**: Bytes written to stdout/stderr
//! - **Stack hashes**: Hash of current stack traces for stability detection
//!
//! # Scoring
//!
//! Metrics are combined using configurable weights to produce a "forward progress"
//! score. The default weights are:
//!
//! - File changes: 40%
//! - I/O bytes: 25%
//! - Network bytes: 20%
//! - Output bytes: 10%
//! - CPU with syscalls: 5%
//!
//! # Detection Patterns
//!
//! The module detects several problematic patterns:
//!
//! - **Busy loop**: High CPU usage with low syscall activity and stable stack traces
//! - **Complete stall**: Zero activity across all metrics
//! - **Slow progress**: Activity present but below threshold
//!
//! # Usage
//!
//! ```ignore
//! use ah_hang_diag::progress::{
//!     ProgressSampler, ProgressWindow, ScoringConfig, TimeoutDecision,
//!     should_timeout,
//! };
//!
//! let sampler = /* platform-specific sampler */;
//! let mut window = ProgressWindow::new(ScoringConfig::default());
//!
//! // Collect samples over time
//! let sample = sampler.sample(pid)?;
//! window.push(sample);
//!
//! // Make timeout decision
//! match should_timeout(&window) {
//!     TimeoutDecision::Continue => { /* keep waiting */ }
//!     TimeoutDecision::ExtendDeadline(duration) => { /* progress detected */ }
//!     TimeoutDecision::TriggerDiagnosis => { /* no progress, investigate */ }
//!     TimeoutDecision::KillImmediately => { /* definite hang detected */ }
//! }
//! ```

#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod busy;
mod decision;
mod monitor;
mod real_sampler;
mod sample;
mod sampler;
mod scoring;
mod window;

// Linux-specific progress signal collection
#[cfg(target_os = "linux")]
pub mod linux;
// macOS-specific progress signal collection
#[cfg(target_os = "macos")]
pub mod macos;

pub use decision::{TimeoutDecision, should_timeout, works_while_output_unknown};
pub use monitor::{
    DEFAULT_MAX_EXTENSIONS, DEFAULT_SAMPLING_INTERVAL_MS, DEFAULT_WINDOW_SIZE, MonitorConfig,
    MonitorError, ProgressMonitor,
};
pub use real_sampler::RealSampler;
pub use sample::ProgressSample;
pub use sampler::{MockSampler, ProgressSampler, SamplerError};
pub use scoring::{ProgressScore, ScoringConfig};
pub use window::ProgressWindow;

// Re-export Linux-specific types for convenience
#[cfg(target_os = "linux")]
pub use linux::{LinuxProgressSampler, LinuxSamplerConfig};
#[cfg(target_os = "macos")]
pub use macos::MacosProgressSampler;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Integration test: verify the complete workflow from samples to decision.
    #[test]
    fn test_complete_workflow() {
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        // Simulate a process making progress
        let sample1 = ProgressSample::builder()
            .cpu_time_us(1000)
            .io_bytes(10000)
            .output_bytes(500)
            .build();
        window.push(sample1);

        let sample2 = ProgressSample::builder()
            .cpu_time_us(2000)
            .io_bytes(25000)
            .output_bytes(1200)
            .build();
        window.push(sample2);

        // Should extend deadline due to progress
        let decision = should_timeout(&window);
        assert!(
            matches!(
                decision,
                TimeoutDecision::ExtendDeadline(_) | TimeoutDecision::Continue
            ),
            "Expected Continue or ExtendDeadline, got {:?}",
            decision
        );
    }

    /// Integration test: verify stall detection.
    #[test]
    fn test_stall_workflow() {
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        // Simulate a completely stalled process with multiple identical samples
        // The window needs at least 2 samples to detect a stall
        let stalled_sample = ProgressSample::builder()
            .cpu_time_us(1000) // Some initial CPU time
            .syscall_count(Some(100))
            .io_bytes(0)
            .output_bytes(0)
            .build();

        // Push multiple identical samples to indicate no change
        for _ in 0..5 {
            window.push(stalled_sample.clone());
        }

        let decision = should_timeout(&window);
        // With no activity delta, should trigger diagnosis or kill
        assert!(
            matches!(
                decision,
                TimeoutDecision::TriggerDiagnosis | TimeoutDecision::KillImmediately
            ),
            "Expected TriggerDiagnosis or KillImmediately, got {:?}",
            decision
        );
    }

    /// Integration test: verify busy loop detection.
    #[test]
    fn test_busyloop_workflow() {
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        // Create a sample with high CPU but no syscalls and stable stack
        let stack_hash = 0xDEADBEEF;

        // Push multiple samples with increasing CPU but same syscalls and stack
        for i in 0..5 {
            let sample = ProgressSample::builder()
                .cpu_time_us(1000000 * (i + 1) as u64) // High CPU usage, increasing
                .syscall_count(Some(10)) // Very low syscall count, not increasing
                .io_bytes(0)
                .network_bytes(0)
                .output_bytes(0)
                .stack_hash(Some(stack_hash)) // Same stack hash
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

    /// Test that scoring config weights sum to approximately 1.0.
    #[test]
    fn test_scoring_weights_sum() {
        let config = ScoringConfig::default();
        let sum = config.file_changes_weight
            + config.io_bytes_weight
            + config.network_bytes_weight
            + config.output_bytes_weight
            + config.cpu_syscall_weight;
        assert!(
            (sum - 1.0).abs() < 0.001,
            "Weights should sum to 1.0, got {}",
            sum
        );
    }

    /// Test default alpha value for EWMA.
    #[test]
    fn test_default_ewma_alpha() {
        let config = ScoringConfig::default();
        assert!(
            (config.ewma_alpha - 0.3).abs() < f64::EPSILON,
            "Default alpha should be 0.3"
        );
    }

    /// Test that MockSampler works correctly.
    #[test]
    fn test_mock_sampler() {
        let samples = vec![
            ProgressSample::builder().cpu_time_us(1000).build(),
            ProgressSample::builder().cpu_time_us(2000).build(),
        ];

        let sampler = MockSampler::new(samples);

        // First sample
        let s1 = sampler.sample(123);
        assert!(s1.is_ok());
        assert_eq!(s1.map(|s| s.cpu_time_us).ok(), Some(1000));

        // Second sample
        let s2 = sampler.sample(123);
        assert!(s2.is_ok());
        assert_eq!(s2.map(|s| s.cpu_time_us).ok(), Some(2000));
    }

    /// Test ExtendDeadline duration is reasonable.
    #[test]
    fn test_extend_deadline_duration() {
        let config = ScoringConfig::default();
        let mut window = ProgressWindow::new(config);

        // Simulate active progress
        window.push(ProgressSample::builder().io_bytes(1000).build());
        window.push(ProgressSample::builder().io_bytes(5000).build());

        if let TimeoutDecision::ExtendDeadline(duration) = should_timeout(&window) {
            // Extension should be reasonable (1-60 seconds)
            assert!(
                duration >= Duration::from_secs(1) && duration <= Duration::from_secs(60),
                "Extension duration should be 1-60 seconds, got {:?}",
                duration
            );
        }
    }
}
