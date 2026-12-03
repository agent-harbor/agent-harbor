// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which hub replica owns each session — `specs/Durable-Execution-State-and-HA.md`
//! § 10 (FHA-AREQ1, FHA-AREQ7), milestone FHA-M8 of
//! `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org` (gap G1).
//!
//! With two replicas on one database, a replica that restarts must not
//! reconcile the other replica's sessions as if it were alone. Each session
//! therefore names its owning replica in `session_owners`, and each replica
//! holds a **node lease**: its `server_nodes.heartbeat_at`, written and
//! compared in **database time** ([`crate::db_time`]) exactly like the M4
//! shard leases, so a skewed host clock can neither expire a live peer nor
//! keep a dead one alive.
//!
//! The rules:
//!
//! - The replica that inserts a session owns it: [`crate::SessionStore`]
//!   writes the row in the insert's own transaction when it was given an
//!   owner ([`crate::SessionStore::with_owner_node`]). A second insert of the
//!   same session (the task handler and the session store may persist it in
//!   either order) keeps the first owner.
//! - The replica whose executor claims a queued session takes it over, in the
//!   claim's own transaction ([`crate::SessionStore::claim_queued`]): its
//!   runner and recording live with that replica, which alone can tell after
//!   a restart whether the session still runs.
//! - A replica's startup reconciliation touches only the sessions it owns
//!   ([`SessionOwnerStore::owned_by`]) and those it **adopts**: sessions whose
//!   owner's node lease has expired ([`SessionOwnerStore::adopt_expired`]).
//!   Adoption is a conditional update fenced on the previous owner, so two
//!   survivors adopting at once take each session exactly once.
//! - A session with no row was written by a path that names no owner (a
//!   direct session from a user's machine, an import, a single-node server
//!   before it became a replica). A multi-replica startup leaves it alone; a
//!   single-node server owns every session and does not consult this table.

use std::collections::HashSet;

use sqlx::{AnyPool, Row};

use crate::db_time::{db_now, db_now_conn, db_now_plus};
use crate::dialect::{portable, portable_conn};

/// One adoption by [`SessionOwnerStore::adopt_expired`]: the session and the
/// replica whose expired lease it was taken from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AdoptedSession {
    pub session_id: String,
    pub previous_owner: String,
}

/// The `session_owners` table.
pub struct SessionOwnerStore {
    pool: AnyPool,
}

// Read-routing policy (§4): ownership decides which replica may interrupt a
// session, so an owner read off a lagging standby could let a replica take a
// live peer's session. Strong reads only.
impl crate::connection::RoutedReads for SessionOwnerStore {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

impl SessionOwnerStore {
    pub fn new(pool: &AnyPool) -> Self {
        Self { pool: pool.clone() }
    }

    /// Record `owner_node` as the owner of `session_id` on a caller-owned
    /// connection, normally the session insert's transaction, unless the
    /// session already has an owner. Returns whether this call recorded it.
    pub async fn record_owner_on(
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
        owner_node: &str,
    ) -> crate::Result<bool> {
        let now = db_now_conn(&mut *conn).await?;
        let sql = portable_conn(
            &mut *conn,
            "INSERT INTO session_owners (session_id, owner_node, claimed_at) VALUES (?, ?, ?) \
             ON CONFLICT(session_id) DO NOTHING",
        );
        let result = sqlx::query(&sql)
            .bind(session_id)
            .bind(owner_node)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Make `owner_node` the owner of `session_id` on a caller-owned
    /// connection, whoever owned it before: the replica whose executor
    /// claimed the session in the same transaction
    /// ([`crate::SessionStore::claim_queued`]).
    pub async fn take_on(
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
        owner_node: &str,
    ) -> crate::Result<()> {
        let now = db_now_conn(&mut *conn).await?;
        let sql = portable_conn(
            &mut *conn,
            "INSERT INTO session_owners (session_id, owner_node, claimed_at) VALUES (?, ?, ?) \
             ON CONFLICT(session_id) DO UPDATE SET owner_node = excluded.owner_node, \
             claimed_at = excluded.claimed_at",
        );
        sqlx::query(&sql)
            .bind(session_id)
            .bind(owner_node)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// The owner of `session_id`, if it has one.
    pub async fn owner_of(&self, session_id: &str) -> crate::Result<Option<String>> {
        let sql = portable(
            &self.pool,
            "SELECT owner_node FROM session_owners WHERE session_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(&self.pool).await?;
        Ok(row.map(|row| row.get::<String, _>("owner_node")))
    }

    /// Every session `node_id` owns.
    pub async fn owned_by(&self, node_id: &str) -> crate::Result<HashSet<String>> {
        let sql = portable(
            &self.pool,
            "SELECT session_id FROM session_owners WHERE owner_node = ?",
        )
        .await?;
        let rows = sqlx::query(&sql).bind(node_id).fetch_all(&self.pool).await?;
        Ok(rows.iter().map(|row| row.get::<String, _>("session_id")).collect())
    }

    /// Adopt, for `node_id`, every session whose owner's node lease has
    /// expired: the owner has no `server_nodes` row, or its `heartbeat_at` is
    /// more than `node_lease_ttl_secs` behind database time.
    ///
    /// Each adoption is a conditional update fenced on the previous owner, so
    /// of two replicas adopting the same session at once exactly one takes it,
    /// and a previous owner that renews its lease between the read and the
    /// update keeps any session it renews before the update. Returns the
    /// sessions this call adopted, sorted.
    pub async fn adopt_expired(
        &self,
        node_id: &str,
        node_lease_ttl_secs: i64,
    ) -> crate::Result<Vec<AdoptedSession>> {
        let expired_before = db_now_plus(&self.pool, -node_lease_ttl_secs.max(0)).await?;
        let candidates_sql = portable(
            &self.pool,
            r#"
            SELECT o.session_id, o.owner_node
              FROM session_owners o
              LEFT JOIN server_nodes n ON n.node_id = o.owner_node
             WHERE o.owner_node <> ?
               AND (n.node_id IS NULL OR n.heartbeat_at < ?)
            "#,
        )
        .await?;
        let candidates = sqlx::query(&candidates_sql)
            .bind(node_id)
            .bind(&expired_before)
            .fetch_all(&self.pool)
            .await?;
        // The fence re-checks the previous owner's lease in the same
        // statement, so a peer that came back between the read above and this
        // update keeps its session.
        let adopt_sql = portable(
            &self.pool,
            r#"
            UPDATE session_owners
               SET owner_node = ?, claimed_at = ?
             WHERE session_id = ?
               AND owner_node = ?
               AND NOT EXISTS (
                   SELECT 1 FROM server_nodes n
                    WHERE n.node_id = session_owners.owner_node
                      AND n.heartbeat_at >= ?
               )
            "#,
        )
        .await?;
        let mut adopted = Vec::new();
        for row in candidates {
            let session_id: String = row.get("session_id");
            let previous_owner: String = row.get("owner_node");
            let now = db_now(&self.pool).await?;
            let applied = sqlx::query(&adopt_sql)
                .bind(node_id)
                .bind(&now)
                .bind(&session_id)
                .bind(&previous_owner)
                .bind(&expired_before)
                .execute(&self.pool)
                .await?
                .rows_affected();
            if applied == 1 {
                adopted.push(AdoptedSession {
                    session_id,
                    previous_owner,
                });
            }
        }
        adopted.sort();
        Ok(adopted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, ServerNodeStore};

    async fn owners_db() -> Database {
        Database::open_in_memory().await.expect("open in-memory database")
    }

    async fn record(db: &Database, session_id: &str, owner: &str) -> bool {
        let mut conn = db.pool().acquire().await.expect("acquire");
        SessionOwnerStore::record_owner_on(conn.as_mut(), session_id, owner)
            .await
            .expect("record owner")
    }

    /// Fails if a second insert of a session moves it to another replica:
    /// ownership changes only by adoption.
    #[tokio::test]
    async fn the_first_recorded_owner_is_kept() {
        let db = owners_db().await;
        assert!(record(&db, "s1", "a").await);
        assert!(!record(&db, "s1", "b").await, "a second record is a no-op");
        let owners = SessionOwnerStore::new(db.pool());
        assert_eq!(owners.owner_of("s1").await.unwrap().as_deref(), Some("a"));
        assert_eq!(
            owners.owned_by("a").await.unwrap(),
            HashSet::from(["s1".to_string()])
        );
        assert!(owners.owned_by("b").await.unwrap().is_empty());
    }

    /// Fails if a replica adopts a session whose owner's lease is live, or
    /// fails to adopt one whose owner's lease has expired or which names a
    /// node that never registered.
    #[tokio::test]
    async fn only_sessions_of_expired_owners_are_adopted() {
        let db = owners_db().await;
        let nodes = ServerNodeStore::new(db.pool());
        nodes.register("live", "v", "e").await.unwrap();
        nodes.register("dead", "v", "e").await.unwrap();
        nodes.register("me", "v", "e").await.unwrap();
        // `dead` last heartbeated an hour ago, in database time.
        let hour_ago = db_now_plus(db.pool(), -3600).await.unwrap();
        sqlx::query("UPDATE server_nodes SET heartbeat_at = ? WHERE node_id = 'dead'")
            .bind(&hour_ago)
            .execute(db.pool())
            .await
            .unwrap();
        record(&db, "of-live", "live").await;
        record(&db, "of-dead", "dead").await;
        record(&db, "of-ghost", "ghost").await;
        record(&db, "mine", "me").await;

        let owners = SessionOwnerStore::new(db.pool());
        let adopted = owners.adopt_expired("me", 30).await.unwrap();
        assert_eq!(
            adopted,
            vec![
                AdoptedSession {
                    session_id: "of-dead".into(),
                    previous_owner: "dead".into()
                },
                AdoptedSession {
                    session_id: "of-ghost".into(),
                    previous_owner: "ghost".into()
                },
            ]
        );
        assert_eq!(
            owners.owned_by("me").await.unwrap(),
            HashSet::from(["mine".into(), "of-dead".into(), "of-ghost".into()])
        );
        assert_eq!(
            owners.owner_of("of-live").await.unwrap().as_deref(),
            Some("live")
        );
        // A second pass adopts nothing more.
        assert!(owners.adopt_expired("me", 30).await.unwrap().is_empty());
    }

    /// Fails if a node lease reads live after it expired, or expired while it
    /// is live, or live for a node that never registered.
    #[tokio::test]
    async fn a_node_lease_is_live_only_within_its_lifetime() {
        let db = owners_db().await;
        let nodes = ServerNodeStore::new(db.pool());
        nodes.register("n", "v", "e").await.unwrap();
        assert!(nodes.lease_is_live("n", 30).await.unwrap());
        assert!(!nodes.lease_is_live("never", 30).await.unwrap());
        let hour_ago = db_now_plus(db.pool(), -3600).await.unwrap();
        sqlx::query("UPDATE server_nodes SET heartbeat_at = ? WHERE node_id = 'n'")
            .bind(&hour_ago)
            .execute(db.pool())
            .await
            .unwrap();
        assert!(!nodes.lease_is_live("n", 30).await.unwrap());
        assert!(nodes.lease_is_live("n", 7200).await.unwrap());
    }

    /// Fails if an owner that renews its lease after the candidates were read
    /// still loses its session (the fence must re-check the lease).
    #[tokio::test]
    async fn an_owner_that_comes_back_keeps_its_session() {
        let db = owners_db().await;
        let nodes = ServerNodeStore::new(db.pool());
        nodes.register("b", "v", "e").await.unwrap();
        let hour_ago = db_now_plus(db.pool(), -3600).await.unwrap();
        sqlx::query("UPDATE server_nodes SET heartbeat_at = ? WHERE node_id = 'b'")
            .bind(&hour_ago)
            .execute(db.pool())
            .await
            .unwrap();
        record(&db, "s", "b").await;
        // `b` heartbeats again; its lease is live, so nothing is adopted even
        // though it was expired a moment ago.
        nodes.heartbeat("b").await.unwrap();
        let owners = SessionOwnerStore::new(db.pool());
        assert!(owners.adopt_expired("a", 30).await.unwrap().is_empty());
        assert_eq!(owners.owner_of("s").await.unwrap().as_deref(), Some("b"));
    }
}
