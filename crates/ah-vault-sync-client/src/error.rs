// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error type for the vault sync client.
//!
//! Every fallible operation returns [`SyncError`]; nothing in this crate
//! panics, `unwrap`s, or `expect`s on caller- or network-influenced input.
//! Vault/crypto failures are wrapped transparently so callers can still
//! distinguish a decryption failure from a transport or protocol problem.

use thiserror::Error;

/// The result type used throughout this crate.
pub type Result<T> = core::result::Result<T, SyncError>;

/// Errors produced by the vault sync client.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum SyncError {
    /// A local vault operation failed (seal/open/read/write/lock).
    #[error("vault error: {0}")]
    Vault(#[from] ah_vault::VaultError),

    /// An HTTP transport error talking to the platform.
    #[error("vault-sync transport error: {0}")]
    Transport(#[from] reqwest::Error),

    /// A URL could not be built/parsed.
    #[error("vault-sync url error: {0}")]
    Url(#[from] url::ParseError),

    /// JSON (de)serialization of a wire body failed.
    #[error("vault-sync json error: {0}")]
    Json(#[from] serde_json::Error),

    /// The bearer token could not be turned into an HTTP header value.
    #[error("vault-sync auth header error: {0}")]
    Auth(String),

    /// The server rejected a write as a stale version (HTTP 409). The push
    /// loop catches this and re-resolves by pulling, so it rarely escapes.
    #[error("vault-sync conflict on object {object_id}: {detail}")]
    Conflict {
        /// The object id whose write conflicted.
        object_id: String,
        /// The server-provided detail (or a synthesized one).
        detail: String,
    },

    /// The server returned a non-success status that is not a 409 conflict.
    #[error("vault-sync server error (status {status}): {body}")]
    Server {
        /// The HTTP status code.
        status: u16,
        /// The response body (best-effort, may be truncated).
        body: String,
    },

    /// A response body or stored ciphertext was not the hex/JSON the protocol
    /// requires.
    #[error("vault-sync malformed data: {0}")]
    Malformed(String),

    /// The SSE invalidation stream failed.
    #[error("vault-sync sse error: {0}")]
    Sse(String),
}
