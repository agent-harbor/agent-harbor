// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable hosted-session placement for the M7 BYO executor path.
//!
//! HTTP replicas write these rows after tenant-scoped placement.  Any HTTP
//! replica can subsequently reconstruct the executor route, while the separate
//! gateway pool consumes the referenced durable command.  No live connection
//! or load-balancer affinity is stored here.

use sqlx::{Any, AnyPool, Row};

use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedExecutorAssignment {
    pub session_id: String,
    pub org_id: String,
    /// Org/Team separation OT5: the active team this hosted session was placed
    /// under (`None` ⇒ org-level, no active team). OT1 added the nullable column;
    /// OT5 records the real active team here.
    pub team_id: Option<String>,
    pub executor_id: String,
    pub executor_session_id: String,
    pub command_id: String,
    pub request_payload: String,
    pub status: String,
    pub assigned_at: String,
    pub updated_at: String,
}

/// Immutable values required to create a durable hosted-executor assignment.
///
/// Keeping the values in a named record makes additions such as the OT5 team
/// scope explicit at every call site and avoids an error-prone positional API.
#[derive(Debug, Clone, Copy)]
pub struct NewHostedExecutorAssignment<'a> {
    /// Session being routed to the hosted executor.
    pub session_id: &'a str,
    /// Organization that owns the session and executor.
    pub org_id: &'a str,
    /// Active team used for placement, or `None` for org-level placement.
    pub team_id: Option<&'a str>,
    /// Executor selected for the session.
    pub executor_id: &'a str,
    /// Session identifier understood by the executor.
    pub executor_session_id: &'a str,
    /// Durable command queue identifier.
    pub command_id: &'a str,
    /// Serialized request consumed by the executor gateway.
    pub request_payload: &'a str,
}

pub struct HostedExecutorAssignmentStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
    org_id: Option<String>,
}

impl<'a> HostedExecutorAssignmentStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self {
            pool,
            database: None,
            org_id: None,
        }
    }

    /// Construct a request-scoped assignment store. The authenticated tenant
    /// is fixed at construction and cannot be selected by an assignment
    /// payload or by rediscovering an owner from the tenant table itself.
    pub fn for_database(database: &'a crate::Database, tenant: &crate::TenantContext) -> Self {
        Self {
            pool: database.pool(),
            database: Some(database),
            org_id: Some(tenant.org_id().as_str().to_string()),
        }
    }

    async fn begin_operation(&self) -> Result<sqlx::Transaction<'a, Any>> {
        if let (Some(database), Some(org_id)) = (self.database, self.org_id.as_deref()) {
            database.begin_tenant_tx(org_id).await
        } else {
            Ok(self.pool.begin().await?)
        }
    }

    /// Persist a new hosted-executor assignment in the `assigned` state.
    pub async fn assign(&self, assignment: NewHostedExecutorAssignment<'_>) -> Result<()> {
        let mut tx = self.begin_operation().await?;
        self.assign_on(tx.as_mut(), assignment).await?;
        tx.commit().await.map_err(Error::Database)?;
        Ok(())
    }

    /// [`Self::assign`] on a caller-owned connection, normally the session
    /// org's signed transaction ([`crate::Database::begin_tenant_tx`]).
    ///
    /// Writing the assignment in the same transaction as the session row is
    /// what makes a hosted placement atomic: a replica never sees a `queued`
    /// session without the executor it was placed on, and a failed assignment
    /// leaves no session behind.
    pub async fn assign_on(
        &self,
        conn: &mut sqlx::AnyConnection,
        assignment: NewHostedExecutorAssignment<'_>,
    ) -> Result<()> {
        if self.org_id.as_deref().is_some_and(|org_id| org_id != assignment.org_id) {
            return Err(Error::generic(
                "hosted executor assignment org does not match authenticated tenant",
            ));
        }
        let now = db_now_conn(&mut *conn).await.map_err(Error::Database)?;
        let org_id_expression = if crate::db_time::conn_is_postgres(&mut *conn) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let template = format!(
            r#"
            INSERT INTO hosted_executor_assignments (
                session_id, org_id, team_id, executor_id, executor_session_id,
                command_id, request_payload, status, assigned_at, updated_at
            ) VALUES (?, {org_id_expression}, ?, ?, ?, ?, ?, 'assigned', ?, ?)
            "#,
        );
        let sql = portable_conn(&mut *conn, &template);
        sqlx::query(&sql)
            .bind(assignment.session_id)
            .bind(assignment.org_id)
            .bind(assignment.team_id)
            .bind(assignment.executor_id)
            .bind(assignment.executor_session_id)
            .bind(assignment.command_id)
            .bind(assignment.request_payload)
            .bind(&now)
            .bind(&now)
            .execute(&mut *conn)
            .await
            .map_err(Error::Database)?;
        Ok(())
    }

    pub async fn get(&self, session_id: &str) -> Result<Option<HostedExecutorAssignment>> {
        let mut tx = self.begin_operation().await?;
        let org_predicate = if self.org_id.is_some() {
            " AND CAST(org_id AS TEXT) = ?"
        } else {
            ""
        };
        let template = format!(
            r#"
            SELECT session_id, org_id, team_id, executor_id, executor_session_id,
                   command_id, request_payload, status, assigned_at, updated_at
              FROM hosted_executor_assignments
             WHERE session_id = ?{org_predicate}
            "#,
        );
        let sql = portable_conn(tx.as_mut(), &template);
        let mut query = sqlx::query(&sql).bind(session_id);
        if let Some(org_id) = self.org_id.as_deref() {
            query = query.bind(org_id);
        }
        let assignment = query
            .fetch_optional(tx.as_mut())
            .await
            .map_err(Error::Database)?
            .map(|row| row_to_assignment(&row))
            .transpose()?;
        tx.commit().await.map_err(Error::Database)?;
        Ok(assignment)
    }

    /// Every placement not finished, of every organization (recovery after a
    /// restart): `assigned` and `running`, and `merging`, whose agent run
    /// ended while its task-state merge-back is still pending.
    pub async fn list_incomplete(&self) -> Result<Vec<HostedExecutorAssignment>> {
        if self.database.is_some() {
            return Err(Error::generic(
                "cross-org assignment recovery is unavailable to request-scoped stores",
            ));
        }
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT session_id, org_id, team_id, executor_id, executor_session_id,
                   command_id, request_payload, status, assigned_at, updated_at
              FROM hosted_executor_assignments
             WHERE status IN ('assigned', 'running', 'merging')
             ORDER BY assigned_at, session_id
            "#,
        );
        let assignments = sqlx::query(&sql)
            .fetch_all(tx.as_mut())
            .await
            .map_err(Error::Database)?
            .iter()
            .map(row_to_assignment)
            .collect::<Result<Vec<_>>>()?;
        tx.commit().await.map_err(Error::Database)?;
        Ok(assignments)
    }

    pub async fn set_status(&self, session_id: &str, status: &str) -> Result<bool> {
        let mut tx = self.begin_operation().await?;
        let now = db_now_conn(tx.as_mut()).await.map_err(Error::Database)?;
        let org_predicate = if self.org_id.is_some() {
            " AND CAST(org_id AS TEXT) = ?"
        } else {
            ""
        };
        let template = format!(
            r#"
            UPDATE hosted_executor_assignments
               SET status = ?, updated_at = ?
             WHERE session_id = ?{org_predicate}
            "#,
        );
        let sql = portable_conn(tx.as_mut(), &template);
        let mut query = sqlx::query(&sql).bind(status).bind(&now).bind(session_id);
        if let Some(org_id) = self.org_id.as_deref() {
            query = query.bind(org_id);
        }
        let affected = query.execute(tx.as_mut()).await.map_err(Error::Database)?.rows_affected();
        tx.commit().await.map_err(Error::Database)?;
        Ok(affected > 0)
    }
}

fn row_to_assignment(row: &sqlx::any::AnyRow) -> Result<HostedExecutorAssignment> {
    Ok(HostedExecutorAssignment {
        session_id: row.try_get("session_id").map_err(Error::Database)?,
        org_id: row.try_get("org_id").map_err(Error::Database)?,
        team_id: row.try_get("team_id").map_err(Error::Database)?,
        executor_id: row.try_get("executor_id").map_err(Error::Database)?,
        executor_session_id: row.try_get("executor_session_id").map_err(Error::Database)?,
        command_id: row.try_get("command_id").map_err(Error::Database)?,
        request_payload: row.try_get("request_payload").map_err(Error::Database)?,
        status: row.try_get("status").map_err(Error::Database)?,
        assigned_at: row.try_get("assigned_at").map_err(Error::Database)?,
        updated_at: row.try_get("updated_at").map_err(Error::Database)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, SessionRecord, SessionStore, TenantContext};

    #[tokio::test]
    async fn assignment_roundtrips_and_status_is_durable() {
        let db = Database::open_in_memory().await.unwrap();
        let tenant = TenantContext::default();
        SessionStore::new(db.pool(), &tenant)
            .insert(&SessionRecord {
                id: "session-a".to_string(),
                task_id: None,
                role: None,
                project_id: None,
                repo_id: None,
                workspace_id: None,
                agent_id: None,
                runtime_id: None,
                multiplexer_kind: None,
                mux_session: None,
                mux_window: None,
                pane_left: None,
                pane_right: None,
                pid_agent: None,
                status: "queued".to_string(),
                log_path: None,
                workspace_path: None,
                started_at: "2026-07-19T00:00:00Z".to_string(),
                ended_at: None,
                agent_config: None,
                runtime_config: None,
                parent_session_ids: None,
                continues_from: None,
                forked_from_session_id: None,
                forked_from_moment_id: None,
                forked_from_snapshot_id: None,
                agentharborfs_branch_id: None,
                base_snapshot_id: None,
                head_snapshot_id: None,
                starting_point_selection_kind: None,
                starting_point_artifact_identity: None,
                starting_point_fallback_reason: None,
                associated_account: None,
                associated_provider: None,
                account_lineage: Vec::new(),
                effective_allowed_providers: None,
                effective_allowed_accounts: None,
                history_exposed_repositories: Vec::new(),
                priority: Default::default(),
                governing_data_sources: Vec::new(),
            })
            .await
            .unwrap();

        let store = HostedExecutorAssignmentStore::new(db.pool());
        store
            .assign(NewHostedExecutorAssignment {
                session_id: "session-a",
                org_id: tenant.org_id().as_ref(),
                team_id: None,
                executor_id: "exec-a",
                executor_session_id: "session-a",
                command_id: "cmd-a",
                request_payload: r#"{"method":"heartbeat","executor_id":"exec-a"}"#,
            })
            .await
            .unwrap();
        // A placement whose agent run ended with its task-state merge still
        // pending is incomplete: every replica resumes it after a restart.
        assert!(store.set_status("session-a", "merging").await.unwrap());
        assert_eq!(
            store
                .list_incomplete()
                .await
                .unwrap()
                .iter()
                .map(|assignment| assignment.session_id.as_str())
                .collect::<Vec<_>>(),
            ["session-a"]
        );
        assert!(store.set_status("session-a", "succeeded").await.unwrap());
        assert!(store.list_incomplete().await.unwrap().is_empty());
        let row = store.get("session-a").await.unwrap().unwrap();
        assert_eq!(row.org_id, tenant.org_id().as_ref());
        assert_eq!(row.team_id, None);
        assert_eq!(row.executor_id, "exec-a");
        assert_eq!(row.command_id, "cmd-a");
        assert!(row.request_payload.contains("heartbeat"));
        assert_eq!(row.status, "succeeded");
    }
}
