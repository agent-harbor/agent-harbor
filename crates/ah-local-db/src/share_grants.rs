// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Persisted `share_grant` capability records (Session-Sharing **M6**,
//! `Session-Sharing.md` §"Permalink and Token Model" / §"Access Control").
//!
//! A `share_grant` is a per-session capability behind a stable permalink. It
//! binds a `(session_id, mode, scope, exp)` tuple to an **opaque, revocable
//! token** carried in the permalink `st=<token>` query. The token is not a
//! secret embedded in the session — it is a random handle to this row, so the
//! server can revoke a link independently of the session by setting
//! `revoked_at` (leaving the session and every other grant untouched).
//!
//! # Tenancy
//!
//! Mint / list / revoke are tenant-scoped: they carry an explicit `tenant_id`
//! and never cross it. **Token resolution deliberately does not** — a capability
//! token is precisely the mechanism by which someone outside the owning tenant
//! may reach one session at the granted scope, so [`ShareGrantStore::get_by_token`]
//! resolves purely by token. The token's unguessability is its authorization;
//! `authorize_token` (in `ah-rest-api-contract`) then enforces revocation,
//! expiry, session-binding and mode.

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::dialect::portable;

/// A persisted share-grant row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareGrantRecord {
    /// Unique grant id (UUID/ULID).
    pub id: String,
    /// The session this grant authorizes reaching.
    pub session_id: String,
    /// The owning tenant.
    pub tenant_id: String,
    /// The owner who minted the share (`ah_user_id`), when known.
    pub created_by: Option<String>,
    /// Capability mode tag: `view` | `suggest` | `drive`.
    pub mode: String,
    /// Audience scope tag: `anyone_with_link` | `signed_in` | `org_members`.
    pub scope: String,
    /// Opaque capability token carried in the permalink.
    pub token: String,
    /// Expiry, unix epoch seconds. `None` = no expiry.
    pub expires_at: Option<i64>,
    /// Revocation time, unix epoch seconds. `Some` = revoked.
    pub revoked_at: Option<i64>,
    /// Concurrency cap for drive links.
    pub max_drivers: Option<i64>,
    /// Approval routing policy for suggest grants.
    pub approval_policy: Option<String>,
    /// Creation time, unix epoch seconds.
    pub created_at: i64,
}

/// Parameters for minting a new grant.
#[derive(Debug, Clone)]
pub struct NewShareGrant {
    /// Unique grant id (UUID/ULID).
    pub id: String,
    /// Target session.
    pub session_id: String,
    /// Owning tenant.
    pub tenant_id: String,
    /// Minting owner (`ah_user_id`), when known.
    pub created_by: Option<String>,
    /// Capability mode tag.
    pub mode: String,
    /// Audience scope tag.
    pub scope: String,
    /// Opaque capability token.
    pub token: String,
    /// Expiry, unix epoch seconds.
    pub expires_at: Option<i64>,
    /// Concurrency cap for drive links.
    pub max_drivers: Option<i64>,
    /// Approval routing policy tag.
    pub approval_policy: Option<String>,
    /// Creation time, unix epoch seconds.
    pub created_at: i64,
}

/// Store for `share_grant` rows over a borrowed pool.
#[derive(Clone)]
pub struct ShareGrantStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> ShareGrantStore<'a> {
    /// Create a new store over the given pool.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    fn row_to_record(row: &sqlx::any::AnyRow) -> Result<ShareGrantRecord> {
        Ok(ShareGrantRecord {
            id: row.try_get("id")?,
            session_id: row.try_get("session_id")?,
            tenant_id: row.try_get("tenant_id")?,
            created_by: row.try_get("created_by")?,
            mode: row.try_get("mode")?,
            scope: row.try_get("scope")?,
            token: row.try_get("token")?,
            expires_at: row.try_get("expires_at")?,
            revoked_at: row.try_get("revoked_at")?,
            max_drivers: row.try_get("max_drivers")?,
            approval_policy: row.try_get("approval_policy")?,
            created_at: row.try_get("created_at")?,
        })
    }

    const SELECT_COLS: &'static str = "id, session_id, tenant_id, created_by, mode, scope, token, \
         expires_at, revoked_at, max_drivers, approval_policy, created_at";

    /// Mint (persist) a new grant.
    pub async fn create(&self, grant: &NewShareGrant) -> Result<()> {
        let sql = portable(
            self.pool,
            "INSERT INTO share_grants \
                (id, session_id, tenant_id, created_by, mode, scope, token, \
                 expires_at, revoked_at, max_drivers, approval_policy, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?, ?)",
        )
        .await?;
        sqlx::query(&sql)
            .bind(&grant.id)
            .bind(&grant.session_id)
            .bind(&grant.tenant_id)
            .bind(&grant.created_by)
            .bind(&grant.mode)
            .bind(&grant.scope)
            .bind(&grant.token)
            .bind(grant.expires_at)
            .bind(grant.max_drivers)
            .bind(&grant.approval_policy)
            .bind(grant.created_at)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Resolve a grant by its opaque token (capability lookup; unscoped by
    /// tenant). Returns `None` if no such token exists.
    pub async fn get_by_token(&self, token: &str) -> Result<Option<ShareGrantRecord>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {} FROM share_grants WHERE token = ? LIMIT 1",
                Self::SELECT_COLS
            ),
        )
        .await?;
        let row = sqlx::query(&sql).bind(token).fetch_optional(self.pool).await?;
        row.map(|r| Self::row_to_record(&r)).transpose()
    }

    /// Fetch a grant by id, scoped to a tenant (list/revoke ownership check).
    pub async fn get_for_tenant(
        &self,
        id: &str,
        tenant_id: &str,
    ) -> Result<Option<ShareGrantRecord>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {} FROM share_grants WHERE id = ? AND tenant_id = ? LIMIT 1",
                Self::SELECT_COLS
            ),
        )
        .await?;
        let row = sqlx::query(&sql).bind(id).bind(tenant_id).fetch_optional(self.pool).await?;
        row.map(|r| Self::row_to_record(&r)).transpose()
    }

    /// List all grants for a session within a tenant, most recent first.
    pub async fn list_for_session(
        &self,
        session_id: &str,
        tenant_id: &str,
    ) -> Result<Vec<ShareGrantRecord>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {} FROM share_grants \
                 WHERE session_id = ? AND tenant_id = ? \
                 ORDER BY created_at DESC, id DESC",
                Self::SELECT_COLS
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(session_id).bind(tenant_id).fetch_all(self.pool).await?;
        rows.iter().map(Self::row_to_record).collect()
    }

    /// Revoke a grant (set `revoked_at`), scoped to a tenant. Returns `true`
    /// when a matching, not-already-revoked grant was revoked. Idempotent: a
    /// second revoke returns `false`.
    pub async fn revoke(&self, id: &str, tenant_id: &str, revoked_at: i64) -> Result<bool> {
        let sql = portable(
            self.pool,
            "UPDATE share_grants SET revoked_at = ? \
             WHERE id = ? AND tenant_id = ? AND revoked_at IS NULL",
        )
        .await?;
        let result = sqlx::query(&sql)
            .bind(revoked_at)
            .bind(id)
            .bind(tenant_id)
            .execute(self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]
    use super::*;
    use crate::connection::Database;

    fn sample(id: &str, session: &str, tenant: &str, token: &str) -> NewShareGrant {
        NewShareGrant {
            id: id.to_string(),
            session_id: session.to_string(),
            tenant_id: tenant.to_string(),
            created_by: Some("owner-1".to_string()),
            mode: "view".to_string(),
            scope: "anyone_with_link".to_string(),
            token: token.to_string(),
            expires_at: None,
            max_drivers: None,
            approval_policy: None,
            created_at: 1000,
        }
    }

    #[tokio::test]
    async fn create_and_resolve_by_token() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ShareGrantStore::new(db.pool());
        store.create(&sample("g1", "S1", "t1", "tok-1")).await.unwrap();

        let got = store.get_by_token("tok-1").await.unwrap().expect("resolved");
        assert_eq!(got.id, "g1");
        assert_eq!(got.session_id, "S1");
        assert_eq!(got.mode, "view");
        assert!(got.revoked_at.is_none());

        assert!(store.get_by_token("nope").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn revoke_invalidates_only_that_grant() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ShareGrantStore::new(db.pool());
        store.create(&sample("g1", "S1", "t1", "tok-1")).await.unwrap();
        store.create(&sample("g2", "S1", "t1", "tok-2")).await.unwrap();

        assert!(store.revoke("g1", "t1", 2000).await.unwrap());
        // Second revoke is a no-op.
        assert!(!store.revoke("g1", "t1", 2001).await.unwrap());

        let g1 = store.get_by_token("tok-1").await.unwrap().unwrap();
        assert_eq!(g1.revoked_at, Some(2000));
        // The sibling grant is untouched.
        let g2 = store.get_by_token("tok-2").await.unwrap().unwrap();
        assert!(g2.revoked_at.is_none());
    }

    #[tokio::test]
    async fn revoke_respects_tenant_scope() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ShareGrantStore::new(db.pool());
        store.create(&sample("g1", "S1", "t1", "tok-1")).await.unwrap();
        // A different tenant cannot revoke it.
        assert!(!store.revoke("g1", "t2", 2000).await.unwrap());
        assert!(store.get_by_token("tok-1").await.unwrap().unwrap().revoked_at.is_none());
    }

    #[tokio::test]
    async fn list_for_session_scoped_to_tenant() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ShareGrantStore::new(db.pool());
        store.create(&sample("g1", "S1", "t1", "tok-1")).await.unwrap();
        store.create(&sample("g2", "S1", "t1", "tok-2")).await.unwrap();
        store.create(&sample("g3", "S1", "t2", "tok-3")).await.unwrap();
        store.create(&sample("g4", "S2", "t1", "tok-4")).await.unwrap();

        let listed = store.list_for_session("S1", "t1").await.unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().all(|g| g.session_id == "S1" && g.tenant_id == "t1"));
    }
}
