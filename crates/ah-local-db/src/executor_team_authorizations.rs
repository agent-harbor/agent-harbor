// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor → team authorizations (Org/Team separation OT5).
//!
//! A team-enrolled executor is bound to a single team by the `team_id` on its
//! enrollment record (`issued_svids` / `managed_executors`). This store backs the
//! second enrollment surface — the `executor_team_authorizations` join table —
//! which lets that executor serve SEVERAL teams within its org: one row grants
//! the executor to one additional team.
//!
//! See specs/Organizations-and-Teams.md (§Implementation Scope →
//! Executors) and Org-Team.milestones.org (OT5).
//!
//! ## Isolation
//!
//! The row carries a denormalized `org_id` (== the executor's org). Org stays
//! the RLS isolation boundary; the team is an intra-org selection refinement, so
//! there is no `team_id` RLS predicate. On the hosted (PostgreSQL) twin the
//! denormalized `org_id` makes the row inherit the same forced-RLS
//! `org_id = current_org_id()` policy as `managed_executors`/`team_members`.
//!
//! Because of that policy, a hosted request can only grant or revoke an
//! authorization inside a transaction that pinned the signed org context: on a
//! bare pool connection of the non-owner request role the INSERT fails the
//! policy's WITH CHECK and the DELETE matches no row. The grant and the revoke
//! therefore also exist as connection-scoped associated functions
//! ([`ExecutorTeamAuthorizationStore::authorize_on`],
//! [`ExecutorTeamAuthorizationStore::revoke_on`]) that run on the caller's
//! connection — the platform's `security::begin_org_tx` transaction, or
//! [`crate::Database::begin_tenant_tx`] — so a caller's team guard and the
//! write are one org-scoped transaction. The pool methods delegate to them.
//! Each issues exactly one statement (a write).

use sqlx::{AnyPool, Row};
use uuid::Uuid;

use crate::db_time::conn_is_postgres;
use crate::dialect::{portable, portable_conn};
use crate::{Error, Result};

/// One `(executor_id, org_id, team_id)` authorization: "this executor may serve
/// this team within this org".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutorTeamAuthorization {
    pub executor_id: String,
    pub org_id: String,
    pub team_id: String,
}

/// CRUD + membership queries over `executor_team_authorizations`.
pub struct ExecutorTeamAuthorizationStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> ExecutorTeamAuthorizationStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Authorize `executor_id` (in `org_id`) to serve `team_id`. Idempotent: a
    /// repeat authorization for the same `(executor, org, team)` is a no-op
    /// rather than a UNIQUE violation, so re-granting is safe.
    ///
    /// Runs on a pooled connection with no org context; see
    /// [`Self::authorize_on`] for the transaction-scoped form.
    pub async fn authorize(&self, executor_id: &str, org_id: &str, team_id: &str) -> Result<()> {
        let mut conn = self.pool.acquire().await?;
        Self::authorize_on(&mut conn, executor_id, org_id, team_id).await?;
        Ok(())
    }

    /// [`Self::authorize`] on a caller-owned connection, normally the caller's
    /// signed org transaction (see the module docs). Returns `true` when this
    /// call created the authorization and `false` when it already existed (the
    /// idempotent repeat).
    ///
    /// `org_id` is UUID in the hosted PostgreSQL schema and TEXT in SQLite, so
    /// the org bind is cast on PostgreSQL (a text parameter is not assignable
    /// to a UUID column).
    pub async fn authorize_on(
        conn: &mut sqlx::AnyConnection,
        executor_id: &str,
        org_id: &str,
        team_id: &str,
    ) -> Result<bool> {
        let org_bind = if conn_is_postgres(conn) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let sql = portable_conn(
            conn,
            &format!(
                r#"
            INSERT INTO executor_team_authorizations (id, executor_id, org_id, team_id)
            VALUES (?, ?, {org_bind}, ?)
            ON CONFLICT (executor_id, org_id, team_id) DO NOTHING
            "#
            ),
        );
        let affected = sqlx::query(&sql)
            .bind(Uuid::new_v4().to_string())
            .bind(executor_id)
            .bind(org_id)
            .bind(team_id)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Revoke a single `(executor, org, team)` authorization. Returns `true`
    /// when a row was removed.
    ///
    /// Runs on a pooled connection with no org context; see
    /// [`Self::revoke_on`] for the transaction-scoped form.
    pub async fn revoke(&self, executor_id: &str, org_id: &str, team_id: &str) -> Result<bool> {
        let mut conn = self.pool.acquire().await?;
        Self::revoke_on(&mut conn, executor_id, org_id, team_id).await
    }

    /// [`Self::revoke`] on a caller-owned connection, normally the caller's
    /// signed org transaction (see the module docs). Returns `true` when a row
    /// was removed and `false` when no matching authorization is visible on
    /// `conn` — including, in the hosted plane, another org's.
    ///
    /// The org predicate compares the column as text (`CAST(org_id AS TEXT)`),
    /// the portable form for a UUID column on PostgreSQL and a no-op on SQLite.
    pub async fn revoke_on(
        conn: &mut sqlx::AnyConnection,
        executor_id: &str,
        org_id: &str,
        team_id: &str,
    ) -> Result<bool> {
        let sql = portable_conn(
            conn,
            r#"
            DELETE FROM executor_team_authorizations
             WHERE executor_id = ? AND CAST(org_id AS TEXT) = ? AND team_id = ?
            "#,
        );
        let affected = sqlx::query(&sql)
            .bind(executor_id)
            .bind(org_id)
            .bind(team_id)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// `true` iff `executor_id` is explicitly authorized for `team_id` within
    /// `org_id`. This is the "authorized-for-team" leg of the selection
    /// predicate (the other legs are org-enrolled and team-enrolled-for-T).
    ///
    /// Runs on a pooled connection with no org context, so on hosted
    /// PostgreSQL under the non-owner request role it sees no row (forced
    /// RLS); it answers for the local plane and for owner/test connections.
    /// The org predicate compares the column as text, as [`Self::revoke_on`]
    /// does: `org_id` is UUID on PostgreSQL, where `uuid = text` is an error.
    pub async fn is_authorized(
        &self,
        executor_id: &str,
        org_id: &str,
        team_id: &str,
    ) -> Result<bool> {
        let sql = portable(
            self.pool,
            r#"
            SELECT 1 AS present
              FROM executor_team_authorizations
             WHERE executor_id = ? AND CAST(org_id AS TEXT) = ? AND team_id = ?
             LIMIT 1
            "#,
        )
        .await?;
        Ok(sqlx::query(&sql)
            .bind(executor_id)
            .bind(org_id)
            .bind(team_id)
            .fetch_optional(self.pool)
            .await?
            .is_some())
    }

    /// The teams `executor_id` is authorized to serve within `org_id`, in
    /// deterministic (ascending) order. Same connection and org-predicate
    /// rules as [`Self::is_authorized`].
    pub async fn teams_for_executor(&self, executor_id: &str, org_id: &str) -> Result<Vec<String>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT team_id
              FROM executor_team_authorizations
             WHERE executor_id = ? AND CAST(org_id AS TEXT) = ?
             ORDER BY team_id ASC
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).bind(executor_id).bind(org_id).fetch_all(self.pool).await?;
        rows.iter()
            .map(|r| r.try_get::<String, _>("team_id").map_err(Error::Database))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    async fn seed(pool: &AnyPool) {
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) VALUES ('org-1', 'o', 'o', 'active')",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO teams (id, org_id, name, slug, status) \
             VALUES ('team-1', 'org-1', 't', 't', 'active')",
        )
        .execute(pool)
        .await
        .unwrap();
    }

    /// The connection-scoped grant and revoke share the caller's transaction
    /// (a rollback discards them) and report whether they changed anything.
    #[tokio::test]
    async fn connection_scoped_grant_and_revoke_report_outcomes_and_share_the_transaction() {
        let db = Database::open_in_memory().await.unwrap();
        let pool = db.pool();
        seed(pool).await;
        let store = ExecutorTeamAuthorizationStore::new(pool);

        let mut tx = pool.begin().await.unwrap();
        assert!(
            ExecutorTeamAuthorizationStore::authorize_on(&mut tx, "exec-1", "org-1", "team-1")
                .await
                .unwrap(),
            "a first grant creates the authorization"
        );
        tx.rollback().await.unwrap();
        assert!(!store.is_authorized("exec-1", "org-1", "team-1").await.unwrap());

        let mut tx = pool.begin().await.unwrap();
        assert!(
            !ExecutorTeamAuthorizationStore::revoke_on(&mut tx, "exec-1", "org-1", "team-1")
                .await
                .unwrap(),
            "nothing to revoke"
        );
        assert!(
            ExecutorTeamAuthorizationStore::authorize_on(&mut tx, "exec-1", "org-1", "team-1")
                .await
                .unwrap()
        );
        assert!(
            !ExecutorTeamAuthorizationStore::authorize_on(&mut tx, "exec-1", "org-1", "team-1")
                .await
                .unwrap(),
            "a repeated grant is an idempotent no-op"
        );
        tx.commit().await.unwrap();
        assert!(store.is_authorized("exec-1", "org-1", "team-1").await.unwrap());

        let mut tx = pool.begin().await.unwrap();
        assert!(
            !ExecutorTeamAuthorizationStore::revoke_on(&mut tx, "exec-1", "org-2", "team-1")
                .await
                .unwrap(),
            "the org is part of the key: another org revokes nothing"
        );
        assert!(
            ExecutorTeamAuthorizationStore::revoke_on(&mut tx, "exec-1", "org-1", "team-1")
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        assert!(!store.is_authorized("exec-1", "org-1", "team-1").await.unwrap());
    }
}
