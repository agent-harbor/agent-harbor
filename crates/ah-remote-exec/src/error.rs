// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for remote execution operations.
//!
//! This module defines the error hierarchy for SSH-based remote execution,
//! including connection failures, authentication errors, command execution
//! failures, and file transfer errors.

use std::path::PathBuf;
use std::time::Duration;
use thiserror::Error;

/// Errors that can occur during remote execution operations.
#[derive(Debug, Error)]
pub enum RemoteExecError {
    /// SSH connection failed.
    #[error("SSH connection failed to {host}: {message}")]
    ConnectionFailed {
        /// The host that failed to connect.
        host: String,
        /// Error message with details.
        message: String,
    },

    /// SSH authentication failed.
    #[error("SSH authentication failed for {user}@{host}: {message}")]
    AuthenticationFailed {
        /// The host where authentication failed.
        host: String,
        /// The username that failed to authenticate.
        user: String,
        /// Error message with details.
        message: String,
    },

    /// Command execution failed with a non-zero exit code.
    #[error("Command failed with exit code {exit_code}: {stderr}")]
    CommandFailed {
        /// The exit code returned by the command.
        exit_code: i32,
        /// Standard error output from the command.
        stderr: String,
        /// Standard output from the command (may be empty).
        stdout: String,
    },

    /// Command execution timed out.
    #[error("Command timed out after {0:?}")]
    CommandTimeout(Duration),

    /// File copy operation failed.
    #[error("File copy failed from {source_path} to {destination}: {message}")]
    FileCopyFailed {
        /// Source path (local for copy_to, remote for copy_from).
        source_path: String,
        /// Destination path (remote for copy_to, local for copy_from).
        destination: String,
        /// Error message with details.
        message: String,
    },

    /// Remote host is not reachable.
    #[error("Remote host {host} is not reachable: {message}")]
    NotReachable {
        /// The host that is not reachable.
        host: String,
        /// Error message with details.
        message: String,
    },

    /// SSH ControlMaster operation failed.
    #[error("ControlMaster operation failed: {message}")]
    ControlMasterError {
        /// Error message with details.
        message: String,
    },

    /// SSH ControlMaster socket path issue.
    #[error("ControlMaster socket error at {path}: {message}")]
    ControlMasterSocketError {
        /// Path to the socket file.
        path: PathBuf,
        /// Error message with details.
        message: String,
    },

    /// Invalid configuration.
    #[error("Invalid configuration: {message}")]
    InvalidConfig {
        /// Error message describing the configuration issue.
        message: String,
    },

    /// SSH key file not found or inaccessible.
    #[error("SSH key file not found: {path}")]
    KeyFileNotFound {
        /// Path to the missing key file.
        path: PathBuf,
    },

    /// sshpass not available for password authentication.
    #[error("sshpass not found in PATH (required for password authentication)")]
    SshpassNotFound,

    /// Transient error that may succeed on retry.
    ///
    /// This variant wraps errors that are known to be transient and
    /// worth retrying, such as connection resets or temporary network issues.
    #[error("Transient error (attempt {attempt}/{max_attempts}): {message}")]
    TransientError {
        /// Current attempt number.
        attempt: u32,
        /// Maximum number of attempts configured.
        max_attempts: u32,
        /// Error message with details.
        message: String,
    },

    /// Maximum retry attempts exceeded.
    #[error("Maximum retry attempts ({max_attempts}) exceeded: {last_error}")]
    MaxRetriesExceeded {
        /// Maximum number of attempts that were tried.
        max_attempts: u32,
        /// The last error message before giving up.
        last_error: String,
    },

    /// I/O error occurred during operations.
    #[error("I/O error: {0}")]
    IoError(#[from] std::io::Error),

    /// Generic error with context.
    #[error("{0}")]
    Other(#[from] anyhow::Error),
}

impl RemoteExecError {
    /// Check if this error is transient and worth retrying.
    ///
    /// Transient errors include:
    /// - Connection refused (SSH server not yet ready)
    /// - Connection reset (network glitch)
    /// - Connection timed out (temporary network issue)
    /// - Broken pipe (connection dropped)
    /// - Key exchange identification failures (server overloaded)
    ///
    /// # Returns
    ///
    /// `true` if the error is likely transient and worth retrying.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::TransientError { .. } => true,
            Self::ConnectionFailed { message, .. } => is_transient_ssh_error(message),
            Self::CommandFailed {
                stderr, exit_code, ..
            } => {
                // SSH returns exit code 255 for connection errors
                *exit_code == 255 && is_transient_ssh_error(stderr)
            }
            Self::IoError(e) => {
                // Check for transient I/O errors
                matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::BrokenPipe
                )
            }
            _ => false,
        }
    }

    /// Create a connection failed error.
    pub fn connection_failed(host: impl Into<String>, message: impl Into<String>) -> Self {
        Self::ConnectionFailed {
            host: host.into(),
            message: message.into(),
        }
    }

    /// Create an authentication failed error.
    pub fn auth_failed(
        host: impl Into<String>,
        user: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::AuthenticationFailed {
            host: host.into(),
            user: user.into(),
            message: message.into(),
        }
    }

    /// Create a command failed error.
    pub fn command_failed(
        exit_code: i32,
        stdout: impl Into<String>,
        stderr: impl Into<String>,
    ) -> Self {
        Self::CommandFailed {
            exit_code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    /// Create a file copy failed error.
    pub fn file_copy_failed(
        source_path: impl Into<String>,
        destination: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::FileCopyFailed {
            source_path: source_path.into(),
            destination: destination.into(),
            message: message.into(),
        }
    }

    /// Create a ControlMaster error.
    pub fn control_master_error(message: impl Into<String>) -> Self {
        Self::ControlMasterError {
            message: message.into(),
        }
    }

    /// Create a transient error for retry tracking.
    pub fn transient(attempt: u32, max_attempts: u32, message: impl Into<String>) -> Self {
        Self::TransientError {
            attempt,
            max_attempts,
            message: message.into(),
        }
    }
}

/// Check if an error message indicates a transient SSH error.
///
/// This function examines the error message for patterns that indicate
/// temporary failures that may succeed on retry. These patterns are
/// extracted from common SSH client error messages.
///
/// # Arguments
///
/// * `error` - The error message to check.
///
/// # Returns
///
/// `true` if the error appears to be transient.
///
/// # References
///
/// - OpenSSH error handling: <https://www.openssh.com/txt/release-8.0>
/// - Common SSH connection issues: <https://man.openbsd.org/ssh.1>
pub fn is_transient_ssh_error(error: &str) -> bool {
    let error_lower = error.to_lowercase();

    // List of patterns that indicate transient errors.
    // These patterns are based on common SSH client error messages
    // that typically resolve on retry.
    const TRANSIENT_PATTERNS: &[&str] = &[
        "connection timed out",
        "connection refused",
        "connection closed",
        "connection reset",
        "no route to host",
        "kex_exchange_identification",
        "broken pipe",
        "network is unreachable",
        "host is down",
        "host unreachable",
        "software caused connection abort",
        "read: connection reset by peer",
        "write: broken pipe",
        "ssh_exchange_identification",
        "banner exchange",
    ];

    TRANSIENT_PATTERNS.iter().any(|pattern| error_lower.contains(pattern))
}

/// Result type alias for remote execution operations.
pub type Result<T> = std::result::Result<T, RemoteExecError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_transient_ssh_error_patterns() {
        // Transient errors should return true
        assert!(is_transient_ssh_error("Connection refused"));
        assert!(is_transient_ssh_error("Connection timed out after 30s"));
        assert!(is_transient_ssh_error("connection reset by peer"));
        assert!(is_transient_ssh_error(
            "kex_exchange_identification: read: Connection reset"
        ));
        assert!(is_transient_ssh_error("broken pipe"));
        assert!(is_transient_ssh_error("No route to host"));
        assert!(is_transient_ssh_error("Network is unreachable"));
        assert!(is_transient_ssh_error(
            "ssh_exchange_identification: read: Connection reset"
        ));

        // Non-transient errors should return false
        assert!(!is_transient_ssh_error("Permission denied"));
        assert!(!is_transient_ssh_error("Authentication failed"));
        assert!(!is_transient_ssh_error("Host key verification failed"));
        assert!(!is_transient_ssh_error("No such file or directory"));
    }

    #[test]
    fn test_error_is_transient() {
        let transient_err = RemoteExecError::TransientError {
            attempt: 1,
            max_attempts: 3,
            message: "Connection refused".to_string(),
        };
        assert!(transient_err.is_transient());

        let connection_err = RemoteExecError::ConnectionFailed {
            host: "localhost".to_string(),
            message: "Connection refused".to_string(),
        };
        assert!(connection_err.is_transient());

        let connection_err_perm = RemoteExecError::ConnectionFailed {
            host: "localhost".to_string(),
            message: "Permission denied".to_string(),
        };
        assert!(!connection_err_perm.is_transient());

        let command_err = RemoteExecError::CommandFailed {
            exit_code: 255,
            stdout: String::new(),
            stderr: "Connection reset by peer".to_string(),
        };
        assert!(command_err.is_transient());

        let command_err_normal = RemoteExecError::CommandFailed {
            exit_code: 1,
            stdout: String::new(),
            stderr: "command not found".to_string(),
        };
        assert!(!command_err_normal.is_transient());
    }

    #[test]
    fn test_error_display() {
        let err = RemoteExecError::connection_failed("example.com", "Connection refused");
        assert_eq!(
            err.to_string(),
            "SSH connection failed to example.com: Connection refused"
        );

        let err = RemoteExecError::auth_failed("example.com", "admin", "Invalid password");
        assert_eq!(
            err.to_string(),
            "SSH authentication failed for admin@example.com: Invalid password"
        );

        let err = RemoteExecError::command_failed(1, "", "command not found");
        assert_eq!(
            err.to_string(),
            "Command failed with exit code 1: command not found"
        );

        let err = RemoteExecError::CommandTimeout(Duration::from_secs(30));
        assert_eq!(err.to_string(), "Command timed out after 30s");
    }
}
