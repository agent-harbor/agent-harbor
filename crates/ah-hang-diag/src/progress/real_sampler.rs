// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real progress sampler implementation for collecting process metrics.
//!
//! This module provides the `RealSampler` struct which implements the
//! `ProgressSampler` trait using actual system calls and procfs on Linux.
//! It collects CPU time, I/O bytes, and syscall information to determine
//! whether a process is making forward progress.
//!
//! # Platform Support
//!
//! The current implementation is Linux-specific, using the `/proc` filesystem
//! to gather process metrics:
//!
//! - `/proc/[pid]/stat` - CPU time (utime + stime)
//! - `/proc/[pid]/io` - I/O bytes (read_bytes + write_bytes), plus tmpfs file
//!   writes, which `write_bytes` never charges, from `/proc/[pid]/fdinfo`
//!   ([`super::linux::TmpfsWriteTracker`])
//! - `/proc/[pid]/syscall` - Current syscall state
//!
//! On macOS it delegates to [`super::MacosProgressSampler`] (libproc task
//! counters and `proc_pid_rusage`). On other platforms it returns
//! `SamplerError::MetricNotAvailable`.
//!
//! # Degraded Mode
//!
//! The sampler is designed to operate gracefully when some metrics are
//! unavailable. For example:
//!
//! - I/O stats may be unavailable due to permissions
//! - Syscall information may not be readable for all processes
//! - Some metrics may not be available in containers
//!
//! When a metric is unavailable, the sampler logs a warning and continues
//! with the metrics it can collect.
//!
//! # References
//!
//! - proc(5): <https://man7.org/linux/man-pages/man5/proc.5.html>

#![deny(clippy::unwrap_used, clippy::expect_used)]

use super::{ProgressSample, ProgressSampler, SamplerError};

/// A real progress sampler that collects metrics from the operating system.
///
/// This sampler gathers CPU time, I/O bytes, and syscall information from
/// the target process to determine if it is making forward progress.
///
/// # Example
///
/// ```ignore
/// use ah_hang_diag::progress::{RealSampler, ProgressSampler};
///
/// let sampler = RealSampler::new();
/// let sample = sampler.sample(std::process::id())?;
/// println!("CPU time: {} us", sample.cpu_time_us);
/// println!("I/O bytes: {}", sample.io_bytes);
/// ```
#[derive(Debug, Default)]
pub struct RealSampler {
    /// Tracks the last syscall number observed for each process.
    /// Used to detect syscall changes (as a proxy for syscall count).
    #[cfg(target_os = "linux")]
    last_syscall: std::sync::Mutex<std::collections::HashMap<u32, i64>>,

    /// Tracks the number of syscall changes observed for each process.
    /// This serves as an approximation of syscall count since we cannot
    /// get the actual syscall count without ptrace.
    #[cfg(target_os = "linux")]
    syscall_change_count: std::sync::Mutex<std::collections::HashMap<u32, u64>>,

    /// Writes to tmpfs files, which `write_bytes` misses.
    #[cfg(target_os = "linux")]
    tmpfs_writes: super::linux::TmpfsWriteTracker,
}

impl RealSampler {
    /// Creates a new `RealSampler`.
    ///
    /// The sampler is ready to use immediately after creation.
    pub fn new() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            last_syscall: std::sync::Mutex::new(std::collections::HashMap::new()),
            #[cfg(target_os = "linux")]
            syscall_change_count: std::sync::Mutex::new(std::collections::HashMap::new()),
            #[cfg(target_os = "linux")]
            tmpfs_writes: super::linux::TmpfsWriteTracker::new(),
        }
    }
}

impl ProgressSampler for RealSampler {
    fn sample(&self, pid: u32) -> Result<ProgressSample, SamplerError> {
        #[cfg(target_os = "linux")]
        {
            self.sample_linux(pid)
        }

        #[cfg(target_os = "macos")]
        {
            super::macos::MacosProgressSampler::new().sample(pid)
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = pid;
            Err(SamplerError::MetricNotAvailable(
                "RealSampler is only supported on Linux and macOS".to_string(),
            ))
        }
    }

    fn name(&self) -> &'static str {
        "RealSampler"
    }
}

#[cfg(target_os = "linux")]
impl RealSampler {
    /// Linux-specific implementation of process sampling.
    ///
    /// Collects metrics from the procfs filesystem:
    /// - CPU time from /proc/[pid]/stat
    /// - I/O bytes from /proc/[pid]/io
    /// - Syscall state from /proc/[pid]/syscall
    fn sample_linux(&self, pid: u32) -> Result<ProgressSample, SamplerError> {
        use ah_proc_inspect::linux::procfs;

        // Check if process exists
        if !procfs::process_exists(pid) {
            return Err(SamplerError::ProcessNotFound(pid));
        }

        // Collect CPU time from /proc/[pid]/stat
        let cpu_time_us = self.read_cpu_time(pid)?;

        // Collect I/O bytes from /proc/[pid]/io (may fail due to permissions)
        let io_bytes = self
            .read_io_bytes(pid)
            .unwrap_or(0)
            .saturating_add(self.tmpfs_writes.sample(pid).unwrap_or(0));

        // Track syscall changes as a proxy for syscall count
        let syscall_count = self.track_syscall_changes(pid);

        // Build the sample
        Ok(ProgressSample::builder()
            .cpu_time_us(cpu_time_us)
            .io_bytes(io_bytes)
            .syscall_count(syscall_count)
            .build())
    }

    /// Reads CPU time from /proc/[pid]/stat.
    ///
    /// Returns the total CPU time (user + system) in microseconds.
    fn read_cpu_time(&self, pid: u32) -> Result<u64, SamplerError> {
        use ah_proc_inspect::linux::procfs::stat::read_stat;

        let stat = read_stat(pid).map_err(|e| match e {
            ah_proc_inspect::InspectError::ProcessNotFound(pid)
            | ah_proc_inspect::InspectError::ProcessExited(pid) => {
                SamplerError::ProcessNotFound(pid)
            }
            ah_proc_inspect::InspectError::PermissionDenied(msg) => {
                SamplerError::PermissionDenied(msg)
            }
            ah_proc_inspect::InspectError::IoError(msg) => SamplerError::IoError(msg),
            ah_proc_inspect::InspectError::ParseError(msg) => SamplerError::IoError(msg),
            _ => SamplerError::IoError(format!("Failed to read stat: {}", e)),
        })?;

        // Get clock ticks per second (typically 100 on Linux)
        let clock_ticks_per_sec = get_clock_ticks_per_sec();

        // Convert clock ticks to microseconds
        // total_ticks / ticks_per_sec * 1_000_000 = total_ticks * 1_000_000 / ticks_per_sec
        let total_ticks = stat.total_cpu_ticks();
        let cpu_time_us = total_ticks.saturating_mul(1_000_000).saturating_div(clock_ticks_per_sec);

        Ok(cpu_time_us)
    }

    /// Reads I/O bytes from /proc/[pid]/io.
    ///
    /// Returns the total bytes read and written by the process to storage.
    /// `rchar`/`wchar` are deliberately not used: they also count pipes,
    /// terminals and sockets, which are not file I/O; tmpfs file writes,
    /// which `write_bytes` misses, are added by the caller.
    /// This may fail due to permissions (requires CAP_SYS_PTRACE or same UID).
    fn read_io_bytes(&self, pid: u32) -> Result<u64, SamplerError> {
        let path = format!("/proc/{}/io", pid);

        let content = std::fs::read_to_string(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                SamplerError::ProcessNotFound(pid)
            } else if e.kind() == std::io::ErrorKind::PermissionDenied {
                SamplerError::PermissionDenied(format!("cannot read {}: {}", path, e))
            } else {
                SamplerError::IoError(format!("{}: {}", path, e))
            }
        })?;

        // Parse the io file
        // Format:
        // rchar: <bytes>
        // wchar: <bytes>
        // syscr: <count>
        // syscw: <count>
        // read_bytes: <bytes>
        // write_bytes: <bytes>
        // cancelled_write_bytes: <bytes>

        let mut read_bytes: u64 = 0;
        let mut write_bytes: u64 = 0;

        for line in content.lines() {
            if let Some(value) = line.strip_prefix("read_bytes: ") {
                if let Ok(v) = value.trim().parse::<u64>() {
                    read_bytes = v;
                }
            } else if let Some(value) = line.strip_prefix("write_bytes: ") {
                if let Ok(v) = value.trim().parse::<u64>() {
                    write_bytes = v;
                }
            }
        }

        Ok(read_bytes.saturating_add(write_bytes))
    }

    /// Tracks syscall changes as a proxy for syscall count.
    ///
    /// Since we cannot get the actual syscall count without ptrace, we instead
    /// track how often the current syscall changes. Each change indicates at
    /// least one syscall was made.
    ///
    /// This returns the cumulative count of observed syscall changes.
    fn track_syscall_changes(&self, pid: u32) -> Option<u64> {
        use ah_proc_inspect::linux::procfs::syscall::{SyscallState, read_syscall};

        // Read current syscall state
        let state = match read_syscall(pid) {
            Ok(state) => state,
            Err(_) => return None, // Can't read syscall info
        };

        // Extract syscall number (or -1 for running/not-in-syscall)
        let current_syscall = match state {
            SyscallState::Running => -1,
            SyscallState::InSyscall(info) => info.number,
        };

        // Get mutable access to tracking state
        let mut last_syscall = match self.last_syscall.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };

        let mut change_count = match self.syscall_change_count.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };

        // Check if syscall changed
        let last = last_syscall.get(&pid).copied();
        let count = change_count.entry(pid).or_insert(0);

        if last.is_some() && last != Some(current_syscall) {
            // Syscall changed, increment count
            *count = count.saturating_add(1);
        }

        // Update last syscall
        last_syscall.insert(pid, current_syscall);

        Some(*count)
    }
}

/// Gets the number of clock ticks per second.
///
/// This uses `sysconf(_SC_CLK_TCK)` on Linux, falling back to 100 (the common
/// default) if the call fails.
#[cfg(target_os = "linux")]
fn get_clock_ticks_per_sec() -> u64 {
    // Use libc sysconf
    // SAFETY: sysconf is safe to call with this constant
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks > 0 {
        ticks as u64
    } else {
        100 // Default value (common on Linux)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_real_sampler_creation() {
        let sampler = RealSampler::new();
        assert_eq!(sampler.name(), "RealSampler");
    }

    #[test]
    fn test_real_sampler_default() {
        let sampler = RealSampler::default();
        assert_eq!(sampler.name(), "RealSampler");
    }

    /// Test sampling the current process (Linux only).
    #[cfg(target_os = "linux")]
    #[test]
    fn test_real_sampler_self() {
        let sampler = RealSampler::new();
        let pid = std::process::id();

        // Do some CPU work to ensure we have measurable CPU time
        let mut sum: u64 = 0;
        for i in 0..100_000 {
            sum = sum.wrapping_add(i);
        }
        std::hint::black_box(sum);

        // Should be able to sample our own process
        // CPU time might be 0 in very fast execution, which is fine
        let result = sampler.sample(pid);
        assert!(
            result.is_ok(),
            "Failed to sample own process: {:?}",
            result.err()
        );
    }

    /// Test sampling a non-existent process.
    #[test]
    fn test_real_sampler_nonexistent_process() {
        let sampler = RealSampler::new();

        // Use a very high PID that's unlikely to exist
        let result = sampler.sample(u32::MAX - 1);

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert!(
            matches!(result, Err(SamplerError::ProcessNotFound(_))),
            "Expected ProcessNotFound, got {:?}",
            result
        );

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        assert!(
            matches!(result, Err(SamplerError::MetricNotAvailable(_))),
            "Expected MetricNotAvailable on this platform, got {:?}",
            result
        );
    }

    /// Test that CPU time increases with activity (Linux only).
    #[cfg(target_os = "linux")]
    #[test]
    fn test_cpu_time_increases() {
        let sampler = RealSampler::new();
        let pid = std::process::id();

        // Take first sample
        let sample1 = sampler.sample(pid);
        assert!(sample1.is_ok());

        // Do some CPU work
        let mut sum: u64 = 0;
        for i in 0..1_000_000 {
            sum = sum.wrapping_add(i);
        }
        // Prevent optimization
        std::hint::black_box(sum);

        // Take second sample
        let sample2 = sampler.sample(pid);
        assert!(sample2.is_ok());

        // CPU time should have increased (or at least not decreased)
        if let (Ok(s1), Ok(s2)) = (sample1, sample2) {
            assert!(
                s2.cpu_time_us >= s1.cpu_time_us,
                "CPU time should not decrease: {} vs {}",
                s1.cpu_time_us,
                s2.cpu_time_us
            );
        }
    }

    /// Test that syscall tracking works (Linux only).
    #[cfg(target_os = "linux")]
    #[test]
    fn test_syscall_tracking() {
        let sampler = RealSampler::new();
        let pid = std::process::id();

        // Take a few samples with syscalls in between
        let s1 = sampler.sample(pid).expect("first sample should succeed");

        // Do some syscalls
        let _ = std::fs::metadata("/proc/self/stat");
        let _ = std::fs::metadata("/proc/self/status");

        let s2 = sampler.sample(pid).expect("second sample should succeed");

        // Syscall tracking may or may not show changes depending on timing,
        // but the syscall count should be non-decreasing.
        // Note: CPU time might be 0 in very fast execution (see test_real_sampler_self).
        assert!(
            s2.syscall_count >= s1.syscall_count,
            "syscall count should not decrease: {:?} -> {:?}",
            s1.syscall_count,
            s2.syscall_count
        );
    }

    /// A sample's `syscall_count` is the cumulative count of observed changes
    /// of the system call the process is in (`track_syscall_changes`, from
    /// `/proc/[pid]/syscall`). It is `None` only in degraded mode, when that
    /// file cannot be read, which is never the case for the sampler's own
    /// process; and the first sample of a process has seen no change yet.
    #[cfg(target_os = "linux")]
    #[test]
    fn sampling_its_own_process_reports_a_syscall_change_count() {
        let sampler = RealSampler::new();
        let pid = std::process::id();

        let first = sampler.sample(pid).expect("sample our own process");
        let second = sampler.sample(pid).expect("sample our own process again");

        assert_eq!(
            first.syscall_count,
            Some(0),
            "the first sample is the baseline of the count"
        );
        assert!(
            second.syscall_count.is_some(),
            "our own /proc/[pid]/syscall is readable, so a count is reported: {:?}",
            second.syscall_count
        );
    }
}
