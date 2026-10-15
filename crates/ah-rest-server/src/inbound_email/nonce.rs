// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Replay protection and retry deduplication for the inbound message API.
//!
//! The store is keyed by `(keyid, nonce)`; see
//! [`ah_local_db::InboundEmailNonceStore`] for the claim protocol. The server
//! uses the database-backed implementation over its own database, so replicas
//! that share the hosted PostgreSQL share the replay state; the trait exists so
//! tests can inject storage failures.

use std::sync::Arc;

use async_trait::async_trait;

use ah_local_db::{Database, InboundEmailNonceStore, NonceClaim};

/// Claim / accept / release over the nonce state.
#[async_trait]
pub trait InboundNonceStore: Send + Sync {
    /// Claim `(key_id, nonce)` for a request with `request_digest`, expiring at
    /// `expires_at` (Unix seconds); `now` prunes expired claims first.
    async fn claim(
        &self,
        key_id: &str,
        nonce: &str,
        request_digest: &str,
        expires_at: i64,
        now: i64,
    ) -> Result<NonceClaim, String>;

    /// Mark the claim accepted.
    async fn mark_accepted(&self, key_id: &str, nonce: &str) -> Result<(), String>;

    /// Release a pending claim so a retry can claim it again.
    async fn release(&self, key_id: &str, nonce: &str) -> Result<(), String>;
}

/// [`InboundNonceStore`] over the server database (`inbound_email_nonces`).
#[derive(Clone)]
pub struct DbInboundNonceStore {
    db: Arc<Database>,
}

impl std::fmt::Debug for DbInboundNonceStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbInboundNonceStore").finish_non_exhaustive()
    }
}

impl DbInboundNonceStore {
    /// A store over `db`.
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl InboundNonceStore for DbInboundNonceStore {
    async fn claim(
        &self,
        key_id: &str,
        nonce: &str,
        request_digest: &str,
        expires_at: i64,
        now: i64,
    ) -> Result<NonceClaim, String> {
        InboundEmailNonceStore::new(self.db.pool())
            .claim(key_id, nonce, request_digest, expires_at, now)
            .await
            .map_err(|e| e.to_string())
    }

    async fn mark_accepted(&self, key_id: &str, nonce: &str) -> Result<(), String> {
        InboundEmailNonceStore::new(self.db.pool())
            .mark_accepted(key_id, nonce)
            .await
            .map_err(|e| e.to_string())
    }

    async fn release(&self, key_id: &str, nonce: &str) -> Result<(), String> {
        InboundEmailNonceStore::new(self.db.pool())
            .release(key_id, nonce)
            .await
            .map_err(|e| e.to_string())
    }
}

/// A store that is never reachable: every operation fails. Backs
/// [`super::InboundEmailApi::unconfigured`], whose empty keyring refuses every
/// request before the nonce is claimed.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnavailableNonceStore;

#[async_trait]
impl InboundNonceStore for UnavailableNonceStore {
    async fn claim(
        &self,
        _key_id: &str,
        _nonce: &str,
        _request_digest: &str,
        _expires_at: i64,
        _now: i64,
    ) -> Result<NonceClaim, String> {
        Err("no replay store is configured".to_string())
    }

    async fn mark_accepted(&self, _key_id: &str, _nonce: &str) -> Result<(), String> {
        Err("no replay store is configured".to_string())
    }

    async fn release(&self, _key_id: &str, _nonce: &str) -> Result<(), String> {
        Err("no replay store is configured".to_string())
    }
}
