// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Progress sampler trait and implementations.
//!
//! This module defines the `ProgressSampler` trait for collecting progress
//! metrics from a running process. The trait is designed for dependency
//! injection, allowing platform-specific implementations and test mocks.
//!
//! # Platform Implementations
//!
//! Platform-specific samplers (e.g., `LinuxProgressSampler`) implement this
//! trait using OS-specific APIs:
//!
//! - **Linux**: `/proc/[pid]/stat`, `/proc/[pid]/io`, perf events, etc.
//! - **macOS**: Mach APIs, `rusage`, etc.
//! - **Windows**: Performance counters, ETW, etc.
//!
//! # Testing
//!
//! The `MockSampler` implementation provides deterministic sampling for
//! testing timeout decisions without relying on actual processes or
//! wall-clock timing.

#![deny(clippy::unwrap_used, clippy::expect_used)]

use super::ProgressSample;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicUsize, Ordering};
use thiserror::Error;

/// Errors that can occur during progress sampling.
///
/// These errors represent various failure modes when collecting progress
/// metrics from a process.
#[derive(Debug, Clone, Error, PartialEq, Eq, Serialize, Deserialize)]
pub enum SamplerError {
    /// The target process was not found.
    ///
    /// This typically means the process has exited or the PID is invalid.
    #[error("process not found: {0}")]
    ProcessNotFound(u32),

    /// Permission was denied when accessing process information.
    ///
    /// This can occur when the sampler lacks privileges to inspect the
    /// target process.
    #[error("permission denied: {0}")]
    PermissionDenied(String),

    /// A metric is not available on this platform.
    ///
    /// Some metrics (like syscall count) may not be available on all
    /// platforms or may require special privileges.
    #[error("metric not available: {0}")]
    MetricNotAvailable(String),

    /// An I/O error occurred while reading process information.
    #[error("I/O error: {0}")]
    IoError(String),

    /// The mock sampler ran out of pre-configured samples.
    #[error("mock sampler exhausted: no more samples available")]
    MockExhausted,
}

/// Trait for collecting progress samples from a process.
///
/// Implementors of this trait provide platform-specific logic for collecting
/// process activity metrics. The trait requires `Send + Sync` to support
/// usage from multiple threads or async contexts.
///
/// # Example
///
/// ```ignore
/// use ah_hang_diag::progress::{ProgressSampler, ProgressSample, SamplerError};
///
/// struct MyPlatformSampler;
///
/// impl ProgressSampler for MyPlatformSampler {
///     fn sample(&self, pid: u32) -> Result<ProgressSample, SamplerError> {
///         // Platform-specific implementation
///         Ok(ProgressSample::new())
///     }
/// }
/// ```
pub trait ProgressSampler: Send + Sync {
    /// Collects a progress sample from the specified process.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to sample
    ///
    /// # Returns
    ///
    /// A `ProgressSample` containing current metrics, or a `SamplerError`
    /// if sampling failed.
    ///
    /// # Errors
    ///
    /// - `SamplerError::ProcessNotFound` if the process doesn't exist
    /// - `SamplerError::PermissionDenied` if access is denied
    /// - `SamplerError::IoError` for other I/O failures
    fn sample(&self, pid: u32) -> Result<ProgressSample, SamplerError>;

    /// Returns the name of this sampler for logging purposes.
    fn name(&self) -> &'static str {
        "ProgressSampler"
    }
}

/// A mock sampler for deterministic testing.
///
/// This sampler returns pre-configured samples in sequence, allowing tests
/// to verify timeout decision logic without relying on actual processes
/// or wall-clock timing.
///
/// # Thread Safety
///
/// The `MockSampler` uses atomic operations internally and is safe to use
/// from multiple threads, though typical usage is single-threaded testing.
///
/// # Example
///
/// ```
/// use ah_hang_diag::progress::{MockSampler, ProgressSample, ProgressSampler};
///
/// let samples = vec![
///     ProgressSample::builder().cpu_time_us(1000).build(),
///     ProgressSample::builder().cpu_time_us(2000).build(),
///     ProgressSample::builder().cpu_time_us(3000).build(),
/// ];
///
/// let sampler = MockSampler::new(samples);
///
/// // Each call returns the next sample in sequence
/// let s1 = sampler.sample(123).unwrap();
/// assert_eq!(s1.cpu_time_us, 1000);
///
/// let s2 = sampler.sample(123).unwrap();
/// assert_eq!(s2.cpu_time_us, 2000);
/// ```
pub struct MockSampler {
    /// The pre-configured samples to return.
    samples: Vec<ProgressSample>,

    /// The index of the next sample to return.
    index: AtomicUsize,

    /// Whether to cycle through samples when exhausted.
    cycle: bool,
}

impl MockSampler {
    /// Creates a new `MockSampler` with the given samples.
    ///
    /// Samples are returned in order. When exhausted, `sample()` returns
    /// `SamplerError::MockExhausted`.
    pub fn new(samples: Vec<ProgressSample>) -> Self {
        Self {
            samples,
            index: AtomicUsize::new(0),
            cycle: false,
        }
    }

    /// Creates a new `MockSampler` that cycles through samples.
    ///
    /// When the last sample is returned, the next call wraps around to
    /// the first sample.
    pub fn cycling(samples: Vec<ProgressSample>) -> Self {
        Self {
            samples,
            index: AtomicUsize::new(0),
            cycle: true,
        }
    }

    /// Creates a `MockSampler` that always returns the same sample.
    ///
    /// This is useful for simulating a stalled process.
    pub fn constant(sample: ProgressSample) -> Self {
        Self::cycling(vec![sample])
    }

    /// Creates a `MockSampler` that simulates a busy loop.
    ///
    /// Returns samples with increasing CPU time but constant syscall count
    /// and stable stack hash.
    pub fn busyloop(cpu_increment: u64, samples: usize) -> Self {
        let stack_hash = 0xDEADBEEF_CAFEBABE;
        let samples: Vec<_> = (0..samples)
            .map(|i| {
                ProgressSample::builder()
                    .cpu_time_us(cpu_increment * (i as u64 + 1))
                    .syscall_count(Some(10)) // Very few syscalls
                    .stack_hash(Some(stack_hash))
                    .build()
            })
            .collect();
        Self::new(samples)
    }

    /// Creates a `MockSampler` that simulates a stalled process.
    ///
    /// Returns samples with no activity changes.
    #[allow(dead_code)] // Useful for testing
    pub fn stalled(_samples: usize) -> Self {
        let sample = ProgressSample::builder()
            .cpu_time_us(1000) // Some initial CPU time
            .syscall_count(Some(100))
            .io_bytes(0)
            .network_bytes(0)
            .output_bytes(0)
            .build();
        Self::cycling(vec![sample])
    }

    /// Creates a `MockSampler` that simulates a process making progress.
    ///
    /// Returns samples with increasing activity metrics.
    pub fn active(samples: usize) -> Self {
        let samples: Vec<_> = (0..samples)
            .map(|i| {
                let mult = (i as u64 + 1) * 1000;
                ProgressSample::builder()
                    .cpu_time_us(mult * 10)
                    .syscall_count(Some(mult * 5))
                    .io_bytes(mult * 100)
                    .network_bytes(mult * 50)
                    .output_bytes(mult * 10)
                    .file_changes_count(i as u64)
                    .build()
            })
            .collect();
        Self::new(samples)
    }

    /// Returns the number of samples that have been consumed.
    pub fn samples_taken(&self) -> usize {
        self.index.load(Ordering::Relaxed)
    }

    /// Resets the sampler to return samples from the beginning.
    pub fn reset(&self) {
        self.index.store(0, Ordering::Relaxed);
    }
}

impl ProgressSampler for MockSampler {
    fn sample(&self, _pid: u32) -> Result<ProgressSample, SamplerError> {
        let idx = self.index.fetch_add(1, Ordering::Relaxed);

        if self.samples.is_empty() {
            return Err(SamplerError::MockExhausted);
        }

        let effective_idx = if self.cycle {
            idx % self.samples.len()
        } else if idx < self.samples.len() {
            idx
        } else {
            return Err(SamplerError::MockExhausted);
        };

        // Clone the sample to return an owned value
        Ok(self.samples[effective_idx].clone())
    }

    fn name(&self) -> &'static str {
        "MockSampler"
    }
}

/// A sampler that wraps another sampler and records all samples.
///
/// This is useful for testing and debugging to see what samples were
/// collected over time.
#[allow(dead_code)] // Useful utility for debugging
pub struct RecordingSampler<S: ProgressSampler> {
    inner: S,
    samples: std::sync::Mutex<Vec<ProgressSample>>,
}

#[allow(dead_code)] // Useful utility for debugging
impl<S: ProgressSampler> RecordingSampler<S> {
    /// Creates a new recording sampler wrapping the given sampler.
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            samples: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Returns all samples that have been recorded.
    ///
    /// Note: Returns an empty Vec if the lock is poisoned (which shouldn't
    /// happen in normal usage).
    pub fn recorded_samples(&self) -> Vec<ProgressSample> {
        self.samples.lock().map(|guard| guard.clone()).unwrap_or_default()
    }

    /// Clears all recorded samples.
    pub fn clear(&self) {
        if let Ok(mut guard) = self.samples.lock() {
            guard.clear();
        }
    }
}

impl<S: ProgressSampler> ProgressSampler for RecordingSampler<S> {
    fn sample(&self, pid: u32) -> Result<ProgressSample, SamplerError> {
        let sample = self.inner.sample(pid)?;
        if let Ok(mut guard) = self.samples.lock() {
            guard.push(sample.clone());
        }
        Ok(sample)
    }

    fn name(&self) -> &'static str {
        "RecordingSampler"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mock_sampler_sequence() {
        let samples = vec![
            ProgressSample::builder().cpu_time_us(100).build(),
            ProgressSample::builder().cpu_time_us(200).build(),
            ProgressSample::builder().cpu_time_us(300).build(),
        ];

        let sampler = MockSampler::new(samples);

        assert_eq!(sampler.sample(1).map(|s| s.cpu_time_us).ok(), Some(100));
        assert_eq!(sampler.sample(1).map(|s| s.cpu_time_us).ok(), Some(200));
        assert_eq!(sampler.sample(1).map(|s| s.cpu_time_us).ok(), Some(300));
        assert!(matches!(
            sampler.sample(1),
            Err(SamplerError::MockExhausted)
        ));
    }

    #[test]
    fn test_mock_sampler_cycling() {
        let samples = vec![
            ProgressSample::builder().cpu_time_us(100).build(),
            ProgressSample::builder().cpu_time_us(200).build(),
        ];

        let sampler = MockSampler::cycling(samples);

        assert_eq!(sampler.sample(1).map(|s| s.cpu_time_us).ok(), Some(100));
        assert_eq!(sampler.sample(1).map(|s| s.cpu_time_us).ok(), Some(200));
        assert_eq!(sampler.sample(1).map(|s| s.cpu_time_us).ok(), Some(100)); // Cycles back
        assert_eq!(sampler.sample(1).map(|s| s.cpu_time_us).ok(), Some(200));
    }

    #[test]
    fn test_mock_sampler_constant() {
        let sample = ProgressSample::builder().cpu_time_us(500).build();
        let sampler = MockSampler::constant(sample);

        // Should always return the same value
        for _ in 0..10 {
            assert_eq!(sampler.sample(1).map(|s| s.cpu_time_us).ok(), Some(500));
        }
    }

    #[test]
    fn test_mock_sampler_busyloop() {
        let sampler = MockSampler::busyloop(100_000, 5);

        // Should have increasing CPU but stable syscalls and stack
        let s1 = sampler.sample(1).ok();
        let s2 = sampler.sample(1).ok();

        assert!(s1.is_some());
        assert!(s2.is_some());

        if let (Some(s1), Some(s2)) = (s1, s2) {
            assert!(s2.cpu_time_us > s1.cpu_time_us);
            assert_eq!(s1.syscall_count, s2.syscall_count); // Same syscall count
            assert_eq!(s1.stack_hash, s2.stack_hash); // Same stack
        }
    }

    #[test]
    fn test_mock_sampler_active() {
        let sampler = MockSampler::active(5);

        let s1 = sampler.sample(1).ok();
        let s2 = sampler.sample(1).ok();
        let s3 = sampler.sample(1).ok();

        // All metrics should be increasing
        if let (Some(s1), Some(s2), Some(s3)) = (s1, s2, s3) {
            assert!(s2.cpu_time_us > s1.cpu_time_us);
            assert!(s3.cpu_time_us > s2.cpu_time_us);
            assert!(s2.io_bytes > s1.io_bytes);
            assert!(s3.io_bytes > s2.io_bytes);
        }
    }

    #[test]
    fn test_mock_sampler_samples_taken() {
        let samples = vec![
            ProgressSample::builder().build(),
            ProgressSample::builder().build(),
        ];

        let sampler = MockSampler::new(samples);

        assert_eq!(sampler.samples_taken(), 0);
        let _ = sampler.sample(1);
        assert_eq!(sampler.samples_taken(), 1);
        let _ = sampler.sample(1);
        assert_eq!(sampler.samples_taken(), 2);
    }

    #[test]
    fn test_mock_sampler_reset() {
        let samples = vec![
            ProgressSample::builder().cpu_time_us(100).build(),
            ProgressSample::builder().cpu_time_us(200).build(),
        ];

        let sampler = MockSampler::new(samples);

        assert_eq!(sampler.sample(1).map(|s| s.cpu_time_us).ok(), Some(100));
        assert_eq!(sampler.sample(1).map(|s| s.cpu_time_us).ok(), Some(200));

        sampler.reset();

        assert_eq!(sampler.samples_taken(), 0);
        assert_eq!(sampler.sample(1).map(|s| s.cpu_time_us).ok(), Some(100));
    }

    #[test]
    fn test_mock_sampler_empty() {
        let sampler = MockSampler::new(vec![]);
        assert!(matches!(
            sampler.sample(1),
            Err(SamplerError::MockExhausted)
        ));
    }

    #[test]
    fn test_sampler_error_display() {
        assert_eq!(
            SamplerError::ProcessNotFound(123).to_string(),
            "process not found: 123"
        );
        assert_eq!(
            SamplerError::PermissionDenied("no access".to_string()).to_string(),
            "permission denied: no access"
        );
        assert_eq!(
            SamplerError::MetricNotAvailable("syscalls".to_string()).to_string(),
            "metric not available: syscalls"
        );
        assert_eq!(
            SamplerError::IoError("read failed".to_string()).to_string(),
            "I/O error: read failed"
        );
        assert_eq!(
            SamplerError::MockExhausted.to_string(),
            "mock sampler exhausted: no more samples available"
        );
    }

    #[test]
    fn test_recording_sampler() {
        let mock = MockSampler::active(5);
        let recording = RecordingSampler::new(mock);

        let _ = recording.sample(1);
        let _ = recording.sample(1);
        let _ = recording.sample(1);

        let recorded = recording.recorded_samples();
        assert_eq!(recorded.len(), 3);

        recording.clear();
        assert!(recording.recorded_samples().is_empty());
    }

    #[test]
    fn test_sampler_name() {
        let mock = MockSampler::new(vec![]);
        assert_eq!(mock.name(), "MockSampler");

        let recording = RecordingSampler::new(MockSampler::new(vec![]));
        assert_eq!(recording.name(), "RecordingSampler");
    }

    /// `ProgressSampler::name` "Returns the name of this sampler for logging
    /// purposes", and a sampler that does not override it is named after the
    /// trait, "ProgressSampler". That is also what
    /// `ProgressMonitor::sampler_name` ("Returns the sampler name for
    /// logging/debugging") reports for a monitor built on such a sampler.
    #[test]
    fn a_sampler_that_does_not_name_itself_is_called_progress_sampler() {
        use crate::progress::{MonitorConfig, ProgressMonitor};

        /// Implements only the required `sample` method.
        struct Unnamed;

        impl ProgressSampler for Unnamed {
            fn sample(&self, _pid: u32) -> Result<ProgressSample, SamplerError> {
                Ok(ProgressSample::new())
            }
        }

        assert_eq!(Unnamed.name(), "ProgressSampler");
        let monitor = ProgressMonitor::new(Unnamed, MonitorConfig::default());
        assert_eq!(monitor.sampler_name(), "ProgressSampler");
    }
}
