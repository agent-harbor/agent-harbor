// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for remote build operations.
//!
//! This module defines the error hierarchy for remote build execution,
//! including build failures, sync errors, and configuration issues.

use std::path::PathBuf;
use std::time::Duration;
use thiserror::Error;

/// Errors that can occur during remote build operations.
#[derive(Debug, Error)]
pub enum RemoteBuildError {
    /// Build command failed with a non-zero exit code.
    #[error("Build failed with exit code {exit_code}: {stderr}")]
    BuildFailed {
        /// The exit code returned by the build command.
        exit_code: i32,
        /// Standard output from the build.
        stdout: String,
        /// Standard error from the build.
        stderr: String,
    },

    /// Test command failed with a non-zero exit code.
    #[error("Test failed with exit code {exit_code}: {stderr}")]
    TestFailed {
        /// The exit code returned by the test command.
        exit_code: i32,
        /// Standard output from the test.
        stdout: String,
        /// Standard error from the test.
        stderr: String,
    },

    /// Build or test timed out.
    #[error("Operation timed out after {0:?}")]
    Timeout(Duration),

    /// Mutagen sync flush failed.
    #[error("Failed to flush Mutagen sync: {message}")]
    SyncFlushFailed {
        /// Error message describing the sync failure.
        message: String,
    },

    /// Remote execution failed.
    #[error("Remote execution failed: {message}")]
    RemoteExecFailed {
        /// Error message describing the execution failure.
        message: String,
    },

    /// Invalid configuration.
    #[error("Invalid configuration: {message}")]
    InvalidConfig {
        /// Error message describing the configuration issue.
        message: String,
    },

    /// Configuration file not found.
    #[error("Configuration file not found at {path}")]
    ConfigNotFound {
        /// Path where the config file was expected.
        path: PathBuf,
    },

    /// Log file creation failed.
    #[error("Failed to create log file at {path}: {message}")]
    LogFileCreationFailed {
        /// Path where the log file was to be created.
        path: PathBuf,
        /// Error message describing the failure.
        message: String,
    },

    /// Log file write failed.
    #[error("Failed to write to log file at {path}: {message}")]
    LogWriteFailed {
        /// Path to the log file.
        path: PathBuf,
        /// Error message describing the failure.
        message: String,
    },

    /// Remote workspace path not configured.
    #[error("Remote workspace path not configured for host {host}")]
    WorkspacePathNotConfigured {
        /// The host missing workspace configuration.
        host: String,
    },

    /// Build profile not found for OS.
    #[error("Build profile not found for OS {os}")]
    ProfileNotFound {
        /// The OS for which no profile was found.
        os: String,
    },

    /// I/O error occurred during operations.
    #[error("I/O error: {0}")]
    IoError(#[from] std::io::Error),

    /// TOML parsing error.
    #[error("TOML parsing error: {0}")]
    TomlError(#[from] toml::de::Error),

    /// Mutagen sync error.
    #[error("Mutagen sync error: {0}")]
    MutagenError(#[from] ah_mutagen_sync::MutagenSyncError),

    /// Remote execution error.
    #[error("Remote execution error: {0}")]
    RemoteExecError(#[from] ah_remote_exec::RemoteExecError),

    /// Generic error with context.
    #[error("{0}")]
    Other(#[from] anyhow::Error),
}

impl RemoteBuildError {
    /// Check if this error is transient and worth retrying.
    ///
    /// Transient errors include network issues and temporary sync problems
    /// that may resolve on retry.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Timeout(_) => true,
            Self::SyncFlushFailed { message } => {
                let lower = message.to_lowercase();
                lower.contains("timeout")
                    || lower.contains("connection")
                    || lower.contains("network")
            }
            Self::RemoteExecFailed { message } => {
                let lower = message.to_lowercase();
                lower.contains("connection") || lower.contains("timeout") || lower.contains("reset")
            }
            Self::MutagenError(e) => e.is_transient(),
            Self::RemoteExecError(e) => e.is_transient(),
            _ => false,
        }
    }

    /// Create a build failed error.
    pub fn build_failed(
        exit_code: i32,
        stdout: impl Into<String>,
        stderr: impl Into<String>,
    ) -> Self {
        Self::BuildFailed {
            exit_code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    /// Create a test failed error.
    pub fn test_failed(
        exit_code: i32,
        stdout: impl Into<String>,
        stderr: impl Into<String>,
    ) -> Self {
        Self::TestFailed {
            exit_code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    /// Create an invalid config error.
    pub fn invalid_config(message: impl Into<String>) -> Self {
        Self::InvalidConfig {
            message: message.into(),
        }
    }

    /// Create a sync flush failed error.
    pub fn sync_flush_failed(message: impl Into<String>) -> Self {
        Self::SyncFlushFailed {
            message: message.into(),
        }
    }

    /// Create a remote exec failed error.
    pub fn remote_exec_failed(message: impl Into<String>) -> Self {
        Self::RemoteExecFailed {
            message: message.into(),
        }
    }

    /// Create a log file creation failed error.
    pub fn log_file_creation_failed(path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Self::LogFileCreationFailed {
            path: path.into(),
            message: message.into(),
        }
    }
}

/// Result type alias for remote build operations.
pub type Result<T> = std::result::Result<T, RemoteBuildError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_display() {
        let err = RemoteBuildError::build_failed(1, "some output", "error: compilation failed");
        assert!(err.to_string().contains("exit code 1"));
        assert!(err.to_string().contains("compilation failed"));

        let err = RemoteBuildError::Timeout(Duration::from_secs(60));
        assert!(err.to_string().contains("60s"));

        let err = RemoteBuildError::invalid_config("missing field");
        assert!(err.to_string().contains("missing field"));
    }

    #[test]
    fn test_is_transient() {
        assert!(RemoteBuildError::Timeout(Duration::from_secs(30)).is_transient());
        assert!(RemoteBuildError::sync_flush_failed("Connection timeout").is_transient());
        assert!(RemoteBuildError::remote_exec_failed("Connection reset").is_transient());

        assert!(!RemoteBuildError::build_failed(1, "", "").is_transient());
        assert!(!RemoteBuildError::invalid_config("bad config").is_transient());
    }
}
