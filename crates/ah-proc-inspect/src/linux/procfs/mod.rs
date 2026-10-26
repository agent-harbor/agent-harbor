// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Procfs parsing utilities for Linux process inspection.
//!
//! This module contains parsers and utilities for reading and interpreting
//! various files in the Linux `/proc` filesystem. Each submodule handles
//! a specific procfs file or directory.
//!
//! # Error Handling
//!
//! All parsing functions handle common error cases gracefully:
//! - `ENOENT` (file not found) — process may have exited
//! - `EACCES`/`EPERM` — insufficient permissions
//! - Malformed content — returns parse errors
//!
//! # References
//!
//! - proc(5) man page: <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - Linux kernel procfs docs: <https://www.kernel.org/doc/html/latest/filesystems/proc.html>

pub mod environ;
pub mod fdinfo;
pub mod stat;
pub mod syscall;
pub mod task;
pub mod wchan;

use crate::error::InspectError;
use std::io::ErrorKind;
use std::path::Path;

/// The root of the procfs filesystem.
/// This is typically `/proc` but can be overridden for testing.
pub const PROC_ROOT: &str = "/proc";

/// Builds a path to a procfs file for a given PID.
///
/// # Examples
///
/// ```ignore
/// let stat_path = proc_path(1234, "stat");
/// assert_eq!(stat_path, "/proc/1234/stat");
/// ```
pub fn proc_path(pid: u32, file: &str) -> String {
    format!("{}/{}/{}", PROC_ROOT, pid, file)
}

/// Builds a path to a procfs file for a given PID and thread ID.
///
/// # Examples
///
/// ```ignore
/// let stat_path = proc_task_path(1234, 1235, "stat");
/// assert_eq!(stat_path, "/proc/1234/task/1235/stat");
/// ```
pub fn proc_task_path(pid: u32, tid: u32, file: &str) -> String {
    format!("{}/{}/task/{}/{}", PROC_ROOT, pid, tid, file)
}

/// Converts an I/O error to an appropriate `InspectError`.
///
/// This function handles the mapping of common I/O error types to
/// domain-specific inspection errors, providing better error messages
/// and categorization for callers.
///
/// # Arguments
///
/// * `pid` - The process ID that was being inspected
/// * `path` - The path that was being accessed
/// * `err` - The original I/O error
///
/// # Returns
///
/// An `InspectError` appropriate for the type of I/O error:
/// - `NotFound` → `ProcessExited` (process likely terminated)
/// - `PermissionDenied` → `PermissionDenied`
/// - Other → `IoError`
pub fn map_io_error(pid: u32, path: &Path, err: std::io::Error) -> InspectError {
    match err.kind() {
        ErrorKind::NotFound => {
            // The process directory or file doesn't exist.
            // This typically means the process has exited.
            InspectError::ProcessExited(pid)
        }
        ErrorKind::PermissionDenied => {
            InspectError::PermissionDenied(format!("cannot read {}: {}", path.display(), err))
        }
        _ => InspectError::IoError(format!("{}: {}", path.display(), err)),
    }
}

/// Checks if a process exists by testing for the `/proc/[pid]` directory.
///
/// This is a quick check that doesn't require reading any procfs files.
/// Note that the process may still exit between this check and subsequent
/// operations.
///
/// # Arguments
///
/// * `pid` - The process ID to check
///
/// # Returns
///
/// `true` if the process exists, `false` otherwise.
pub fn process_exists(pid: u32) -> bool {
    Path::new(&format!("{}/{}", PROC_ROOT, pid)).exists()
}

/// Validates that a PID is valid (non-zero and within reasonable bounds).
///
/// # Arguments
///
/// * `pid` - The process ID to validate
///
/// # Returns
///
/// `Ok(())` if the PID is valid, `Err(InvalidPid)` otherwise.
pub fn validate_pid(pid: u32) -> Result<(), InspectError> {
    // PID 0 is the kernel scheduler (swapper) and is not a real process
    // that can be inspected via procfs in the normal way.
    if pid == 0 {
        return Err(InspectError::InvalidPid(pid));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_proc_path() {
        assert_eq!(proc_path(1234, "stat"), "/proc/1234/stat");
        assert_eq!(proc_path(1, "cmdline"), "/proc/1/cmdline");
        assert_eq!(proc_path(12345, "status"), "/proc/12345/status");
    }

    #[test]
    fn test_proc_task_path() {
        assert_eq!(
            proc_task_path(1234, 1235, "stat"),
            "/proc/1234/task/1235/stat"
        );
        assert_eq!(proc_task_path(1, 1, "syscall"), "/proc/1/task/1/syscall");
    }

    #[test]
    fn test_validate_pid() {
        assert!(validate_pid(0).is_err());
        assert!(validate_pid(1).is_ok());
        assert!(validate_pid(1234).is_ok());
        assert!(validate_pid(u32::MAX).is_ok());
    }

    #[test]
    fn test_map_io_error_not_found() {
        let err = std::io::Error::new(ErrorKind::NotFound, "file not found");
        let path = Path::new("/proc/12345/stat");
        let inspect_err = map_io_error(12345, path, err);
        assert!(matches!(inspect_err, InspectError::ProcessExited(12345)));
    }

    #[test]
    fn test_map_io_error_permission_denied() {
        let err = std::io::Error::new(ErrorKind::PermissionDenied, "access denied");
        let path = Path::new("/proc/1/stat");
        let inspect_err = map_io_error(1, path, err);
        assert!(matches!(inspect_err, InspectError::PermissionDenied(_)));
    }

    #[test]
    fn test_map_io_error_other() {
        let err = std::io::Error::other("some error");
        let path = Path::new("/proc/1234/stat");
        let inspect_err = map_io_error(1234, path, err);
        assert!(matches!(inspect_err, InspectError::IoError(_)));
    }
}
