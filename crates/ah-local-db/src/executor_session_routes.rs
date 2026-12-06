// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which executor each executor-resident session runs on —
//! `specs/Durable-Execution-State-and-HA.md` § 4, "Route rows name a session's
//! executor", milestone FHA-M9 of
//! `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org` (gap G2).
//!
//! The replica that terminates an executor's connection routes the executor's
//! sessions in memory (`ah_rest_server::executor_routing::StaticExecutorRouter`)
//! and records each route here, so another replica asked about the session can
//! reach the executor through the replica that holds it. A row names only the
//! executor: the executor's own live `executor_gateways` row decides the
//! replica.
//!
//! - **Upsert by session.** Routing a session replaces its row, so an executor
//!   that reconnects to another replica overwrites the rows a dead replica
//!   left.
//! - **Delete** when the route is dropped, the session ends, or the reconciler
//!   reaps the session's lease, so a row does not outlive its session.

use sqlx::{AnyPool, Row};

use crate::db_time::db_now;
use crate::dialect::portable;

/// One session's route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutorSessionRoute {
    pub session_id: String,
    /// The route's tenant binding; `None` for a route registered without one
    /// (a single-user hub).
    pub org_id: Option<String>,
    pub executor_id: String,
    /// The session id the executor's workspace service knows the session by.
    pub executor_session_id: String,
}

/// The `executor_session_routes` table.
#[derive(Clone)]
pub struct ExecutorSessionRouteStore {
    pool: AnyPool,
}

// Read-routing policy (§4): a route read off a lagging standby would name an
// executor the session left. Strong reads.
impl crate::connection::RoutedReads for ExecutorSessionRouteStore {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

impl ExecutorSessionRouteStore {
    pub fn new(pool: &AnyPool) -> Self {
        Self { pool: pool.clone() }
    }

    /// Record `route`, replacing the session's earlier one.
    pub async fn upsert(&self, route: &ExecutorSessionRoute) -> crate::Result<()> {
        let now = db_now(&self.pool).await?;
        let sql = portable(
            &self.pool,
            "INSERT INTO executor_session_routes \
                 (session_id, org_id, executor_id, executor_session_id, routed_at) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (session_id) DO UPDATE SET \
                 org_id = excluded.org_id, \
                 executor_id = excluded.executor_id, \
                 executor_session_id = excluded.executor_session_id, \
                 routed_at = excluded.routed_at",
        )
        .await?;
        sqlx::query(&sql)
            .bind(&route.session_id)
            .bind(route.org_id.as_deref())
            .bind(&route.executor_id)
            .bind(&route.executor_session_id)
            .bind(&now)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Delete the session's row. `true` when there was one.
    pub async fn delete(&self, session_id: &str) -> crate::Result<bool> {
        let sql = portable(
            &self.pool,
            "DELETE FROM executor_session_routes WHERE session_id = ?",
        )
        .await?;
        Ok(sqlx::query(&sql).bind(session_id).execute(&self.pool).await?.rows_affected() == 1)
    }

    /// [`Self::delete`] on a caller's transaction: a session that ends loses
    /// its route in the same transaction as its status.
    pub async fn delete_on(conn: &mut sqlx::AnyConnection, session_id: &str) -> crate::Result<()> {
        let sql = crate::dialect::portable_conn(
            conn,
            "DELETE FROM executor_session_routes WHERE session_id = ?",
        );
        sqlx::query(&sql).bind(session_id).execute(&mut *conn).await?;
        Ok(())
    }

    /// The session's route, if it has one.
    pub async fn get(&self, session_id: &str) -> crate::Result<Option<ExecutorSessionRoute>> {
        let sql = portable(
            &self.pool,
            "SELECT session_id, org_id, executor_id, executor_session_id \
               FROM executor_session_routes WHERE session_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(&self.pool).await?;
        Ok(match row {
            None => None,
            Some(row) => Some(ExecutorSessionRoute {
                session_id: row.try_get("session_id")?,
                org_id: row.try_get("org_id")?,
                executor_id: row.try_get("executor_id")?,
                executor_session_id: row.try_get("executor_session_id")?,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    fn route(session: &str, executor: &str, org: Option<&str>) -> ExecutorSessionRoute {
        ExecutorSessionRoute {
            session_id: session.to_string(),
            org_id: org.map(str::to_string),
            executor_id: executor.to_string(),
            executor_session_id: format!("{session}-on-{executor}"),
        }
    }

    /// Fails if routing a session again does not replace its row (an executor
    /// reconnected to another replica re-registers its routes), or a deleted
    /// row is still found.
    #[tokio::test]
    async fn a_session_has_one_route_which_the_latest_routing_replaces() {
        let db = Database::open_in_memory().await.expect("open in-memory database");
        let store = ExecutorSessionRouteStore::new(db.pool());
        store.upsert(&route("s", "exec-1", Some("org"))).await.unwrap();
        store.upsert(&route("s", "exec-2", Some("org"))).await.unwrap();
        store.upsert(&route("other", "exec-1", None)).await.unwrap();
        assert_eq!(
            store.get("s").await.unwrap(),
            Some(route("s", "exec-2", Some("org")))
        );
        assert_eq!(
            store.get("other").await.unwrap(),
            Some(route("other", "exec-1", None))
        );
        assert!(store.delete("s").await.unwrap());
        assert!(!store.delete("s").await.unwrap());
        assert_eq!(store.get("s").await.unwrap(), None);
    }
}
