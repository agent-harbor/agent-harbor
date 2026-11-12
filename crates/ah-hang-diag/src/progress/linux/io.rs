// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! I/O bytes delta sampling from `/proc/[pid]/io`.
//!
//! This module provides functionality to sample I/O bytes (read and written)
//! from a process and calculate deltas between samples. It parses the
//! `read_bytes` and `write_bytes` fields from `/proc/[pid]/io`.
//!
//! # Permissions
//!
//! Reading `/proc/[pid]/io` requires either:
//! - Running as the same user as the target process
//! - Having `CAP_SYS_PTRACE` capability
//! - Being root
//!
//! If permission is denied, the sampler returns a zero sample rather than
//! an error, allowing graceful degradation when this metric is unavailable.
//!
//! # Format
//!
//! The `/proc/[pid]/io` file contains key-value pairs:
//!
//! ```text
//! rchar: <bytes>           - Total bytes read (including from page cache)
//! wchar: <bytes>           - Total bytes written (including buffered)
//! syscr: <count>           - Read syscalls count
//! syscw: <count>           - Write syscalls count
//! read_bytes: <bytes>      - Actual bytes read from storage
//! write_bytes: <bytes>     - Actual bytes written to storage
//! cancelled_write_bytes: <bytes> - Bytes written then cancelled
//! ```
//!
//! We use `read_bytes` and `write_bytes` as they represent actual storage I/O,
//! not just buffer operations. `rchar`/`wchar` would also count every pipe,
//! terminal and socket transfer, which the progress signal must not take for
//! file I/O. `write_bytes` is never charged for a file on tmpfs; those writes
//! are measured separately ([`super::tmpfs_writes`]).
//!
//! # References
//!
//! - proc(5) man page: <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - Documentation/filesystems/proc.rst in the Linux kernel source

#![deny(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;

/// Error type for I/O sampling operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IoSampleError {
    /// The process was not found (likely exited).
    ProcessNotFound(u32),
    /// Permission denied when reading process information.
    PermissionDenied(String),
    /// Failed to parse the io file.
    ParseError(String),
    /// I/O error reading the io file.
    IoError(String),
}

impl std::fmt::Display for IoSampleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IoSampleError::ProcessNotFound(pid) => write!(f, "process {} not found", pid),
            IoSampleError::PermissionDenied(msg) => write!(f, "permission denied: {}", msg),
            IoSampleError::ParseError(msg) => write!(f, "parse error: {}", msg),
            IoSampleError::IoError(msg) => write!(f, "I/O error: {}", msg),
        }
    }
}

impl std::error::Error for IoSampleError {}

/// A snapshot of I/O bytes for a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IoBytesSample {
    /// Total bytes read from storage.
    pub read_bytes: u64,
    /// Total bytes written to storage.
    pub write_bytes: u64,
    /// Combined total (read + write).
    pub total_bytes: u64,
}

impl IoBytesSample {
    /// Creates a new zero-valued sample.
    pub fn zero() -> Self {
        Self::default()
    }

    /// Calculates the delta between this sample and a previous sample.
    ///
    /// Returns a new sample containing the differences. Uses saturating
    /// subtraction to handle counter wraparound gracefully.
    pub fn delta_from(&self, previous: &IoBytesSample) -> IoBytesSample {
        IoBytesSample {
            read_bytes: self.read_bytes.saturating_sub(previous.read_bytes),
            write_bytes: self.write_bytes.saturating_sub(previous.write_bytes),
            total_bytes: self.total_bytes.saturating_sub(previous.total_bytes),
        }
    }

    /// Returns true if this sample shows no I/O activity.
    pub fn is_zero(&self) -> bool {
        self.total_bytes == 0
    }
}

/// I/O bytes sampler that reads from `/proc/[pid]/io`.
///
/// This sampler reads the read_bytes and write_bytes fields from the process
/// io file to track actual storage I/O performed by the process.
#[derive(Debug, Default, Clone)]
pub struct IoSampler;

impl IoSampler {
    /// Creates a new I/O sampler.
    pub fn new() -> Self {
        Self
    }

    /// Samples I/O bytes for the specified process.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to sample
    ///
    /// # Returns
    ///
    /// An `IoBytesSample` containing the current I/O bytes, or an error if the
    /// process cannot be sampled.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The process does not exist (`ProcessNotFound`)
    /// - Permission is denied (`PermissionDenied`)
    /// - The io file cannot be parsed (`ParseError`)
    /// - An I/O error occurs (`IoError`)
    pub fn sample(&self, pid: u32) -> Result<IoBytesSample, IoSampleError> {
        let path = format!("/proc/{}/io", pid);
        let path = Path::new(&path);

        let content = fs::read_to_string(path).map_err(|e| map_io_error(pid, path, e))?;

        parse_io_content(&content, pid)
    }

    /// Samples I/O bytes, returning a zero sample on permission denied.
    ///
    /// This is useful when you want to continue with partial metrics even
    /// when some processes restrict access to their I/O stats.
    ///
    /// # Arguments
    ///
    /// * `pid` - The process ID to sample
    ///
    /// # Returns
    ///
    /// An `IoBytesSample` containing the current I/O bytes, or a zero sample
    /// if permission is denied. Returns an error only for process not found
    /// or actual I/O errors.
    pub fn sample_or_zero(&self, pid: u32) -> Result<IoBytesSample, IoSampleError> {
        match self.sample(pid) {
            Ok(sample) => Ok(sample),
            Err(IoSampleError::PermissionDenied(_)) => Ok(IoBytesSample::zero()),
            Err(e) => Err(e),
        }
    }
}

/// Parses the content of `/proc/[pid]/io` to extract I/O bytes.
fn parse_io_content(content: &str, pid: u32) -> Result<IoBytesSample, IoSampleError> {
    let mut read_bytes: u64 = 0;
    let mut write_bytes: u64 = 0;
    let mut found_read = false;
    let mut found_write = false;

    for line in content.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("read_bytes:") {
            read_bytes = value.trim().parse().map_err(|e| {
                IoSampleError::ParseError(format!(
                    "pid {}: invalid read_bytes '{}': {}",
                    pid,
                    value.trim(),
                    e
                ))
            })?;
            found_read = true;
        } else if let Some(value) = line.strip_prefix("write_bytes:") {
            write_bytes = value.trim().parse().map_err(|e| {
                IoSampleError::ParseError(format!(
                    "pid {}: invalid write_bytes '{}': {}",
                    pid,
                    value.trim(),
                    e
                ))
            })?;
            found_write = true;
        }
    }

    // These fields should always be present in a valid io file
    if !found_read || !found_write {
        return Err(IoSampleError::ParseError(format!(
            "pid {}: missing read_bytes or write_bytes fields",
            pid
        )));
    }

    let total_bytes = read_bytes.saturating_add(write_bytes);

    Ok(IoBytesSample {
        read_bytes,
        write_bytes,
        total_bytes,
    })
}

/// Maps an I/O error to an `IoSampleError`.
fn map_io_error(pid: u32, path: &Path, err: std::io::Error) -> IoSampleError {
    match err.kind() {
        std::io::ErrorKind::NotFound => IoSampleError::ProcessNotFound(pid),
        std::io::ErrorKind::PermissionDenied => {
            IoSampleError::PermissionDenied(format!("cannot read {}: {}", path.display(), err))
        }
        _ => IoSampleError::IoError(format!("{}: {}", path.display(), err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE_IO: &str = r#"rchar: 12345678
wchar: 8765432
syscr: 1000
syscw: 500
read_bytes: 1048576
write_bytes: 524288
cancelled_write_bytes: 0
"#;

    #[test]
    fn test_io_bytes_sample_zero() {
        let sample = IoBytesSample::zero();
        assert_eq!(sample.read_bytes, 0);
        assert_eq!(sample.write_bytes, 0);
        assert_eq!(sample.total_bytes, 0);
        assert!(sample.is_zero());
    }

    #[test]
    fn test_io_bytes_sample_delta() {
        let prev = IoBytesSample {
            read_bytes: 1000,
            write_bytes: 500,
            total_bytes: 1500,
        };
        let curr = IoBytesSample {
            read_bytes: 2500,
            write_bytes: 1500,
            total_bytes: 4000,
        };

        let delta = curr.delta_from(&prev);
        assert_eq!(delta.read_bytes, 1500);
        assert_eq!(delta.write_bytes, 1000);
        assert_eq!(delta.total_bytes, 2500);
    }

    #[test]
    fn test_io_bytes_sample_delta_saturating() {
        // Test that delta doesn't underflow
        let prev = IoBytesSample {
            read_bytes: 2000,
            write_bytes: 1000,
            total_bytes: 3000,
        };
        let curr = IoBytesSample {
            read_bytes: 1000,
            write_bytes: 500,
            total_bytes: 1500,
        };

        let delta = curr.delta_from(&prev);
        assert_eq!(delta.read_bytes, 0);
        assert_eq!(delta.write_bytes, 0);
        assert_eq!(delta.total_bytes, 0);
    }

    #[test]
    fn test_parse_io_content() {
        let result = parse_io_content(EXAMPLE_IO, 1234);
        assert!(result.is_ok(), "Failed to parse: {:?}", result);

        if let Ok(sample) = result {
            assert_eq!(sample.read_bytes, 1048576);
            assert_eq!(sample.write_bytes, 524288);
            assert_eq!(sample.total_bytes, 1048576 + 524288);
        }
    }

    #[test]
    fn test_parse_io_content_missing_field() {
        let content = "rchar: 12345\nwchar: 6789\nread_bytes: 1000\n";
        let result = parse_io_content(content, 1234);
        assert!(result.is_err());
        assert!(matches!(result, Err(IoSampleError::ParseError(_))));
    }

    #[test]
    fn test_parse_io_content_invalid_value() {
        let content = "read_bytes: not_a_number\nwrite_bytes: 1000\n";
        let result = parse_io_content(content, 1234);
        assert!(result.is_err());
        assert!(matches!(result, Err(IoSampleError::ParseError(_))));
    }

    #[test]
    fn test_io_sampler_creation() {
        let _sampler = IoSampler::new();
    }

    /// Test sampling the current process.
    #[test]
    fn test_io_delta() {
        let sampler = IoSampler::new();
        let pid = std::process::id();

        // Take first sample - may fail due to permissions, that's OK
        let sample1 = match sampler.sample(pid) {
            Ok(s) => s,
            Err(IoSampleError::PermissionDenied(_)) => {
                // Skip test if we can't read our own I/O stats
                return;
            }
            Err(e) => panic!("Unexpected error: {:?}", e),
        };

        // Do some I/O work
        let temp_path = std::env::temp_dir().join(format!("io_test_{}", pid));
        let _ = std::fs::write(&temp_path, "test data for I/O sampling");
        let _ = std::fs::read(&temp_path);
        let _ = std::fs::remove_file(&temp_path);

        // Take second sample
        let sample2 = sampler.sample(pid);
        assert!(sample2.is_ok(), "Failed to sample: {:?}", sample2.err());

        // I/O bytes should have increased (or at least not decreased)
        if let Ok(s2) = sample2 {
            assert!(
                s2.total_bytes >= sample1.total_bytes,
                "I/O bytes should not decrease: {} vs {}",
                sample1.total_bytes,
                s2.total_bytes
            );
        }
    }

    #[test]
    fn test_io_sampler_nonexistent_process() {
        let sampler = IoSampler::new();
        // Use a very high PID that's unlikely to exist
        let result = sampler.sample(u32::MAX - 1);
        assert!(matches!(result, Err(IoSampleError::ProcessNotFound(_))));
    }

    #[test]
    fn test_io_sampler_sample_or_zero() {
        let sampler = IoSampler::new();
        let pid = std::process::id();

        // sample_or_zero should not return PermissionDenied
        let result = sampler.sample_or_zero(pid);
        // It should either succeed or fail with something other than PermissionDenied
        match result {
            Ok(_) => {} // Good
            Err(IoSampleError::PermissionDenied(_)) => {
                panic!("sample_or_zero should not return PermissionDenied");
            }
            Err(e) => {
                // Other errors are possible but unlikely for our own process
                panic!("Unexpected error for own process: {:?}", e);
            }
        }
    }
}
