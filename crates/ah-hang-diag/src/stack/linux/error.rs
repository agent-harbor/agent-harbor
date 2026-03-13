// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for Linux stack sampling operations.
//!
//! This module defines the [`StackSampleError`] enum which covers all
//! error conditions that may occur during stack trace collection from
//! the Linux `/proc` filesystem.
//!
//! # Error Categories
//!
//! Stack sampling can fail for several reasons:
//!
//! - **Process lifecycle**: The process may have exited before or during sampling
//! - **Permissions**: Kernel restrictions may prevent reading `/proc/<pid>/stack`
//! - **Parsing**: The `/proc` file format may differ from expected
//! - **I/O**: General filesystem errors
//!
//! # Kernel Requirements
//!
//! Reading `/proc/<pid>/stack` requires `CAP_SYS_PTRACE` capability or the
//! process must have the same UID as the target. The `kernel.yama.ptrace_scope`
//! sysctl also affects access permissions.
//!
//! # References
//!
//! - `/proc/<pid>/stack`: <https://man7.org/linux/man-pages/man5/proc.5.html>
//! - ptrace access checking: <https://www.kernel.org/doc/Documentation/security/Yama.txt>

use std::fmt;

/// Errors that can occur during stack sampling operations.
///
/// These errors cover the range of issues that may arise when
/// attempting to read and parse kernel stack traces for a process.
///
/// # Error Handling Strategy
///
/// - **ProcessNotFound**: The target process has exited; no further action needed.
/// - **PermissionDenied**: Retry with elevated privileges or skip this process.
/// - **ParseError**: Log for debugging; may indicate kernel version differences.
/// - **IoError**: Log and retry; may indicate transient conditions.
///
/// # Example
///
/// ```
/// use ah_hang_diag::stack::linux::StackSampleError;
///
/// fn handle_error(err: StackSampleError) {
///     match err {
///         StackSampleError::ProcessNotFound => {
///             // Process exited, nothing to do
///         }
///         StackSampleError::PermissionDenied => {
///             // Need elevated privileges
///         }
///         StackSampleError::ParseError(msg) => {
///             // Log parsing issue for debugging
///         }
///         StackSampleError::IoError(msg) => {
///             // May be transient, consider retry
///         }
///     }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StackSampleError {
    /// The specified process was not found.
    ///
    /// This typically indicates that the process with the given PID
    /// has already terminated or never existed. On Linux, this maps
    /// to ESRCH (No such process).
    ProcessNotFound,

    /// Permission was denied when attempting to read the process stack.
    ///
    /// This can occur when:
    /// - The sampling process doesn't have `CAP_SYS_PTRACE` capability
    /// - The kernel's `ptrace_scope` setting restricts access
    /// - Security modules (e.g., SELinux, AppArmor) block access
    /// - Container isolation prevents inspection
    ///
    /// On Linux, this typically maps to EACCES or EPERM.
    PermissionDenied,

    /// Failed to parse stack trace data.
    ///
    /// This can occur when:
    /// - The format of `/proc/<pid>/stack` differs from expected
    /// - The kernel version uses a different output format
    /// - The stack trace data is truncated or malformed
    ///
    /// The string contains details about what parsing failed.
    ParseError(String),

    /// An I/O error occurred during stack sampling.
    ///
    /// This wraps system errors that occur when reading from `/proc`
    /// that don't fall into the more specific error categories.
    ///
    /// The string contains the error message from the underlying I/O operation.
    IoError(String),
}

impl StackSampleError {
    /// Creates an I/O error from a string message.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::linux::StackSampleError;
    ///
    /// let err = StackSampleError::io("failed to read file");
    /// assert!(matches!(err, StackSampleError::IoError(_)));
    /// ```
    pub fn io(msg: impl Into<String>) -> Self {
        StackSampleError::IoError(msg.into())
    }

    /// Creates a parse error from a string message.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::linux::StackSampleError;
    ///
    /// let err = StackSampleError::parse("invalid frame format");
    /// assert!(matches!(err, StackSampleError::ParseError(_)));
    /// ```
    pub fn parse(msg: impl Into<String>) -> Self {
        StackSampleError::ParseError(msg.into())
    }

    /// Returns whether this error is retryable.
    ///
    /// Some errors (like I/O errors) may succeed on retry, while others
    /// (like process not found) are permanent.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::linux::StackSampleError;
    ///
    /// assert!(!StackSampleError::ProcessNotFound.is_retryable());
    /// assert!(StackSampleError::io("transient").is_retryable());
    /// ```
    pub fn is_retryable(&self) -> bool {
        match self {
            StackSampleError::ProcessNotFound => false, // Process is gone
            StackSampleError::PermissionDenied => false, // Won't change without privilege escalation
            StackSampleError::ParseError(_) => false,    // Unlikely to change on retry
            StackSampleError::IoError(_) => true,        // May be transient
        }
    }

    /// Returns whether this error indicates the process is no longer available.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::linux::StackSampleError;
    ///
    /// assert!(StackSampleError::ProcessNotFound.process_unavailable());
    /// assert!(!StackSampleError::PermissionDenied.process_unavailable());
    /// ```
    pub fn process_unavailable(&self) -> bool {
        matches!(self, StackSampleError::ProcessNotFound)
    }
}

impl fmt::Display for StackSampleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StackSampleError::ProcessNotFound => {
                write!(f, "process not found")
            }
            StackSampleError::PermissionDenied => {
                write!(f, "permission denied reading process stack")
            }
            StackSampleError::ParseError(msg) => {
                write!(f, "parse error: {}", msg)
            }
            StackSampleError::IoError(msg) => {
                write!(f, "I/O error: {}", msg)
            }
        }
    }
}

impl std::error::Error for StackSampleError {}

impl From<std::io::Error> for StackSampleError {
    fn from(err: std::io::Error) -> Self {
        match err.kind() {
            std::io::ErrorKind::NotFound => StackSampleError::ProcessNotFound,
            std::io::ErrorKind::PermissionDenied => StackSampleError::PermissionDenied,
            _ => StackSampleError::IoError(err.to_string()),
        }
    }
}

/// Conversion from the main DiagError type for interoperability.
impl From<crate::DiagError> for StackSampleError {
    fn from(err: crate::DiagError) -> Self {
        match err {
            crate::DiagError::ProcessNotFound(_) => StackSampleError::ProcessNotFound,
            crate::DiagError::PermissionDenied(_) => StackSampleError::PermissionDenied,
            crate::DiagError::Timeout => StackSampleError::IoError("timeout".to_string()),
            crate::DiagError::InspectionError(msg) => StackSampleError::IoError(msg),
            crate::DiagError::UnsupportedPlatform => {
                StackSampleError::IoError("unsupported platform".to_string())
            }
        }
    }
}

/// Conversion to the main DiagError type for interoperability.
impl From<StackSampleError> for crate::DiagError {
    fn from(err: StackSampleError) -> Self {
        match err {
            StackSampleError::ProcessNotFound => crate::DiagError::ProcessNotFound(0),
            StackSampleError::PermissionDenied => {
                crate::DiagError::PermissionDenied("stack sampling denied".to_string())
            }
            StackSampleError::ParseError(msg) => {
                crate::DiagError::InspectionError(format!("parse error: {}", msg))
            }
            StackSampleError::IoError(msg) => crate::DiagError::InspectionError(msg),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_display() {
        assert_eq!(
            StackSampleError::ProcessNotFound.to_string(),
            "process not found"
        );
        assert_eq!(
            StackSampleError::PermissionDenied.to_string(),
            "permission denied reading process stack"
        );
        assert_eq!(
            StackSampleError::parse("bad format").to_string(),
            "parse error: bad format"
        );
        assert_eq!(
            StackSampleError::io("read failed").to_string(),
            "I/O error: read failed"
        );
    }

    #[test]
    fn test_error_equality() {
        assert_eq!(
            StackSampleError::ProcessNotFound,
            StackSampleError::ProcessNotFound
        );
        assert_eq!(
            StackSampleError::PermissionDenied,
            StackSampleError::PermissionDenied
        );
        assert_eq!(
            StackSampleError::parse("msg"),
            StackSampleError::ParseError("msg".to_string())
        );
        assert_ne!(
            StackSampleError::ProcessNotFound,
            StackSampleError::PermissionDenied
        );
    }

    #[test]
    fn test_convenience_constructors() {
        let err = StackSampleError::io("test error");
        assert!(matches!(err, StackSampleError::IoError(_)));

        let err = StackSampleError::parse("parse failed");
        assert!(matches!(err, StackSampleError::ParseError(_)));
    }

    #[test]
    fn test_retryable() {
        // Retryable errors
        assert!(StackSampleError::io("transient").is_retryable());

        // Non-retryable errors
        assert!(!StackSampleError::ProcessNotFound.is_retryable());
        assert!(!StackSampleError::PermissionDenied.is_retryable());
        assert!(!StackSampleError::parse("bad").is_retryable());
    }

    #[test]
    fn test_process_unavailable() {
        assert!(StackSampleError::ProcessNotFound.process_unavailable());
        assert!(!StackSampleError::PermissionDenied.process_unavailable());
        assert!(!StackSampleError::io("error").process_unavailable());
        assert!(!StackSampleError::parse("error").process_unavailable());
    }

    #[test]
    fn test_from_io_error() {
        let not_found = std::io::Error::new(std::io::ErrorKind::NotFound, "gone");
        let err: StackSampleError = not_found.into();
        assert_eq!(err, StackSampleError::ProcessNotFound);

        let perm_denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        let err: StackSampleError = perm_denied.into();
        assert_eq!(err, StackSampleError::PermissionDenied);

        let other = std::io::Error::other("other error");
        let err: StackSampleError = other.into();
        assert!(matches!(err, StackSampleError::IoError(_)));
    }

    #[test]
    fn test_from_diag_error() {
        let diag_err = crate::DiagError::ProcessNotFound(123);
        let stack_err: StackSampleError = diag_err.into();
        assert_eq!(stack_err, StackSampleError::ProcessNotFound);

        let diag_err = crate::DiagError::PermissionDenied("denied".to_string());
        let stack_err: StackSampleError = diag_err.into();
        assert_eq!(stack_err, StackSampleError::PermissionDenied);

        let diag_err = crate::DiagError::Timeout;
        let stack_err: StackSampleError = diag_err.into();
        assert!(matches!(stack_err, StackSampleError::IoError(_)));
    }

    #[test]
    fn test_to_diag_error() {
        let stack_err = StackSampleError::ProcessNotFound;
        let diag_err: crate::DiagError = stack_err.into();
        assert!(matches!(diag_err, crate::DiagError::ProcessNotFound(_)));

        let stack_err = StackSampleError::PermissionDenied;
        let diag_err: crate::DiagError = stack_err.into();
        assert!(matches!(diag_err, crate::DiagError::PermissionDenied(_)));

        let stack_err = StackSampleError::parse("bad");
        let diag_err: crate::DiagError = stack_err.into();
        assert!(matches!(diag_err, crate::DiagError::InspectionError(_)));

        let stack_err = StackSampleError::io("io error");
        let diag_err: crate::DiagError = stack_err.into();
        assert!(matches!(diag_err, crate::DiagError::InspectionError(_)));
    }
}
