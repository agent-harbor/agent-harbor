// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for VM provisioning operations.
//!
//! This module defines the error hierarchy for remote VM provisioning,
//! including step execution failures, configuration errors, and remote
//! execution errors propagated from `ah-remote-exec`.

use std::time::Duration;
use thiserror::Error;

/// Errors that can occur during VM provisioning operations.
#[derive(Debug, Error)]
pub enum ProvisionError {
    /// A provisioning step failed to execute.
    #[error("Provisioning step '{step_name}' failed: {message}")]
    StepFailed {
        /// Name of the step that failed.
        step_name: String,
        /// Error message describing the failure.
        message: String,
    },

    /// A provisioning step is not supported on the target OS.
    #[error("Provisioning step '{step_name}' is not supported on {os}")]
    StepUnsupported {
        /// Name of the unsupported step.
        step_name: String,
        /// Operating system where the step is not supported.
        os: String,
    },

    /// Precondition check failed with an unexpected error.
    #[error("Precondition check failed for step '{step_name}': {message}")]
    PreconditionCheckFailed {
        /// Name of the step whose precondition check failed.
        step_name: String,
        /// Error message describing the failure.
        message: String,
    },

    /// OS detection failed.
    #[error("Failed to detect operating system: {message}")]
    OsDetectionFailed {
        /// Error message describing why OS detection failed.
        message: String,
    },

    /// Provisioning plan has no steps to execute.
    #[error("Provisioning plan is empty - no steps to execute")]
    EmptyPlan,

    /// Provisioning plan execution timed out.
    #[error("Provisioning plan execution timed out after {0:?}")]
    PlanTimeout(Duration),

    /// Configuration is invalid.
    #[error("Invalid configuration: {message}")]
    InvalidConfig {
        /// Error message describing the configuration issue.
        message: String,
    },

    /// SSH public key not found or inaccessible.
    #[error("SSH public key not found at path: {path}")]
    SshKeyNotFound {
        /// Path to the missing SSH key file.
        path: String,
    },

    /// Remote execution error propagated from `ah-remote-exec`.
    #[error("Remote execution error: {0}")]
    RemoteExec(#[from] ah_remote_exec::RemoteExecError),

    /// I/O error occurred during operations.
    #[error("I/O error: {0}")]
    IoError(#[from] std::io::Error),

    /// TOML parsing error for configuration files.
    #[error("TOML parsing error: {0}")]
    TomlError(#[from] toml::de::Error),

    /// JSON serialization error for progress events.
    #[error("JSON serialization error: {0}")]
    JsonError(#[from] serde_json::Error),

    /// Generic error with context.
    #[error("{0}")]
    Other(#[from] anyhow::Error),
}

impl ProvisionError {
    /// Create a step failed error.
    pub fn step_failed(step_name: impl Into<String>, message: impl Into<String>) -> Self {
        Self::StepFailed {
            step_name: step_name.into(),
            message: message.into(),
        }
    }

    /// Create a step unsupported error.
    pub fn step_unsupported(step_name: impl Into<String>, os: impl Into<String>) -> Self {
        Self::StepUnsupported {
            step_name: step_name.into(),
            os: os.into(),
        }
    }

    /// Create a precondition check failed error.
    pub fn precondition_failed(step_name: impl Into<String>, message: impl Into<String>) -> Self {
        Self::PreconditionCheckFailed {
            step_name: step_name.into(),
            message: message.into(),
        }
    }

    /// Create an OS detection failed error.
    pub fn os_detection_failed(message: impl Into<String>) -> Self {
        Self::OsDetectionFailed {
            message: message.into(),
        }
    }

    /// Create an invalid configuration error.
    pub fn invalid_config(message: impl Into<String>) -> Self {
        Self::InvalidConfig {
            message: message.into(),
        }
    }

    /// Create an SSH key not found error.
    pub fn ssh_key_not_found(path: impl Into<String>) -> Self {
        Self::SshKeyNotFound { path: path.into() }
    }

    /// Check if this error indicates a step is unsupported (not a failure).
    ///
    /// Unsupported steps are expected when targeting Windows for Nix-related
    /// operations and should not be treated as failures.
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Self::StepUnsupported { .. })
    }

    /// Check if this error is recoverable (transient).
    ///
    /// Recoverable errors may succeed on retry, such as network issues.
    pub fn is_recoverable(&self) -> bool {
        match self {
            Self::RemoteExec(e) => e.is_transient(),
            _ => false,
        }
    }
}

/// Result type alias for VM provisioning operations.
pub type Result<T> = std::result::Result<T, ProvisionError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_display_step_failed() {
        let err = ProvisionError::step_failed("NixInstall", "Installation script failed");
        assert_eq!(
            err.to_string(),
            "Provisioning step 'NixInstall' failed: Installation script failed"
        );
    }

    #[test]
    fn test_error_display_step_unsupported() {
        let err = ProvisionError::step_unsupported("NixInstall", "Windows");
        assert_eq!(
            err.to_string(),
            "Provisioning step 'NixInstall' is not supported on Windows"
        );
        assert!(err.is_unsupported());
    }

    #[test]
    fn test_error_display_precondition_failed() {
        let err = ProvisionError::precondition_failed("NixInstall", "SSH connection failed");
        assert_eq!(
            err.to_string(),
            "Precondition check failed for step 'NixInstall': SSH connection failed"
        );
    }

    #[test]
    fn test_error_display_os_detection_failed() {
        let err = ProvisionError::os_detection_failed("uname command failed");
        assert_eq!(
            err.to_string(),
            "Failed to detect operating system: uname command failed"
        );
    }

    #[test]
    fn test_error_display_invalid_config() {
        let err = ProvisionError::invalid_config("Missing required field 'host'");
        assert_eq!(
            err.to_string(),
            "Invalid configuration: Missing required field 'host'"
        );
    }

    #[test]
    fn test_error_is_unsupported() {
        let unsupported = ProvisionError::step_unsupported("NixInstall", "Windows");
        let failed = ProvisionError::step_failed("NixInstall", "Installation failed");

        assert!(unsupported.is_unsupported());
        assert!(!failed.is_unsupported());
    }

    #[test]
    fn test_error_is_recoverable() {
        // Non-transient errors are not recoverable.
        let step_failed = ProvisionError::step_failed("Test", "error");
        assert!(!step_failed.is_recoverable());

        let invalid_config = ProvisionError::invalid_config("bad config");
        assert!(!invalid_config.is_recoverable());
    }
}
