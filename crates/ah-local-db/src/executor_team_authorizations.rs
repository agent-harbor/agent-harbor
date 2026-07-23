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
//! See specs/Public/Organizations-and-Teams.md (§Implementation Scope →
//! Executors) and Org-Team.milestones.org (OT5).
//!
//! ## Isolation
//!
//! The row carries a denormalized `org_id` (== the executor's org). Org stays
//! the RLS isolation boundary; the team is an intra-org selection refinement, so
//! there is no `team_id` RLS predicate. On the hosted (PostgreSQL) twin the
//! denormalized `org_id` makes the row inherit the same forced-RLS
//! `org_id = current_org_id()` policy as `managed_executors`/`team_members`.

use sqlx::{AnyPool, Row};
use uuid::Uuid;

use crate::dialect::portable;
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
    pub async fn authorize(&self, executor_id: &str, org_id: &str, team_id: &str) -> Result<()> {
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO executor_team_authorizations (id, executor_id, org_id, team_id)
            VALUES (?, ?, ?, ?)
            ON CONFLICT (executor_id, org_id, team_id) DO NOTHING
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(Uuid::new_v4().to_string())
            .bind(executor_id)
            .bind(org_id)
            .bind(team_id)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Revoke a single `(executor, org, team)` authorization. Returns `true`
    /// when a row was removed.
    pub async fn revoke(&self, executor_id: &str, org_id: &str, team_id: &str) -> Result<bool> {
        let sql = portable(
            self.pool,
            r#"
            DELETE FROM executor_team_authorizations
             WHERE executor_id = ? AND org_id = ? AND team_id = ?
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(executor_id)
            .bind(org_id)
            .bind(team_id)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// `true` iff `executor_id` is explicitly authorized for `team_id` within
    /// `org_id`. This is the "authorized-for-team" leg of the selection
    /// predicate (the other legs are org-enrolled and team-enrolled-for-T).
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
             WHERE executor_id = ? AND org_id = ? AND team_id = ?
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
    /// deterministic (ascending) order.
    pub async fn teams_for_executor(&self, executor_id: &str, org_id: &str) -> Result<Vec<String>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT team_id
              FROM executor_team_authorizations
             WHERE executor_id = ? AND org_id = ?
             ORDER BY team_id ASC
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).bind(executor_id).bind(org_id).fetch_all(self.pool).await?;
        rows.iter()
            .map(|r| Ok(r.try_get::<String, _>("team_id").map_err(Error::Database)?))
            .collect()
    }
}
