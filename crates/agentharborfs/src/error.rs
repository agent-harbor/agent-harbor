// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for AgentHarborFS mode operations.

use thiserror::Error;

/// Errors that can occur during AgentHarborFS mode operations.
#[derive(Error, Debug)]
pub enum AgentHarborFsError {
    /// Setup operation timed out.
    #[error("setup timed out after {0:?}")]
    SetupTimeout(std::time::Duration),

    /// The daemon failed to start or respond.
    #[error("daemon error: {0}")]
    DaemonError(String),

    /// Failed to mount the filesystem (FUSE mode).
    #[error("mount failed: {0}")]
    MountFailed(String),

    /// Failed to unmount the filesystem (FUSE mode).
    #[error("unmount failed: {0}")]
    UnmountFailed(String),

    /// Command execution failed.
    #[error("command execution failed: {0}")]
    CommandFailed(String),

    /// Invalid configuration provided.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    /// I/O error during operation.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Generic error with context.
    #[error("{0}")]
    Other(#[from] anyhow::Error),
}
