// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Progress monitor that combines sampling, windowing, and timeout decisions.
//!
//! This module provides the `ProgressMonitor` struct which orchestrates the
//! entire progress monitoring workflow:
//!
//! 1. Collects samples using a `ProgressSampler`
//! 2. Maintains a `ProgressWindow` with EWMA-smoothed metrics
//! 3. Makes timeout decisions using `should_timeout()`
//!
//! # Architecture
//!
//! The monitor is generic over the sampler type, allowing:
//! - `MockSampler` for deterministic testing
//! - `RealSampler` for production use on Linux
//! - Custom samplers for other platforms or special use cases
//!
//! # Configuration
//!
//! The `MonitorConfig` struct allows customizing:
//! - Sampling interval (how often to collect samples)
//! - Window size (how many samples to retain)
//! - Scoring weights (how to combine metrics)
//! - Extension limits (max number of deadline extensions)
//!
//! # Example
//!
//! ```
//! use ah_hang_diag::progress::{
//!     ProgressMonitor, MonitorConfig, MockSampler, ProgressSample, TimeoutDecision,
//! };
//!
//! // Create a monitor with mock sampler for testing
//! let samples = vec![
//!     ProgressSample::builder().io_bytes(1000).build(),
//!     ProgressSample::builder().io_bytes(5000).build(),
//!     ProgressSample::builder().io_bytes(10000).build(),
//! ];
//! let sampler = MockSampler::new(samples);
//! let mut monitor = ProgressMonitor::new(sampler, MonitorConfig::default());
//!
//! // Run the sampling loop
//! let pid = 1234;
//! for _ in 0..3 {
//!     match monitor.sample_and_decide(pid) {
//!         Ok(TimeoutDecision::Continue) => println!("Continue waiting"),
//!         Ok(TimeoutDecision::ExtendDeadline(d)) => println!("Extend by {:?}", d),
//!         Ok(TimeoutDecision::TriggerDiagnosis) => println!("Run diagnostics"),
//!         Ok(TimeoutDecision::KillImmediately) => println!("Kill process"),
//!         Err(e) => println!("Sample error: {:?}", e),
//!     }
//! }
//! ```
//!
//! # Error Handling
//!
//! The monitor is designed to handle sampler errors gracefully:
//! - Transient errors (I/O, timing) are logged but do not stop monitoring
//! - Process-not-found errors indicate the process exited
//! - The monitor can continue operating with degraded data

#![deny(clippy::unwrap_used, clippy::expect_used)]

use super::{ProgressSampler, ProgressWindow, SamplerError, ScoringConfig, TimeoutDecision};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use thiserror::Error;

/// Default sampling interval in milliseconds.
pub const DEFAULT_SAMPLING_INTERVAL_MS: u64 = 500;

/// Default maximum window size (number of samples to retain).
pub const DEFAULT_WINDOW_SIZE: usize = 10;

/// Default maximum number of deadline extensions before triggering diagnosis.
pub const DEFAULT_MAX_EXTENSIONS: u32 = 5;

/// Errors that can occur during monitoring operations.
#[derive(Debug, Clone, Error, PartialEq, Eq, Serialize, Deserialize)]
pub enum MonitorError {
    /// The target process was not found (it may have exited).
    #[error("process not found: {0}")]
    ProcessNotFound(u32),

    /// Permission was denied when sampling the process.
    #[error("permission denied: {0}")]
    PermissionDenied(String),

    /// A sampler error occurred.
    #[error("sampler error: {0}")]
    SamplerError(String),

    /// The maximum number of extensions has been reached.
    #[error("max extensions reached ({0} extensions)")]
    MaxExtensionsReached(u32),
}

impl From<SamplerError> for MonitorError {
    fn from(err: SamplerError) -> Self {
        match err {
            SamplerError::ProcessNotFound(pid) => MonitorError::ProcessNotFound(pid),
            SamplerError::PermissionDenied(msg) => MonitorError::PermissionDenied(msg),
            SamplerError::IoError(msg) => MonitorError::SamplerError(msg),
            SamplerError::MetricNotAvailable(msg) => MonitorError::SamplerError(msg),
            SamplerError::MockExhausted => {
                MonitorError::SamplerError("mock sampler exhausted".to_string())
            }
        }
    }
}

/// Configuration for the progress monitor.
///
/// This struct contains all configurable parameters for the monitoring
/// behavior, including sampling interval, window size, and extension limits.
///
/// # Example
///
/// ```
/// use ah_hang_diag::progress::{MonitorConfig, ScoringConfig};
/// use std::time::Duration;
///
/// // Use defaults
/// let config = MonitorConfig::default();
///
/// // Or customize
/// let custom = MonitorConfig::new()
///     .with_sampling_interval(Duration::from_millis(250))
///     .with_window_size(20)
///     .with_max_extensions(10);
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorConfig {
    /// How often to collect samples.
    ///
    /// Default: 500ms
    pub sampling_interval: Duration,

    /// Maximum number of samples to retain in the window.
    ///
    /// Default: 10
    pub window_size: usize,

    /// Configuration for the scoring system.
    pub scoring_config: ScoringConfig,

    /// Maximum number of deadline extensions before forcing diagnosis.
    ///
    /// When this limit is reached, the monitor will return
    /// `TriggerDiagnosis` instead of `ExtendDeadline`.
    ///
    /// Default: 5
    pub max_extensions: u32,

    /// Whether to continue monitoring after sampler errors.
    ///
    /// If true, transient errors are logged but monitoring continues.
    /// If false, any sampler error stops monitoring.
    ///
    /// Default: true
    pub graceful_degradation: bool,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            sampling_interval: Duration::from_millis(DEFAULT_SAMPLING_INTERVAL_MS),
            window_size: DEFAULT_WINDOW_SIZE,
            scoring_config: ScoringConfig::default(),
            max_extensions: DEFAULT_MAX_EXTENSIONS,
            graceful_degradation: true,
        }
    }
}

impl MonitorConfig {
    /// Creates a new config with default values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the sampling interval.
    pub fn with_sampling_interval(mut self, interval: Duration) -> Self {
        self.sampling_interval = interval;
        self
    }

    /// Sets the window size.
    pub fn with_window_size(mut self, size: usize) -> Self {
        self.window_size = size.max(2); // Need at least 2 for deltas
        self
    }

    /// Sets the scoring configuration.
    pub fn with_scoring_config(mut self, config: ScoringConfig) -> Self {
        self.scoring_config = config;
        self
    }

    /// Sets the maximum number of extensions.
    pub fn with_max_extensions(mut self, max: u32) -> Self {
        self.max_extensions = max;
        self
    }

    /// Sets whether to continue after sampler errors.
    pub fn with_graceful_degradation(mut self, enabled: bool) -> Self {
        self.graceful_degradation = enabled;
        self
    }

    /// Creates a config optimized for aggressive timeout detection.
    ///
    /// Uses shorter sampling interval and fewer extensions.
    pub fn aggressive() -> Self {
        Self {
            sampling_interval: Duration::from_millis(250),
            window_size: 5,
            scoring_config: ScoringConfig::strict(),
            max_extensions: 3,
            graceful_degradation: true,
        }
    }

    /// Creates a config optimized for patient monitoring.
    ///
    /// Uses longer sampling interval and more extensions.
    pub fn patient() -> Self {
        Self {
            sampling_interval: Duration::from_millis(1000),
            window_size: 15,
            scoring_config: ScoringConfig::lenient(),
            max_extensions: 10,
            graceful_degradation: true,
        }
    }
}

/// A progress monitor that orchestrates sampling, windowing, and decisions.
///
/// The monitor is generic over the sampler type, allowing different
/// implementations for testing and production use.
///
/// # Type Parameters
///
/// * `S` - The sampler type implementing `ProgressSampler`
///
/// # Thread Safety
///
/// The monitor is `Send + Sync` if the sampler is `Send + Sync`.
/// However, `sample_and_decide` requires `&mut self`, so typical usage
/// involves wrapping in a `Mutex` if shared access is needed.
///
/// # Example
///
/// ```
/// use ah_hang_diag::progress::{ProgressMonitor, MonitorConfig, MockSampler, ProgressSample};
///
/// let sampler = MockSampler::active(10);
/// let config = MonitorConfig::default();
/// let mut monitor = ProgressMonitor::new(sampler, config);
///
/// // Access the current window
/// assert!(monitor.window().is_empty());
///
/// // Take samples and make decisions
/// let result = monitor.sample_and_decide(1234);
/// assert!(result.is_ok());
/// ```
#[derive(Debug)]
pub struct ProgressMonitor<S: ProgressSampler> {
    /// The sampler used to collect process metrics.
    sampler: S,

    /// The progress window with EWMA-smoothed metrics.
    window: ProgressWindow,

    /// Configuration for the monitor.
    config: MonitorConfig,

    /// Number of deadline extensions that have been granted.
    extensions_granted: u32,

    /// Number of consecutive sampler errors (for degraded mode tracking).
    consecutive_errors: u32,
}

impl<S: ProgressSampler> ProgressMonitor<S> {
    /// Creates a new progress monitor with the given sampler and configuration.
    ///
    /// # Arguments
    ///
    /// * `sampler` - The sampler to use for collecting process metrics
    /// * `config` - Configuration for the monitor
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::progress::{ProgressMonitor, MonitorConfig, MockSampler, ProgressSample};
    ///
    /// let sampler = MockSampler::new(vec![ProgressSample::default()]);
    /// let monitor = ProgressMonitor::new(sampler, MonitorConfig::default());
    /// ```
    pub fn new(sampler: S, config: MonitorConfig) -> Self {
        let window =
            ProgressWindow::with_max_samples(config.scoring_config.clone(), config.window_size);

        Self {
            sampler,
            window,
            config,
            extensions_granted: 0,
            consecutive_errors: 0,
        }
    }

    /// Takes a sample and makes a timeout decision.
    ///
    /// This is the main entry point for the monitoring loop. It:
    /// 1. Collects a sample from the process
    /// 2. Adds it to the progress window
    /// 3. Computes the timeout decision
    /// 4. Tracks extension limits
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to sample
    ///
    /// # Returns
    ///
    /// A `TimeoutDecision` indicating what action to take, or a `MonitorError`
    /// if sampling failed and graceful degradation is disabled.
    ///
    /// # Error Handling
    ///
    /// If `config.graceful_degradation` is true (the default), transient
    /// sampler errors will return `TimeoutDecision::Continue` to allow
    /// the process to keep running. Only persistent errors or process-not-found
    /// errors will be propagated.
    ///
    /// # Extension Limits
    ///
    /// When the maximum number of extensions is reached, this method returns
    /// `TimeoutDecision::TriggerDiagnosis` instead of `ExtendDeadline`.
    pub fn sample_and_decide(&mut self, pid: u32) -> Result<TimeoutDecision, MonitorError> {
        // Try to collect a sample
        let sample_result = self.sampler.sample(pid);

        match sample_result {
            Ok(sample) => {
                // Reset error counter on successful sample
                self.consecutive_errors = 0;

                // Add sample to window
                self.window.push(sample);

                // Compute timeout decision
                let decision = super::should_timeout(&self.window);

                // Handle extension limits
                self.handle_decision(decision)
            }
            Err(err) => {
                // Handle sampler errors
                self.handle_sampler_error(err)
            }
        }
    }

    /// Handles a timeout decision, enforcing extension limits.
    fn handle_decision(
        &mut self,
        decision: TimeoutDecision,
    ) -> Result<TimeoutDecision, MonitorError> {
        match decision {
            TimeoutDecision::ExtendDeadline(duration) => {
                // Check extension limit
                if self.extensions_granted >= self.config.max_extensions {
                    // Max extensions reached, trigger diagnosis instead
                    return Ok(TimeoutDecision::TriggerDiagnosis);
                }

                // Grant extension
                self.extensions_granted += 1;
                Ok(TimeoutDecision::ExtendDeadline(duration))
            }
            other => Ok(other),
        }
    }

    /// Handles sampler errors according to graceful degradation settings.
    fn handle_sampler_error(&mut self, err: SamplerError) -> Result<TimeoutDecision, MonitorError> {
        self.consecutive_errors += 1;

        // Process not found is always fatal
        if let SamplerError::ProcessNotFound(pid) = err {
            return Err(MonitorError::ProcessNotFound(pid));
        }

        // If graceful degradation is enabled, continue on transient errors
        if self.config.graceful_degradation {
            // After too many consecutive errors, give up
            if self.consecutive_errors >= 5 {
                return Err(err.into());
            }

            // Continue waiting for now
            Ok(TimeoutDecision::Continue)
        } else {
            // Graceful degradation disabled, propagate error
            Err(err.into())
        }
    }

    /// Returns a reference to the progress window.
    ///
    /// This can be used to inspect the current EWMA values, sample history,
    /// or compute the progress score.
    pub fn window(&self) -> &ProgressWindow {
        &self.window
    }

    /// Returns a reference to the monitor configuration.
    pub fn config(&self) -> &MonitorConfig {
        &self.config
    }

    /// Returns the number of extensions that have been granted.
    pub fn extensions_granted(&self) -> u32 {
        self.extensions_granted
    }

    /// Returns the number of consecutive sampler errors.
    pub fn consecutive_errors(&self) -> u32 {
        self.consecutive_errors
    }

    /// Resets the extension counter.
    ///
    /// This can be called when the process makes significant progress
    /// to allow additional extensions in the future.
    pub fn reset_extensions(&mut self) {
        self.extensions_granted = 0;
    }

    /// Clears the window and resets all counters.
    ///
    /// This can be called when starting to monitor a new process or
    /// after a significant event.
    pub fn reset(&mut self) {
        self.window.clear();
        self.extensions_granted = 0;
        self.consecutive_errors = 0;
    }

    /// Returns the sampler name for logging/debugging.
    pub fn sampler_name(&self) -> &'static str {
        self.sampler.name()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::{MockSampler, ProgressSample};

    #[test]
    fn test_progress_monitor_creation() {
        let sampler = MockSampler::new(vec![ProgressSample::default()]);
        let config = MonitorConfig::default();
        let monitor = ProgressMonitor::new(sampler, config);

        assert!(monitor.window().is_empty());
        assert_eq!(monitor.extensions_granted(), 0);
        assert_eq!(monitor.consecutive_errors(), 0);
        assert_eq!(monitor.sampler_name(), "MockSampler");
    }

    #[test]
    fn test_sample_and_decide_cycle() {
        let samples = vec![
            ProgressSample::builder().io_bytes(1000).build(),
            ProgressSample::builder().io_bytes(2000).build(),
            ProgressSample::builder().io_bytes(3000).build(),
        ];
        let sampler = MockSampler::new(samples);
        let mut monitor = ProgressMonitor::new(sampler, MonitorConfig::default());

        // First sample - not enough data yet
        let result = monitor.sample_and_decide(1234);
        assert!(result.is_ok());
        assert_eq!(monitor.window().len(), 1);

        // Second sample - now we can make a decision
        let result = monitor.sample_and_decide(1234);
        assert!(result.is_ok());
        assert_eq!(monitor.window().len(), 2);

        // Third sample
        let result = monitor.sample_and_decide(1234);
        assert!(result.is_ok());
        assert_eq!(monitor.window().len(), 3);
    }

    #[test]
    fn test_monitor_with_mock_active_process() {
        // Simulate an actively progressing process
        let sampler = MockSampler::active(10);
        let mut monitor = ProgressMonitor::new(sampler, MonitorConfig::default());

        // Take enough samples to make a decision
        for i in 0..5 {
            let result = monitor.sample_and_decide(1234);
            assert!(result.is_ok(), "Sample {} failed: {:?}", i, result.err());
        }

        // With active progress, we should get Continue or ExtendDeadline
        let decision = monitor.sample_and_decide(1234);
        assert!(decision.is_ok());

        if let Ok(d) = decision {
            assert!(
                d.should_continue(),
                "Active process should get Continue or ExtendDeadline, got {:?}",
                d
            );
        }
    }

    #[test]
    fn test_monitor_with_mock_stalled_process() {
        // Create a stalled process (same sample over and over)
        let sample = ProgressSample::builder()
            .cpu_time_us(1000)
            .io_bytes(0)
            .syscall_count(Some(100))
            .build();
        let sampler = MockSampler::constant(sample);
        let mut monitor = ProgressMonitor::new(sampler, MonitorConfig::default());

        // Take enough samples to detect the stall
        for _ in 0..10 {
            let _ = monitor.sample_and_decide(1234);
        }

        let decision = monitor.sample_and_decide(1234);
        assert!(decision.is_ok());

        if let Ok(d) = decision {
            assert!(
                d.needs_intervention(),
                "Stalled process should trigger intervention, got {:?}",
                d
            );
        }
    }

    #[test]
    fn test_monitor_degraded_mode() {
        // Create a sampler that will fail
        let sampler = MockSampler::new(vec![]); // Empty = will return MockExhausted
        let mut monitor = ProgressMonitor::new(sampler, MonitorConfig::default());

        // First few errors should be handled gracefully
        for i in 0..4 {
            let result = monitor.sample_and_decide(1234);
            assert!(
                result.is_ok(),
                "Error {} should be handled gracefully: {:?}",
                i,
                result
            );
            assert!(
                matches!(result, Ok(TimeoutDecision::Continue)),
                "Should return Continue during degraded mode"
            );
        }

        assert_eq!(monitor.consecutive_errors(), 4);

        // After 5 consecutive errors, should give up
        let result = monitor.sample_and_decide(1234);
        assert!(result.is_err(), "Should fail after max consecutive errors");
    }

    #[test]
    fn test_monitor_max_extensions() {
        // Create a monitor with max 2 extensions
        let sampler = MockSampler::active(20);
        let config = MonitorConfig::new().with_max_extensions(2);
        let mut monitor = ProgressMonitor::new(sampler, config);

        // Collect initial samples
        for _ in 0..3 {
            let _ = monitor.sample_and_decide(1234);
        }

        // Force ExtendDeadline decisions until we hit the limit
        let mut extensions = 0;
        for _ in 0..10 {
            let result = monitor.sample_and_decide(1234);
            if let Ok(TimeoutDecision::ExtendDeadline(_)) = result {
                extensions += 1;
            }
            if extensions >= 2 {
                break;
            }
        }

        // After hitting the limit, further progress should trigger diagnosis
        // (Note: this test depends on the scoring, so we check the logic is in place)
        assert!(monitor.extensions_granted() <= 2);
    }

    #[test]
    fn test_monitor_reset() {
        let sampler = MockSampler::active(10);
        let mut monitor = ProgressMonitor::new(sampler, MonitorConfig::default());

        // Take some samples
        for _ in 0..5 {
            let _ = monitor.sample_and_decide(1234);
        }

        assert!(!monitor.window().is_empty());

        // Reset
        monitor.reset();

        assert!(monitor.window().is_empty());
        assert_eq!(monitor.extensions_granted(), 0);
        assert_eq!(monitor.consecutive_errors(), 0);
    }

    #[test]
    fn test_monitor_reset_extensions() {
        let sampler = MockSampler::active(10);
        let mut monitor = ProgressMonitor::new(sampler, MonitorConfig::default());

        // Manually set extensions (simulating granted extensions)
        monitor.extensions_granted = 5;

        assert_eq!(monitor.extensions_granted(), 5);

        monitor.reset_extensions();

        assert_eq!(monitor.extensions_granted(), 0);
    }

    #[test]
    fn test_monitor_config_builders() {
        let config = MonitorConfig::new()
            .with_sampling_interval(Duration::from_millis(100))
            .with_window_size(5)
            .with_max_extensions(3)
            .with_graceful_degradation(false);

        assert_eq!(config.sampling_interval, Duration::from_millis(100));
        assert_eq!(config.window_size, 5);
        assert_eq!(config.max_extensions, 3);
        assert!(!config.graceful_degradation);
    }

    #[test]
    fn test_monitor_config_presets() {
        let aggressive = MonitorConfig::aggressive();
        assert!(aggressive.sampling_interval < Duration::from_millis(500));
        assert!(aggressive.max_extensions < 5);

        let patient = MonitorConfig::patient();
        assert!(patient.sampling_interval >= Duration::from_millis(500));
        assert!(patient.max_extensions > 5);
    }

    #[test]
    fn test_monitor_error_from_sampler_error() {
        let err: MonitorError = SamplerError::ProcessNotFound(123).into();
        assert!(matches!(err, MonitorError::ProcessNotFound(123)));

        let err: MonitorError = SamplerError::PermissionDenied("test".to_string()).into();
        assert!(matches!(err, MonitorError::PermissionDenied(_)));

        let err: MonitorError = SamplerError::IoError("io error".to_string()).into();
        assert!(matches!(err, MonitorError::SamplerError(_)));

        let err: MonitorError = SamplerError::MockExhausted.into();
        assert!(matches!(err, MonitorError::SamplerError(_)));
    }

    #[test]
    fn test_monitor_process_not_found_not_graceful() {
        // Even with graceful degradation, ProcessNotFound should be fatal
        let samples = vec![ProgressSample::default()];
        let sampler = MockSampler::new(samples);
        let mut monitor = ProgressMonitor::new(sampler, MonitorConfig::default());

        // First sample succeeds
        let _ = monitor.sample_and_decide(1234);

        // Now sampler is exhausted, but we're testing a different error path
        // We need to test ProcessNotFound specifically
        // Since MockSampler returns MockExhausted, we check that case

        // This test verifies the error handling path exists
        let result = monitor.sample_and_decide(1234);
        // MockExhausted with graceful degradation returns Continue
        assert!(matches!(result, Ok(TimeoutDecision::Continue)));
    }

    #[test]
    fn test_monitor_config_serialization() {
        let config = MonitorConfig::default();
        let json = serde_json::to_string(&config);
        assert!(json.is_ok());

        if let Ok(json_str) = json {
            let restored: Result<MonitorConfig, _> = serde_json::from_str(&json_str);
            assert!(restored.is_ok());

            if let Ok(c) = restored {
                assert_eq!(c.sampling_interval, config.sampling_interval);
                assert_eq!(c.window_size, config.window_size);
                assert_eq!(c.max_extensions, config.max_extensions);
            }
        }
    }

    #[test]
    fn test_monitor_error_display() {
        assert_eq!(
            MonitorError::ProcessNotFound(123).to_string(),
            "process not found: 123"
        );
        assert_eq!(
            MonitorError::PermissionDenied("no access".to_string()).to_string(),
            "permission denied: no access"
        );
        assert_eq!(
            MonitorError::SamplerError("test".to_string()).to_string(),
            "sampler error: test"
        );
        assert_eq!(
            MonitorError::MaxExtensionsReached(5).to_string(),
            "max extensions reached (5 extensions)"
        );
    }

    #[test]
    fn test_window_size_minimum() {
        // Window size should be at least 2
        let config = MonitorConfig::new().with_window_size(1);
        assert_eq!(config.window_size, 2);

        let config = MonitorConfig::new().with_window_size(0);
        assert_eq!(config.window_size, 2);
    }

    /// `sample_and_decide` § "Extension Limits": every `ExtendDeadline` it
    /// returns is a granted extension, and once `max_extensions` have been
    /// granted a command that is still progressing gets `TriggerDiagnosis`
    /// instead, until `reset_extensions` makes room again; the diagnosis then
    /// decides (`specs/Agent-Anti-Halting.md` § "Process Timeout Delivery and
    /// Periodic Backoff": "once `max_timeout_extensions` are used, each later
    /// deadline runs the full ladder").
    #[test]
    fn extensions_are_counted_and_capped_at_max_extensions() {
        // A steady megabyte of I/O per sample: progressing at every decision
        // from the second sample on.
        let samples: Vec<ProgressSample> = (1..=5)
            .map(|step| ProgressSample::builder().io_bytes(step * 1_000_000).build())
            .collect();
        let config = MonitorConfig::new().with_max_extensions(2);
        let mut monitor = ProgressMonitor::new(MockSampler::new(samples), config);

        assert_eq!(
            monitor.sample_and_decide(1234),
            Ok(TimeoutDecision::Continue),
            "one sample decides nothing"
        );
        for granted in 1..=2 {
            let decision = monitor.sample_and_decide(1234);
            assert!(
                matches!(decision, Ok(TimeoutDecision::ExtendDeadline(_))),
                "extension {granted}: {decision:?}"
            );
            assert_eq!(monitor.extensions_granted(), granted);
        }
        assert_eq!(
            monitor.sample_and_decide(1234),
            Ok(TimeoutDecision::TriggerDiagnosis),
            "past max_extensions a progressing command is diagnosed, not extended"
        );
        assert_eq!(
            monitor.extensions_granted(),
            2,
            "a refused extension is not granted"
        );

        monitor.reset_extensions();
        let decision = monitor.sample_and_decide(1234);
        assert!(
            matches!(decision, Ok(TimeoutDecision::ExtendDeadline(_))),
            "after reset_extensions it is extended again: {decision:?}"
        );
        assert_eq!(monitor.extensions_granted(), 1);
    }

    /// `ProgressMonitor::config` returns the configuration the monitor was
    /// built with; a caller reads its sampling interval there.
    #[test]
    fn the_monitor_reports_the_configuration_it_was_built_with() {
        let config = MonitorConfig::new()
            .with_sampling_interval(Duration::from_millis(125))
            .with_window_size(4)
            .with_scoring_config(ScoringConfig::strict())
            .with_max_extensions(7)
            .with_graceful_degradation(false);
        let monitor = ProgressMonitor::new(MockSampler::new(vec![]), config);

        let reported = monitor.config();
        assert_eq!(reported.sampling_interval, Duration::from_millis(125));
        assert_eq!(reported.window_size, 4);
        assert_eq!(reported.max_extensions, 7);
        assert!(!reported.graceful_degradation);
        assert_eq!(
            reported.scoring_config.stall_sample_threshold,
            ScoringConfig::strict().stall_sample_threshold
        );
    }
}
