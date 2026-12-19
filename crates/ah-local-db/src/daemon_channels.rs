// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which hub replica holds each daemon's reverse stream —
//! `specs/Durable-Execution-State-and-HA.md` § 4, "Requests for a connection
//! another hub replica holds", milestone FHA-M9 of
//! `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org` (gap G2).
//!
//! A daemon keeps one reverse stream open to its hub
//! (`specs/Auto-Daemonization.md` § Daemon as local proxy, item 6), and on a
//! hub of several replicas that stream ends on one of them. The replica
//! records it in a `daemon_channels` row, keyed by `(org_id, device_id)`:
//!
//! - **Open** writes the row, replacing an older stream's: the newest stream
//!   wins, on whichever replica it landed.
//! - **Renew** extends the row's `lease_deadline` in database time, only while
//!   the row is still that stream's `(owner_node, generation)`.
//! - **Close** deletes the row, only if it is still that stream's, so an older
//!   stream ending never removes a newer one's row.
//! - A row whose deadline has passed names no connection: its replica died or
//!   stalled, and a request for that daemon is answered at once as
//!   unreachable.
//!
//! Deadlines are computed and compared with [`crate::db_time`], never a host
//! clock.

use sqlx::{AnyPool, Row};

use crate::db_time::{db_now, db_now_plus};
use crate::dialect::portable;

/// The hub HA relations a hosted database keeps out of the request login's
/// reach (SEC-890; `specs/Hosted-Tenant-Isolation.md`, "Hub HA relations",
/// class N): the presence rows, the executor route rows and the
/// pre-warm claims. Multi-replica mode runs only on a single-owner hub, so no
/// hosted serving path reads or writes them.
///
/// `ah-migrate` revokes every privilege of the request login and of PUBLIC on
/// each, and the real-hosted boot (`ah-rest-server`'s dependency builder)
/// refuses to start while the request login holds any table or column
/// privilege on one of them.
pub const HOSTED_NO_REQUEST_ACCESS_HUB_HA_TABLES: [&str; 3] = [
    "daemon_channels",
    "executor_session_routes",
    "prewarm_claims",
];

/// The replica holding a daemon's reverse stream, as its live row says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonChannelOwner {
    pub owner_node: String,
    /// The stream's generation on that replica: a newer stream of the same
    /// daemon on the same replica has a larger one.
    pub generation: i64,
}

/// The `daemon_channels` table.
#[derive(Clone)]
pub struct DaemonChannelStore {
    pool: AnyPool,
}

// Read-routing policy (§4): a presence row read off a lagging standby would
// send a request to a replica that no longer holds the stream. Strong reads.
impl crate::connection::RoutedReads for DaemonChannelStore {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

impl DaemonChannelStore {
    pub fn new(pool: &AnyPool) -> Self {
        Self { pool: pool.clone() }
    }

    /// Record that `node_id` holds `device_id`'s stream at `generation`,
    /// replacing whatever row the daemon had: the newest stream wins.
    pub async fn open(
        &self,
        org_id: &str,
        device_id: &str,
        node_id: &str,
        generation: i64,
        ttl_secs: i64,
    ) -> crate::Result<()> {
        let deadline = db_now_plus(&self.pool, ttl_secs).await?;
        let sql = portable(
            &self.pool,
            "INSERT INTO daemon_channels \
                 (org_id, device_id, owner_node, generation, lease_deadline) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, device_id) DO UPDATE SET \
                 owner_node = excluded.owner_node, \
                 generation = excluded.generation, \
                 lease_deadline = excluded.lease_deadline",
        )
        .await?;
        sqlx::query(&sql)
            .bind(org_id)
            .bind(device_id)
            .bind(node_id)
            .bind(generation)
            .bind(&deadline)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Extend the row's deadline while it is still `(node_id, generation)`'s.
    /// `false`: a newer stream replaced it (or it was closed), so the caller's
    /// stream no longer names the daemon's connection.
    pub async fn renew(
        &self,
        org_id: &str,
        device_id: &str,
        node_id: &str,
        generation: i64,
        ttl_secs: i64,
    ) -> crate::Result<bool> {
        let deadline = db_now_plus(&self.pool, ttl_secs).await?;
        let sql = portable(
            &self.pool,
            "UPDATE daemon_channels SET lease_deadline = ? \
              WHERE org_id = ? AND device_id = ? AND owner_node = ? AND generation = ?",
        )
        .await?;
        Ok(sqlx::query(&sql)
            .bind(&deadline)
            .bind(org_id)
            .bind(device_id)
            .bind(node_id)
            .bind(generation)
            .execute(&self.pool)
            .await?
            .rows_affected()
            == 1)
    }

    /// Delete the row if it is still `(node_id, generation)`'s: an older
    /// stream ending never removes a newer one's row. `true` when it did.
    pub async fn close(
        &self,
        org_id: &str,
        device_id: &str,
        node_id: &str,
        generation: i64,
    ) -> crate::Result<bool> {
        let sql = portable(
            &self.pool,
            "DELETE FROM daemon_channels \
              WHERE org_id = ? AND device_id = ? AND owner_node = ? AND generation = ?",
        )
        .await?;
        Ok(sqlx::query(&sql)
            .bind(org_id)
            .bind(device_id)
            .bind(node_id)
            .bind(generation)
            .execute(&self.pool)
            .await?
            .rows_affected()
            == 1)
    }

    /// The replica holding `device_id`'s stream, if its row is live in
    /// database time; `None` when the daemon is connected nowhere.
    pub async fn live_owner(
        &self,
        org_id: &str,
        device_id: &str,
    ) -> crate::Result<Option<DaemonChannelOwner>> {
        // Database time, in the format every lease table compares
        // (`executor_gateways`, `singleton_leases`).
        let now = db_now(&self.pool).await?;
        let sql = portable(
            &self.pool,
            "SELECT owner_node, generation FROM daemon_channels \
              WHERE org_id = ? AND device_id = ? AND lease_deadline >= ?",
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(device_id)
            .bind(&now)
            .fetch_optional(&self.pool)
            .await?;
        Ok(match row {
            None => None,
            Some(row) => Some(DaemonChannelOwner {
                owner_node: row.try_get("owner_node")?,
                generation: row.try_get("generation")?,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    async fn store() -> (Database, DaemonChannelStore) {
        let db = Database::open_in_memory().await.expect("open in-memory database");
        let store = DaemonChannelStore::new(db.pool());
        (db, store)
    }

    fn owner(node: &str, generation: i64) -> Option<DaemonChannelOwner> {
        Some(DaemonChannelOwner {
            owner_node: node.to_string(),
            generation,
        })
    }

    /// Fails if the newest stream does not win, or an older stream's end
    /// removes the newer one's row.
    #[tokio::test]
    async fn the_newest_stream_owns_the_row_and_an_older_close_leaves_it() {
        let (_db, store) = store().await;
        store.open("org", "dev", "a", 1, 30).await.unwrap();
        assert_eq!(store.live_owner("org", "dev").await.unwrap(), owner("a", 1));

        // The daemon reconnected to replica b.
        store.open("org", "dev", "b", 7, 30).await.unwrap();
        assert_eq!(store.live_owner("org", "dev").await.unwrap(), owner("b", 7));
        // a's old stream ends, and renews or closes nothing of b's.
        assert!(!store.renew("org", "dev", "a", 1, 30).await.unwrap());
        assert!(!store.close("org", "dev", "a", 1).await.unwrap());
        assert_eq!(store.live_owner("org", "dev").await.unwrap(), owner("b", 7));

        assert!(store.renew("org", "dev", "b", 7, 30).await.unwrap());
        assert!(store.close("org", "dev", "b", 7).await.unwrap());
        assert_eq!(store.live_owner("org", "dev").await.unwrap(), None);
    }

    /// Fails if a row past its deadline in database time still names a
    /// connection, or rows of two organizations or devices interfere.
    #[tokio::test]
    async fn an_expired_row_names_no_connection_and_rows_are_per_daemon() {
        let (db, store) = store().await;
        store.open("org", "dev", "a", 1, 30).await.unwrap();
        store.open("org", "other-dev", "a", 2, 30).await.unwrap();
        store.open("other-org", "dev", "b", 3, 30).await.unwrap();

        let past = db_now_plus(db.pool(), -3600).await.unwrap();
        sqlx::query("UPDATE daemon_channels SET lease_deadline = ? WHERE device_id = 'dev' AND org_id = 'org'")
            .bind(&past)
            .execute(db.pool())
            .await
            .unwrap();
        assert_eq!(store.live_owner("org", "dev").await.unwrap(), None);
        assert_eq!(
            store.live_owner("org", "other-dev").await.unwrap(),
            owner("a", 2)
        );
        assert_eq!(
            store.live_owner("other-org", "dev").await.unwrap(),
            owner("b", 3)
        );
    }
}
