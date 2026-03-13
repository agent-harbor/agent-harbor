// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for hang diagnosis operations.
//!
//! This module defines the error types that can occur during process
//! classification and hang diagnosis. These errors are designed to be
//! informative for both programmatic handling and human debugging.

use thiserror::Error;

/// Errors that can occur during hang diagnosis operations.
///
/// These error variants cover the range of issues that may arise when
/// attempting to classify why a process is blocked or unresponsive.
///
/// # Error Handling Strategy
///
/// - **ProcessNotFound**: The target process has exited; no further action needed.
/// - **PermissionDenied**: Retry with elevated privileges or skip this process.
/// - **Timeout**: Return partial results if available; escalate to higher diagnostic level.
/// - **InspectionError**: Log and retry; may indicate transient conditions.
/// - **UnsupportedPlatform**: Gracefully degrade or use alternative methods.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum DiagError {
    /// The specified process was not found.
    ///
    /// This typically indicates that the process with the given PID
    /// has already terminated or never existed.
    #[error("process not found: {0}")]
    ProcessNotFound(u32),

    /// Permission was denied when attempting to diagnose the process.
    ///
    /// This can occur when the diagnosing process does not have
    /// sufficient privileges to inspect the target process.
    ///
    /// # Common Causes
    /// - Target process owned by different user
    /// - ptrace restrictions (e.g., Yama security module)
    /// - Container security policies
    #[error("permission denied: {0}")]
    PermissionDenied(String),

    /// The diagnostic operation exceeded its time budget.
    ///
    /// Each diagnostic level has a time budget (L0: 200ms, L1: 1s, etc.).
    /// When the budget is exceeded, partial results may be available
    /// and the caller should decide whether to escalate to a longer budget.
    #[error("timeout exceeded")]
    Timeout,

    /// An error occurred during process inspection.
    ///
    /// This wraps errors from the underlying process inspection layer,
    /// such as failures reading from `/proc` or calling system APIs.
    #[error("inspection error: {0}")]
    InspectionError(String),

    /// The current platform is not supported for hang diagnosis.
    ///
    /// This error is returned when attempting to use hang diagnosis
    /// features on a platform that does not have a native implementation.
    #[error("unsupported platform")]
    UnsupportedPlatform,
}

impl DiagError {
    /// Creates an inspection error from a string message.
    ///
    /// This is a convenience method for creating inspection errors
    /// with descriptive messages.
    pub fn inspection(msg: impl Into<String>) -> Self {
        DiagError::InspectionError(msg.into())
    }

    /// Creates a permission denied error from a string message.
    ///
    /// This is a convenience method for creating permission errors
    /// with descriptive messages.
    pub fn permission(msg: impl Into<String>) -> Self {
        DiagError::PermissionDenied(msg.into())
    }

    /// Returns whether this error is retryable.
    ///
    /// Some errors (like timeouts) may succeed on retry, while others
    /// (like process not found) are permanent.
    pub fn is_retryable(&self) -> bool {
        match self {
            DiagError::ProcessNotFound(_) => false,  // Process is gone
            DiagError::PermissionDenied(_) => false, // Won't change without privilege escalation
            DiagError::Timeout => true,              // May succeed with more time
            DiagError::InspectionError(_) => true,   // May be transient
            DiagError::UnsupportedPlatform => false, // Platform won't change
        }
    }

    /// Returns whether this error indicates the process is no longer available.
    ///
    /// When true, no further diagnosis should be attempted for this process.
    pub fn process_unavailable(&self) -> bool {
        matches!(self, DiagError::ProcessNotFound(_))
    }
}

/// Conversion from ah_proc_inspect::InspectError to DiagError.
///
/// This allows seamless integration with the process inspection layer,
/// automatically converting inspection errors into diagnosis errors.
impl From<ah_proc_inspect::InspectError> for DiagError {
    fn from(err: ah_proc_inspect::InspectError) -> Self {
        match err {
            ah_proc_inspect::InspectError::ProcessNotFound(pid) => DiagError::ProcessNotFound(pid),
            ah_proc_inspect::InspectError::PermissionDenied(msg) => {
                DiagError::PermissionDenied(msg)
            }
            ah_proc_inspect::InspectError::ProcessExited(pid) => DiagError::ProcessNotFound(pid),
            ah_proc_inspect::InspectError::UnsupportedPlatform => DiagError::UnsupportedPlatform,
            err => DiagError::InspectionError(err.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_display() {
        // Test that error messages are formatted correctly
        let err = DiagError::ProcessNotFound(1234);
        assert_eq!(err.to_string(), "process not found: 1234");

        let err = DiagError::PermissionDenied("cannot ptrace".to_string());
        assert_eq!(err.to_string(), "permission denied: cannot ptrace");

        let err = DiagError::Timeout;
        assert_eq!(err.to_string(), "timeout exceeded");

        let err = DiagError::InspectionError("read failed".to_string());
        assert_eq!(err.to_string(), "inspection error: read failed");

        let err = DiagError::UnsupportedPlatform;
        assert_eq!(err.to_string(), "unsupported platform");
    }

    #[test]
    fn test_error_equality() {
        assert_eq!(
            DiagError::ProcessNotFound(123),
            DiagError::ProcessNotFound(123)
        );
        assert_ne!(
            DiagError::ProcessNotFound(123),
            DiagError::ProcessNotFound(456)
        );
        assert_eq!(DiagError::Timeout, DiagError::Timeout);
    }

    #[test]
    fn test_convenience_constructors() {
        let err = DiagError::inspection("test error");
        assert!(matches!(err, DiagError::InspectionError(_)));

        let err = DiagError::permission("access denied");
        assert!(matches!(err, DiagError::PermissionDenied(_)));
    }

    #[test]
    fn test_retryable() {
        // Retryable errors
        assert!(DiagError::Timeout.is_retryable());
        assert!(DiagError::InspectionError("test".to_string()).is_retryable());

        // Non-retryable errors
        assert!(!DiagError::ProcessNotFound(123).is_retryable());
        assert!(!DiagError::PermissionDenied("test".to_string()).is_retryable());
        assert!(!DiagError::UnsupportedPlatform.is_retryable());
    }

    #[test]
    fn test_process_unavailable() {
        assert!(DiagError::ProcessNotFound(123).process_unavailable());
        assert!(!DiagError::Timeout.process_unavailable());
        assert!(!DiagError::PermissionDenied("test".to_string()).process_unavailable());
    }

    #[test]
    fn test_from_inspect_error() {
        use ah_proc_inspect::InspectError;

        // ProcessNotFound maps directly
        let inspect_err = InspectError::ProcessNotFound(100);
        let diag_err: DiagError = inspect_err.into();
        assert_eq!(diag_err, DiagError::ProcessNotFound(100));

        // PermissionDenied maps directly
        let inspect_err = InspectError::PermissionDenied("no access".to_string());
        let diag_err: DiagError = inspect_err.into();
        assert_eq!(
            diag_err,
            DiagError::PermissionDenied("no access".to_string())
        );

        // ProcessExited maps to ProcessNotFound
        let inspect_err = InspectError::ProcessExited(200);
        let diag_err: DiagError = inspect_err.into();
        assert_eq!(diag_err, DiagError::ProcessNotFound(200));

        // UnsupportedPlatform maps directly
        let inspect_err = InspectError::UnsupportedPlatform;
        let diag_err: DiagError = inspect_err.into();
        assert_eq!(diag_err, DiagError::UnsupportedPlatform);

        // Other errors map to InspectionError
        let inspect_err = InspectError::IoError("read failed".to_string());
        let diag_err: DiagError = inspect_err.into();
        assert!(matches!(diag_err, DiagError::InspectionError(_)));
    }
}
