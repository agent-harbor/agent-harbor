// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The client's typed errors.
//!
//! No variant carries the access token: a server message is truncated and has
//! the token cut out before it is stored ([`scrub_message`]), and transport
//! errors keep only reqwest's description, whose URL holds no credential.

use thiserror::Error;

/// The longest server message kept in an error, in characters.
pub const API_MESSAGE_MAX_CHARS: usize = 300;

/// An error of the environment-config client. [`CodexCloudError::code`] is
/// the stable string a CLI prints and maps to an exit code.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CodexCloudError {
    /// No usable Codex login: `auth.json` is missing, unreadable, or holds no
    /// ChatGPT access token and account id.
    #[error("no Codex ChatGPT login found: {detail}")]
    LoginMissing {
        /// Where the login was looked for and what was missing, without any
        /// token value.
        detail: String,
    },
    /// The access token is past its `exp`, or the API answered 401. The client
    /// never refreshes the login.
    #[error(
        "the Codex login has expired ({detail}); run the Codex CLI once (for example `codex \
         login status` followed by any `codex exec` turn) so it refreshes its own login"
    )]
    LoginExpired {
        /// What showed the expiry.
        detail: String,
    },
    /// The base URL is not one the client sends a token to.
    #[error("refused Codex Cloud API base URL: {reason}")]
    InvalidBaseUrl {
        /// Why the URL was refused.
        reason: String,
    },
    /// The configuration does not exist or the account cannot see it (404).
    #[error("Codex environment configuration not found: {id}")]
    NotFound {
        /// The id that was asked for.
        id: String,
    },
    /// The API refused the request body (400).
    #[error("Codex Cloud refused the request: {message}")]
    InvalidRequest {
        /// The server's message, scrubbed and truncated.
        message: String,
    },
    /// Another writer changed the configuration's draft or version in between
    /// (409). Not retried: the caller decides on fresh state.
    #[error("Codex environment configuration {id} changed concurrently: {message}")]
    Conflict {
        /// The configuration.
        id: String,
        /// The server's message, scrubbed and truncated.
        message: String,
    },
    /// The configuration holds an unpublished draft that differs from its
    /// published version, so an update would publish it too.
    #[error(
        "Codex environment configuration {id} holds an unpublished draft {draft_id} (revision \
         {draft_revision}) with other changes; publish or discard it in the Codex web app first"
    )]
    PendingDraft {
        /// The configuration.
        id: String,
        /// The pending draft's id.
        draft_id: String,
        /// The pending draft's revision.
        draft_revision: u64,
    },
    /// Approve succeeded but the published version ended `failed`.
    #[error("publishing Codex environment configuration {id} failed (version {version_id})")]
    PublishFailed {
        /// The configuration.
        id: String,
        /// The version that failed.
        version_id: String,
    },
    /// The published version did not become ready within the wait.
    #[error(
        "Codex environment configuration {id}: version {version_id} was still {status} after the \
         publication wait"
    )]
    PublishTimeout {
        /// The configuration.
        id: String,
        /// The version still pending.
        version_id: String,
        /// The last status read.
        status: String,
    },
    /// Create succeeded but the draft or approve after it failed. The
    /// configuration exists at revision 1, not yet selectable; finish it with
    /// an update instead of creating another.
    #[error(
        "created Codex environment configuration {id} but did not publish it: {source}; finish \
         it with an update of {id} instead of creating it again"
    )]
    CreatedNotPublished {
        /// The configuration that was created.
        id: String,
        /// Why publishing failed.
        source: Box<CodexCloudError>,
    },
    /// Any other non-success status.
    #[error("Codex Cloud API answered {status}: {message}")]
    Api {
        /// The HTTP status.
        status: u16,
        /// The server's message, scrubbed and truncated.
        message: String,
    },
    /// The answer was not the JSON the client expects.
    #[error("unexpected Codex Cloud API answer: {detail}")]
    Decode {
        /// What did not match.
        detail: String,
    },
    /// The request did not complete.
    #[error("Codex Cloud API request failed: {detail}")]
    Transport {
        /// reqwest's description.
        detail: String,
    },
}

impl CodexCloudError {
    /// The stable code of the error.
    pub fn code(&self) -> &'static str {
        match self {
            Self::LoginMissing { .. } => "login_missing",
            Self::LoginExpired { .. } => "login_expired",
            Self::InvalidBaseUrl { .. } => "invalid_base_url",
            Self::NotFound { .. } => "not_found",
            Self::InvalidRequest { .. } => "invalid_request",
            Self::Conflict { .. } => "conflict",
            Self::PendingDraft { .. } => "pending_draft",
            Self::PublishFailed { .. } => "publish_failed",
            Self::PublishTimeout { .. } => "publish_timeout",
            Self::CreatedNotPublished { .. } => "created_not_published",
            Self::Api { .. } => "api_error",
            Self::Decode { .. } => "decode_error",
            Self::Transport { .. } => "transport_error",
        }
    }
}

/// Extracts the human message of an error body (`{"error": {"message"}}`,
/// `{"detail": "..."}`, `{"detail": {"message"}}`, else the raw text), cuts
/// every occurrence of `secret` out of it and truncates it to
/// [`API_MESSAGE_MAX_CHARS`].
pub fn scrub_message(body: &str, secret: &str) -> String {
    let parsed: Option<serde_json::Value> = serde_json::from_str(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.pointer("/detail/message"))
                .or_else(|| v.get("detail").filter(|d| d.is_string()))
                .and_then(|m| m.as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.trim().to_owned());
    let cleaned = if secret.is_empty() {
        message
    } else {
        message.replace(secret, "[redacted]")
    };
    let mut out: String = cleaned.chars().take(API_MESSAGE_MAX_CHARS).collect();
    if cleaned.chars().count() > API_MESSAGE_MAX_CHARS {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_reads_each_error_shape_and_cuts_the_secret() {
        assert_eq!(
            scrub_message(
                r#"{"error":{"code":-32602,"message":"bad tok-123"}}"#,
                "tok-123"
            ),
            "bad [redacted]"
        );
        assert_eq!(
            scrub_message(r#"{"detail":"Not Found"}"#, "zz-secret"),
            "Not Found"
        );
        assert_eq!(
            scrub_message(
                r#"{"detail":{"code":"token_expired","message":"expired"}}"#,
                "zz-secret"
            ),
            "expired"
        );
        assert_eq!(
            scrub_message("plain tok-1 text", "tok-1"),
            "plain [redacted] text"
        );
    }

    #[test]
    fn scrub_truncates_long_messages() {
        let long = "a".repeat(API_MESSAGE_MAX_CHARS + 50);
        let out = scrub_message(&long, "");
        assert_eq!(out.chars().count(), API_MESSAGE_MAX_CHARS + 1);
        assert!(out.ends_with('…'));
    }
}
