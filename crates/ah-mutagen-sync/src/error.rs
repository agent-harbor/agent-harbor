// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for Mutagen synchronization operations.
//!
//! This module defines the error hierarchy for Mutagen-based file sync,
//! including project lifecycle errors, sync status errors, and configuration
//! validation errors.
//!
//! # References
//!
//! - Mutagen CLI documentation: <https://mutagen.io/documentation/introduction>

use std::path::PathBuf;
use std::time::Duration;
use thiserror::Error;

/// Errors that can occur during Mutagen synchronization operations.
#[derive(Debug, Error)]
pub enum MutagenSyncError {
    /// Mutagen binary not found in PATH.
    #[error("Mutagen binary not found at {path}. Ensure Mutagen is installed and in PATH")]
    MutagenNotFound {
        /// Path that was searched for the binary.
        path: PathBuf,
    },

    /// Mutagen project configuration file not found.
    #[error("Mutagen project configuration not found at {path}")]
    ConfigNotFound {
        /// Path where the config file was expected.
        path: PathBuf,
    },

    /// Mutagen project start failed.
    #[error("Failed to start Mutagen project: {message}")]
    ProjectStartFailed {
        /// Error message from Mutagen.
        message: String,
        /// Standard error output if available.
        stderr: Option<String>,
    },

    /// Mutagen project terminate failed.
    #[error("Failed to terminate Mutagen project: {message}")]
    ProjectTerminateFailed {
        /// Error message from Mutagen.
        message: String,
    },

    /// Mutagen flush operation failed.
    #[error("Flush operation failed: {message}")]
    FlushFailed {
        /// Error message describing the failure.
        message: String,
    },

    /// Mutagen flush operation timed out.
    #[error("Flush operation timed out after {0:?}")]
    FlushTimeout(Duration),

    /// Failed to parse Mutagen status output.
    #[error("Failed to parse Mutagen status output: {message}")]
    StatusParseFailed {
        /// Error message describing the parse failure.
        message: String,
        /// Raw output that failed to parse.
        raw_output: Option<String>,
    },

    /// Sync conflict detected.
    #[error("Sync conflict detected on {entry}: {conflicts:?}")]
    ConflictDetected {
        /// Name of the sync entry with conflicts.
        entry: String,
        /// List of conflicting paths.
        conflicts: Vec<String>,
    },

    /// Sync session is disconnected.
    #[error("Sync session '{entry}' is disconnected: {reason}")]
    Disconnected {
        /// Name of the disconnected sync entry.
        entry: String,
        /// Reason for disconnection.
        reason: String,
    },

    /// Invalid configuration.
    #[error("Invalid configuration: {message}")]
    InvalidConfig {
        /// Error message describing the configuration issue.
        message: String,
    },

    /// Failed to generate mutagen.yml file.
    #[error("Failed to generate mutagen.yml: {message}")]
    YamlGenerationFailed {
        /// Error message describing the failure.
        message: String,
    },

    /// Failed to write configuration file.
    #[error("Failed to write configuration to {path}: {message}")]
    ConfigWriteFailed {
        /// Path where the write was attempted.
        path: PathBuf,
        /// Error message describing the failure.
        message: String,
    },

    /// Mutagen command execution failed.
    #[error("Mutagen command failed with exit code {exit_code}: {stderr}")]
    CommandFailed {
        /// Exit code from the Mutagen process.
        exit_code: i32,
        /// Standard output from the command.
        stdout: String,
        /// Standard error from the command.
        stderr: String,
    },

    /// Command execution timed out.
    #[error("Command timed out after {0:?}")]
    CommandTimeout(Duration),

    /// No sync entries configured.
    #[error("No sync entries configured. Add at least one remote host")]
    NoSyncEntries,

    /// Project is not running when expected.
    #[error("Mutagen project is not running")]
    ProjectNotRunning,

    /// Project is already running when starting.
    #[error("Mutagen project is already running")]
    ProjectAlreadyRunning,

    /// Fence snapshot operation failed.
    #[error("Fence snapshot operation failed: {message}")]
    FenceSnapshotFailed {
        /// Error message describing the failure.
        message: String,
    },

    /// I/O error occurred during operations.
    #[error("I/O error: {0}")]
    IoError(#[from] std::io::Error),

    /// YAML serialization/deserialization error.
    #[error("YAML error: {0}")]
    YamlError(#[from] serde_yaml::Error),

    /// JSON serialization/deserialization error.
    #[error("JSON error: {0}")]
    JsonError(#[from] serde_json::Error),

    /// Generic error with context.
    #[error("{0}")]
    Other(#[from] anyhow::Error),
}

impl MutagenSyncError {
    /// Check if this error indicates a transient condition worth retrying.
    ///
    /// Transient errors include network timeouts and temporary connection issues
    /// that may resolve on retry.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::FlushTimeout(_) | Self::CommandTimeout(_) => true,
            Self::Disconnected { .. } => true,
            Self::CommandFailed { stderr, .. } => {
                let stderr_lower = stderr.to_lowercase();
                stderr_lower.contains("connection refused")
                    || stderr_lower.contains("connection reset")
                    || stderr_lower.contains("timeout")
                    || stderr_lower.contains("network")
            }
            Self::IoError(e) => matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::TimedOut
            ),
            _ => false,
        }
    }

    /// Create a configuration not found error.
    pub fn config_not_found(path: impl Into<PathBuf>) -> Self {
        Self::ConfigNotFound { path: path.into() }
    }

    /// Create a project start failed error.
    pub fn project_start_failed(message: impl Into<String>, stderr: Option<String>) -> Self {
        Self::ProjectStartFailed {
            message: message.into(),
            stderr,
        }
    }

    /// Create an invalid config error.
    pub fn invalid_config(message: impl Into<String>) -> Self {
        Self::InvalidConfig {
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

    /// Create a status parse failed error.
    pub fn status_parse_failed(message: impl Into<String>, raw_output: Option<String>) -> Self {
        Self::StatusParseFailed {
            message: message.into(),
            raw_output,
        }
    }

    /// Create a flush failed error.
    pub fn flush_failed(message: impl Into<String>) -> Self {
        Self::FlushFailed {
            message: message.into(),
        }
    }

    /// Create a YAML generation failed error.
    pub fn yaml_generation_failed(message: impl Into<String>) -> Self {
        Self::YamlGenerationFailed {
            message: message.into(),
        }
    }

    /// Create a conflict detected error.
    pub fn conflict_detected(entry: impl Into<String>, conflicts: Vec<String>) -> Self {
        Self::ConflictDetected {
            entry: entry.into(),
            conflicts,
        }
    }

    /// Create a disconnected error.
    pub fn disconnected(entry: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::Disconnected {
            entry: entry.into(),
            reason: reason.into(),
        }
    }
}

/// Result type alias for Mutagen synchronization operations.
pub type Result<T> = std::result::Result<T, MutagenSyncError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_display() {
        let err = MutagenSyncError::invalid_config("missing host field");
        assert_eq!(err.to_string(), "Invalid configuration: missing host field");

        let err = MutagenSyncError::FlushTimeout(Duration::from_secs(30));
        assert_eq!(err.to_string(), "Flush operation timed out after 30s");

        let err = MutagenSyncError::command_failed(1, "", "command not found");
        assert_eq!(
            err.to_string(),
            "Mutagen command failed with exit code 1: command not found"
        );
    }

    #[test]
    fn test_is_transient() {
        assert!(MutagenSyncError::FlushTimeout(Duration::from_secs(30)).is_transient());
        assert!(MutagenSyncError::CommandTimeout(Duration::from_secs(30)).is_transient());
        assert!(MutagenSyncError::disconnected("linux-vm", "network error").is_transient());

        let transient_cmd = MutagenSyncError::command_failed(1, "", "Connection refused");
        assert!(transient_cmd.is_transient());

        let non_transient_cmd = MutagenSyncError::command_failed(1, "", "file not found");
        assert!(!non_transient_cmd.is_transient());

        assert!(!MutagenSyncError::NoSyncEntries.is_transient());
        assert!(!MutagenSyncError::invalid_config("bad config").is_transient());
    }

    #[test]
    fn test_conflict_detected_error() {
        let err = MutagenSyncError::conflict_detected(
            "linux-vm",
            vec!["src/main.rs".to_string(), "Cargo.toml".to_string()],
        );

        match err {
            MutagenSyncError::ConflictDetected { entry, conflicts } => {
                assert_eq!(entry, "linux-vm");
                assert_eq!(conflicts.len(), 2);
                assert!(conflicts.contains(&"src/main.rs".to_string()));
            }
            _ => panic!("Expected ConflictDetected error"),
        }
    }
}
