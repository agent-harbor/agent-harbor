// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for process containment operations.
//!
//! This module defines platform-agnostic error variants that can occur
//! when creating, managing, and destroying process containers.

use thiserror::Error;

/// Errors that can occur during process containment operations.
///
/// These error variants are designed to be platform-agnostic, allowing
/// the same error handling code to work across Linux (cgroups), Windows
/// (Job Objects), and fallback (process groups) implementations.
///
/// # Examples
///
/// ```
/// use ah_proc_contain::ContainError;
///
/// fn handle_error(err: ContainError) {
///     match err {
///         ContainError::SpawnFailed(msg) => {
///             eprintln!("Failed to spawn process: {msg}");
///         }
///         ContainError::Timeout => {
///             eprintln!("Operation timed out");
///         }
///         ContainError::FreezeNotSupported => {
///             eprintln!("Freeze operations not available on this platform");
///         }
///         _ => {
///             eprintln!("Container error: {err}");
///         }
///     }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ContainError {
    /// Failed to spawn a process within the container.
    ///
    /// This error occurs when the container cannot spawn a new process,
    /// which may be due to:
    /// - Invalid command or arguments
    /// - Resource limits (e.g., process count limits)
    /// - Permission issues with the executable
    #[error("failed to spawn process: {0}")]
    SpawnFailed(String),

    /// The specified container was not found.
    ///
    /// This error occurs when attempting to operate on a container
    /// that does not exist, has been destroyed, or was never created.
    #[error("container not found: {0}")]
    ContainerNotFound(String),

    /// The operation timed out before completing.
    ///
    /// This error is returned when an operation exceeds its deadline.
    /// Common causes include:
    /// - Waiting for processes to exit (via `wait_empty`)
    /// - Processes not responding to termination signals
    #[error("operation timed out")]
    Timeout,

    /// The requested operation is not supported.
    ///
    /// This error indicates that a specific operation is not available
    /// on the current platform or with the current containment tier.
    /// The message describes what operation was attempted.
    #[error("operation not supported: {0}")]
    NotSupported(String),

    /// Permission was denied for the requested operation.
    ///
    /// This error occurs when the calling process lacks sufficient
    /// privileges to perform the containment operation. Common causes:
    /// - Insufficient privileges for cgroup operations
    /// - Cannot signal processes owned by other users
    /// - Job Object access denied on Windows
    #[error("permission denied: {0}")]
    PermissionDenied(String),

    /// An I/O error occurred during the operation.
    ///
    /// This wraps underlying I/O errors that may occur when:
    /// - Reading/writing cgroup control files
    /// - Interacting with process files in /proc
    /// - Performing system calls that fail
    #[error("I/O error: {0}")]
    IoError(String),

    /// The container has already been destroyed.
    ///
    /// This error occurs when attempting to perform operations on a
    /// container that has already been cleaned up. Once destroyed,
    /// a container cannot be reused.
    #[error("container already destroyed")]
    AlreadyDestroyed,

    /// Freeze operations are not supported on this platform.
    ///
    /// Freezing processes (suspending all execution) requires specific
    /// kernel support:
    /// - Linux: cgroup v2 freezer controller
    /// - Windows: Job Object suspend (limited support)
    /// - macOS: Not supported
    ///
    /// When this error is returned, callers should fall back to
    /// alternative strategies (e.g., sending SIGSTOP on Unix).
    #[error("freeze not supported on this platform")]
    FreezeNotSupported,

    /// A new execution was refused because the previous execution of the
    /// same containment boundary is not confirmed gone, or the boundary holds
    /// processes that are not this container's.
    ///
    /// Agent Session Supervision §4 step 6 and Task-Resource-Management §8.3:
    /// no replacement starts before the old execution's exact process tree is
    /// confirmed gone. The message names what is still present. Retrying is
    /// correct once [`ContainedProcess::wait_empty`](crate::ContainedProcess::wait_empty)
    /// has confirmed the previous execution gone.
    #[error("previous execution not confirmed gone: {0}")]
    NotConfirmedGone(String),
}

impl ContainError {
    /// Creates an I/O error from a standard library I/O error.
    ///
    /// This is a convenience method for converting `std::io::Error` into
    /// a `ContainError::IoError` with the error message preserved.
    ///
    /// # Examples
    ///
    /// ```
    /// use ah_proc_contain::ContainError;
    /// use std::io;
    ///
    /// let io_err = io::Error::new(io::ErrorKind::NotFound, "cgroup not found");
    /// let contain_err = ContainError::from_io(io_err);
    /// assert!(matches!(contain_err, ContainError::IoError(_)));
    /// ```
    pub fn from_io(err: std::io::Error) -> Self {
        ContainError::IoError(err.to_string())
    }

    /// Creates a spawn failed error with the given message.
    ///
    /// # Examples
    ///
    /// ```
    /// use ah_proc_contain::ContainError;
    ///
    /// let err = ContainError::spawn_failed("executable not found");
    /// assert!(matches!(err, ContainError::SpawnFailed(_)));
    /// ```
    pub fn spawn_failed(msg: impl Into<String>) -> Self {
        ContainError::SpawnFailed(msg.into())
    }

    /// Creates a container not found error with the given identifier.
    ///
    /// # Examples
    ///
    /// ```
    /// use ah_proc_contain::ContainError;
    ///
    /// let err = ContainError::not_found("cgroup:/sys/fs/cgroup/missing");
    /// assert!(matches!(err, ContainError::ContainerNotFound(_)));
    /// ```
    pub fn not_found(id: impl Into<String>) -> Self {
        ContainError::ContainerNotFound(id.into())
    }

    /// Creates a not supported error with the given operation description.
    ///
    /// # Examples
    ///
    /// ```
    /// use ah_proc_contain::ContainError;
    ///
    /// let err = ContainError::not_supported("atomic freeze on this platform");
    /// assert!(matches!(err, ContainError::NotSupported(_)));
    /// ```
    pub fn not_supported(operation: impl Into<String>) -> Self {
        ContainError::NotSupported(operation.into())
    }

    /// Creates a permission denied error with the given reason.
    ///
    /// # Examples
    ///
    /// ```
    /// use ah_proc_contain::ContainError;
    ///
    /// let err = ContainError::permission_denied("cannot write to cgroup.procs");
    /// assert!(matches!(err, ContainError::PermissionDenied(_)));
    /// ```
    pub fn permission_denied(reason: impl Into<String>) -> Self {
        ContainError::PermissionDenied(reason.into())
    }

    /// Returns `true` if this error indicates a transient condition that
    /// may succeed if retried.
    ///
    /// Currently, only [`Timeout`](ContainError::Timeout) is considered retryable,
    /// as other errors typically indicate persistent problems.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(self, ContainError::Timeout)
    }

    /// Returns `true` if this error indicates the container no longer exists.
    ///
    /// This is useful for cleanup code that should ignore already-destroyed
    /// containers.
    #[must_use]
    pub const fn is_gone(&self) -> bool {
        matches!(
            self,
            ContainError::ContainerNotFound(_) | ContainError::AlreadyDestroyed
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test error message formatting for all variants.
    #[test]
    fn test_error_display() {
        let test_cases = [
            (
                ContainError::SpawnFailed("command not found".to_string()),
                "failed to spawn process: command not found",
            ),
            (
                ContainError::ContainerNotFound("cgroup-42".to_string()),
                "container not found: cgroup-42",
            ),
            (ContainError::Timeout, "operation timed out"),
            (
                ContainError::NotSupported("atomic freeze".to_string()),
                "operation not supported: atomic freeze",
            ),
            (
                ContainError::PermissionDenied("need CAP_SYS_ADMIN".to_string()),
                "permission denied: need CAP_SYS_ADMIN",
            ),
            (
                ContainError::IoError("file not found".to_string()),
                "I/O error: file not found",
            ),
            (
                ContainError::AlreadyDestroyed,
                "container already destroyed",
            ),
            (
                ContainError::FreezeNotSupported,
                "freeze not supported on this platform",
            ),
            (
                ContainError::NotConfirmedGone("pid 7 alive".to_string()),
                "previous execution not confirmed gone: pid 7 alive",
            ),
        ];

        for (error, expected_message) in test_cases {
            assert_eq!(
                error.to_string(),
                expected_message,
                "Unexpected message for error: {error:?}"
            );
        }
    }

    /// Test error equality comparisons.
    #[test]
    fn test_error_equality() {
        // Same variant and message should be equal
        assert_eq!(
            ContainError::SpawnFailed("test".to_string()),
            ContainError::SpawnFailed("test".to_string())
        );

        // Same variant but different message should not be equal
        assert_ne!(
            ContainError::SpawnFailed("a".to_string()),
            ContainError::SpawnFailed("b".to_string())
        );

        // Different variants should not be equal
        assert_ne!(ContainError::Timeout, ContainError::FreezeNotSupported);
    }

    /// Test convenience constructors.
    #[test]
    fn test_convenience_constructors() {
        // from_io
        let io_err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "access denied");
        let contain_err = ContainError::from_io(io_err);
        assert!(matches!(contain_err, ContainError::IoError(_)));
        assert!(contain_err.to_string().contains("access denied"));

        // spawn_failed
        let err = ContainError::spawn_failed("binary not found");
        assert!(matches!(err, ContainError::SpawnFailed(_)));
        assert!(err.to_string().contains("binary not found"));

        // not_found
        let err = ContainError::not_found("missing-container");
        assert!(matches!(err, ContainError::ContainerNotFound(_)));
        assert!(err.to_string().contains("missing-container"));

        // not_supported
        let err = ContainError::not_supported("freeze on macOS");
        assert!(matches!(err, ContainError::NotSupported(_)));
        assert!(err.to_string().contains("freeze on macOS"));

        // permission_denied
        let err = ContainError::permission_denied("need root");
        assert!(matches!(err, ContainError::PermissionDenied(_)));
        assert!(err.to_string().contains("need root"));
    }

    /// Test the is_retryable method.
    #[test]
    fn test_is_retryable() {
        // Only Timeout should be retryable
        assert!(ContainError::Timeout.is_retryable());

        // All other errors should not be retryable
        assert!(!ContainError::SpawnFailed("test".to_string()).is_retryable());
        assert!(!ContainError::ContainerNotFound("test".to_string()).is_retryable());
        assert!(!ContainError::NotSupported("test".to_string()).is_retryable());
        assert!(!ContainError::PermissionDenied("test".to_string()).is_retryable());
        assert!(!ContainError::IoError("test".to_string()).is_retryable());
        assert!(!ContainError::AlreadyDestroyed.is_retryable());
        assert!(!ContainError::FreezeNotSupported.is_retryable());
    }

    /// Test the is_gone method.
    #[test]
    fn test_is_gone() {
        // Container not found and already destroyed indicate the container is gone
        assert!(ContainError::ContainerNotFound("test".to_string()).is_gone());
        assert!(ContainError::AlreadyDestroyed.is_gone());

        // All other errors do not indicate the container is gone
        assert!(!ContainError::SpawnFailed("test".to_string()).is_gone());
        assert!(!ContainError::Timeout.is_gone());
        assert!(!ContainError::NotSupported("test".to_string()).is_gone());
        assert!(!ContainError::PermissionDenied("test".to_string()).is_gone());
        assert!(!ContainError::IoError("test".to_string()).is_gone());
        assert!(!ContainError::FreezeNotSupported.is_gone());
    }

    /// Test error cloning.
    #[test]
    fn test_error_clone() {
        let original = ContainError::SpawnFailed("test message".to_string());
        let cloned = original.clone();

        assert_eq!(original, cloned);
        assert_eq!(original.to_string(), cloned.to_string());
    }

    /// Test Debug formatting.
    #[test]
    fn test_error_debug() {
        let err = ContainError::Timeout;
        let debug_str = format!("{err:?}");
        assert!(debug_str.contains("Timeout"));

        let err = ContainError::SpawnFailed("test".to_string());
        let debug_str = format!("{err:?}");
        assert!(debug_str.contains("SpawnFailed"));
        assert!(debug_str.contains("test"));
    }
}
