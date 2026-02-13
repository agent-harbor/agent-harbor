// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for process inspection operations.
//!
//! This module defines platform-agnostic error variants that can occur
//! when inspecting processes, threads, and file descriptors.

use thiserror::Error;

/// Errors that can occur during process inspection operations.
///
/// These error variants are designed to be platform-agnostic, allowing
/// the same error handling code to work across Linux, macOS, and other
/// supported platforms.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum InspectError {
    /// The specified process was not found.
    ///
    /// This typically indicates that the process with the given PID
    /// does not exist or has already terminated.
    #[error("process not found: pid {0}")]
    ProcessNotFound(u32),

    /// Permission was denied when attempting to inspect the process.
    ///
    /// This can occur when the inspecting process does not have
    /// sufficient privileges (e.g., trying to inspect a root-owned
    /// process as a non-root user).
    #[error("permission denied: {0}")]
    PermissionDenied(String),

    /// The provided PID is invalid.
    ///
    /// This indicates that the PID value itself is not valid
    /// (e.g., zero or negative values depending on platform).
    #[error("invalid pid: {0}")]
    InvalidPid(u32),

    /// The process exited during the inspection operation.
    ///
    /// This is a transient error that can occur when a process
    /// terminates between the start of an inspection operation
    /// and its completion.
    #[error("process exited during inspection: pid {0}")]
    ProcessExited(u32),

    /// An I/O error occurred during inspection.
    ///
    /// This wraps underlying I/O errors that may occur when reading
    /// from `/proc` filesystem entries or other platform-specific
    /// process information sources.
    #[error("I/O error: {0}")]
    IoError(String),

    /// A parsing error occurred while interpreting process information.
    ///
    /// This can occur when process information (such as `/proc/[pid]/stat`
    /// contents) is malformed or in an unexpected format.
    #[error("parse error: {0}")]
    ParseError(String),

    /// The current platform is not supported for this operation.
    ///
    /// This error is returned when attempting to use process inspection
    /// features on a platform that does not have a native implementation.
    #[error("unsupported platform")]
    UnsupportedPlatform,
}

impl InspectError {
    /// Creates an I/O error from a standard library I/O error.
    ///
    /// This is a convenience method for converting `std::io::Error` into
    /// an `InspectError::IoError` with the error message preserved.
    pub fn from_io(err: std::io::Error) -> Self {
        InspectError::IoError(err.to_string())
    }

    /// Creates a parse error with the given message.
    ///
    /// This is a convenience method for creating parse errors with
    /// a descriptive message about what parsing failed.
    pub fn parse(msg: impl Into<String>) -> Self {
        InspectError::ParseError(msg.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_display() {
        // Test that error messages are formatted correctly
        let err = InspectError::ProcessNotFound(1234);
        assert_eq!(err.to_string(), "process not found: pid 1234");

        let err = InspectError::PermissionDenied("cannot read /proc/1/stat".to_string());
        assert_eq!(
            err.to_string(),
            "permission denied: cannot read /proc/1/stat"
        );

        let err = InspectError::InvalidPid(0);
        assert_eq!(err.to_string(), "invalid pid: 0");

        let err = InspectError::ProcessExited(5678);
        assert_eq!(
            err.to_string(),
            "process exited during inspection: pid 5678"
        );

        let err = InspectError::IoError("file not found".to_string());
        assert_eq!(err.to_string(), "I/O error: file not found");

        let err = InspectError::ParseError("unexpected format".to_string());
        assert_eq!(err.to_string(), "parse error: unexpected format");

        let err = InspectError::UnsupportedPlatform;
        assert_eq!(err.to_string(), "unsupported platform");
    }

    #[test]
    fn test_error_equality() {
        // Test that errors can be compared for equality
        assert_eq!(
            InspectError::ProcessNotFound(123),
            InspectError::ProcessNotFound(123)
        );
        assert_ne!(
            InspectError::ProcessNotFound(123),
            InspectError::ProcessNotFound(456)
        );
    }

    #[test]
    fn test_convenience_constructors() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "test error");
        let inspect_err = InspectError::from_io(io_err);
        assert!(matches!(inspect_err, InspectError::IoError(_)));

        let parse_err = InspectError::parse("invalid format");
        assert!(matches!(parse_err, InspectError::ParseError(_)));
    }
}
