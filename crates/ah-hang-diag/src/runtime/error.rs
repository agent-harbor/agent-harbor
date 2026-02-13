// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for runtime probe operations.
//!
//! This module defines the error types that can occur during runtime-aware
//! diagnostic probing. These errors cover the range of issues that may arise
//! when attempting to capture diagnostic information from specific runtime
//! environments (Python, Node.js, JVM, etc.).

use serde::{Deserialize, Serialize};
use std::fmt;

/// Errors that can occur during runtime probe operations.
///
/// These error variants cover the range of issues that may arise when
/// attempting to capture diagnostic information from a runtime environment.
///
/// # Error Handling Strategy
///
/// - **ProcessNotFound**: The target process has exited; no further action needed.
/// - **PermissionDenied**: Retry with elevated privileges or skip this process.
/// - **Timeout**: The probe operation exceeded its time budget.
/// - **SignalFailed**: Failed to send a signal to the target process.
/// - **CommandFailed**: An external command (e.g., jcmd) failed to execute.
/// - **ParseError**: Failed to parse the diagnostic output.
/// - **IoError**: I/O operation failed (e.g., reading report file).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProbeError {
    /// The specified process was not found.
    ///
    /// This typically indicates that the process with the given PID
    /// has already terminated or never existed.
    ProcessNotFound,

    /// Permission was denied when attempting to probe the process.
    ///
    /// This can occur when the probing process does not have
    /// sufficient privileges to send signals to or inspect the target process.
    PermissionDenied,

    /// The probe operation exceeded its time budget.
    ///
    /// This occurs when waiting for a diagnostic response (e.g., waiting for
    /// a Node.js diagnostic report file to be created) takes longer than
    /// the allowed timeout.
    Timeout,

    /// Failed to send a signal to the target process.
    ///
    /// This includes failures from `kill()` syscall or similar mechanisms
    /// used to trigger runtime diagnostics.
    SignalFailed(String),

    /// An external command failed to execute or returned an error.
    ///
    /// This is typically used for the JVM probe when `jcmd` fails.
    CommandFailed(String),

    /// Failed to parse the diagnostic output.
    ///
    /// This occurs when the captured output cannot be interpreted
    /// as expected for the given runtime.
    ParseError(String),

    /// An I/O error occurred during the probe operation.
    ///
    /// This includes failures reading files (e.g., Node.js diagnostic reports)
    /// or writing to stderr.
    IoError(String),
}

impl ProbeError {
    /// Creates a signal failed error with the given message.
    pub fn signal_failed(msg: impl Into<String>) -> Self {
        ProbeError::SignalFailed(msg.into())
    }

    /// Creates a command failed error with the given message.
    pub fn command_failed(msg: impl Into<String>) -> Self {
        ProbeError::CommandFailed(msg.into())
    }

    /// Creates a parse error with the given message.
    pub fn parse_error(msg: impl Into<String>) -> Self {
        ProbeError::ParseError(msg.into())
    }

    /// Creates an I/O error with the given message.
    pub fn io_error(msg: impl Into<String>) -> Self {
        ProbeError::IoError(msg.into())
    }

    /// Returns whether this error is retryable.
    ///
    /// Some errors (like timeouts) may succeed on retry, while others
    /// (like process not found) are permanent.
    pub fn is_retryable(&self) -> bool {
        match self {
            ProbeError::ProcessNotFound => false,
            ProbeError::PermissionDenied => false,
            ProbeError::Timeout => true,
            ProbeError::SignalFailed(_) => false,
            ProbeError::CommandFailed(_) => true, // Command may succeed on retry
            ProbeError::ParseError(_) => false,
            ProbeError::IoError(_) => true, // I/O may be transient
        }
    }

    /// Returns whether this error indicates the process is no longer available.
    ///
    /// When true, no further probing should be attempted for this process.
    pub fn process_unavailable(&self) -> bool {
        matches!(self, ProbeError::ProcessNotFound)
    }
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProbeError::ProcessNotFound => write!(f, "process not found"),
            ProbeError::PermissionDenied => write!(f, "permission denied"),
            ProbeError::Timeout => write!(f, "probe operation timed out"),
            ProbeError::SignalFailed(msg) => write!(f, "failed to send signal: {}", msg),
            ProbeError::CommandFailed(msg) => write!(f, "command failed: {}", msg),
            ProbeError::ParseError(msg) => write!(f, "failed to parse output: {}", msg),
            ProbeError::IoError(msg) => write!(f, "I/O error: {}", msg),
        }
    }
}

impl std::error::Error for ProbeError {}

/// Conversion from std::io::Error to ProbeError.
impl From<std::io::Error> for ProbeError {
    fn from(err: std::io::Error) -> Self {
        match err.kind() {
            std::io::ErrorKind::NotFound => ProbeError::ProcessNotFound,
            std::io::ErrorKind::PermissionDenied => ProbeError::PermissionDenied,
            std::io::ErrorKind::TimedOut => ProbeError::Timeout,
            _ => ProbeError::IoError(err.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_probe_error_display() {
        assert_eq!(ProbeError::ProcessNotFound.to_string(), "process not found");
        assert_eq!(
            ProbeError::PermissionDenied.to_string(),
            "permission denied"
        );
        assert_eq!(ProbeError::Timeout.to_string(), "probe operation timed out");
        assert_eq!(
            ProbeError::SignalFailed("SIGUSR1".to_string()).to_string(),
            "failed to send signal: SIGUSR1"
        );
        assert_eq!(
            ProbeError::CommandFailed("jcmd not found".to_string()).to_string(),
            "command failed: jcmd not found"
        );
        assert_eq!(
            ProbeError::ParseError("invalid JSON".to_string()).to_string(),
            "failed to parse output: invalid JSON"
        );
        assert_eq!(
            ProbeError::IoError("file not found".to_string()).to_string(),
            "I/O error: file not found"
        );
    }

    #[test]
    fn test_probe_error_retryable() {
        assert!(!ProbeError::ProcessNotFound.is_retryable());
        assert!(!ProbeError::PermissionDenied.is_retryable());
        assert!(ProbeError::Timeout.is_retryable());
        assert!(!ProbeError::SignalFailed("test".to_string()).is_retryable());
        assert!(ProbeError::CommandFailed("test".to_string()).is_retryable());
        assert!(!ProbeError::ParseError("test".to_string()).is_retryable());
        assert!(ProbeError::IoError("test".to_string()).is_retryable());
    }

    #[test]
    fn test_probe_error_process_unavailable() {
        assert!(ProbeError::ProcessNotFound.process_unavailable());
        assert!(!ProbeError::PermissionDenied.process_unavailable());
        assert!(!ProbeError::Timeout.process_unavailable());
    }

    #[test]
    fn test_probe_error_convenience_constructors() {
        let err = ProbeError::signal_failed("test signal");
        assert!(matches!(err, ProbeError::SignalFailed(msg) if msg == "test signal"));

        let err = ProbeError::command_failed("test command");
        assert!(matches!(err, ProbeError::CommandFailed(msg) if msg == "test command"));

        let err = ProbeError::parse_error("test parse");
        assert!(matches!(err, ProbeError::ParseError(msg) if msg == "test parse"));

        let err = ProbeError::io_error("test io");
        assert!(matches!(err, ProbeError::IoError(msg) if msg == "test io"));
    }

    #[test]
    fn test_probe_error_from_io_error() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "file not found");
        let probe_err: ProbeError = io_err.into();
        assert!(matches!(probe_err, ProbeError::ProcessNotFound));

        let io_err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "access denied");
        let probe_err: ProbeError = io_err.into();
        assert!(matches!(probe_err, ProbeError::PermissionDenied));

        let io_err = std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out");
        let probe_err: ProbeError = io_err.into();
        assert!(matches!(probe_err, ProbeError::Timeout));

        let io_err = std::io::Error::other("other error");
        let probe_err: ProbeError = io_err.into();
        assert!(matches!(probe_err, ProbeError::IoError(_)));
    }

    #[test]
    fn test_probe_error_serialization() {
        let errors = vec![
            ProbeError::ProcessNotFound,
            ProbeError::PermissionDenied,
            ProbeError::Timeout,
            ProbeError::SignalFailed("test".to_string()),
            ProbeError::CommandFailed("test".to_string()),
            ProbeError::ParseError("test".to_string()),
            ProbeError::IoError("test".to_string()),
        ];

        for error in &errors {
            let json = serde_json::to_string(error);
            assert!(json.is_ok(), "Failed to serialize {:?}", error);

            let json_str = match json {
                Ok(s) => s,
                Err(_) => continue,
            };

            let deserialized: Result<ProbeError, _> = serde_json::from_str(&json_str);
            assert!(
                deserialized.is_ok(),
                "Failed to deserialize {:?} from JSON: {}",
                error,
                json_str
            );

            if let Ok(restored) = deserialized {
                assert_eq!(*error, restored, "Round-trip failed for {:?}", error);
            }
        }
    }
}
