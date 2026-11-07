// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WebUI sessions that outlive a server restart (`specs/WebUI-PRD.md`,
//! WSIGN-AREQ3 and WSIGN-AREQ4).
//!
//! Backs the `webui_sessions` table of `20261106000100_webui_sessions.up.sql`.
//! The server keeps its live web sessions in memory and answers every request
//! from there; this store is what that memory is rebuilt from at start, so a
//! restart or an upgrade does not sign every browser out. It holds only the hex
//! SHA-256 digest of each session secret, never the secret.
//!
//! All times are Unix seconds, chosen by the caller, so the queries are
//! deterministic and the caller's clock is the only clock. The queries are
//! portable across the local SQLite store and PostgreSQL.

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::dialect::portable;

/// One persisted web session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebuiSessionRow {
    /// Hex SHA-256 digest of the session secret.
    pub secret_digest: String,
    /// How it was signed in: `password`, `passkey` or `login-link`.
    pub method: String,
    /// Whether the user asked to stay signed in (the long lifetime).
    pub keep_signed_in: bool,
    pub created_at: i64,
    pub last_used_at: i64,
    pub expires_at: i64,
}

/// Insert / load / slide / revoke operations over `webui_sessions`.
pub struct WebuiSessionStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> WebuiSessionStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Record a newly minted session. A digest that already exists is an
    /// error (the primary key), which for 256 random bits means a bug.
    pub async fn insert(&self, row: &WebuiSessionRow) -> Result<()> {
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO webui_sessions
                (secret_digest, method, keep_signed_in, created_at, last_used_at, expires_at)
            VALUES (?, ?, ?, ?, ?, ?)
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(&row.secret_digest)
            .bind(&row.method)
            .bind(i64::from(row.keep_signed_in))
            .bind(row.created_at)
            .bind(row.last_used_at)
            .bind(row.expires_at)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Every session that is neither revoked nor expired at `now`.
    pub async fn load_live(&self, now: i64) -> Result<Vec<WebuiSessionRow>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT secret_digest, method, keep_signed_in, created_at, last_used_at, expires_at
            FROM webui_sessions
            WHERE revoked_at IS NULL AND expires_at > ?
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).bind(now).fetch_all(self.pool).await?;
        rows.iter()
            .map(|row| {
                Ok(WebuiSessionRow {
                    secret_digest: row.try_get("secret_digest")?,
                    method: row.try_get("method")?,
                    keep_signed_in: row.try_get::<i64, _>("keep_signed_in")? != 0,
                    created_at: row.try_get("created_at")?,
                    last_used_at: row.try_get("last_used_at")?,
                    expires_at: row.try_get("expires_at")?,
                })
            })
            .collect()
    }

    /// Record a use: the session's new `last_used_at` and slid `expires_at`.
    /// A revoked session is left revoked, so a slide queued before a sign-out
    /// cannot bring the session back.
    pub async fn touch(
        &self,
        secret_digest: &str,
        last_used_at: i64,
        expires_at: i64,
    ) -> Result<()> {
        let sql = portable(
            self.pool,
            r#"
            UPDATE webui_sessions SET last_used_at = ?, expires_at = ?
            WHERE secret_digest = ? AND revoked_at IS NULL
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(last_used_at)
            .bind(expires_at)
            .bind(secret_digest)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Revoke one session at `now`. Returns whether a live row was revoked.
    pub async fn revoke(&self, secret_digest: &str, now: i64) -> Result<bool> {
        let sql = portable(
            self.pool,
            "UPDATE webui_sessions SET revoked_at = ? WHERE secret_digest = ? AND revoked_at IS NULL",
        )
        .await?;
        let done = sqlx::query(&sql).bind(now).bind(secret_digest).execute(self.pool).await?;
        Ok(done.rows_affected() > 0)
    }

    /// Revoke every session at `now`. Returns how many were revoked.
    pub async fn revoke_all(&self, now: i64) -> Result<u64> {
        let sql = portable(
            self.pool,
            "UPDATE webui_sessions SET revoked_at = ? WHERE revoked_at IS NULL",
        )
        .await?;
        let done = sqlx::query(&sql).bind(now).execute(self.pool).await?;
        Ok(done.rows_affected())
    }

    /// Delete every row that expired by `now` or was revoked. Returns how many
    /// were deleted.
    pub async fn prune(&self, now: i64) -> Result<u64> {
        let sql = portable(
            self.pool,
            "DELETE FROM webui_sessions WHERE expires_at <= ? OR revoked_at IS NOT NULL",
        )
        .await?;
        let done = sqlx::query(&sql).bind(now).execute(self.pool).await?;
        Ok(done.rows_affected())
    }
}
