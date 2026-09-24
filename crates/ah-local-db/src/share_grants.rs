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
//! Mint / list / revoke are the owner's operations. Each one runs in its own
//! signed tenant transaction ([`Database::begin_tenant_tx`]) for the owning
//! org, so on hosted PostgreSQL the forced `ah_tenant_isolation` policy on
//! `share_grants` binds them to that org in the database, not only in the
//! `WHERE` clause.
//!
//! **Permalink resolution deliberately crosses orgs**: a capability token is
//! precisely the mechanism by which someone outside the owning org may reach
//! one session at the granted scope, so the resolver has no org context to
//! sign. [`ShareGrantStore::resolve_for_session`] therefore resolves by the
//! permalink's `(session_id, token)` pair only, and returns only a live grant
//! (not revoked, not expired). On hosted PostgreSQL it goes through the
//! SECURITY DEFINER function [`HOSTED_SHARE_GRANT_RESOLVER_FUNCTION`], which
//! ah-migrate converges; the request role cannot read the table outside its
//! signed org. There is intentionally no lookup by token alone and no listing
//! across orgs.

use sqlx::{Any, Row, Transaction};

use crate::Result;
use crate::connection::{Database, DatabaseBackend};
use crate::dialect::portable_conn;

/// Name of the hosted PostgreSQL permalink resolver: a SECURITY DEFINER
/// function in `public`, owned by the platform schema-owner role, with a
/// pinned `search_path` and EXECUTE granted only to the request role.
/// ah-migrate converges it and the real-hosted boot check in ah-rest-server
/// refuses startup when its hardening drifts.
pub const HOSTED_SHARE_GRANT_RESOLVER_FUNCTION: &str = "share_grant_for_session_token";

/// The resolver's argument list as `pg_get_function_arguments` prints it.
pub const HOSTED_SHARE_GRANT_RESOLVER_ARGUMENTS: &str = "p_session_id text, p_token text";

/// The resolver's result type as `pg_get_function_result` prints it: only the
/// scoped descriptor fields permalink resolution needs. The token, the
/// creator, the creation time and the revocation time are never returned.
pub const HOSTED_SHARE_GRANT_RESOLVER_RESULT: &str = "TABLE(grant_id text, org_id text, mode text, \
     scope text, expires_at bigint, max_drivers bigint, approval_policy text)";

/// The resolver's pinned `search_path` (`pg_catalog` first, so no object in
/// `public` can shadow a built-in operator or function in its body).
pub const HOSTED_SHARE_GRANT_RESOLVER_SEARCH_PATH: &str = "pg_catalog, public";

/// The resolver's exact SQL body. It returns at most one row (`token` is
/// UNIQUE) and only when BOTH the session id and the token match a grant that
/// is not revoked and not expired in database time. Plain equality is used:
/// SQL has no constant-time comparison, and the pair lookup is an index probe.
pub const HOSTED_SHARE_GRANT_RESOLVER_BODY: &str = "
    SELECT grant_row.id, grant_row.org_id, grant_row.mode, grant_row.scope,
           grant_row.expires_at, grant_row.max_drivers, grant_row.approval_policy
    FROM public.share_grants AS grant_row
    WHERE grant_row.session_id = p_session_id
      AND grant_row.token = p_token
      AND grant_row.revoked_at IS NULL
      AND (grant_row.expires_at IS NULL
           OR grant_row.expires_at > EXTRACT(EPOCH FROM now()))
";

/// The SELECT-only policy that lets the resolver's owner read `share_grants`
/// without an org context (the org is inside the row being resolved). It
/// applies only to the NOLOGIN schema-owner role, never to the request role.
pub const HOSTED_SHARE_GRANT_RESOLVER_POLICY: &str = "ah_owner_share_grant_resolver";

/// A persisted share-grant row, as its owning org sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareGrantRecord {
    /// Unique grant id (UUID/ULID).
    pub id: String,
    /// The session this grant authorizes reaching.
    pub session_id: String,
    /// The owning tenant.
    pub org_id: String,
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

/// A live grant resolved from a permalink's `(session_id, token)` pair: only
/// the scoped descriptor fields the resolver needs. A resolved grant is never
/// revoked and was unexpired when it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedShareGrant {
    /// Unique grant id.
    pub id: String,
    /// The session the permalink addressed (and the grant is bound to).
    pub session_id: String,
    /// The owning tenant.
    pub org_id: String,
    /// Capability mode tag: `view` | `suggest` | `drive`.
    pub mode: String,
    /// Audience scope tag: `anyone_with_link` | `signed_in` | `org_members`.
    pub scope: String,
    /// Expiry, unix epoch seconds. `None` = no expiry.
    pub expires_at: Option<i64>,
    /// Concurrency cap for drive links.
    pub max_drivers: Option<i64>,
    /// Approval routing policy for suggest grants.
    pub approval_policy: Option<String>,
}

/// Parameters for minting a new grant.
#[derive(Debug, Clone)]
pub struct NewShareGrant {
    /// Unique grant id (UUID/ULID).
    pub id: String,
    /// Target session.
    pub session_id: String,
    /// Owning tenant.
    pub org_id: String,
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

/// Store for `share_grant` rows over a borrowed [`Database`].
#[derive(Clone)]
pub struct ShareGrantStore<'a> {
    database: &'a Database,
}

impl<'a> ShareGrantStore<'a> {
    /// Create a new store over the given database. Owner operations open a
    /// signed tenant transaction for their org; permalink resolution uses the
    /// hosted SECURITY DEFINER resolver on PostgreSQL.
    pub fn new(database: &'a Database) -> Self {
        Self { database }
    }

    fn row_to_record(row: &sqlx::any::AnyRow) -> Result<ShareGrantRecord> {
        Ok(ShareGrantRecord {
            id: row.try_get("id")?,
            session_id: row.try_get("session_id")?,
            org_id: row.try_get("org_id")?,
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

    const SELECT_COLS: &'static str = "id, session_id, org_id, created_by, mode, scope, token, \
         expires_at, revoked_at, max_drivers, approval_policy, created_at";

    async fn begin_owner_tx(&self, org_id: &str) -> Result<Transaction<'a, Any>> {
        self.database.begin_tenant_tx(org_id).await
    }

    /// Mint (persist) a new grant in a signed transaction for its owning org.
    pub async fn create(&self, grant: &NewShareGrant) -> Result<()> {
        let mut tx = self.begin_owner_tx(&grant.org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "INSERT INTO share_grants \
                (id, session_id, org_id, created_by, mode, scope, token, \
                 expires_at, revoked_at, max_drivers, approval_policy, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?, ?)",
        );
        sqlx::query(&sql)
            .bind(&grant.id)
            .bind(&grant.session_id)
            .bind(&grant.org_id)
            .bind(&grant.created_by)
            .bind(&grant.mode)
            .bind(&grant.scope)
            .bind(&grant.token)
            .bind(grant.expires_at)
            .bind(grant.max_drivers)
            .bind(&grant.approval_policy)
            .bind(grant.created_at)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Resolve a permalink: the live grant bound to BOTH `session_id` and
    /// `token`, or `None` when no grant matches the pair, or the matching grant
    /// is revoked or expired (database time). This crosses orgs by design (the
    /// grantee may be outside the owning org) and is the only cross-org read;
    /// it cannot look a token up without its session, and cannot list.
    pub async fn resolve_for_session(
        &self,
        session_id: &str,
        token: &str,
    ) -> Result<Option<ResolvedShareGrant>> {
        let sql = match self.database.backend() {
            DatabaseBackend::Postgres => format!(
                "SELECT grant_id, org_id, mode, scope, expires_at, max_drivers, approval_policy \
                 FROM {HOSTED_SHARE_GRANT_RESOLVER_FUNCTION}($1, $2)"
            ),
            // Local single-user SQLite has no row-level security; the same
            // predicate the hosted resolver enforces is applied here.
            DatabaseBackend::Sqlite => "SELECT id AS grant_id, org_id, mode, scope, expires_at, \
                        max_drivers, approval_policy \
                 FROM share_grants \
                 WHERE session_id = ? AND token = ? AND revoked_at IS NULL \
                   AND (expires_at IS NULL \
                        OR expires_at > CAST(strftime('%s', 'now') AS INTEGER)) \
                 LIMIT 1"
                .to_string(),
        };
        let row = sqlx::query(&sql)
            .bind(session_id)
            .bind(token)
            .fetch_optional(self.database.pool())
            .await?;
        row.map(|row| {
            Ok(ResolvedShareGrant {
                id: row.try_get("grant_id")?,
                session_id: session_id.to_string(),
                org_id: row.try_get("org_id")?,
                mode: row.try_get("mode")?,
                scope: row.try_get("scope")?,
                expires_at: row.try_get("expires_at")?,
                max_drivers: row.try_get("max_drivers")?,
                approval_policy: row.try_get("approval_policy")?,
            })
        })
        .transpose()
    }

    /// Fetch a grant by id, scoped to a tenant (list/revoke ownership check).
    pub async fn get_for_tenant(&self, id: &str, org_id: &str) -> Result<Option<ShareGrantRecord>> {
        let mut tx = self.begin_owner_tx(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {} FROM share_grants WHERE id = ? AND org_id = ? LIMIT 1",
                Self::SELECT_COLS
            ),
        );
        let row = sqlx::query(&sql).bind(id).bind(org_id).fetch_optional(tx.as_mut()).await?;
        tx.commit().await?;
        row.map(|r| Self::row_to_record(&r)).transpose()
    }

    /// List all grants for a session within a tenant, most recent first.
    pub async fn list_for_session(
        &self,
        session_id: &str,
        org_id: &str,
    ) -> Result<Vec<ShareGrantRecord>> {
        let mut tx = self.begin_owner_tx(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {} FROM share_grants \
                 WHERE session_id = ? AND org_id = ? \
                 ORDER BY created_at DESC, id DESC",
                Self::SELECT_COLS
            ),
        );
        let rows = sqlx::query(&sql).bind(session_id).bind(org_id).fetch_all(tx.as_mut()).await?;
        tx.commit().await?;
        rows.iter().map(Self::row_to_record).collect()
    }

    /// Revoke a grant (set `revoked_at`), scoped to a tenant. Returns `true`
    /// when a matching, not-already-revoked grant was revoked. Idempotent: a
    /// second revoke returns `false`. Revocation is an UPDATE; grants are
    /// never deleted.
    pub async fn revoke(&self, id: &str, org_id: &str, revoked_at: i64) -> Result<bool> {
        let mut tx = self.begin_owner_tx(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE share_grants SET revoked_at = ? \
             WHERE id = ? AND org_id = ? AND revoked_at IS NULL",
        );
        let result = sqlx::query(&sql)
            .bind(revoked_at)
            .bind(id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() > 0)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]
    use super::*;

    fn sample(id: &str, session: &str, tenant: &str, token: &str) -> NewShareGrant {
        NewShareGrant {
            id: id.to_string(),
            session_id: session.to_string(),
            org_id: tenant.to_string(),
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

    fn now_secs() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_secs() as i64
    }

    #[tokio::test]
    async fn create_and_resolve_by_session_and_token() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ShareGrantStore::new(&db);
        let mut grant = sample("g1", "S1", "t1", "tok-1");
        grant.max_drivers = Some(2);
        grant.approval_policy = Some("always_human".to_string());
        store.create(&grant).await.unwrap();

        let got = store.resolve_for_session("S1", "tok-1").await.unwrap().expect("resolved");
        assert_eq!(
            got,
            ResolvedShareGrant {
                id: "g1".to_string(),
                session_id: "S1".to_string(),
                org_id: "t1".to_string(),
                mode: "view".to_string(),
                scope: "anyone_with_link".to_string(),
                expires_at: None,
                max_drivers: Some(2),
                approval_policy: Some("always_human".to_string()),
            }
        );

        assert!(store.resolve_for_session("S1", "nope").await.unwrap().is_none());
        // The right token for a different session resolves nothing.
        assert!(store.resolve_for_session("S2", "tok-1").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn resolve_rejects_expired_grants() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ShareGrantStore::new(&db);
        let mut expired = sample("g1", "S1", "t1", "tok-expired");
        expired.expires_at = Some(now_secs() - 60);
        store.create(&expired).await.unwrap();
        let mut live = sample("g2", "S1", "t1", "tok-live");
        live.expires_at = Some(now_secs() + 3600);
        store.create(&live).await.unwrap();

        assert!(store.resolve_for_session("S1", "tok-expired").await.unwrap().is_none());
        assert_eq!(
            store.resolve_for_session("S1", "tok-live").await.unwrap().expect("live").id,
            "g2"
        );
    }

    #[tokio::test]
    async fn revoke_invalidates_only_that_grant() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ShareGrantStore::new(&db);
        store.create(&sample("g1", "S1", "t1", "tok-1")).await.unwrap();
        store.create(&sample("g2", "S1", "t1", "tok-2")).await.unwrap();

        assert!(store.revoke("g1", "t1", 2000).await.unwrap());
        // Second revoke is a no-op.
        assert!(!store.revoke("g1", "t1", 2001).await.unwrap());

        let g1 = store.get_for_tenant("g1", "t1").await.unwrap().unwrap();
        assert_eq!(g1.revoked_at, Some(2000));
        // A revoked grant no longer resolves.
        assert!(store.resolve_for_session("S1", "tok-1").await.unwrap().is_none());
        // The sibling grant is untouched.
        let g2 = store.get_for_tenant("g2", "t1").await.unwrap().unwrap();
        assert!(g2.revoked_at.is_none());
        assert!(store.resolve_for_session("S1", "tok-2").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn revoke_respects_tenant_scope() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ShareGrantStore::new(&db);
        store.create(&sample("g1", "S1", "t1", "tok-1")).await.unwrap();
        // A different tenant cannot revoke it, or even see it.
        assert!(!store.revoke("g1", "t2", 2000).await.unwrap());
        assert!(store.get_for_tenant("g1", "t2").await.unwrap().is_none());
        assert!(store.get_for_tenant("g1", "t1").await.unwrap().unwrap().revoked_at.is_none());
        assert!(store.resolve_for_session("S1", "tok-1").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn list_for_session_scoped_to_tenant() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = ShareGrantStore::new(&db);
        store.create(&sample("g1", "S1", "t1", "tok-1")).await.unwrap();
        store.create(&sample("g2", "S1", "t1", "tok-2")).await.unwrap();
        store.create(&sample("g3", "S1", "t2", "tok-3")).await.unwrap();
        store.create(&sample("g4", "S2", "t1", "tok-4")).await.unwrap();

        let listed = store.list_for_session("S1", "t1").await.unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().all(|g| g.session_id == "S1" && g.org_id == "t1"));
    }
}
