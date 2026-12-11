// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for pidfd operations.
//!
//! This module defines the [`PidFdError`] enum which represents all possible
//! error conditions when working with pidfd syscalls.

use std::fmt;

/// Errors that can occur during pidfd operations.
///
/// These errors map to the underlying syscall errors returned by `pidfd_open()`,
/// `pidfd_send_signal()`, and related operations. The error variants are designed
/// to be actionable: callers can make decisions based on the specific error type.
///
/// # Error Handling Strategies
///
/// | Error             | Typical Action                              |
/// | ----------------- | ------------------------------------------- |
/// | `NotSupported`    | Fall back to traditional `kill()` syscall   |
/// | `ProcessNotFound` | The process has already exited, no action   |
/// | `PermissionDenied`| Escalate privileges or skip this process    |
/// | `InvalidPid`      | Programming error, check PID validation     |
/// | `IoError`         | Log and retry, or treat as fatal            |
///
/// # Example
///
/// ```ignore
/// use ah_proc_contain::linux::pidfd::{PidFd, PidFdError};
///
/// fn signal_process(pid: u32) {
///     match PidFd::open(pid) {
///         Ok(pidfd) => {
///             if let Err(e) = pidfd.send_signal(libc::SIGTERM) {
///                 match e {
///                     PidFdError::ProcessNotFound => {
///                         println!("Process already exited");
///                     }
///                     PidFdError::PermissionDenied => {
///                         eprintln!("Cannot signal process: permission denied");
///                     }
///                     _ => {
///                         eprintln!("Failed to signal process: {}", e);
///                     }
///                 }
///             }
///         }
///         Err(PidFdError::NotSupported) => {
///             // Fall back to kill()
///             unsafe { libc::kill(pid as i32, libc::SIGTERM) };
///         }
///         Err(e) => {
///             eprintln!("Failed to open pidfd: {}", e);
///         }
///     }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PidFdError {
    /// The kernel doesn't support pidfd syscalls.
    ///
    /// This error is returned when `pidfd_open()` fails with `ENOSYS`,
    /// indicating that the syscall doesn't exist on this kernel. This
    /// typically means the kernel is older than version 5.3.
    ///
    /// When this error occurs, callers should fall back to the traditional
    /// `kill()` syscall for process signaling, accepting the inherent
    /// PID reuse race condition.
    NotSupported,

    /// The specified process doesn't exist.
    ///
    /// This error is returned when:
    /// - `pidfd_open()` fails with `ESRCH` because the PID doesn't exist
    /// - `pidfd_send_signal()` fails with `ESRCH` because the process has
    ///   exited since the pidfd was opened
    ///
    /// Unlike the traditional `kill()` syscall, receiving this error from
    /// `pidfd_send_signal()` is race-free: it definitely means the original
    /// process exited, not that the PID was reused by another process.
    ProcessNotFound,

    /// Permission was denied for the operation.
    ///
    /// This error is returned when the calling process lacks sufficient
    /// privileges to:
    /// - Open a pidfd for another user's process (typically requires same
    ///   UID, `CAP_SYS_PTRACE`, or being the parent process)
    /// - Send a signal to the target process
    ///
    /// The specific capability requirements depend on the kernel version
    /// and the relationship between the calling and target processes.
    PermissionDenied,

    /// The specified PID is invalid.
    ///
    /// This error is returned when the PID value is not valid:
    /// - PID is 0 (which would refer to the calling process's group)
    /// - PID is negative
    /// - PID exceeds the maximum PID value (`/proc/sys/kernel/pid_max`)
    ///
    /// This is typically a programming error and indicates that PID
    /// validation should be added earlier in the call chain.
    InvalidPid,

    /// An I/O error occurred during the operation.
    ///
    /// This variant contains the error message as a string. We store the
    /// message rather than the raw `std::io::Error` because `std::io::Error`
    /// doesn't implement `Clone`, `PartialEq`, or `Eq`.
    ///
    /// Common causes include:
    /// - System resource exhaustion (too many open file descriptors)
    /// - Memory allocation failures
    /// - Kernel bugs or unexpected behavior
    IoError(String),
}

impl fmt::Display for PidFdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PidFdError::NotSupported => {
                write!(f, "pidfd syscalls not supported on this kernel")
            }
            PidFdError::ProcessNotFound => {
                write!(f, "process not found (ESRCH)")
            }
            PidFdError::PermissionDenied => {
                write!(f, "permission denied to access process (EPERM)")
            }
            PidFdError::InvalidPid => {
                write!(f, "invalid process ID")
            }
            PidFdError::IoError(msg) => {
                write!(f, "I/O error: {}", msg)
            }
        }
    }
}

impl std::error::Error for PidFdError {}

impl From<std::io::Error> for PidFdError {
    fn from(err: std::io::Error) -> Self {
        // Check for specific error kinds we handle specially
        match err.raw_os_error() {
            Some(libc::ENOSYS) => PidFdError::NotSupported,
            Some(libc::ESRCH) => PidFdError::ProcessNotFound,
            Some(libc::EPERM) | Some(libc::EACCES) => PidFdError::PermissionDenied,
            Some(libc::EINVAL) => PidFdError::InvalidPid,
            _ => PidFdError::IoError(err.to_string()),
        }
    }
}

impl PidFdError {
    /// Create a `PidFdError` from a raw errno value.
    ///
    /// This function maps common errno values to their corresponding
    /// `PidFdError` variants:
    ///
    /// | errno   | PidFdError variant  |
    /// | ------- | ------------------- |
    /// | ENOSYS  | `NotSupported`      |
    /// | ESRCH   | `ProcessNotFound`   |
    /// | EPERM   | `PermissionDenied`  |
    /// | EACCES  | `PermissionDenied`  |
    /// | EINVAL  | `InvalidPid`        |
    /// | other   | `IoError`           |
    ///
    /// # Arguments
    ///
    /// * `errno` - The raw errno value from a failed syscall
    ///
    /// # Returns
    ///
    /// The corresponding `PidFdError` variant.
    pub fn from_errno(errno: i32) -> Self {
        match errno {
            libc::ENOSYS => PidFdError::NotSupported,
            libc::ESRCH => PidFdError::ProcessNotFound,
            libc::EPERM | libc::EACCES => PidFdError::PermissionDenied,
            libc::EINVAL => PidFdError::InvalidPid,
            _ => PidFdError::IoError(std::io::Error::from_raw_os_error(errno).to_string()),
        }
    }

    /// Create a `PidFdError` from the last OS error.
    ///
    /// This is a convenience function that retrieves the current thread's
    /// errno value and converts it to a `PidFdError`.
    ///
    /// # Safety
    ///
    /// This function should be called immediately after a syscall failure,
    /// before any other system calls are made, to ensure the errno value
    /// is still valid.
    pub fn from_last_os_error() -> Self {
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(errno) => Self::from_errno(errno),
            None => PidFdError::IoError(err.to_string()),
        }
    }

    /// Check if this error indicates the process no longer exists.
    ///
    /// This is useful for cleanup code that should ignore already-exited
    /// processes.
    ///
    /// # Returns
    ///
    /// Returns `true` if the error is `ProcessNotFound`, `false` otherwise.
    #[must_use]
    pub const fn is_process_gone(&self) -> bool {
        matches!(self, PidFdError::ProcessNotFound)
    }

    /// Check if this error indicates pidfd is not available.
    ///
    /// This is useful for deciding whether to fall back to traditional
    /// `kill()` syscalls.
    ///
    /// # Returns
    ///
    /// Returns `true` if the error is `NotSupported`, `false` otherwise.
    #[must_use]
    pub const fn should_fallback(&self) -> bool {
        matches!(self, PidFdError::NotSupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test Display formatting for all error variants.
    #[test]
    fn test_error_display() {
        let test_cases = [
            (
                PidFdError::NotSupported,
                "pidfd syscalls not supported on this kernel",
            ),
            (PidFdError::ProcessNotFound, "process not found (ESRCH)"),
            (
                PidFdError::PermissionDenied,
                "permission denied to access process (EPERM)",
            ),
            (PidFdError::InvalidPid, "invalid process ID"),
        ];

        for (error, expected) in test_cases {
            assert_eq!(
                error.to_string(),
                expected,
                "Unexpected display for {:?}",
                error
            );
        }

        // IoError includes the underlying error message
        let pidfd_err = PidFdError::IoError("test error".to_string());
        assert!(pidfd_err.to_string().contains("test error"));
    }

    /// Test from_errno conversion for common errno values.
    #[test]
    fn test_from_errno() {
        assert_eq!(
            PidFdError::from_errno(libc::ENOSYS),
            PidFdError::NotSupported
        );
        assert_eq!(
            PidFdError::from_errno(libc::ESRCH),
            PidFdError::ProcessNotFound
        );
        assert_eq!(
            PidFdError::from_errno(libc::EPERM),
            PidFdError::PermissionDenied
        );
        assert_eq!(
            PidFdError::from_errno(libc::EACCES),
            PidFdError::PermissionDenied
        );
        assert_eq!(PidFdError::from_errno(libc::EINVAL), PidFdError::InvalidPid);

        // Unknown errno should become IoError
        let io_error = PidFdError::from_errno(libc::ENOMEM);
        assert!(
            matches!(io_error, PidFdError::IoError(_)),
            "Unknown errno should become IoError"
        );
    }

    /// Test error equality.
    #[test]
    fn test_error_equality() {
        assert_eq!(PidFdError::NotSupported, PidFdError::NotSupported);
        assert_eq!(PidFdError::ProcessNotFound, PidFdError::ProcessNotFound);
        assert_ne!(PidFdError::NotSupported, PidFdError::ProcessNotFound);

        // IoError equality is based on the message string
        assert_eq!(
            PidFdError::IoError("test".to_string()),
            PidFdError::IoError("test".to_string())
        );
        assert_ne!(
            PidFdError::IoError("test1".to_string()),
            PidFdError::IoError("test2".to_string())
        );
    }

    /// Test is_process_gone helper.
    #[test]
    fn test_is_process_gone() {
        assert!(PidFdError::ProcessNotFound.is_process_gone());
        assert!(!PidFdError::NotSupported.is_process_gone());
        assert!(!PidFdError::PermissionDenied.is_process_gone());
        assert!(!PidFdError::InvalidPid.is_process_gone());
    }

    /// Test should_fallback helper.
    #[test]
    fn test_should_fallback() {
        assert!(PidFdError::NotSupported.should_fallback());
        assert!(!PidFdError::ProcessNotFound.should_fallback());
        assert!(!PidFdError::PermissionDenied.should_fallback());
        assert!(!PidFdError::InvalidPid.should_fallback());
    }

    /// Test Debug formatting.
    #[test]
    fn test_error_debug() {
        let err = PidFdError::NotSupported;
        let debug_str = format!("{:?}", err);
        assert!(debug_str.contains("NotSupported"));

        let err = PidFdError::ProcessNotFound;
        let debug_str = format!("{:?}", err);
        assert!(debug_str.contains("ProcessNotFound"));
    }

    /// Test Clone implementation.
    #[test]
    fn test_error_clone() {
        let original = PidFdError::ProcessNotFound;
        let cloned = original.clone();
        assert_eq!(original, cloned);

        // Also test IoError cloning
        let original = PidFdError::IoError("test message".to_string());
        let cloned = original.clone();
        assert_eq!(original, cloned);
    }

    /// Test From<std::io::Error> implementation.
    #[test]
    fn test_from_io_error() {
        // ENOSYS -> NotSupported
        let io_err = std::io::Error::from_raw_os_error(libc::ENOSYS);
        assert_eq!(PidFdError::from(io_err), PidFdError::NotSupported);

        // ESRCH -> ProcessNotFound
        let io_err = std::io::Error::from_raw_os_error(libc::ESRCH);
        assert_eq!(PidFdError::from(io_err), PidFdError::ProcessNotFound);

        // Other errors -> IoError with message
        let io_err = std::io::Error::other("custom error");
        let pidfd_err = PidFdError::from(io_err);
        assert!(matches!(pidfd_err, PidFdError::IoError(msg) if msg.contains("custom error")));
    }

    /// An `std::io::Error` carrying an errno maps by the table
    /// [`PidFdError::from_errno`] documents, every row of it: the permission
    /// errors and EINVAL too, not only the errors a pidfd call returns most.
    #[test]
    fn an_io_error_maps_by_the_errno_table() {
        let table = [
            (libc::ENOSYS, PidFdError::NotSupported),
            (libc::ESRCH, PidFdError::ProcessNotFound),
            (libc::EPERM, PidFdError::PermissionDenied),
            (libc::EACCES, PidFdError::PermissionDenied),
            (libc::EINVAL, PidFdError::InvalidPid),
        ];
        for (errno, expected) in table {
            assert_eq!(
                PidFdError::from(std::io::Error::from_raw_os_error(errno)),
                expected,
                "errno {errno} through From<std::io::Error>"
            );
            assert_eq!(
                PidFdError::from_errno(errno),
                expected,
                "errno {errno} through from_errno"
            );
        }
        // Any other errno is an I/O error that keeps the system's message.
        let other = PidFdError::from(std::io::Error::from_raw_os_error(libc::EBADF));
        assert_eq!(
            other,
            PidFdError::IoError(std::io::Error::from_raw_os_error(libc::EBADF).to_string())
        );
        assert_eq!(PidFdError::from_errno(libc::EBADF), other);
    }
}
