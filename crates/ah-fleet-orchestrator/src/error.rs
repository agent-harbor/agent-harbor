// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for fleet orchestration.
//!
//! This module defines the error types used throughout the fleet orchestrator,
//! providing detailed context about failures during orchestration stages.

use std::path::PathBuf;
use thiserror::Error;

/// Result type alias using [`OrchestratorError`].
pub type Result<T> = std::result::Result<T, OrchestratorError>;

/// Errors that can occur during fleet orchestration.
///
/// Each variant provides specific context about what went wrong and where,
/// enabling detailed error messages and appropriate error handling.
#[derive(Debug, Error)]
pub enum OrchestratorError {
    /// Failed to load the fleet configuration file.
    #[error("Failed to load fleet config from '{path}': {message}")]
    ConfigLoadFailed {
        /// Path to the configuration file.
        path: PathBuf,
        /// Details about the failure.
        message: String,
    },

    /// Configuration validation failed.
    #[error("Invalid fleet configuration: {message}")]
    ConfigValidationFailed {
        /// Details about the validation failure.
        message: String,
    },

    /// A VM is not reachable via SSH.
    #[error("VM '{vm_name}' is not reachable at {host}: {message}")]
    VmUnreachable {
        /// Name of the VM.
        vm_name: String,
        /// SSH host address.
        host: String,
        /// Details about the connection failure.
        message: String,
    },

    /// SSH execution failed on a VM.
    #[error("Remote execution failed on '{vm_name}': {message}")]
    RemoteExecFailed {
        /// Name of the VM.
        vm_name: String,
        /// Details about the failure.
        message: String,
    },

    /// Provisioning failed on a VM.
    #[error("Provisioning failed on '{vm_name}': {message}")]
    ProvisionFailed {
        /// Name of the VM.
        vm_name: String,
        /// Details about the failure.
        message: String,
    },

    /// Mutagen sync failed.
    #[error("Sync failed for '{vm_name}': {message}")]
    SyncFailed {
        /// Name of the VM.
        vm_name: String,
        /// Details about the failure.
        message: String,
    },

    /// Build failed on a VM.
    #[error("Build failed on '{vm_name}': {message}")]
    BuildFailed {
        /// Name of the VM.
        vm_name: String,
        /// Details about the failure.
        message: String,
    },

    /// A stage timed out.
    #[error("Stage '{stage}' timed out after {timeout_secs}s")]
    StageTimeout {
        /// Name of the stage.
        stage: String,
        /// Timeout duration in seconds.
        timeout_secs: u64,
    },

    /// No VMs are configured in the fleet.
    #[error("Fleet has no VMs configured")]
    EmptyFleet,

    /// IO error during orchestration.
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    /// TOML parsing error.
    #[error("TOML parsing error: {0}")]
    TomlParse(#[from] toml::de::Error),

    /// JSON serialization error.
    #[error("JSON serialization error: {0}")]
    JsonSerialization(#[from] serde_json::Error),

    /// Error propagated from ah-remote-exec.
    #[error("Remote execution error: {0}")]
    RemoteExec(#[from] ah_remote_exec::RemoteExecError),

    /// Error propagated from ah-vm-provision.
    #[error("Provisioning error: {0}")]
    Provision(#[from] ah_vm_provision::ProvisionError),

    /// Error propagated from ah-mutagen-sync.
    #[error("Mutagen sync error: {0}")]
    MutagenSync(#[from] ah_mutagen_sync::MutagenSyncError),

    /// Error propagated from ah-remote-build.
    #[error("Remote build error: {0}")]
    RemoteBuild(#[from] ah_remote_build::RemoteBuildError),
}

impl OrchestratorError {
    /// Create a configuration load error.
    pub fn config_load_failed(path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Self::ConfigLoadFailed {
            path: path.into(),
            message: message.into(),
        }
    }

    /// Create a configuration validation error.
    pub fn config_validation_failed(message: impl Into<String>) -> Self {
        Self::ConfigValidationFailed {
            message: message.into(),
        }
    }

    /// Create a VM unreachable error.
    pub fn vm_unreachable(
        vm_name: impl Into<String>,
        host: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::VmUnreachable {
            vm_name: vm_name.into(),
            host: host.into(),
            message: message.into(),
        }
    }

    /// Create a remote execution failed error.
    pub fn remote_exec_failed(vm_name: impl Into<String>, message: impl Into<String>) -> Self {
        Self::RemoteExecFailed {
            vm_name: vm_name.into(),
            message: message.into(),
        }
    }

    /// Create a provisioning failed error.
    pub fn provision_failed(vm_name: impl Into<String>, message: impl Into<String>) -> Self {
        Self::ProvisionFailed {
            vm_name: vm_name.into(),
            message: message.into(),
        }
    }

    /// Create a sync failed error.
    pub fn sync_failed(vm_name: impl Into<String>, message: impl Into<String>) -> Self {
        Self::SyncFailed {
            vm_name: vm_name.into(),
            message: message.into(),
        }
    }

    /// Create a build failed error.
    pub fn build_failed(vm_name: impl Into<String>, message: impl Into<String>) -> Self {
        Self::BuildFailed {
            vm_name: vm_name.into(),
            message: message.into(),
        }
    }

    /// Create a stage timeout error.
    pub fn stage_timeout(stage: impl Into<String>, timeout_secs: u64) -> Self {
        Self::StageTimeout {
            stage: stage.into(),
            timeout_secs,
        }
    }

    /// Check if this error indicates a transient failure that might succeed on retry.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::VmUnreachable { .. } | Self::StageTimeout { .. }
        )
    }

    /// Get the VM name associated with this error, if any.
    pub fn vm_name(&self) -> Option<&str> {
        match self {
            Self::VmUnreachable { vm_name, .. }
            | Self::RemoteExecFailed { vm_name, .. }
            | Self::ProvisionFailed { vm_name, .. }
            | Self::SyncFailed { vm_name, .. }
            | Self::BuildFailed { vm_name, .. } => Some(vm_name),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_creation_helpers() {
        let err = OrchestratorError::vm_unreachable("linux-vm", "192.168.1.100", "Connection refused");
        assert!(matches!(err, OrchestratorError::VmUnreachable { .. }));
        assert_eq!(err.vm_name(), Some("linux-vm"));
        assert!(err.is_transient());

        let err = OrchestratorError::build_failed("macos-vm", "Compilation error");
        assert!(matches!(err, OrchestratorError::BuildFailed { .. }));
        assert_eq!(err.vm_name(), Some("macos-vm"));
        assert!(!err.is_transient());
    }

    #[test]
    fn test_error_display() {
        let err = OrchestratorError::stage_timeout("build", 600);
        let msg = format!("{}", err);
        assert!(msg.contains("build"));
        assert!(msg.contains("600"));
    }
}
