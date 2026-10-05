// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Crypto-vault team-membership authority — Durable-Execution-State-and-HA M5 (§4).
//!
//! # This is the CRYPTO KEY DIRECTORY, not the real team-ownership membership
//!
//! One of THREE unrelated "team" concepts (see [`crate::team_members`] for the
//! full disambiguation): this store is over `vault_team_members`, a
//! credential-vault directory of published public keys keyed by a **free-form**
//! logical `team_id` string (this module's own tests insert the literal
//! `"team"`). It is NOT the first-class org-ownership team (`teams` /
//! `team_members`, [`crate::team_members::TeamMemberStore`]) and it carries NO
//! foreign key to `teams(id)` — the `team_id` here is a logical crypto-group
//! label, deliberately a separate namespace (OT3 §"vault FK decision").
//!
//! Internal owner routing re-checks **current membership/permissions against
//! the DB** for destructive/privileged actions rather than trusting a forwarded
//! role or cached claim. This store is the live membership read it uses, over
//! the `vault_team_members` directory (the platform's team-membership metadata
//! authority): a user is an authorized member of a crypto team iff a current row
//! exists for `(org_id, team_id, member_id = user_id)`. Since the vault storage
//! split (`20261004000001_vault_storage_split`) that relation holds
//! organization directories only, with a non-null `org_id` in its key
//! `(org_id, user_id, team_id, member_id)`; personal directory entries live in
//! `user_vault_team_members` and never authorize an organization's action.
//!
//! It is deliberately a tiny, dependency-free read so the routing layer (and any
//! REST handler) can re-check membership without pulling in the larger vault
//! subsystem.

use sqlx::{AnyPool, Row};

use crate::dialect::portable;

/// Errors specific to the membership store.
#[derive(Debug, thiserror::Error)]
pub enum MembershipError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Result alias.
pub type MembershipResult<T> = std::result::Result<T, MembershipError>;

/// Live team-membership authority over `vault_team_members`.
pub struct TeamMembershipStore<'a> {
    pool: &'a AnyPool,
}

// Read-routing policy (Durable-Execution-State-and-HA §4): membership is an
// authorization input, so its reads MUST be strong/primary — a replica's lag
// could otherwise admit a just-revoked member. `Database::store_pool` pins this
// store to the writer pool.
impl crate::connection::RoutedReads for TeamMembershipStore<'_> {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

impl<'a> TeamMembershipStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// `true` iff `member_id` is currently a member of `team_id` within
    /// `org_id`. A LIVE DB read (never a cached role): the answer reflects the
    /// directory at call time, so a revoked member is denied immediately.
    pub async fn is_member(
        &self,
        org_id: &str,
        team_id: &str,
        member_id: &str,
    ) -> MembershipResult<bool> {
        let sql = portable(
            self.pool,
            r#"
            SELECT COUNT(*) AS n FROM vault_team_members
             WHERE org_id = ? AND team_id = ? AND member_id = ?
            "#,
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(team_id)
            .bind(member_id)
            .fetch_one(self.pool)
            .await?;
        Ok(row.try_get::<i64, _>("n")? > 0)
    }

    /// Test/admin support: add a membership directory row (the minimal columns
    /// the membership re-check reads). `user_id` is the owning user; for the
    /// routing re-check the relevant identity is `member_id`. Seeds the owning
    /// `users` row first so the FK holds on PostgreSQL too.
    pub async fn upsert_member_for_test(
        &self,
        user_id: &str,
        org_id: &str,
        team_id: &str,
        member_id: &str,
    ) -> MembershipResult<()> {
        let now = crate::db_time::db_now(self.pool).await?;
        let users_sql = portable(
            self.pool,
            r#"
            INSERT INTO users (id, email, created_at, updated_at)
            VALUES (?, ?, ?, ?)
            ON CONFLICT(id) DO NOTHING
            "#,
        )
        .await?;
        sqlx::query(&users_sql)
            .bind(user_id)
            .bind(format!("{user_id}@example.test"))
            .bind(&now)
            .bind(&now)
            .execute(self.pool)
            .await?;
        let id = format!("{user_id}:{org_id}:{team_id}:{member_id}");
        let members_sql = portable(
            self.pool,
            r#"
            INSERT INTO vault_team_members
                (id, user_id, org_id, team_id, member_id, x25519_public,
                 ed25519_public, is_refresher, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, '', '', 0, ?, ?)
            ON CONFLICT(org_id, user_id, team_id, member_id) DO UPDATE SET
                updated_at = excluded.updated_at
            "#,
        )
        .await?;
        sqlx::query(&members_sql)
            .bind(&id)
            .bind(user_id)
            .bind(org_id)
            .bind(team_id)
            .bind(member_id)
            .bind(&now)
            .bind(&now)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Test/admin support: revoke a membership directory row.
    pub async fn revoke_member_for_test(
        &self,
        team_id: &str,
        member_id: &str,
    ) -> MembershipResult<()> {
        let sql = portable(
            self.pool,
            "DELETE FROM vault_team_members WHERE team_id = ? AND member_id = ?",
        )
        .await?;
        sqlx::query(&sql).bind(team_id).bind(member_id).execute(self.pool).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    #[tokio::test]
    async fn membership_is_a_live_db_read() {
        let db = Database::open_in_memory().await.unwrap();
        let store = TeamMembershipStore::new(db.pool());
        assert!(!store.is_member("t", "team", "u").await.unwrap());
        store.upsert_member_for_test("u", "t", "team", "u").await.unwrap();
        assert!(store.is_member("t", "team", "u").await.unwrap());
        // Revocation is reflected immediately on the next read.
        store.revoke_member_for_test("team", "u").await.unwrap();
        assert!(!store.is_member("t", "team", "u").await.unwrap());
    }
}
