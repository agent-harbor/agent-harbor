// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-org executor-plane policy (Executor-Enrollment.md §2.4.5, §3.4.1).
//!
//! Two questions are answered from one row:
//!
//! * **Does this tenant offer `executor.self_enroll` at all?** The named-verb
//!   matrix (`ah_platform_api::middleware::role_grants`) answers "does this
//!   *role* grant the verb?"; it is deliberately not the place to express "this
//!   organization does not want personal laptops in its fleet", which is a
//!   tenant policy rather than a role definition. §2.4.5 requires that
//!   revocation to be possible org-wide and to fail *closed* with a diagnostic
//!   that names the policy — hence [`OrgExecutorPolicy::policy_name`].
//!
//! * **What was in force when a decision was made?** §3.4.1 pins both
//!   `policy_version` and `access_epoch` on every `policy_decision_log` row.
//!   `access_epoch` is the tenant's membership/permission generation, bumped
//!   when a member's roles change or they are removed from the org; it lives
//!   here because the same administrative act that changes the policy changes
//!   the epoch, and because the decision path then needs one row read rather
//!   than two.
//!
//! An **absent row is the default policy**, not an error: a tenant that has
//! never expressed a policy behaves exactly as §2.4.5 specifies.

use sqlx::Row;

use crate::connection::Database;
use crate::dialect::portable_conn;
use crate::{Error, Result};

/// The default policy name, used when a tenant has no row. It is what a
/// `403 self_enroll_forbidden` body names so the daemon's diagnostic points at
/// something an administrator can actually look up.
pub const DEFAULT_SELF_ENROLL_POLICY_NAME: &str = "executor.self_enroll.default";

/// The default policy version pinned onto decisions for a tenant with no row.
pub const DEFAULT_POLICY_VERSION: &str = "v1";

/// One tenant's executor-plane policy, or the defaults when it has no row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgExecutorPolicy {
    pub org_id: String,
    /// Whether the tenant offers `executor.self_enroll`. `false` is the
    /// org-wide revocation of §2.4.5.
    pub self_enroll_allowed: bool,
    /// The policy an administrator would look up to understand a denial.
    pub policy_name: String,
    /// Pinned onto every `policy_decision_log` row this tenant produces.
    pub policy_version: String,
    /// The tenant's membership/permission generation (§3.4.1).
    pub access_epoch: i64,
}

impl OrgExecutorPolicy {
    /// The policy in force for a tenant that has never expressed one.
    pub fn defaults_for(org_id: &str) -> Self {
        Self {
            org_id: org_id.to_string(),
            self_enroll_allowed: true,
            policy_name: DEFAULT_SELF_ENROLL_POLICY_NAME.to_string(),
            policy_version: DEFAULT_POLICY_VERSION.to_string(),
            access_epoch: 0,
        }
    }
}

/// Read/write access to `org_executor_policies`.
///
/// Every operation runs in its own [`Database::begin_tenant_tx`] for the org
/// it names: a signed transaction on hosted PostgreSQL, where the table is
/// forced-RLS, and an ordinary transaction on SQLite. This is load-bearing for
/// the read: under forced RLS an unsigned read sees no row, and an absent row
/// is the *default* policy, so an unsigned [`Self::get_or_default`] would
/// silently ignore an org-wide revocation and pin `access_epoch` 0.
pub struct OrgExecutorPolicyStore<'a> {
    database: &'a Database,
}

impl<'a> OrgExecutorPolicyStore<'a> {
    pub fn new(database: &'a Database) -> Self {
        Self { database }
    }

    /// The policy in force for `org_id`, falling back to
    /// [`OrgExecutorPolicy::defaults_for`] when the tenant has no row, read in
    /// its own [`Database::begin_tenant_tx`] transaction.
    pub async fn get_or_default(&self, org_id: &str) -> Result<OrgExecutorPolicy> {
        let mut tx = self.database.begin_tenant_tx(org_id).await?;
        let policy = Self::get_or_default_on(&mut tx, org_id).await?;
        tx.commit().await?;
        Ok(policy)
    }

    /// [`Self::get_or_default`] on a caller-owned connection, which must be a
    /// transaction signed for `org_id` ([`Database::begin_tenant_tx`]) on
    /// hosted PostgreSQL: there an unsigned read sees no row and would answer
    /// the default policy. A caller that decides and records a decision in one
    /// transaction reads the policy it pins through this.
    pub async fn get_or_default_on(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
    ) -> Result<OrgExecutorPolicy> {
        let sql = portable_conn(
            conn,
            r#"
            SELECT org_id, self_enroll_allowed, policy_name, policy_version, access_epoch
            FROM org_executor_policies
            WHERE org_id = ?
            "#,
        );
        let row = sqlx::query(&sql).bind(org_id).fetch_optional(&mut *conn).await?;
        match row {
            None => Ok(OrgExecutorPolicy::defaults_for(org_id)),
            Some(row) => Ok(OrgExecutorPolicy {
                org_id: row.try_get("org_id").map_err(Error::Database)?,
                self_enroll_allowed: row
                    .try_get::<i64, _>("self_enroll_allowed")
                    .map_err(Error::Database)?
                    != 0,
                policy_name: row.try_get("policy_name").map_err(Error::Database)?,
                policy_version: row.try_get("policy_version").map_err(Error::Database)?,
                access_epoch: row.try_get("access_epoch").map_err(Error::Database)?,
            }),
        }
    }

    /// Set (or clear) the org-wide `executor.self_enroll` revocation.
    ///
    /// Changing the policy bumps `access_epoch`, so a decision recorded under
    /// the old policy is distinguishable from one recorded under the new one
    /// even when the version string is unchanged.
    ///
    /// One upsert, the transaction's only statement, computes the new epoch
    /// from the stored one, so two concurrent writers cannot both claim the
    /// same epoch, and a SQLite transaction never reads before it writes.
    ///
    /// Hosted PostgreSQL grants the request role SELECT only on this table: no
    /// hosted request path writes it yet, so there this fails with a
    /// permission error rather than letting a tenant request rewrite policy.
    pub async fn set_self_enroll_allowed(
        &self,
        org_id: &str,
        allowed: bool,
        policy_name: &str,
        policy_version: &str,
        updated_at_unix: i64,
    ) -> Result<OrgExecutorPolicy> {
        let mut tx = self.database.begin_tenant_tx(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            INSERT INTO org_executor_policies (
                org_id, self_enroll_allowed, policy_name, policy_version,
                access_epoch, updated_at
            ) VALUES (?, ?, ?, ?, 1, ?)
            ON CONFLICT(org_id) DO UPDATE SET
                self_enroll_allowed = excluded.self_enroll_allowed,
                policy_name = excluded.policy_name,
                policy_version = excluded.policy_version,
                access_epoch = org_executor_policies.access_epoch + 1,
                updated_at = excluded.updated_at
            RETURNING access_epoch
            "#,
        );
        let access_epoch: i64 = sqlx::query(&sql)
            .bind(org_id)
            .bind(i64::from(allowed))
            .bind(policy_name)
            .bind(policy_version)
            .bind(updated_at_unix)
            .fetch_one(tx.as_mut())
            .await?
            .try_get("access_epoch")
            .map_err(Error::Database)?;
        tx.commit().await?;
        Ok(OrgExecutorPolicy {
            org_id: org_id.to_string(),
            self_enroll_allowed: allowed,
            policy_name: policy_name.to_string(),
            policy_version: policy_version.to_string(),
            access_epoch,
        })
    }

    /// Bump the tenant's membership/permission generation without changing the
    /// policy itself.
    ///
    /// This is the hook the membership-mutation path calls when a member's
    /// roles change or they are removed from the org (§3.4.1). Fleet Connect M1
    /// *reads* the epoch onto every decision; no production path calls this
    /// yet (the membership writers are not wired), so hosted PostgreSQL grants
    /// the request role no write on the table and this fails there with a
    /// permission error until a writer is designed and granted.
    ///
    /// Like [`Self::set_self_enroll_allowed`], one upsert computes the new
    /// epoch from the stored one. A tenant without a row gets the default
    /// policy with epoch 1.
    pub async fn bump_access_epoch(&self, org_id: &str, updated_at_unix: i64) -> Result<i64> {
        let mut tx = self.database.begin_tenant_tx(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            INSERT INTO org_executor_policies (
                org_id, self_enroll_allowed, policy_name, policy_version,
                access_epoch, updated_at
            ) VALUES (?, 1, ?, ?, 1, ?)
            ON CONFLICT(org_id) DO UPDATE SET
                access_epoch = org_executor_policies.access_epoch + 1,
                updated_at = excluded.updated_at
            RETURNING access_epoch
            "#,
        );
        let access_epoch: i64 = sqlx::query(&sql)
            .bind(org_id)
            .bind(DEFAULT_SELF_ENROLL_POLICY_NAME)
            .bind(DEFAULT_POLICY_VERSION)
            .bind(updated_at_unix)
            .fetch_one(tx.as_mut())
            .await?
            .try_get("access_epoch")
            .map_err(Error::Database)?;
        tx.commit().await?;
        Ok(access_epoch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    #[tokio::test]
    async fn an_absent_row_means_self_enroll_is_offered() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = OrgExecutorPolicyStore::new(&db);
        let policy = store.get_or_default("org-never-configured").await.expect("read");
        assert!(policy.self_enroll_allowed);
        assert_eq!(policy.policy_name, DEFAULT_SELF_ENROLL_POLICY_NAME);
        assert_eq!(policy.policy_version, DEFAULT_POLICY_VERSION);
        assert_eq!(policy.access_epoch, 0);
    }

    #[tokio::test]
    async fn revoking_org_wide_persists_and_bumps_the_access_epoch() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = OrgExecutorPolicyStore::new(&db);

        let revoked = store
            .set_self_enroll_allowed("org-a", false, "acme-no-personal-laptops", "v2", 100)
            .await
            .expect("revoke");
        assert!(!revoked.self_enroll_allowed);
        assert_eq!(revoked.access_epoch, 1);

        let read_back = store.get_or_default("org-a").await.expect("read");
        assert_eq!(read_back, revoked);
        assert_eq!(read_back.policy_name, "acme-no-personal-laptops");

        // Another tenant is untouched by org-a's revocation.
        assert!(store.get_or_default("org-b").await.expect("read").self_enroll_allowed);

        // Re-granting bumps the epoch again rather than resetting it.
        let regranted = store
            .set_self_enroll_allowed("org-a", true, "acme-personal-laptops-ok", "v3", 200)
            .await
            .expect("regrant");
        assert!(regranted.self_enroll_allowed);
        assert_eq!(regranted.access_epoch, 2);
    }

    #[tokio::test]
    async fn bumping_the_epoch_preserves_the_policy() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = OrgExecutorPolicyStore::new(&db);
        store
            .set_self_enroll_allowed("org-a", false, "acme-locked", "v2", 100)
            .await
            .expect("revoke");

        let epoch = store.bump_access_epoch("org-a", 150).await.expect("bump");
        assert_eq!(epoch, 2);

        let policy = store.get_or_default("org-a").await.expect("read");
        assert!(
            !policy.self_enroll_allowed,
            "a membership change must not re-grant the verb"
        );
        assert_eq!(policy.policy_name, "acme-locked");
        assert_eq!(policy.access_epoch, 2);
    }
}
