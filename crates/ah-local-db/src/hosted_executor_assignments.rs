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

    /// The sessions, of every organization, whose hard deadline
    /// ([`hosted_session_deadline`]: placed plus `max_lifetime_secs`) is at or
    /// before `now` (database time, ISO-8601) and whose `EndSession` has not
    /// been enqueued yet (Batch K2c-2, D5 and D8: the reaper ends them, with or
    /// without a `session_instance` lease). A placement whose `assigned_at`
    /// does not parse is skipped, never ended on a guess.
    pub async fn list_past_deadline(
        &self,
        now: &str,
        max_lifetime_secs: u64,
    ) -> Result<Vec<HostedExecutorAssignment>> {
        if self.database.is_some() {
            return Err(Error::generic(
                "the cross-org deadline sweep is unavailable to request-scoped stores",
            ));
        }
        let now = chrono::DateTime::parse_from_rfc3339(now)
            .map_err(|error| Error::generic(format!("database time '{now}': {error}")))?
            .with_timezone(&chrono::Utc);
        let mut tx = self.begin_operation().await?;
        // A session whose end is already enqueued is done with: the command id
        // is one per session ([`end_session_command_id`]).
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT h.session_id, h.org_id, h.team_id, h.executor_id, h.executor_session_id,
                   h.command_id, h.request_payload, h.status, h.assigned_at, h.updated_at
              FROM hosted_executor_assignments h
             WHERE NOT EXISTS (
                     SELECT 1 FROM commands c
                      WHERE c.command_id = 'end-session:' || h.session_id
                   )
             ORDER BY h.assigned_at, h.session_id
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
        Ok(assignments
            .into_iter()
            .filter(|assignment| {
                hosted_session_deadline(&assignment.assigned_at, max_lifetime_secs)
                    .is_some_and(|deadline| deadline <= now)
            })
            .collect())
    }

    /// Set the placement's status.
    ///
    /// A terminal status (`succeeded`, `failed`, `cancelled`) says the
    /// session's agent run ended. It does **not** end the session: its
    /// post-run surfaces (the diff, file reads, review, recording seek, forks,
    /// the `Workspace` verb) are still routed to its executor by this row
    /// whatever its status, so the executor keeps the session (a guest-mode
    /// host keeps its guest) until the session is deleted or its deadline
    /// passes (`specs/Executor-Enrollment.md` §3.1.1, D8; §6.3 `EndSession`).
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

    /// Enqueue `session_id`'s `EndSession` now (the reaper ended it past its
    /// deadline). Idempotent: one command per session, ever
    /// ([`end_session_command_id`]). Answers whether the session has a
    /// placement. Deleting a session enqueues it in the delete's own
    /// transaction ([`crate::SessionStore::delete`]).
    pub async fn end_session(&self, session_id: &str) -> Result<bool> {
        let mut tx = self.begin_operation().await?;
        let ended = end_session_in_tx(&mut tx, session_id, self.org_id.as_deref()).await?;
        tx.commit().await.map_err(Error::Database)?;
        Ok(ended)
    }
}

/// Enqueue `session_id`'s `EndSession` in `tx` when the session is placed on
/// an executor (`specs/Executor-Enrollment.md` §3.1.1, D8; §6.3): addressed
/// to its executor, naming the session as the executor knows it. `org_id`
/// narrows the placement read to one organization (the caller's tenant; its
/// signed transaction under forced row-level security). Idempotent: the
/// command id is derived from the session ([`end_session_command_id`]) and a
/// second enqueue is a no-op. Answers whether the session has a placement.
///
/// A session ends when its row is deleted, which deletes its placement with
/// it (`ON DELETE CASCADE`): the caller enqueues this in the same transaction,
/// before the delete, so the end is recorded exactly when the session goes
/// and never for a delete that rolls back.
pub(crate) async fn end_session_in_tx(
    tx: &mut sqlx::Transaction<'_, Any>,
    session_id: &str,
    org_id: Option<&str>,
) -> Result<bool> {
    let now = db_now_conn(tx.as_mut()).await.map_err(Error::Database)?;
    let Some(placement) = placement_on(tx.as_mut(), session_id, org_id).await? else {
        return Ok(false);
    };
    enqueue_end_session(tx, &placement, &now).await?;
    Ok(true)
}

/// What `EndSession` needs of a placement, read in `conn`'s transaction.
async fn placement_on(
    conn: &mut sqlx::AnyConnection,
    session_id: &str,
    org_id: Option<&str>,
) -> Result<Option<EndingPlacement>> {
    let org_predicate = if org_id.is_some() {
        " AND CAST(org_id AS TEXT) = ?"
    } else {
        ""
    };
    let template = format!(
        r#"
        SELECT CAST(org_id AS TEXT) AS org_text, executor_id, executor_session_id
          FROM hosted_executor_assignments
         WHERE session_id = ?{org_predicate}
        "#,
    );
    let sql = portable_conn(&mut *conn, &template);
    let mut query = sqlx::query(&sql).bind(session_id);
    if let Some(org_id) = org_id {
        query = query.bind(org_id);
    }
    let Some(row) = query.fetch_optional(&mut *conn).await.map_err(Error::Database)? else {
        return Ok(None);
    };
    Ok(Some(EndingPlacement {
        session_id: session_id.to_string(),
        org_id: row.try_get("org_text").map_err(Error::Database)?,
        executor_id: row.try_get("executor_id").map_err(Error::Database)?,
        executor_session_id: row.try_get("executor_session_id").map_err(Error::Database)?,
    }))
}

/// A hosted session's hard deadline (D5, `specs/Executor-Enrollment.md`
/// §3.1.1, Batch K2c-2): when it was placed (`assigned_at`) plus the
/// maximum session lifetime. The server sends it to the executor in
/// `ExecuteAgent.session_deadline_unix` (a guest-mode host never lets the
/// session's guest outlive it), and the reaper ends the session once it
/// passes (`HostedExecutorAssignmentStore::list_past_deadline`), with or
/// without a `session_instance` lease. `None` when `assigned_at` does not
/// parse.
pub fn hosted_session_deadline(
    assigned_at: &str,
    max_lifetime_secs: u64,
) -> Option<chrono::DateTime<chrono::Utc>> {
    // Bounded as `session_instance_deadline` bounds it: a century is no
    // deadline anyone means, and `chrono::Duration::seconds` panics on more.
    const CENTURY_SECS: i64 = 100 * 365 * 24 * 60 * 60;
    let lifetime = chrono::Duration::seconds(
        i64::try_from(max_lifetime_secs).unwrap_or(CENTURY_SECS).min(CENTURY_SECS),
    );
    chrono::DateTime::parse_from_rfc3339(assigned_at)
        .ok()
        .map(|at| at.with_timezone(&chrono::Utc))
        .and_then(|placed| placed.checked_add_signed(lifetime))
}

/// How long an `EndSession` waits for its executor to connect before it
/// dead-letters: well past the default maximum session lifetime (D5, 24 h), by
/// when the executor has torn the session's guest down on its own (D8's
/// backstop).
pub const END_SESSION_COMMAND_TTL_SECS: i64 = 7 * 24 * 60 * 60;

/// The durable command id of `session_id`'s `EndSession`: one per session, so
/// enqueueing it again is a no-op.
pub fn end_session_command_id(session_id: &str) -> String {
    format!("end-session:{session_id}")
}

/// A placement whose session is ending.
struct EndingPlacement {
    session_id: String,
    org_id: String,
    executor_id: String,
    executor_session_id: String,
}

/// Enqueue `placement`'s `EndSession` in `tx`: addressed to its executor,
/// naming the session as the executor knows it, on the session's own shard so
/// the executor's epoch fence treats it like the session's other commands.
async fn enqueue_end_session(
    tx: &mut sqlx::Transaction<'_, Any>,
    placement: &EndingPlacement,
    now: &str,
) -> Result<()> {
    let payload = serde_json::json!({
        "request": {
            "method": "end_session",
            "session_id": placement.executor_session_id,
        }
    })
    .to_string();
    let command = crate::EnqueueCommand {
        command_id: end_session_command_id(&placement.session_id),
        executor_id: placement.executor_id.clone(),
        cell_id: crate::DEFAULT_CELL_ID.to_string(),
        shard_id: crate::shard_id_for(&placement.org_id, "session", &placement.session_id),
        org_id: placement.org_id.clone(),
        shard_epoch: 1,
        verb: "end_session".to_string(),
        payload: Some(payload),
        idempotent: true,
        priority: 0,
        expires_in_secs: Some(END_SESSION_COMMAND_TTL_SECS),
    };
    crate::CommandStore::enqueue_in_tx(tx, &command, now)
        .await
        .map_err(|error| match error {
            crate::commands::CommandError::Db(error) => Error::Database(error),
            other => Error::generic(other.to_string()),
        })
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
