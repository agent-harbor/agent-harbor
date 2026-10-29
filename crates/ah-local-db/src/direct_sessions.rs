// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Direct sessions (`specs/Auto-Daemonization.md` § AHR streaming upstream,
//! step 0; `specs/REST-Service/API.md` `PUT /api/v1/sessions/{id}/direct`;
//! migration `20261029000100_direct_sessions`).
//!
//! A direct session is a live session that runs on another machine — one
//! launched straight from a terminal there (`ah claude …`) — and that the
//! machine's local daemon registered with this server. On the server it is an
//! ordinary `sessions` row with no placement (nothing launches it here and no
//! executor claims it) plus one `direct_sessions` row recording its **origin**:
//! the device id of the machine whose daemon registered it. Only that origin
//! may register the session again or upload its recording.
//!
//! The row deliberately holds nothing about how the session was launched (no
//! working directory, prompt or environment): the server learns only the
//! agent, the times, the status and the uploaded events.
//!
//! Every function runs on a caller-owned connection, normally the request's
//! org-scoped transaction ([`crate::Database::begin_tenant_tx`]).

use sqlx::Row;

use crate::dialect::portable_conn;

/// One stored direct session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectSessionRecord {
    /// The `sessions` row.
    pub session_id: String,
    /// The tenant.
    pub org_id: String,
    /// The device id of the machine whose daemon registered the session.
    pub origin_device_id: String,
    /// The agent, when the daemon named one.
    pub agent: Option<String>,
    pub registered_at: String,
    pub updated_at: String,
}

/// The `direct_sessions` table.
pub struct DirectSessions;

const COLUMNS: &str = "session_id, org_id, origin_device_id, agent, registered_at, updated_at";

impl DirectSessions {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<DirectSessionRecord> {
        Ok(DirectSessionRecord {
            session_id: row.try_get("session_id")?,
            org_id: row.try_get("org_id")?,
            origin_device_id: row.try_get("origin_device_id")?,
            agent: row.try_get("agent")?,
            registered_at: row.try_get("registered_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    /// The direct session whose `sessions` row is `session_id` in `org_id`, or
    /// `None` when that session is not a direct one.
    pub async fn get(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> crate::Result<Option<DirectSessionRecord>> {
        let sql = portable_conn(
            conn,
            &format!("SELECT {COLUMNS} FROM direct_sessions WHERE org_id = ? AND session_id = ?"),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// The id of every direct session in the database, of every organization:
    /// for this server's own background maintenance of its recordings
    /// directory, which must leave the origins' uploads alone (it reads the
    /// local SQLite database, never a hosted one).
    pub async fn all_session_ids(pool: &sqlx::AnyPool) -> crate::Result<Vec<String>> {
        let rows = sqlx::query("SELECT session_id FROM direct_sessions").fetch_all(pool).await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("session_id").map_err(Into::into))
            .collect()
    }

    /// Record the origin of `session_id`, whose `sessions` row the caller has
    /// written on the same connection. Returns `false`, writing nothing, when
    /// the session already has a row (a concurrent registration won).
    pub async fn insert(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        origin_device_id: &str,
        agent: Option<&str>,
    ) -> crate::Result<bool> {
        let now = crate::db_time::db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            &format!(
                "INSERT INTO direct_sessions ({COLUMNS}) VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (session_id) DO NOTHING"
            ),
        );
        let result = sqlx::query(&sql)
            .bind(session_id)
            .bind(org_id)
            .bind(origin_device_id)
            .bind(agent)
            .bind(&now)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Refresh `updated_at` (and the agent, when one is named) of an existing
    /// direct session of `origin_device_id`. Returns `false` when there is no
    /// such row for that origin.
    pub async fn touch(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        origin_device_id: &str,
        agent: Option<&str>,
    ) -> crate::Result<bool> {
        let now = crate::db_time::db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE direct_sessions SET updated_at = ?, agent = COALESCE(?, agent) \
             WHERE org_id = ? AND session_id = ? AND origin_device_id = ?",
        );
        let result = sqlx::query(&sql)
            .bind(&now)
            .bind(agent)
            .bind(org_id)
            .bind(session_id)
            .bind(origin_device_id)
            .execute(&mut *conn)
            .await?;
        Ok(result.rows_affected() == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, SessionRecord, SessionStore, TenantContext};

    fn session(id: &str) -> SessionRecord {
        SessionRecord {
            id: id.to_string(),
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
            status: "running".to_string(),
            log_path: None,
            workspace_path: None,
            started_at: chrono::Utc::now().to_rfc3339(),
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
        }
    }

    #[tokio::test]
    async fn a_direct_session_records_its_origin_once_and_only_that_origin_refreshes_it() {
        let db = Database::open_in_memory().await.expect("database");
        let tenant = TenantContext::default();
        let org = tenant.org_id().as_str().to_string();
        SessionStore::new(db.pool(), &tenant)
            .insert(&session("s-1"))
            .await
            .expect("session");

        let mut tx = db.begin_tenant_tx(&org).await.expect("tx");
        assert!(
            DirectSessions::insert(tx.as_mut(), &org, "s-1", "device-a", Some("codex"))
                .await
                .unwrap()
        );
        // A second registration (a concurrent one, or another origin) writes
        // nothing.
        assert!(
            !DirectSessions::insert(tx.as_mut(), &org, "s-1", "device-b", None)
                .await
                .unwrap()
        );
        let row = DirectSessions::get(tx.as_mut(), &org, "s-1").await.unwrap().expect("row");
        assert_eq!(row.origin_device_id, "device-a");
        assert_eq!(row.agent.as_deref(), Some("codex"));
        assert!(DirectSessions::touch(tx.as_mut(), &org, "s-1", "device-a", None).await.unwrap());
        assert!(!DirectSessions::touch(tx.as_mut(), &org, "s-1", "device-b", None).await.unwrap());
        assert!(DirectSessions::get(tx.as_mut(), &org, "s-2").await.unwrap().is_none());
        tx.commit().await.unwrap();
    }
}
