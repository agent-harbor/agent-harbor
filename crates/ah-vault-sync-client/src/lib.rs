// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! # ah-vault-sync-client
//!
//! The **sync protocol client** (milestone M4 of *Platform Login and Credential
//! Sync*). It pushes and pulls the local [`ah_vault`] vault's opaque sealed
//! objects to/from the platform's blind-relay object store
//! (`/api/v1/vault/objects`, committed as platform Pass A) over
//! [`ah_rest_client`](https://docs.rs/ah-rest-client)-style `Bearer` auth, and
//! resolves credential conflicts last-writer-wins by the **AH-Managed Agent
//! Homes** freshness rules.
//!
//! It adds **no cryptography** — sealing/opening stay inside [`ah_vault`]; the
//! client only ever moves opaque ciphertext over the wire and decrypts locally
//! through the unlocked vault, preserving the zero-knowledge guarantee.
//!
//! ## What it provides
//!
//! - [`transport`] — a thin authenticated HTTP client speaking the platform
//!   object endpoints (`PUT/GET/list /api/v1/vault/objects`).
//! - [`client::VaultSyncClient`] — [`push`](client::VaultSyncClient::push),
//!   [`pull`](client::VaultSyncClient::pull),
//!   [`sync_once`](client::VaultSyncClient::sync_once), and a `--dry-run`
//!   preview. `push` handles the server's `409 Conflict` (optimistic
//!   concurrency) by pulling + re-resolving.
//! - [`conflict`] — last-writer-wins resolution keyed to
//!   `last_refresh` → `expiresAt`/`expires_at` → mtime, the same freshness
//!   semantics `ah-credentials` applies (study/reuse, do not fork).
//! - [`sse`] — the SSE invalidation subscriber + [`subscribe_and_pull`] driver
//!   that turns each platform invalidation into a `pull`, reconnecting with
//!   backoff when the stream drops (M14).
//! - [`interval`] — a reusable background-sync interval driver for the daemon.
//! - [`integrity`] — the relay-integrity floor: every push, pull and preview
//!   refuses each object the relay rolled back below, or dropped at, the
//!   version it acknowledged, and each write it acknowledges at another
//!   version than the one asked for (`specs/Credential-Threat-Model.md`
//!   control 8), recording a typed alert ([`RelayIntegrityViolation`]) in
//!   [`SyncReport::relay_integrity`];
//!   [`VaultSyncClient::accept_relay_loss`] is the explicit user action that
//!   accepts a relay which really lost data.
//! - [`floors`] — where those floors are kept: per configured relay vault
//!   ([`RelayIdentity`]: the configured server origin and vault, never a
//!   token claim), in a locked store beside the ledger where a floor only
//!   rises; a token naming another identity refuses the pass
//!   ([`SyncError::RelayIdentityChanged`]).
//!
//! See `specs/Platform-Login-and-Credential-Sync.md` (§"Sync Protocol").

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod conflict;
pub mod error;
pub mod floors;
pub mod integrity;
pub mod interval;
pub mod merge;
pub mod objectkind;
pub mod sse;
pub mod transport;
pub mod wire;

pub use client::{DEFAULT_WALK_PUTS_PER_PASS, SyncDirection, SyncReport, VaultSyncClient};
pub use conflict::{Candidate, Winner, resolve};
pub use error::{Result, SyncError};
pub use floors::{IdentityChange, RelayIdentity};
pub use integrity::{RelayIntegrityViolation, accept_relay_loss};
pub use interval::run_interval;
pub use merge::{ConflictDecision, ObjectMerger, PullDecision};
pub use objectkind::WireObject;
pub use sse::{Invalidation, InvalidationStream, subscribe_and_pull};
pub use transport::{PutOutcome, VaultSyncTransport};
