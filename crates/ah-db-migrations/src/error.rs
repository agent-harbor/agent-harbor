// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The runner's error type.
//!
//! Every failure is classified so a consumer can decide what to do without
//! parsing messages: a [`Error::Legacy`] database is one the consumer may
//! choose to recreate, a [`Error::Privilege`] failure carries the exact SQL an
//! operator has to run, a [`Error::History`] contradiction needs a human, and
//! a [`Error::Database`] / [`Error::Io`] failure is transient infrastructure.
//! The `Display` text of each variant is the complete, operator-facing message
//! (no variant prefix), so consumers that fold everything into their own
//! error type keep the wording verbatim.

use std::fmt;

/// Result type of this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Why a migration run, classification or recreation failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The consumer's [`MigrationConfig`](crate::MigrationConfig) or an input
    /// path is unusable (for example a tracking-table name that is not a plain
    /// identifier and could not be interpolated into DDL safely).
    #[error("invalid migration configuration: {0}")]
    Config(String),

    /// The recorded history contradicts the embedded migration set: a
    /// partially applied row, a version the binary does not know, a modified
    /// migration, a back-dated file, or a tracking table that changed
    /// underneath the runner. Needs a human; never retried automatically.
    #[error("{0}")]
    History(String),

    /// The database is a legacy one (or has ambiguous tracking tables) where
    /// only a current or empty database is acceptable.
    #[error("{0}")]
    Legacy(String),

    /// A legacy database had to be dropped and recreated but this role may
    /// not do it. The message names the database, the evidence, and the exact
    /// statements an operator must run instead.
    #[error("{0}")]
    Privilege(String),

    /// The database driver failed while inspecting, migrating or recreating.
    #[error("{context}: {source}")]
    Database {
        context: String,
        #[source]
        source: sqlx::Error,
    },

    /// A filesystem operation failed (deleting a legacy SQLite database).
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

impl Error {
    pub(crate) fn database(context: impl fmt::Display, source: sqlx::Error) -> Self {
        Self::Database {
            context: context.to_string(),
            source,
        }
    }

    pub(crate) fn io(context: impl fmt::Display, source: std::io::Error) -> Self {
        Self::Io {
            context: context.to_string(),
            source,
        }
    }
}
