// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Crate-wide error type.

use thiserror::Error;

/// Result alias used across the crate.
pub type BotManagerResult<T> = Result<T, BotManagerError>;

/// Top-level error type for the bot manager.
#[derive(Debug, Error)]
pub enum BotManagerError {
    /// The master key file (referenced by `token_encryption_key_path`) is
    /// missing, unreadable, or has an unexpected length.
    #[error("master key file invalid: {0}")]
    MasterKey(String),

    /// AES-GCM authentication failure — ciphertext or tag was tampered with,
    /// or the wrong key was used.
    #[error("authenticated decryption failed")]
    AuthFailure,

    /// The tenant_data_keys row for the given tenant does not exist and one
    /// could not be created.
    #[error("tenant data-key error: {0}")]
    TenantDataKey(String),

    /// A SQL error bubbled up from `ah-local-db`.
    #[error(transparent)]
    Db(#[from] ah_local_db::Error),

    /// A SQL error from a direct `sqlx::query` call.
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),

    /// JSON encoding / decoding error for the per-channel `config_json` blob.
    #[error(transparent)]
    Serde(#[from] serde_json::Error),

    /// I/O while reading the master key file.
    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// Catch-all for unexpected conditions.
    #[error("{0}")]
    Other(String),
}

impl BotManagerError {
    /// Construct a `BotManagerError::Other` from any `Display` message.
    pub fn other(msg: impl Into<String>) -> Self {
        Self::Other(msg.into())
    }
}
