// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The client's typed errors (spec § Commands, exit codes and the JSON error
//! form `{"error": {"code", "message"}}`).
//!
//! No variant carries the access token: the API message of [`CloudError::Api`]
//! is truncated and has the token cut out before it is stored, and transport
//! errors keep only reqwest's description, whose URL holds no credential.

use thiserror::Error;

/// The longest server message kept in [`CloudError::Api`], in characters.
pub const API_MESSAGE_MAX_CHARS: usize = 300;

/// An error of the cloud-session client. [`CloudError::code`] is the stable
/// string the CLI prints and maps to an exit code.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CloudError {
    /// No access token: neither `CLAUDE_CODE_OAUTH_TOKEN` nor a credentials
    /// file with `claudeAiOauth.accessToken`.
    #[error("no Claude login found: {detail}")]
    LoginMissing {
        /// Where the token was looked for, without any token value.
        detail: String,
    },
    /// The login is past its `expiresAt`, or the API answered 401. The client
    /// never refreshes it.
    #[error(
        "the Claude login has expired ({detail}); log in again, the client does not refresh logins"
    )]
    LoginExpired {
        /// What showed the expiry.
        detail: String,
    },
    /// The session does not exist (404).
    #[error("cloud session not found: {session_id}")]
    NotFound {
        /// The id that was asked for.
        session_id: String,
    },
    /// The id does not match `^(?:session|cse)_[A-Za-z0-9_-]+$`, or the API
    /// answered 400 to a session read.
    #[error("invalid cloud session id: {id:?}")]
    InvalidSessionId {
        /// The refused id, truncated.
        id: String,
    },
    /// The session is bound to a device and refused an unsigned event (403 on
    /// `POST …/events`). `ah cloud send` does not sign events.
    #[error("cloud session {session_id} is bound to a device and refuses unsigned events")]
    DeviceBoundSession {
        /// The session the event was posted to.
        session_id: String,
    },
    /// A send to an archived session, refused before the event is posted.
    #[error("cloud session {session_id} is archived; a message is not sent to it")]
    SessionArchived {
        /// The archived session.
        session_id: String,
    },
    /// `AH_CLAUDE_CLOUD_BASE_URL` (or an explicit base URL) is not a URL the
    /// client sends a token to.
    #[error("refused cloud API base URL: {reason}")]
    InvalidBaseUrl {
        /// Why the URL was refused.
        reason: String,
    },
    /// Any other answer of the API: the status and the server's message,
    /// truncated, never the token.
    #[error("cloud API answered HTTP {status}: {message}")]
    Api {
        /// The HTTP status (0 when the answer was 2xx but malformed).
        status: u16,
        /// The server's message (or a description of the malformed answer).
        message: String,
    },
    /// The request did not complete: connect, TLS, timeout or body read.
    #[error("cloud API request failed: {message}")]
    Transport {
        /// reqwest's description of the failure.
        message: String,
    },
}

impl CloudError {
    /// The stable code of the error, as the CLI prints it in
    /// `{"error": {"code", "message"}}`.
    /// Whether a later attempt of the same call may succeed: a transport
    /// failure or a 5xx answer. Every other error (a 4xx, a refused login, a
    /// malformed answer) would fail the same way again.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Transport { .. } => true,
            Self::Api { status, .. } => *status >= 500,
            _ => false,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::LoginMissing { .. } => "login_missing",
            Self::LoginExpired { .. } => "login_expired",
            Self::NotFound { .. } => "not_found",
            Self::InvalidSessionId { .. } => "invalid_session_id",
            Self::DeviceBoundSession { .. } => "device_bound_session",
            Self::SessionArchived { .. } => "session_archived",
            Self::InvalidBaseUrl { .. } => "invalid_base_url",
            Self::Api { .. } => "api",
            Self::Transport { .. } => "transport",
        }
    }
}

/// Truncates `text` to [`API_MESSAGE_MAX_CHARS`] characters, marking the cut.
pub(crate) fn truncate_message(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= API_MESSAGE_MAX_CHARS {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(API_MESSAGE_MAX_CHARS).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_messages_are_truncated() {
        let long = "x".repeat(API_MESSAGE_MAX_CHARS + 50);
        let cut = truncate_message(&long);
        assert_eq!(cut.chars().count(), API_MESSAGE_MAX_CHARS + 1);
        assert!(cut.ends_with('…'));
        assert_eq!(truncate_message("  short  "), "short");
    }
}
