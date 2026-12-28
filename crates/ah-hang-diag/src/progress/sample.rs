// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Progress sample data structure.
//!
//! This module defines the `ProgressSample` struct which captures a point-in-time
//! snapshot of process activity metrics. These samples are collected periodically
//! and analyzed to determine if a process is making forward progress.
//!
//! # Metrics
//!
//! The sample captures several categories of metrics:
//!
//! - **CPU time**: Total user + system CPU time consumed by the process
//! - **Syscall count**: Number of syscalls made (platform-dependent availability)
//! - **File changes**: Count of file create/modify/delete operations
//! - **I/O bytes**: Total bytes read from and written to files
//! - **Network bytes**: Total bytes sent and received over network
//! - **Output bytes**: Total bytes written to stdout/stderr
//! - **Stack hashes**: Hashes of stack traces for stability detection
//!
//! # Platform Agnostic
//!
//! The `ProgressSample` struct is platform-agnostic. Platform-specific samplers
//! implement the `ProgressSampler` trait to collect these metrics.

#![deny(clippy::unwrap_used, clippy::expect_used)]

use serde::{Deserialize, Serialize};
use std::time::Instant;

/// A point-in-time snapshot of process activity metrics.
///
/// This struct captures various metrics that indicate whether a process is
/// making forward progress. All counters are cumulative from process start,
/// allowing delta calculation between samples.
///
/// # Example
///
/// ```
/// use ah_hang_diag::progress::ProgressSample;
///
/// let sample = ProgressSample::builder()
///     .cpu_time_us(1500000)  // 1.5 seconds of CPU time
///     .syscall_count(Some(15000))
///     .io_bytes(1024 * 1024)  // 1 MB I/O
///     .network_bytes(512 * 1024)  // 512 KB network
///     .output_bytes(4096)  // 4 KB output
///     .build();
///
/// assert_eq!(sample.cpu_time_us, 1500000);
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressSample {
    /// Timestamp when this sample was taken.
    ///
    /// Note: This field is excluded from serialization since `Instant`
    /// cannot be serialized. When deserializing, it defaults to `Instant::now()`.
    #[serde(skip, default = "Instant::now")]
    pub timestamp: Instant,

    /// Cumulative CPU time in microseconds (user + system).
    ///
    /// This represents the total CPU time the process has consumed since
    /// it started. Delta between samples indicates CPU activity.
    pub cpu_time_us: u64,

    /// Cumulative syscall count, if available.
    ///
    /// On platforms that support it (Linux with strace or perf), this
    /// counts the total number of syscalls made by the process. A process
    /// that is CPU-bound with no syscalls may be in a busy loop.
    ///
    /// `None` indicates the metric is not available on this platform.
    pub syscall_count: Option<u64>,

    /// Cumulative **busy calls** of the process, if the sampler can count
    /// them: the system calls its units of execution made over intervals in
    /// which the same unit also used at least 5% of a core
    /// ([`crate::progress::busy`]). On Linux the unit is a thread and the
    /// calls are its read and write calls (`syscr` + `syscw`); a process
    /// that computes and writes counts although it never blocks.
    ///
    /// A rise shows the process computing and interacting with the kernel,
    /// which a busy loop never does, and which a timer thread beside a
    /// spinning one does not fake, since each unit is judged on its own. It
    /// is not scored. It serves the rule for a tree whose output is unknown
    /// (`specs/Agent-Anti-Halting.md`, "Output unknown"), where Linux's
    /// [`Self::syscall_count`] is too coarse: it counts changes of the state
    /// seen at each sample, and a process whose calls never block reads as
    /// running every time, as a busy loop does.
    ///
    /// `None` when not available. The engine judges a process whose sampler
    /// gives none but counts its system calls (macOS) per process instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy_calls: Option<u64>,

    /// Cumulative count of file operations (create, modify, delete).
    ///
    /// Tracked via filesystem monitoring or inotify on Linux.
    pub file_changes_count: u64,

    /// Cumulative bytes read and written to files.
    ///
    /// This is typically read from `/proc/[pid]/io` on Linux or
    /// equivalent APIs on other platforms.
    pub io_bytes: u64,

    /// Cumulative block-I/O *wait* time in microseconds, if available.
    ///
    /// Sourced from `delayacct_blkio_ticks` (field 42 of `/proc/[pid]/stat`) on
    /// Linux kernels built with `CONFIG_TASK_DELAY_ACCT` and with delay
    /// accounting enabled. Unlike [`io_bytes`](Self::io_bytes) (throughput),
    /// this is the time the task was *blocked* on synchronous block I/O — the
    /// component the Session-Analytics CPU-vs-I/O-wait ratio wants. `None` when
    /// delay accounting is unavailable (older kernels, non-Linux, or the
    /// counter reads as unsupported), in which case analytics fall back to the
    /// CPU-time-vs-I/O-**bytes** ratio (see
    /// `specs/Session-Analytics.md` §"CPU-time vs. I/O-wait ratio").
    pub io_wait_us: Option<u64>,

    /// Cumulative bytes sent and received over network.
    ///
    /// This tracks network I/O separately from file I/O since network
    /// activity often indicates meaningful work (e.g., downloading,
    /// API calls).
    pub network_bytes: u64,

    /// Cumulative bytes written to stdout/stderr.
    ///
    /// Output activity indicates the process is producing results,
    /// which is a strong indicator of forward progress.
    pub output_bytes: u64,

    /// Whether the command's output is **unknown** at this sample: a process
    /// of its tree stopped reporting while it goes on (`ReportsEnd`), so
    /// [`Self::output_bytes`] no longer counts what it prints. Output then
    /// leaves the score instead of reading as none
    /// (`specs/Agent-Anti-Halting.md` § "Implementation:
    /// `HangDiagnosticEngine`", "Output unknown").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub output_unknown: bool,

    /// Hash of the current stack traces for stability detection.
    ///
    /// When the stack hash remains constant across multiple samples,
    /// it suggests the process is stuck in the same code path. Combined
    /// with high CPU and low syscalls, this indicates a busy loop.
    ///
    /// `None` indicates stack sampling was not performed or failed.
    pub stack_hash: Option<u64>,

    /// When the sampled process started, if the sampler knows — the identity
    /// that distinguishes two processes that held the same pid. A consumer
    /// that differences samples by pid treats a changed start time as a new
    /// process, never as the old one's counters going backwards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_started_at: Option<std::time::SystemTime>,
}

impl ProgressSample {
    /// Creates a new `ProgressSample` with all metrics set to zero.
    ///
    /// The timestamp is set to the current instant.
    pub fn new() -> Self {
        Self {
            timestamp: Instant::now(),
            cpu_time_us: 0,
            syscall_count: None,
            busy_calls: None,
            file_changes_count: 0,
            io_bytes: 0,
            io_wait_us: None,
            network_bytes: 0,
            output_bytes: 0,
            output_unknown: false,
            stack_hash: None,
            process_started_at: None,
        }
    }

    /// Creates a builder for constructing a `ProgressSample`.
    ///
    /// This is the preferred way to create samples with specific values.
    pub fn builder() -> ProgressSampleBuilder {
        ProgressSampleBuilder::new()
    }

    /// Calculates the delta between this sample and a previous sample.
    ///
    /// Returns a new `ProgressSample` where each metric represents the
    /// difference between the two samples. Useful for calculating rates
    /// and detecting activity.
    ///
    /// # Panics
    ///
    /// This function does not panic. If the previous sample has a higher
    /// value for any metric (which shouldn't happen with cumulative counters),
    /// the delta is set to 0 using saturating subtraction.
    pub fn delta_from(&self, previous: &ProgressSample) -> ProgressSample {
        ProgressSample {
            timestamp: self.timestamp,
            cpu_time_us: self.cpu_time_us.saturating_sub(previous.cpu_time_us),
            syscall_count: match (self.syscall_count, previous.syscall_count) {
                (Some(curr), Some(prev)) => Some(curr.saturating_sub(prev)),
                _ => None,
            },
            busy_calls: match (self.busy_calls, previous.busy_calls) {
                (Some(curr), Some(prev)) => Some(curr.saturating_sub(prev)),
                _ => None,
            },
            file_changes_count: self.file_changes_count.saturating_sub(previous.file_changes_count),
            io_bytes: self.io_bytes.saturating_sub(previous.io_bytes),
            io_wait_us: match (self.io_wait_us, previous.io_wait_us) {
                (Some(curr), Some(prev)) => Some(curr.saturating_sub(prev)),
                _ => None,
            },
            network_bytes: self.network_bytes.saturating_sub(previous.network_bytes),
            output_bytes: self.output_bytes.saturating_sub(previous.output_bytes),
            // Whether the output is known is this sample's state: the bytes
            // counted since the previous one still count either way.
            output_unknown: self.output_unknown,
            // Stack hash is not a cumulative counter, so delta doesn't apply
            stack_hash: self.stack_hash,
            process_started_at: self.process_started_at,
        }
    }

    /// Returns true if all activity metrics are zero.
    ///
    /// This indicates the process has made no progress since the last
    /// sample (if this is a delta) or since it started (if this is
    /// cumulative).
    ///
    /// Note: `stack_hash` is not considered an activity metric.
    pub fn is_zero_activity(&self) -> bool {
        self.cpu_time_us == 0
            && self.file_changes_count == 0
            && self.io_bytes == 0
            && self.network_bytes == 0
            && self.output_bytes == 0
            && self.syscall_count.is_none_or(|c| c == 0)
    }

    /// Returns true if this appears to be a busy loop pattern.
    ///
    /// A busy loop is characterized by:
    /// - High CPU time delta
    /// - Low or zero syscall count delta
    ///
    /// This method checks if CPU activity significantly exceeds syscall
    /// activity, which suggests the process is spinning in user code
    /// without making system calls.
    ///
    /// # Arguments
    ///
    /// * `cpu_threshold_us` - Minimum CPU time to consider "high"
    /// * `syscall_threshold` - Maximum syscall count to consider "low"
    pub fn looks_like_busyloop(&self, cpu_threshold_us: u64, syscall_threshold: u64) -> bool {
        let high_cpu = self.cpu_time_us >= cpu_threshold_us;
        let low_syscalls = self.syscall_count.is_some_and(|c| c <= syscall_threshold);

        high_cpu && low_syscalls
    }

    /// Returns the elapsed time since this sample was taken.
    pub fn age(&self) -> std::time::Duration {
        self.timestamp.elapsed()
    }

    /// Returns the total activity across all I/O-related metrics.
    ///
    /// This combines file I/O, network I/O, and output bytes into a
    /// single measure of I/O activity.
    pub fn total_io_activity(&self) -> u64 {
        self.io_bytes
            .saturating_add(self.network_bytes)
            .saturating_add(self.output_bytes)
    }
}

impl Default for ProgressSample {
    fn default() -> Self {
        Self::new()
    }
}

/// Builder for constructing `ProgressSample` instances.
///
/// Provides a fluent interface for setting sample values.
///
/// # Example
///
/// ```
/// use ah_hang_diag::progress::ProgressSample;
///
/// let sample = ProgressSample::builder()
///     .cpu_time_us(1000)
///     .io_bytes(5000)
///     .syscall_count(Some(500))
///     .build();
/// ```
#[derive(Debug, Clone, Default)]
pub struct ProgressSampleBuilder {
    sample: ProgressSample,
}

impl ProgressSampleBuilder {
    /// Creates a new builder with default (zero) values.
    pub fn new() -> Self {
        Self {
            sample: ProgressSample::new(),
        }
    }

    /// Sets the CPU time in microseconds.
    pub fn cpu_time_us(mut self, value: u64) -> Self {
        self.sample.cpu_time_us = value;
        self
    }

    /// Sets the syscall count.
    pub fn syscall_count(mut self, value: Option<u64>) -> Self {
        self.sample.syscall_count = value;
        self
    }

    /// Sets the busy calls ([`ProgressSample::busy_calls`]).
    pub fn busy_calls(mut self, value: Option<u64>) -> Self {
        self.sample.busy_calls = value;
        self
    }

    /// Sets the file changes count.
    pub fn file_changes_count(mut self, value: u64) -> Self {
        self.sample.file_changes_count = value;
        self
    }

    /// Sets the I/O bytes (read + write).
    pub fn io_bytes(mut self, value: u64) -> Self {
        self.sample.io_bytes = value;
        self
    }

    /// Sets the block-I/O wait time in microseconds (`delayacct_blkio_ticks`).
    pub fn io_wait_us(mut self, value: Option<u64>) -> Self {
        self.sample.io_wait_us = value;
        self
    }

    /// Sets the network bytes (send + recv).
    pub fn network_bytes(mut self, value: u64) -> Self {
        self.sample.network_bytes = value;
        self
    }

    /// Sets the output bytes (stdout + stderr).
    pub fn output_bytes(mut self, value: u64) -> Self {
        self.sample.output_bytes = value;
        self
    }

    /// Sets whether the output is unknown ([`ProgressSample::output_unknown`]).
    pub fn output_unknown(mut self, value: bool) -> Self {
        self.sample.output_unknown = value;
        self
    }

    /// Sets the stack hash.
    pub fn stack_hash(mut self, value: Option<u64>) -> Self {
        self.sample.stack_hash = value;
        self
    }

    /// Sets when the sampled process started (its identity across pid reuse).
    pub fn process_started_at(mut self, value: std::time::SystemTime) -> Self {
        self.sample.process_started_at = Some(value);
        self
    }

    /// Sets the timestamp (defaults to now).
    pub fn timestamp(mut self, value: Instant) -> Self {
        self.sample.timestamp = value;
        self
    }

    /// Builds the `ProgressSample`.
    pub fn build(self) -> ProgressSample {
        self.sample
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sample_builder() {
        let sample = ProgressSample::builder()
            .cpu_time_us(1000)
            .syscall_count(Some(500))
            .file_changes_count(10)
            .io_bytes(2000)
            .network_bytes(3000)
            .output_bytes(100)
            .stack_hash(Some(0xABCD))
            .build();

        assert_eq!(sample.cpu_time_us, 1000);
        assert_eq!(sample.syscall_count, Some(500));
        assert_eq!(sample.file_changes_count, 10);
        assert_eq!(sample.io_bytes, 2000);
        assert_eq!(sample.network_bytes, 3000);
        assert_eq!(sample.output_bytes, 100);
        assert_eq!(sample.stack_hash, Some(0xABCD));
    }

    #[test]
    fn test_sample_default() {
        let sample = ProgressSample::default();
        assert_eq!(sample.cpu_time_us, 0);
        assert_eq!(sample.syscall_count, None);
        assert_eq!(sample.file_changes_count, 0);
        assert_eq!(sample.io_bytes, 0);
        assert_eq!(sample.network_bytes, 0);
        assert_eq!(sample.output_bytes, 0);
        assert_eq!(sample.stack_hash, None);
    }

    #[test]
    fn test_delta_from() {
        let prev = ProgressSample::builder()
            .cpu_time_us(1000)
            .syscall_count(Some(100))
            .io_bytes(5000)
            .build();

        let curr = ProgressSample::builder()
            .cpu_time_us(2500)
            .syscall_count(Some(250))
            .io_bytes(8000)
            .build();

        let delta = curr.delta_from(&prev);

        assert_eq!(delta.cpu_time_us, 1500);
        assert_eq!(delta.syscall_count, Some(150));
        assert_eq!(delta.io_bytes, 3000);
    }

    /// Busy calls difference like the other counters, and a sample that
    /// does not know them gives a delta that does not either. They are no
    /// activity of their own: a sample with only them is zero activity.
    #[test]
    fn busy_calls_difference_and_are_not_activity_by_themselves() {
        let prev = ProgressSample::builder().busy_calls(Some(40)).build();
        let curr = ProgressSample::builder().busy_calls(Some(47)).build();
        assert_eq!(curr.delta_from(&prev).busy_calls, Some(7));
        assert_eq!(curr.delta_from(&ProgressSample::new()).busy_calls, None);
        assert!(curr.delta_from(&prev).is_zero_activity());
    }

    #[test]
    fn test_delta_saturating_subtraction() {
        // Test that we don't underflow if current < previous (shouldn't happen
        // with cumulative counters, but we handle it gracefully)
        let prev = ProgressSample::builder().cpu_time_us(1000).build();
        let curr = ProgressSample::builder().cpu_time_us(500).build();

        let delta = curr.delta_from(&prev);
        assert_eq!(delta.cpu_time_us, 0); // Saturating subtraction
    }

    #[test]
    fn test_is_zero_activity() {
        let zero = ProgressSample::new();
        assert!(zero.is_zero_activity());

        let with_cpu = ProgressSample::builder().cpu_time_us(100).build();
        assert!(!with_cpu.is_zero_activity());

        let with_io = ProgressSample::builder().io_bytes(100).build();
        assert!(!with_io.is_zero_activity());

        // Syscall count of 0 is still zero activity
        let with_zero_syscalls = ProgressSample::builder().syscall_count(Some(0)).build();
        assert!(with_zero_syscalls.is_zero_activity());

        let with_syscalls = ProgressSample::builder().syscall_count(Some(10)).build();
        assert!(!with_syscalls.is_zero_activity());
    }

    #[test]
    fn test_looks_like_busyloop() {
        // High CPU, low syscalls -> busy loop
        let busyloop = ProgressSample::builder()
            .cpu_time_us(1_000_000) // 1 second of CPU
            .syscall_count(Some(5)) // Almost no syscalls
            .build();
        assert!(busyloop.looks_like_busyloop(100_000, 100));

        // High CPU, high syscalls -> not a busy loop (normal CPU-bound work)
        let normal = ProgressSample::builder()
            .cpu_time_us(1_000_000)
            .syscall_count(Some(10000))
            .build();
        assert!(!normal.looks_like_busyloop(100_000, 100));

        // Low CPU -> not a busy loop
        let idle = ProgressSample::builder().cpu_time_us(1000).syscall_count(Some(5)).build();
        assert!(!idle.looks_like_busyloop(100_000, 100));

        // No syscall info -> can't determine busy loop
        let no_syscall_info = ProgressSample::builder().cpu_time_us(1_000_000).build();
        assert!(!no_syscall_info.looks_like_busyloop(100_000, 100));
    }

    #[test]
    fn test_total_io_activity() {
        let sample = ProgressSample::builder()
            .io_bytes(1000)
            .network_bytes(2000)
            .output_bytes(500)
            .build();

        assert_eq!(sample.total_io_activity(), 3500);
    }

    #[test]
    fn test_total_io_activity_overflow() {
        // Test saturating addition doesn't overflow
        let sample = ProgressSample::builder().io_bytes(u64::MAX - 100).network_bytes(200).build();

        // Should saturate at MAX instead of wrapping
        assert_eq!(sample.total_io_activity(), u64::MAX);
    }

    #[test]
    fn test_serialization() {
        let sample = ProgressSample::builder()
            .cpu_time_us(1000)
            .syscall_count(Some(500))
            .io_bytes(2000)
            .build();

        let json = serde_json::to_string(&sample);
        assert!(json.is_ok());

        let json_str = match json {
            Ok(s) => s,
            Err(_) => return,
        };

        let deserialized: Result<ProgressSample, _> = serde_json::from_str(&json_str);
        assert!(deserialized.is_ok());

        if let Ok(restored) = deserialized {
            assert_eq!(restored.cpu_time_us, sample.cpu_time_us);
            assert_eq!(restored.syscall_count, sample.syscall_count);
            assert_eq!(restored.io_bytes, sample.io_bytes);
            // Timestamp won't match since it's regenerated on deserialization
        }
    }
}
