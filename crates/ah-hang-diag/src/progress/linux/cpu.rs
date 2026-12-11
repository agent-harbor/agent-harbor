// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CPU time delta sampling from `/proc/[pid]/stat`.
//!
//! This module provides functionality to sample CPU time (user + system) from
//! a process and calculate deltas between samples. It parses the `utime` and
//! `stime` fields from `/proc/[pid]/stat` and converts clock ticks to microseconds.
//!
//! # Implementation Details
//!
//! The CPU time is read from `/proc/[pid]/stat` which contains:
//! - `utime`: User time in clock ticks (field 14, 1-indexed)
//! - `stime`: System time in clock ticks (field 15, 1-indexed)
//!
//! Clock ticks are converted to microseconds using the system clock tick rate
//! obtained from `sysconf(_SC_CLK_TCK)` (typically 100 Hz on Linux).
//!
//! # References
//!
//! - proc(5) man page: <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - sysconf(3) man page: <https://man7.org/linux/man-pages/man3/sysconf.3.html>

#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;

/// Error type for CPU sampling operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CpuSampleError {
    /// The process was not found (likely exited).
    ProcessNotFound(u32),
    /// Permission denied when reading process information.
    PermissionDenied(String),
    /// Failed to parse the stat file.
    ParseError(String),
    /// I/O error reading the stat file.
    IoError(String),
}

impl std::fmt::Display for CpuSampleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CpuSampleError::ProcessNotFound(pid) => write!(f, "process {} not found", pid),
            CpuSampleError::PermissionDenied(msg) => write!(f, "permission denied: {}", msg),
            CpuSampleError::ParseError(msg) => write!(f, "parse error: {}", msg),
            CpuSampleError::IoError(msg) => write!(f, "I/O error: {}", msg),
        }
    }
}

impl std::error::Error for CpuSampleError {}

/// A snapshot of CPU time for a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTimeSample {
    /// Total CPU time (user + system) in microseconds.
    pub total_us: u64,
    /// User CPU time in microseconds.
    pub user_us: u64,
    /// System CPU time in microseconds.
    pub system_us: u64,
}

impl CpuTimeSample {
    /// Creates a new zero-valued sample.
    pub fn zero() -> Self {
        Self {
            total_us: 0,
            user_us: 0,
            system_us: 0,
        }
    }

    /// Calculates the delta between this sample and a previous sample.
    ///
    /// Returns a new sample containing the differences. Uses saturating
    /// subtraction to handle counter wraparound gracefully.
    pub fn delta_from(&self, previous: &CpuTimeSample) -> CpuTimeSample {
        CpuTimeSample {
            total_us: self.total_us.saturating_sub(previous.total_us),
            user_us: self.user_us.saturating_sub(previous.user_us),
            system_us: self.system_us.saturating_sub(previous.system_us),
        }
    }

    /// Returns true if this sample shows no CPU activity.
    pub fn is_zero(&self) -> bool {
        self.total_us == 0
    }
}

/// CPU time sampler that reads from `/proc/[pid]/stat`.
///
/// This sampler reads the utime and stime fields from the process stat file
/// and converts them to microseconds for easier comparison and delta calculation.
#[derive(Debug, Default)]
pub struct CpuSampler {
    /// Clock ticks per second, cached from sysconf.
    clock_ticks_per_sec: u64,
}

impl CpuSampler {
    /// Creates a new CPU sampler.
    ///
    /// Retrieves the system clock tick rate for accurate time conversion.
    pub fn new() -> Self {
        Self {
            clock_ticks_per_sec: get_clock_ticks_per_sec(),
        }
    }

    /// Samples CPU time for the specified process.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to sample
    ///
    /// # Returns
    ///
    /// A `CpuTimeSample` containing the current CPU time, or an error if the
    /// process cannot be sampled.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The process does not exist (`ProcessNotFound`)
    /// - Permission is denied (`PermissionDenied`)
    /// - The stat file cannot be parsed (`ParseError`)
    /// - An I/O error occurs (`IoError`)
    pub fn sample(&self, pid: u32) -> Result<CpuTimeSample, CpuSampleError> {
        let path = format!("/proc/{}/stat", pid);
        let path = Path::new(&path);

        let content = fs::read_to_string(path).map_err(|e| map_io_error(pid, path, e))?;

        self.parse_stat_for_cpu(&content, pid)
    }

    /// Parses the stat file content to extract CPU time.
    ///
    /// The comm field (field 2) can contain spaces and parentheses, so we
    /// extract it by finding the first '(' and last ')' in the line.
    fn parse_stat_for_cpu(&self, content: &str, pid: u32) -> Result<CpuTimeSample, CpuSampleError> {
        // Find the comm field boundaries (it's enclosed in parentheses and can contain spaces)
        let close_paren = content.rfind(')').ok_or_else(|| {
            CpuSampleError::ParseError(format!(
                "pid {}: missing closing parenthesis for comm field",
                pid
            ))
        })?;

        // Fields after comm start after the closing parenthesis
        let rest = &content[close_paren + 1..];
        let fields: Vec<&str> = rest.split_whitespace().collect();

        // We need at least 13 fields (utime is at index 11, stime at 12, 0-indexed)
        // Field indices after comm:
        // 0: state, 1: ppid, ..., 11: utime, 12: stime
        if fields.len() < 13 {
            return Err(CpuSampleError::ParseError(format!(
                "pid {}: expected at least 13 fields after comm, got {}",
                pid,
                fields.len()
            )));
        }

        // Parse utime (field 11, 0-indexed after comm)
        let utime_ticks: u64 = fields[11].parse().map_err(|e| {
            CpuSampleError::ParseError(format!(
                "pid {}: invalid utime '{}': {}",
                pid, fields[11], e
            ))
        })?;

        // Parse stime (field 12, 0-indexed after comm)
        let stime_ticks: u64 = fields[12].parse().map_err(|e| {
            CpuSampleError::ParseError(format!(
                "pid {}: invalid stime '{}': {}",
                pid, fields[12], e
            ))
        })?;

        // Convert clock ticks to microseconds
        let user_us = ticks_to_us(utime_ticks, self.clock_ticks_per_sec);
        let system_us = ticks_to_us(stime_ticks, self.clock_ticks_per_sec);
        let total_us = user_us.saturating_add(system_us);

        Ok(CpuTimeSample {
            total_us,
            user_us,
            system_us,
        })
    }
}

/// Converts clock ticks to microseconds.
///
/// Uses saturating arithmetic to prevent overflow.
fn ticks_to_us(ticks: u64, ticks_per_sec: u64) -> u64 {
    if ticks_per_sec == 0 {
        return 0;
    }
    // ticks * 1_000_000 / ticks_per_sec
    // To avoid overflow, we compute (ticks / ticks_per_sec) * 1_000_000 + remainder
    let seconds = ticks / ticks_per_sec;
    let remainder_ticks = ticks % ticks_per_sec;
    let us_from_seconds = seconds.saturating_mul(1_000_000);
    let us_from_remainder = remainder_ticks.saturating_mul(1_000_000) / ticks_per_sec;
    us_from_seconds.saturating_add(us_from_remainder)
}

/// Gets the number of clock ticks per second from the system.
///
/// Uses `sysconf(_SC_CLK_TCK)`, falling back to 100 (the common Linux default)
/// if the call fails.
fn get_clock_ticks_per_sec() -> u64 {
    // SAFETY: sysconf is safe to call with this constant
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks > 0 {
        ticks as u64
    } else {
        100 // Default value (common on Linux)
    }
}

/// Maps an I/O error to a `CpuSampleError`.
fn map_io_error(pid: u32, path: &Path, err: std::io::Error) -> CpuSampleError {
    match err.kind() {
        std::io::ErrorKind::NotFound => CpuSampleError::ProcessNotFound(pid),
        std::io::ErrorKind::PermissionDenied => {
            CpuSampleError::PermissionDenied(format!("cannot read {}: {}", path.display(), err))
        }
        _ => CpuSampleError::IoError(format!("{}: {}", path.display(), err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cpu_time_sample_zero() {
        let sample = CpuTimeSample::zero();
        assert_eq!(sample.total_us, 0);
        assert_eq!(sample.user_us, 0);
        assert_eq!(sample.system_us, 0);
        assert!(sample.is_zero());
    }

    #[test]
    fn test_cpu_time_sample_delta() {
        let prev = CpuTimeSample {
            total_us: 1000,
            user_us: 600,
            system_us: 400,
        };
        let curr = CpuTimeSample {
            total_us: 2500,
            user_us: 1500,
            system_us: 1000,
        };

        let delta = curr.delta_from(&prev);
        assert_eq!(delta.total_us, 1500);
        assert_eq!(delta.user_us, 900);
        assert_eq!(delta.system_us, 600);
    }

    #[test]
    fn test_cpu_time_sample_delta_saturating() {
        // Test that delta doesn't underflow
        let prev = CpuTimeSample {
            total_us: 2000,
            user_us: 1200,
            system_us: 800,
        };
        let curr = CpuTimeSample {
            total_us: 1000,
            user_us: 600,
            system_us: 400,
        };

        let delta = curr.delta_from(&prev);
        assert_eq!(delta.total_us, 0);
        assert_eq!(delta.user_us, 0);
        assert_eq!(delta.system_us, 0);
    }

    #[test]
    fn test_ticks_to_us() {
        // 100 ticks at 100 Hz = 1 second = 1_000_000 us
        assert_eq!(ticks_to_us(100, 100), 1_000_000);
        // 50 ticks at 100 Hz = 0.5 seconds = 500_000 us
        assert_eq!(ticks_to_us(50, 100), 500_000);
        // 1 tick at 100 Hz = 10_000 us
        assert_eq!(ticks_to_us(1, 100), 10_000);
        // Edge case: 0 ticks
        assert_eq!(ticks_to_us(0, 100), 0);
        // Edge case: 0 ticks per second (should not happen, but handle gracefully)
        assert_eq!(ticks_to_us(100, 0), 0);
    }

    #[test]
    fn test_get_clock_ticks_per_sec() {
        let ticks = get_clock_ticks_per_sec();
        // Should be a reasonable value (typically 100 on Linux)
        assert!(ticks > 0);
        assert!(ticks <= 10000); // Sanity check
    }

    #[test]
    fn test_cpu_sampler_creation() {
        let sampler = CpuSampler::new();
        assert!(sampler.clock_ticks_per_sec > 0);
    }

    #[test]
    fn test_cpu_sampler_parse_stat() {
        let sampler = CpuSampler {
            clock_ticks_per_sec: 100,
        };

        // Example stat content: utime=50, stime=25 (in ticks)
        let content = "1234 (test prog) S 1 1234 1234 0 -1 4194304 100 0 0 0 50 25 0 0 20 0 1 0 12345 67890 1000 18446744073709551615";

        let result = sampler.parse_stat_for_cpu(content, 1234);
        assert!(result.is_ok(), "Failed to parse: {:?}", result);

        let sample = result.ok();
        assert!(sample.is_some());

        if let Some(sample) = sample {
            // 50 ticks at 100 Hz = 500_000 us
            assert_eq!(sample.user_us, 500_000);
            // 25 ticks at 100 Hz = 250_000 us
            assert_eq!(sample.system_us, 250_000);
            assert_eq!(sample.total_us, 750_000);
        }
    }

    #[test]
    fn test_cpu_sampler_parse_stat_with_spaces_in_comm() {
        let sampler = CpuSampler {
            clock_ticks_per_sec: 100,
        };

        // Comm field contains spaces: "(test prog with spaces)"
        let content = "1234 (test prog with spaces) S 1 1234 1234 0 -1 4194304 100 0 0 0 100 50 0 0 20 0 1 0 12345 67890 1000 18446744073709551615";

        let result = sampler.parse_stat_for_cpu(content, 1234);
        assert!(result.is_ok(), "Failed to parse: {:?}", result);

        if let Ok(sample) = result {
            assert_eq!(sample.user_us, 1_000_000);
            assert_eq!(sample.system_us, 500_000);
        }
    }

    #[test]
    fn test_cpu_sampler_parse_stat_insufficient_fields() {
        let sampler = CpuSampler {
            clock_ticks_per_sec: 100,
        };

        // Not enough fields after comm
        let content = "1234 (test) S 1 2 3";

        let result = sampler.parse_stat_for_cpu(content, 1234);
        assert!(result.is_err());
        assert!(matches!(result, Err(CpuSampleError::ParseError(_))));
    }

    /// Test sampling the current process.
    #[test]
    fn test_cpu_delta() {
        let sampler = CpuSampler::new();
        let pid = std::process::id();

        // Take first sample
        let sample1 = sampler.sample(pid);
        assert!(sample1.is_ok(), "Failed to sample: {:?}", sample1.err());

        // Do some CPU work
        let mut sum: u64 = 0;
        for i in 0..500_000 {
            sum = sum.wrapping_add(i);
        }
        std::hint::black_box(sum);

        // Take second sample
        let sample2 = sampler.sample(pid);
        assert!(sample2.is_ok(), "Failed to sample: {:?}", sample2.err());

        // CPU time should have increased (or at least not decreased)
        if let (Ok(s1), Ok(s2)) = (sample1, sample2) {
            assert!(
                s2.total_us >= s1.total_us,
                "CPU time should not decrease: {} vs {}",
                s1.total_us,
                s2.total_us
            );
        }
    }

    #[test]
    fn test_cpu_sampler_nonexistent_process() {
        let sampler = CpuSampler::new();
        // Use a very high PID that's unlikely to exist
        let result = sampler.sample(u32::MAX - 1);
        assert!(matches!(result, Err(CpuSampleError::ProcessNotFound(_))));
    }

    /// `CpuTimeSample::is_zero` "Returns true if this sample shows no CPU
    /// activity": the delta over an interval in which the process used CPU
    /// time is not zero, and the delta between two equal samples is.
    #[test]
    fn a_delta_with_cpu_time_is_not_zero() {
        let before = CpuTimeSample {
            total_us: 750_000,
            user_us: 500_000,
            system_us: 250_000,
        };
        let after = CpuTimeSample {
            total_us: 760_000,
            user_us: 510_000,
            system_us: 250_000,
        };
        assert!(
            !after.delta_from(&before).is_zero(),
            "one tick of user time is CPU activity"
        );
        assert!(
            after.delta_from(&after).is_zero(),
            "no change is no CPU activity"
        );
    }
}
