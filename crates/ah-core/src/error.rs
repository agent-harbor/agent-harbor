// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core error types for the AH system.

/// Core error type for all AH operations.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Task error: {message}")]
    Task { message: String },

    #[error("Session error: {message}")]
    Session { message: String },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("Database error: {0}")]
    Database(#[from] ah_local_db::Error),

    #[error("Generic error: {0}")]
    Generic(String),

    /// A session writer cannot stamp the agent version the session it
    /// generates must carry: the source session records none and the
    /// installed agent's version is unknown. No placeholder is ever stamped
    /// (`specs/Native-Session-Migration.md` R5). Installing the agent clears
    /// it, which is why callers report it apart from internal failures.
    #[error("{message}")]
    AgentVersionUnknown { message: String },
}

impl Error {
    /// Create a new task-related error.
    pub fn task<S: Into<String>>(message: S) -> Self {
        Self::Task {
            message: message.into(),
        }
    }

    /// Create a new session-related error.
    pub fn session<S: Into<String>>(message: S) -> Self {
        Self::Session {
            message: message.into(),
        }
    }

    /// Create an [`Error::AgentVersionUnknown`].
    pub fn agent_version_unknown<S: Into<String>>(message: S) -> Self {
        Self::AgentVersionUnknown {
            message: message.into(),
        }
    }

    /// Create a new generic error.
    pub fn generic<S: Into<String>>(message: S) -> Self {
        Self::Generic(message.into())
    }
}
