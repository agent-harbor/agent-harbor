// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Replay and retry state of the provider-neutral inbound message API
//! (`POST /api/v1/inbound-email/messages`, `specs/Communication-Channels.md`
//! §"The inbound message API").
//!
//! Backs the `inbound_email_nonces` table introduced by
//! `20261015000002_inbound_email_nonces.up.sql`. Every correctly signed request
//! claims its `(key_id, nonce)` pair before it is processed:
//!
//! * the first claim inserts a `pending` row and the caller processes the
//!   message; it then marks the row `accepted`, or releases it when processing
//!   failed in a way the sender should retry;
//! * a later claim of the same pair reports the existing row's state and
//!   whether it was made for the same request content (`request_digest`), so
//!   the caller can acknowledge a retry without reprocessing it and refuse a
//!   nonce reused for different content.
//!
//! Rows carry an absolute expiry (`expires_at`, Unix seconds) chosen by the
//! caller past the last instant at which the signed request could still be
//! accepted; expired rows are deleted at the start of every claim, so the table
//! stays bounded by the request rate times the timestamp window without a
//! background task. The queries are portable across the local SQLite store and
//! the hosted PostgreSQL authority; replicas that share the database share the
//! replay state.

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::dialect::portable;

/// State of a claimed nonce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonceState {
    /// A request with this nonce is being processed.
    Pending,
    /// A request with this nonce was accepted and handed downstream.
    Accepted,
}

/// Outcome of [`InboundEmailNonceStore::claim`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonceClaim {
    /// The nonce was free; the caller now owns it in the `pending` state.
    Claimed,
    /// The nonce is already claimed.
    Duplicate {
        /// The existing claim's state.
        state: NonceState,
        /// Whether the existing claim was made for the same request digest.
        same_request: bool,
    },
}

/// Claim / accept / release operations over `inbound_email_nonces`.
pub struct InboundEmailNonceStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> InboundEmailNonceStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Claim `(key_id, nonce)` for a request whose digest is `request_digest`,
    /// expiring at `expires_at` (Unix seconds). Rows that expired before `now`
    /// are deleted first, so an expired claim never blocks a new one.
    pub async fn claim(
        &self,
        key_id: &str,
        nonce: &str,
        request_digest: &str,
        expires_at: i64,
        now: i64,
    ) -> Result<NonceClaim> {
        let prune = portable(
            self.pool,
            "DELETE FROM inbound_email_nonces WHERE expires_at < ?",
        )
        .await?;
        sqlx::query(&prune).bind(now).execute(self.pool).await?;

        let insert = portable(
            self.pool,
            r#"
            INSERT INTO inbound_email_nonces (key_id, nonce, request_digest, state, expires_at)
            VALUES (?, ?, ?, 'pending', ?)
            ON CONFLICT (key_id, nonce) DO NOTHING
            "#,
        )
        .await?;
        let select = portable(
            self.pool,
            "SELECT request_digest, state FROM inbound_email_nonces WHERE key_id = ? AND nonce = ?",
        )
        .await?;

        // A conflicting row can disappear between the INSERT and the SELECT
        // when a concurrent claim prunes it as expired or releases it; retry
        // the insert once in that case rather than misreport the nonce.
        for _ in 0..2 {
            let inserted = sqlx::query(&insert)
                .bind(key_id)
                .bind(nonce)
                .bind(request_digest)
                .bind(expires_at)
                .execute(self.pool)
                .await?;
            if inserted.rows_affected() > 0 {
                return Ok(NonceClaim::Claimed);
            }
            let row =
                sqlx::query(&select).bind(key_id).bind(nonce).fetch_optional(self.pool).await?;
            if let Some(row) = row {
                let existing_digest: String = row.try_get("request_digest")?;
                let state: String = row.try_get("state")?;
                let state = if state == "accepted" {
                    NonceState::Accepted
                } else {
                    NonceState::Pending
                };
                return Ok(NonceClaim::Duplicate {
                    state,
                    same_request: existing_digest == request_digest,
                });
            }
        }
        // Two consecutive races lost: report the nonce as busy so the caller
        // asks the sender to retry.
        Ok(NonceClaim::Duplicate {
            state: NonceState::Pending,
            same_request: true,
        })
    }

    /// Mark a claimed nonce accepted: later claims of it are duplicates of an
    /// accepted request.
    pub async fn mark_accepted(&self, key_id: &str, nonce: &str) -> Result<()> {
        let sql = portable(
            self.pool,
            "UPDATE inbound_email_nonces SET state = 'accepted' WHERE key_id = ? AND nonce = ?",
        )
        .await?;
        sqlx::query(&sql).bind(key_id).bind(nonce).execute(self.pool).await?;
        Ok(())
    }

    /// Release a nonce still `pending` (processing failed and the sender
    /// should retry), so the retry can claim it again. An accepted nonce is
    /// left untouched.
    pub async fn release(&self, key_id: &str, nonce: &str) -> Result<()> {
        let sql = portable(
            self.pool,
            "DELETE FROM inbound_email_nonces WHERE key_id = ? AND nonce = ? AND state = 'pending'",
        )
        .await?;
        sqlx::query(&sql).bind(key_id).bind(nonce).execute(self.pool).await?;
        Ok(())
    }
}
