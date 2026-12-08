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
    /// The user the first registration was authenticated as: the session's
    /// launcher on record (LRC-AREQ1). `None` for a caller with no user id
    /// (the deployment owner of a single-user server), and for a row
    /// registered before the column existed.
    pub launcher_user_id: Option<String>,
    pub registered_at: String,
    pub updated_at: String,
}

/// The `direct_sessions` table.
pub struct DirectSessions;

const COLUMNS: &str =
    "session_id, org_id, origin_device_id, agent, launcher_user_id, registered_at, updated_at";

impl DirectSessions {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<DirectSessionRecord> {
        Ok(DirectSessionRecord {
            session_id: row.try_get("session_id")?,
            org_id: row.try_get("org_id")?,
            origin_device_id: row.try_get("origin_device_id")?,
            agent: row.try_get("agent")?,
            launcher_user_id: row.try_get("launcher_user_id")?,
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
    /// written on the same connection, and its launcher on record
    /// (`launcher_user_id`, the user the registration was authenticated as).
    /// Returns `false`, writing nothing, when the session already has a row
    /// (a concurrent registration won).
    pub async fn insert(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        origin_device_id: &str,
        agent: Option<&str>,
        launcher_user_id: Option<&str>,
    ) -> crate::Result<bool> {
        let now = crate::db_time::db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            &format!(
                "INSERT INTO direct_sessions ({COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (session_id) DO NOTHING"
            ),
        );
        let result = sqlx::query(&sql)
            .bind(session_id)
            .bind(org_id)
            .bind(origin_device_id)
            .bind(agent)
            .bind(launcher_user_id)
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

/// The `direct_session_deletions` table: deletions of direct sessions that
/// their origin has not acknowledged yet (operator decision, 2026-11-12,
/// `specs/Session-Activity-States.md` § How an execution ends, decision 6;
/// `specs/REST-Service/API.md` `GET /api/v1/daemon-channel`, request kind
/// `sessionDeleted`; migration `20261114000200_direct_session_deletions`).
///
/// Deleting a direct session removes its `sessions` row and, by cascade, its
/// [`DirectSessions`] row, so the deletion keeps the origin in a row of its
/// own. The server sends the origin a `sessionDeleted` request for every row
/// of that origin, at the deletion when the origin's reverse stream is live
/// and on every later stream, and removes the row once the origin answers
/// that it holds no copy ([`Self::acknowledge`]). The rows outlive a restart
/// of the server because they are in its database.
pub struct DirectSessionDeletions;

impl DirectSessionDeletions {
    /// Record that `session_id`, registered by `origin_device_id`, was deleted
    /// and its origin has not been told yet. Recording one deletion twice
    /// keeps the first row.
    pub async fn record(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        origin_device_id: &str,
    ) -> crate::Result<()> {
        let now = crate::db_time::db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "INSERT INTO direct_session_deletions \
             (org_id, session_id, origin_device_id, deleted_at) VALUES (?, ?, ?, ?) \
             ON CONFLICT (org_id, session_id) DO NOTHING",
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .bind(origin_device_id)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// The deleted sessions `origin_device_id` has not acknowledged, oldest
    /// deletion first.
    pub async fn unacknowledged(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        origin_device_id: &str,
    ) -> crate::Result<Vec<String>> {
        let sql = portable_conn(
            conn,
            "SELECT session_id FROM direct_session_deletions \
             WHERE org_id = ? AND origin_device_id = ? ORDER BY deleted_at, session_id",
        );
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(origin_device_id)
            .fetch_all(&mut *conn)
            .await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("session_id").map_err(Into::into))
            .collect()
    }

    /// Forget the deletion of `session_id`: its origin `origin_device_id`
    /// answered that it holds no copy. Returns `false` when no such deletion
    /// of that origin is recorded (another origin's answer forgets nothing).
    pub async fn acknowledge(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        origin_device_id: &str,
    ) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            "DELETE FROM direct_session_deletions \
             WHERE org_id = ? AND session_id = ? AND origin_device_id = ?",
        );
        let result = sqlx::query(&sql)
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
            origin_front_end: Default::default(),
            workspace_facts: None,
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
            DirectSessions::insert(
                tx.as_mut(),
                &org,
                "s-1",
                "device-a",
                Some("codex"),
                Some("alice")
            )
            .await
            .unwrap()
        );
        // A second registration (a concurrent one, or another origin) writes
        // nothing.
        assert!(
            !DirectSessions::insert(tx.as_mut(), &org, "s-1", "device-b", None, Some("bob"))
                .await
                .unwrap()
        );
        let row = DirectSessions::get(tx.as_mut(), &org, "s-1").await.unwrap().expect("row");
        assert_eq!(row.origin_device_id, "device-a");
        assert_eq!(row.agent.as_deref(), Some("codex"));
        // The launcher on record is the first registration's.
        assert_eq!(row.launcher_user_id.as_deref(), Some("alice"));
        assert!(DirectSessions::touch(tx.as_mut(), &org, "s-1", "device-a", None).await.unwrap());
        let row = DirectSessions::get(tx.as_mut(), &org, "s-1").await.unwrap().expect("row");
        assert_eq!(
            row.launcher_user_id.as_deref(),
            Some("alice"),
            "a refresh keeps it"
        );
        assert!(!DirectSessions::touch(tx.as_mut(), &org, "s-1", "device-b", None).await.unwrap());
        assert!(DirectSessions::get(tx.as_mut(), &org, "s-2").await.unwrap().is_none());
        tx.commit().await.unwrap();
    }

    /// NI-M7 item 6: a deletion is kept per origin until that origin
    /// acknowledges it, across connections (a new transaction stands for a
    /// restart: the rows are in the database), and only its own origin's
    /// answer forgets it.
    #[tokio::test]
    async fn test_ni_m7_6_a_deletion_is_kept_until_its_origin_acknowledges_it() {
        let db = Database::open_in_memory().await.expect("database");
        let org = TenantContext::default().org_id().as_str().to_string();

        let mut tx = db.begin_tenant_tx(&org).await.expect("tx");
        DirectSessionDeletions::record(tx.as_mut(), &org, "s-1", "device-a")
            .await
            .unwrap();
        DirectSessionDeletions::record(tx.as_mut(), &org, "s-2", "device-a")
            .await
            .unwrap();
        DirectSessionDeletions::record(tx.as_mut(), &org, "s-3", "device-b")
            .await
            .unwrap();
        // The same deletion recorded again (a retried DELETE) keeps one row
        // and its origin.
        DirectSessionDeletions::record(tx.as_mut(), &org, "s-1", "device-b")
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let mut tx = db.begin_tenant_tx(&org).await.expect("tx");
        assert_eq!(
            DirectSessionDeletions::unacknowledged(tx.as_mut(), &org, "device-a")
                .await
                .unwrap(),
            vec!["s-1".to_string(), "s-2".to_string()]
        );
        assert_eq!(
            DirectSessionDeletions::unacknowledged(tx.as_mut(), &org, "device-b")
                .await
                .unwrap(),
            vec!["s-3".to_string()]
        );
        assert!(
            DirectSessionDeletions::unacknowledged(tx.as_mut(), "another-org", "device-a")
                .await
                .unwrap()
                .is_empty(),
            "another organization's origin of the same name is not told"
        );
        // Another origin's answer forgets nothing.
        assert!(
            !DirectSessionDeletions::acknowledge(tx.as_mut(), &org, "s-1", "device-b")
                .await
                .unwrap()
        );
        assert!(
            DirectSessionDeletions::acknowledge(tx.as_mut(), &org, "s-1", "device-a")
                .await
                .unwrap()
        );
        assert!(
            !DirectSessionDeletions::acknowledge(tx.as_mut(), &org, "s-1", "device-a")
                .await
                .unwrap(),
            "an acknowledged deletion is forgotten"
        );
        assert_eq!(
            DirectSessionDeletions::unacknowledged(tx.as_mut(), &org, "device-a")
                .await
                .unwrap(),
            vec!["s-2".to_string()]
        );
        tx.commit().await.unwrap();
    }
}
