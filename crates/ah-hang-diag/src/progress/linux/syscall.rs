// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Syscall rate sampling from `/proc/[pid]/syscall`.
//!
//! This module provides functionality to track syscall changes as a proxy for
//! syscall activity. Since we cannot get actual syscall counts without ptrace
//! or perf events, we instead track how often the current syscall changes between
//! samples.
//!
//! # Why Track Syscall Changes?
//!
//! A process that is making forward progress typically makes many syscalls.
//! By periodically checking what syscall a process is in (or if it's running
//! in user space), we can detect:
//!
//! - **Busy loops**: High CPU with no syscall changes suggests spinning in user code
//! - **Stalled I/O**: Stuck in the same syscall (e.g., read, futex) for many samples
//! - **Normal progress**: Frequent syscall changes indicate active work
//!
//! # Implementation
//!
//! The `SyscallSampler` tracks the last observed syscall number for each process
//! and counts how many times it changes. Each change represents at least one
//! syscall having completed.
//!
//! # References
//!
//! - proc(5) man page: <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - `/proc/[pid]/syscall` documentation

#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

/// Error type for syscall sampling operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyscallSampleError {
    /// The process was not found (likely exited).
    ProcessNotFound(u32),
    /// Permission denied when reading process information.
    PermissionDenied(String),
    /// Failed to parse the syscall file.
    ParseError(String),
    /// I/O error reading the syscall file.
    IoError(String),
}

impl std::fmt::Display for SyscallSampleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyscallSampleError::ProcessNotFound(pid) => write!(f, "process {} not found", pid),
            SyscallSampleError::PermissionDenied(msg) => write!(f, "permission denied: {}", msg),
            SyscallSampleError::ParseError(msg) => write!(f, "parse error: {}", msg),
            SyscallSampleError::IoError(msg) => write!(f, "I/O error: {}", msg),
        }
    }
}

impl std::error::Error for SyscallSampleError {}

/// Represents the current syscall state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyscallState {
    /// The process is running in user space (not in a syscall).
    Running,
    /// The process is in a syscall with the given syscall number.
    InSyscall(i64),
}

impl SyscallState {
    /// Returns the syscall number, or -1 if running.
    pub fn number(&self) -> i64 {
        match self {
            SyscallState::Running => -1,
            SyscallState::InSyscall(n) => *n,
        }
    }
}

/// A snapshot of syscall activity for a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyscallSample {
    /// Current syscall state.
    pub state: SyscallState,
    /// Cumulative count of observed syscall changes.
    pub change_count: u64,
}

impl SyscallSample {
    /// Creates a new sample with zero change count.
    pub fn new(state: SyscallState) -> Self {
        Self {
            state,
            change_count: 0,
        }
    }

    /// Returns true if the process is currently in a syscall.
    pub fn is_in_syscall(&self) -> bool {
        matches!(self.state, SyscallState::InSyscall(_))
    }

    /// Returns true if the process is running in user space.
    pub fn is_running(&self) -> bool {
        matches!(self.state, SyscallState::Running)
    }
}

/// Syscall rate sampler that tracks syscall changes as an activity proxy.
///
/// This sampler reads `/proc/[pid]/syscall` to determine what syscall a process
/// is currently in (or if it's running in user space), and tracks how many
/// times the syscall changes between samples.
pub struct SyscallSampler {
    /// Map from PID to last observed syscall number (-1 for running).
    last_syscall: Mutex<HashMap<u32, i64>>,
    /// Map from PID to cumulative syscall change count.
    change_counts: Mutex<HashMap<u32, u64>>,
}

impl std::fmt::Debug for SyscallSampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyscallSampler").finish()
    }
}

impl Default for SyscallSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl SyscallSampler {
    /// Creates a new syscall sampler.
    pub fn new() -> Self {
        Self {
            last_syscall: Mutex::new(HashMap::new()),
            change_counts: Mutex::new(HashMap::new()),
        }
    }

    /// Samples syscall activity for the specified process.
    ///
    /// This method reads the current syscall state and compares it to the
    /// previous sample. If the syscall has changed, the change count is
    /// incremented.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to sample
    ///
    /// # Returns
    ///
    /// A `SyscallSample` containing the current state and cumulative change count.
    ///
    /// # Errors
    ///
    /// Returns an error if the syscall file cannot be read or parsed.
    pub fn sample(&self, pid: u32) -> Result<SyscallSample, SyscallSampleError> {
        let path = format!("/proc/{}/syscall", pid);
        let path = Path::new(&path);

        let content = fs::read_to_string(path).map_err(|e| map_io_error(pid, path, e))?;

        let state = parse_syscall_content(&content, pid)?;
        let current_number = state.number();

        // Track changes
        let mut last_syscall = match self.last_syscall.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };

        let mut change_counts = match self.change_counts.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };

        let change_count = change_counts.entry(pid).or_insert(0);
        let last = last_syscall.get(&pid).copied();

        // Count a change if we have a previous value and it differs
        if let Some(last_num) = last {
            if last_num != current_number {
                *change_count = change_count.saturating_add(1);
            }
        }

        // Update last seen syscall
        last_syscall.insert(pid, current_number);

        Ok(SyscallSample {
            state,
            change_count: *change_count,
        })
    }

    /// Returns the cumulative syscall change count for a process.
    ///
    /// Returns `None` if the process has never been sampled.
    pub fn change_count(&self, pid: u32) -> Option<u64> {
        let change_counts = match self.change_counts.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        change_counts.get(&pid).copied()
    }

    /// Resets the tracking state for a process.
    ///
    /// This clears the last syscall and change count for the specified process.
    pub fn reset(&self, pid: u32) {
        if let Ok(mut last) = self.last_syscall.lock() {
            last.remove(&pid);
        }
        if let Ok(mut counts) = self.change_counts.lock() {
            counts.remove(&pid);
        }
    }

    /// Resets all tracking state.
    pub fn reset_all(&self) {
        if let Ok(mut last) = self.last_syscall.lock() {
            last.clear();
        }
        if let Ok(mut counts) = self.change_counts.lock() {
            counts.clear();
        }
    }
}

/// Parses the content of `/proc/[pid]/syscall`.
fn parse_syscall_content(content: &str, pid: u32) -> Result<SyscallState, SyscallSampleError> {
    let content = content.trim();

    // Check for "running" indicator
    if content == "running" {
        return Ok(SyscallState::Running);
    }

    // Parse the syscall number from the first field
    let first_field = content.split_whitespace().next().ok_or_else(|| {
        SyscallSampleError::ParseError(format!("pid {}: empty syscall content", pid))
    })?;

    let syscall_nr: i64 = first_field.parse().map_err(|e| {
        SyscallSampleError::ParseError(format!(
            "pid {}: invalid syscall number '{}': {}",
            pid, first_field, e
        ))
    })?;

    // -1 means "not in a syscall" (running in user space)
    if syscall_nr == -1 {
        return Ok(SyscallState::Running);
    }

    Ok(SyscallState::InSyscall(syscall_nr))
}

/// Maps an I/O error to a `SyscallSampleError`.
fn map_io_error(pid: u32, path: &Path, err: std::io::Error) -> SyscallSampleError {
    match err.kind() {
        std::io::ErrorKind::NotFound => SyscallSampleError::ProcessNotFound(pid),
        std::io::ErrorKind::PermissionDenied => {
            SyscallSampleError::PermissionDenied(format!("cannot read {}: {}", path.display(), err))
        }
        _ => SyscallSampleError::IoError(format!("{}: {}", path.display(), err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_syscall_state_number() {
        assert_eq!(SyscallState::Running.number(), -1);
        assert_eq!(SyscallState::InSyscall(0).number(), 0);
        assert_eq!(SyscallState::InSyscall(202).number(), 202);
    }

    #[test]
    fn test_syscall_sample_new() {
        let sample = SyscallSample::new(SyscallState::Running);
        assert!(sample.is_running());
        assert!(!sample.is_in_syscall());
        assert_eq!(sample.change_count, 0);
    }

    #[test]
    fn test_parse_syscall_content_running() {
        let result = parse_syscall_content("running", 1234);
        assert!(result.is_ok());
        assert_eq!(result.ok(), Some(SyscallState::Running));
    }

    #[test]
    fn test_parse_syscall_content_minus_one() {
        let result = parse_syscall_content("-1 0x0 0x0 0x0 0x0 0x0 0x0 0x0 0x0", 1234);
        assert!(result.is_ok());
        assert_eq!(result.ok(), Some(SyscallState::Running));
    }

    #[test]
    fn test_parse_syscall_content_in_syscall() {
        let result = parse_syscall_content("0 0x3 0x7fff0000 0x1000 0x0 0x0 0x0 0x0 0x0", 1234);
        assert!(result.is_ok());
        assert_eq!(result.ok(), Some(SyscallState::InSyscall(0)));
    }

    #[test]
    fn test_parse_syscall_content_futex() {
        let result = parse_syscall_content("202 0x7f0000 0x80 0x0 0x0 0x0 0x0 0x0 0x0", 1234);
        assert!(result.is_ok());
        assert_eq!(result.ok(), Some(SyscallState::InSyscall(202)));
    }

    #[test]
    fn test_parse_syscall_content_empty() {
        let result = parse_syscall_content("", 1234);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_syscall_content_invalid() {
        let result = parse_syscall_content("not_a_number 0x0 0x0", 1234);
        assert!(result.is_err());
    }

    #[test]
    fn test_syscall_sampler_creation() {
        let sampler = SyscallSampler::new();
        assert!(sampler.change_count(1234).is_none());
    }

    /// Test sampling the current process.
    #[test]
    fn test_syscall_rate() {
        let sampler = SyscallSampler::new();
        let pid = std::process::id();

        // Take first sample
        let sample1 = sampler.sample(pid);
        assert!(sample1.is_ok(), "Failed to sample: {:?}", sample1.err());

        // Initial sample should have 0 changes
        if let Ok(s1) = sample1 {
            assert_eq!(s1.change_count, 0);
        }

        // Do some syscalls
        let _ = std::fs::metadata("/proc/self/stat");
        let _ = std::fs::metadata("/proc/self/status");
        let _ = std::fs::read_to_string("/proc/self/comm");

        // Take more samples - we may or may not observe changes depending on timing
        let _ = sampler.sample(pid);
        let _ = sampler.sample(pid);
        let sample_n = sampler.sample(pid);

        assert!(sample_n.is_ok(), "Failed to sample: {:?}", sample_n.err());

        // Change count should exist after sampling
        if let Ok(sn) = sample_n {
            // We can't guarantee syscall changes are observed due to timing,
            // but the count should be available (u64 is always non-negative)
            let _count = sn.change_count; // Just verify it exists
        }
    }

    #[test]
    fn test_syscall_sampler_reset() {
        let sampler = SyscallSampler::new();
        let pid = std::process::id();

        // Sample the process
        let _ = sampler.sample(pid);
        assert!(sampler.change_count(pid).is_some());

        // Reset
        sampler.reset(pid);
        assert!(sampler.change_count(pid).is_none());
    }

    #[test]
    fn test_syscall_sampler_reset_all() {
        let sampler = SyscallSampler::new();
        let pid = std::process::id();

        // Sample the process
        let _ = sampler.sample(pid);
        assert!(sampler.change_count(pid).is_some());

        // Reset all
        sampler.reset_all();
        assert!(sampler.change_count(pid).is_none());
    }

    #[test]
    fn test_syscall_sampler_nonexistent_process() {
        let sampler = SyscallSampler::new();
        let result = sampler.sample(u32::MAX - 1);
        assert!(matches!(
            result,
            Err(SyscallSampleError::ProcessNotFound(_))
        ));
    }

    /// A `SyscallSampleError` displays as what went wrong, with the detail it
    /// carries, so a logged sampling failure explains itself: the parse error
    /// for an empty `/proc/<pid>/syscall` names the pid and the cause.
    #[test]
    fn a_syscall_sampling_error_displays_its_cause() {
        let empty = parse_syscall_content("", 7).expect_err("empty content is an error");
        assert_eq!(
            empty.to_string(),
            "parse error: pid 7: empty syscall content"
        );
        assert_eq!(
            SyscallSampleError::ProcessNotFound(7).to_string(),
            "process 7 not found"
        );
        assert_eq!(
            SyscallSampleError::PermissionDenied("no access".into()).to_string(),
            "permission denied: no access"
        );
        assert_eq!(
            SyscallSampleError::IoError("interrupted".into()).to_string(),
            "I/O error: interrupted"
        );
    }

    /// `SyscallSample::is_in_syscall` "Returns true if the process is
    /// currently in a syscall": a process blocked in syscall 202 (`futex` on
    /// x86_64) is in one, and is not running in user space.
    #[test]
    fn a_process_blocked_in_a_syscall_is_in_a_syscall() {
        let state = parse_syscall_content("202 0x7f0000 0x80 0x0 0x0 0x0 0x0 0x0 0x0", 7)
            .expect("parse a process blocked in futex");
        let sample = SyscallSample::new(state);
        assert!(sample.is_in_syscall(), "{sample:?} is in a syscall");
        assert!(
            !sample.is_running(),
            "{sample:?} is not running in user space"
        );
    }
}
