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
    ///
    /// `{0:#}` — NOT `{0}`. `anyhow::Error`'s plain `Display` renders only the
    /// OUTERMOST `.context()` layer; the alternate form joins the whole chain
    /// as `outermost: … : root cause`. With `{0}` this variant silently
    /// discarded every underlying cause of an `anyhow` error the moment it was
    /// converted here, which defeats the caller-side chain preservation in
    /// `ah_fs_snapshots::agentharborfs::provider_error` (the FSKit setup path
    /// converts through exactly this variant). See
    /// <https://docs.rs/anyhow/latest/anyhow/struct.Error.html#display-representations>.
    #[error("{0:#}")]
    Other(#[from] anyhow::Error),
}
