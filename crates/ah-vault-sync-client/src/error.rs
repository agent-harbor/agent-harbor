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

    /// The per-relay floor store (`vault/relay-floors.json`,
    /// [`crate::floors`]) or its lock could not be read or written.
    #[error("vault-sync relay floor store {}: {source}", path.display())]
    FloorStore {
        /// The file the operation failed on.
        path: std::path::PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// **Relay integrity alert** (`specs/Credential-Threat-Model.md` control
    /// 8, threat T6): the relay contradicted a version it acknowledged
    /// earlier, or the version it was asked to store. It presented an object
    /// below its floor (a rollback), no longer holds it (a deletion), or
    /// acknowledged a write at another version than the one it was asked to
    /// store. A sync pass refuses each such object and records the alert in
    /// [`SyncReport::relay_integrity`](crate::SyncReport::relay_integrity);
    /// this error is how a caller that fails closed reports them
    /// ([`SyncReport::ensure_relay_integrity`](crate::SyncReport::ensure_relay_integrity)),
    /// and how a pass stops when nothing else stands between such an answer
    /// and the ledger. Either way nothing from the contradicting answer was
    /// recorded: the local copies, their ledger entries and floors are as they
    /// were. A legitimate deletion never looks like this (it is a sealed
    /// tombstone at a higher version); a relay that really lost data is
    /// accepted only by explicit user action
    /// ([`VaultSyncClient::accept_relay_loss`](crate::VaultSyncClient::accept_relay_loss)).
    #[error(
        "vault-sync relay integrity alert: {}; refused, the local copies were kept \
         (a legitimate relay reset must be accepted explicitly)",
        crate::integrity::describe(.violations)
    )]
    RelayIntegrity {
        /// Every contradiction found in the refused answer, ordered by object
        /// id.
        violations: Vec<crate::integrity::RelayIntegrityViolation>,
    },

    /// **Relay identity alert** (control 8, [`crate::floors`]): the bearer
    /// token, which the relay's server issues and renews, names another vault
    /// identity (org or user) than the one recorded for the client's
    /// configured relay vault. The pass was refused before anything was
    /// pushed or pulled, and the floors were kept: a token never starts fresh
    /// floors. `violations` are the alerts the relay's listing raised against
    /// those floors (a relay serving another vault lacks the objects this one
    /// acknowledged). A legitimate change is accepted only by explicit user
    /// action
    /// ([`VaultSyncClient::accept_relay_identity`](crate::VaultSyncClient::accept_relay_identity));
    /// configuring another server or vault starts fresh floors instead.
    #[error(
        "vault-sync relay identity alert: {relay}: {}; refused, the floors were kept (a \
         legitimate identity change must be accepted explicitly)",
        crate::floors::describe_refusal(.changes, .violations)
    )]
    RelayIdentityChanged {
        /// The configured relay vault.
        relay: crate::floors::RelayIdentity,
        /// The token claims that name another identity than recorded.
        changes: Vec<crate::floors::IdentityChange>,
        /// The relay integrity alerts the relay's listing raised meanwhile,
        /// ordered by object id.
        violations: Vec<crate::integrity::RelayIntegrityViolation>,
    },
}
