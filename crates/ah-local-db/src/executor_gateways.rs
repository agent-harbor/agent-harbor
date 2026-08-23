// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor-gateway ownership coordinator — Durable-Execution-State-and-HA M5
//! (§4, axis 2).
//!
//! An executor serves multiple teams, so its single long-lived QUIC connection
//! cannot belong to any one team owner. Instead, an **executor gateway** owns
//! the connection for each executor it holds, **sharded by `executor_id`** and
//! independent of which teams that executor serves (the team may be invisible at
//! the QUIC handshake). The [`ExecutorGatewayStore`] is the leaderless
//! ownership coordinator over the `executor_gateways` table, mirroring the
//! axis-1 [`crate::shards::ShardStore`]:
//!
//! - **Leaderless claim.** A peer claims an unowned/expired row with a single
//!   atomic conditional `UPDATE` whose `WHERE` carries the claimability
//!   predicate (the portable form of `SELECT … FOR UPDATE SKIP LOCKED`). On
//!   PostgreSQL concurrent claimers contend on the row write-lock and exactly
//!   one wins; on SQLite the single-writer serialization gives the same
//!   "exactly one winner, epoch bumps once" guarantee. The claim bumps `epoch`,
//!   sets `owner_node`, and renews the DB-time deadline.
//! - **DB-time lease deadlines (§4).** Deadlines are computed and compared in
//!   **database time** ([`crate::db_time`]), never on application-host clocks.
//!   Renewal is fenced on `owner_node` + `epoch`.
//! - **Failover is reconnect + reassignment, never connection adoption.** A
//!   live QUIC connection terminates at one server instance and cannot be handed
//!   to a peer. On owner death the executor reconnects to another gateway, which
//!   claims the `executor_id` row (this store) and then reclaims that executor's
//!   in-flight command claims (see [`crate::commands`]).
//!
//! Ownership is committed only after certificate and `Hello` validation, but
//! before `HelloAck` publishes the connection as usable. This prevents two
//! gateways from acknowledging the same executor concurrently.

use sqlx::{AnyPool, Row};

use crate::db_time::{backend_is_postgres, db_now, db_now_plus};
use crate::dialect::{portable, to_pg_placeholders};

/// A `executor_gateways` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutorGateway {
    pub cell_id: String,
    pub executor_id: String,
    pub owner_node: Option<String>,
    pub epoch: i64,
    pub lease_deadline: Option<String>,
    /// Tenant authorized by the exact SVID on the current hosted connection.
    pub tenant_id: Option<String>,
    /// Exact issued-SVID serial on the current hosted connection.
    pub svid_serial: Option<String>,
}

/// Errors specific to the gateway coordinator.
#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("no executor_gateways row for executor {0:?}")]
    NotFound(String),
}

/// Result alias.
pub type GatewayResult<T> = std::result::Result<T, GatewayError>;

/// Outcome of an [`ExecutorGatewayStore::claim`] attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayClaim {
    /// `true` when this node won the claim (the row was unowned/expired and this
    /// call bumped the epoch + took ownership).
    pub claimed: bool,
    /// The epoch AFTER the attempt.
    pub epoch: i64,
    /// The owning node AFTER the attempt.
    pub owner_node: Option<String>,
}

/// Leaderless executor-gateway ownership coordinator over the
/// `executor_gateways` table.
pub struct ExecutorGatewayStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> ExecutorGatewayStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Ensure a row exists for `(cell_id, executor_id)`, unowned and at epoch 0.
    /// Idempotent; never resets an existing row.
    pub async fn ensure(&self, cell_id: &str, executor_id: &str) -> GatewayResult<()> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO executor_gateways (cell_id, executor_id, owner_node, epoch, lease_deadline)
            VALUES (?, ?, NULL, 0, ?)
            ON CONFLICT(executor_id) DO NOTHING
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(cell_id)
            .bind(executor_id)
            .bind(&now)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// **Leaderless claim (§4).** Claim the gateway entry for `executor_id` for
    /// `node_id` if it is unowned, already owned by this node, or its lease has
    /// expired in **database time**. A win bumps `epoch`, sets
    /// `owner_node = node_id`, and renews `lease_deadline = db_now + ttl`. Ensures
    /// the row first so a never-before-seen executor is claimable on first
    /// connect.
    ///
    /// The claim is a single atomic conditional `UPDATE`: on PostgreSQL the row
    /// write-lock makes the loser skip; on SQLite the single-writer
    /// serialization gives the same guarantee. Expiry is decided by
    /// `lease_deadline < db_now` evaluated **on the database**, never a host
    /// clock.
    pub async fn claim(
        &self,
        cell_id: &str,
        executor_id: &str,
        node_id: &str,
        ttl_secs: i64,
    ) -> GatewayResult<GatewayClaim> {
        self.ensure(cell_id, executor_id).await?;
        let now = db_now(self.pool).await?;
        let deadline = db_now_plus(self.pool, ttl_secs).await?;

        // Fix #7: report the epoch/owner produced by THIS claim, not a separate
        // `get()`. On PostgreSQL use `RETURNING`; on SQLite read inside the same
        // transaction as the conditional update so a racing peer claim cannot
        // interleave between the write and the read. The `claimed` bool (rows
        // affected) was already sound — only the reported epoch/owner were racy.
        if backend_is_postgres(self.pool).await? {
            let sql = to_pg_placeholders(
                r#"
                UPDATE executor_gateways
                   SET owner_node = ?,
                       epoch = epoch + 1,
                       lease_deadline = ?
                 WHERE cell_id = ? AND executor_id = ?
                   AND ( owner_node IS NULL
                         OR owner_node = ?
                         OR lease_deadline IS NULL
                         OR lease_deadline < ? )
                RETURNING epoch, owner_node
                "#,
            );
            let returned = sqlx::query(&sql)
                .bind(node_id)
                .bind(&deadline)
                .bind(cell_id)
                .bind(executor_id)
                .bind(node_id)
                .bind(&now)
                .fetch_optional(self.pool)
                .await?;
            return match returned {
                Some(row) => Ok(GatewayClaim {
                    claimed: true,
                    epoch: row.try_get("epoch")?,
                    owner_node: row.try_get("owner_node")?,
                }),
                None => {
                    let g = self
                        .get(cell_id, executor_id)
                        .await?
                        .ok_or_else(|| GatewayError::NotFound(executor_id.to_string()))?;
                    Ok(GatewayClaim {
                        claimed: false,
                        epoch: g.epoch,
                        owner_node: g.owner_node,
                    })
                }
            };
        }

        // SQLite: serialized writers. Conditional update + read of the resulting
        // epoch/owner in ONE transaction so no sibling claim can interleave.
        let update_sql = r#"
            UPDATE executor_gateways
               SET owner_node = ?,
                   epoch = epoch + 1,
                   lease_deadline = ?
             WHERE cell_id = ? AND executor_id = ?
               AND ( owner_node IS NULL
                     OR owner_node = ?
                     OR lease_deadline IS NULL
                     OR lease_deadline < ? )
            "#;
        let read_sql =
            "SELECT epoch, owner_node FROM executor_gateways WHERE cell_id = ? AND executor_id = ?";
        let mut tx = self.pool.begin().await?;
        let affected = sqlx::query(update_sql)
            .bind(node_id)
            .bind(&deadline)
            .bind(cell_id)
            .bind(executor_id)
            .bind(node_id)
            .bind(&now)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        let row = sqlx::query(read_sql)
            .bind(cell_id)
            .bind(executor_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| GatewayError::NotFound(executor_id.to_string()))?;
        let epoch: i64 = row.try_get("epoch")?;
        let owner_node: Option<String> = row.try_get("owner_node")?;
        tx.commit().await?;
        Ok(GatewayClaim {
            claimed: affected > 0,
            epoch,
            owner_node,
        })
    }

    /// Claim a hosted executor connection and bind the winning lease to the
    /// exact active SVID authority used at the mTLS handshake. Placement only
    /// considers these bound rows, never an unqualified executor id.
    pub async fn claim_authorized(
        &self,
        cell_id: &str,
        executor_id: &str,
        node_id: &str,
        ttl_secs: i64,
        tenant_id: &str,
        svid_serial: &str,
    ) -> GatewayResult<GatewayClaim> {
        let claim = self.claim(cell_id, executor_id, node_id, ttl_secs).await?;
        if claim.claimed {
            let sql = portable(
                self.pool,
                r#"
                UPDATE executor_gateways
                   SET tenant_id = ?, svid_serial = ?
                 WHERE cell_id = ? AND executor_id = ?
                   AND owner_node = ? AND epoch = ?
                "#,
            )
            .await?;
            let affected = sqlx::query(&sql)
                .bind(tenant_id)
                .bind(svid_serial)
                .bind(cell_id)
                .bind(executor_id)
                .bind(node_id)
                .bind(claim.epoch)
                .execute(self.pool)
                .await?
                .rows_affected();
            if affected != 1 {
                return Err(GatewayError::NotFound(executor_id.to_string()));
            }
        }
        Ok(claim)
    }

    /// **DB-time lease renewal (§4).** Conditional update fenced on
    /// `owner_node` + `epoch`; the new deadline is computed in database time.
    /// Returns `true` when this node still owns the gateway at the given epoch.
    pub async fn renew(
        &self,
        cell_id: &str,
        executor_id: &str,
        node_id: &str,
        epoch: i64,
        ttl_secs: i64,
    ) -> GatewayResult<bool> {
        let deadline = db_now_plus(self.pool, ttl_secs).await?;
        let sql = portable(
            self.pool,
            r#"
            UPDATE executor_gateways
               SET lease_deadline = ?
             WHERE cell_id = ? AND executor_id = ?
               AND owner_node = ? AND epoch = ?
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(&deadline)
            .bind(cell_id)
            .bind(executor_id)
            .bind(node_id)
            .bind(epoch)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Release ownership this node holds (graceful drain / clean disconnect):
    /// clear `owner_node` + the deadline so a peer can claim immediately. Fenced
    /// on `owner_node` + `epoch`. Returns `true` when it applied.
    pub async fn release(
        &self,
        cell_id: &str,
        executor_id: &str,
        node_id: &str,
        epoch: i64,
    ) -> GatewayResult<bool> {
        let sql = portable(
            self.pool,
            r#"
            UPDATE executor_gateways
               SET owner_node = NULL, lease_deadline = NULL,
                   tenant_id = NULL, svid_serial = NULL
             WHERE cell_id = ? AND executor_id = ?
               AND owner_node = ? AND epoch = ?
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(cell_id)
            .bind(executor_id)
            .bind(node_id)
            .bind(epoch)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Read a gateway row by `(cell_id, executor_id)`.
    pub async fn get(
        &self,
        cell_id: &str,
        executor_id: &str,
    ) -> GatewayResult<Option<ExecutorGateway>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT cell_id, executor_id, owner_node, epoch, lease_deadline,
                   tenant_id, svid_serial
              FROM executor_gateways
             WHERE cell_id = ? AND executor_id = ?
            "#,
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(cell_id)
            .bind(executor_id)
            .fetch_optional(self.pool)
            .await?;
        match row {
            None => Ok(None),
            Some(row) => Ok(Some(row_to_gateway(&row)?)),
        }
    }

    /// The current owner of a gateway entry, or `None` if the row is missing /
    /// unowned. Used to route a command's dispatch to the owning gateway.
    pub async fn owner_of(
        &self,
        cell_id: &str,
        executor_id: &str,
    ) -> GatewayResult<Option<String>> {
        Ok(self.get(cell_id, executor_id).await?.and_then(|g| g.owner_node))
    }

    /// Select one live, non-revoked executor authorized for `tenant_id`.
    ///
    /// Placement is derived entirely from durable authority: a current
    /// DB-time gateway lease plus at least one unexpired, non-revoked issuance
    /// row whose `vm_id` matches the gateway's `executor_id`.  The optional
    /// requested id is still tenant-checked by the same query, so a caller
    /// cannot select another tenant's executor by guessing its id.
    pub async fn active_for_tenant(
        &self,
        cell_id: &str,
        tenant_id: &str,
        now_unix: i64,
        requested_executor_id: Option<&str>,
    ) -> GatewayResult<Option<ExecutorGateway>> {
        Ok(self
            .query_active_for_tenant(cell_id, tenant_id, now_unix, requested_executor_id, true)
            .await?
            .into_iter()
            .next())
    }

    /// List every live, non-revoked executor authorized for `tenant_id`.
    ///
    /// This is the inventory counterpart to [`Self::active_for_tenant`]: it
    /// uses the exact same durable gateway-lease and active-SVID predicates,
    /// but returns the complete tenant-scoped set in executor-id order.
    pub async fn list_active_for_tenant(
        &self,
        cell_id: &str,
        tenant_id: &str,
        now_unix: i64,
    ) -> GatewayResult<Vec<ExecutorGateway>> {
        self.query_active_for_tenant(cell_id, tenant_id, now_unix, None, false).await
    }

    async fn query_active_for_tenant(
        &self,
        cell_id: &str,
        tenant_id: &str,
        now_unix: i64,
        requested_executor_id: Option<&str>,
        limit_one: bool,
    ) -> GatewayResult<Vec<ExecutorGateway>> {
        let now = db_now(self.pool).await?;
        let requested_clause = if requested_executor_id.is_some() {
            " AND g.executor_id = ?"
        } else {
            ""
        };
        let limit_clause = if limit_one { " LIMIT 1" } else { "" };
        let sql = portable(
            self.pool,
            &format!(
                r#"
                SELECT g.cell_id, g.executor_id, g.owner_node, g.epoch, g.lease_deadline,
                       g.tenant_id, g.svid_serial
                  FROM executor_gateways g
                 WHERE g.cell_id = ?
                   AND g.owner_node IS NOT NULL
                   AND g.lease_deadline IS NOT NULL
                   AND g.lease_deadline > ?
                   AND g.tenant_id = ?
                   AND g.svid_serial IS NOT NULL
                   AND EXISTS (
                       SELECT 1
                         FROM issued_svids s
                        WHERE s.vm_id = g.executor_id
                          AND s.tenant = g.tenant_id
                          AND s.serial_hex = g.svid_serial
                          AND s.revoked_at IS NULL
                          AND s.expires_at > ?
                   )
                   {requested_clause}
                 ORDER BY g.executor_id
                 {limit_clause}
                "#
            ),
        )
        .await?;
        let mut query = sqlx::query(&sql).bind(cell_id).bind(&now).bind(tenant_id).bind(now_unix);
        if let Some(executor_id) = requested_executor_id {
            query = query.bind(executor_id);
        }
        let rows = query.fetch_all(self.pool).await?;
        rows.iter().map(row_to_gateway).collect()
    }

    /// List the gateway entries owned by `node_id`.
    pub async fn list_owned_by(&self, node_id: &str) -> GatewayResult<Vec<ExecutorGateway>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT cell_id, executor_id, owner_node, epoch, lease_deadline,
                   tenant_id, svid_serial
              FROM executor_gateways
             WHERE owner_node = ?
             ORDER BY executor_id
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).bind(node_id).fetch_all(self.pool).await?;
        rows.iter().map(row_to_gateway).collect()
    }

    /// Test-support: force the gateway's `lease_deadline` to a DB-time value
    /// `offset_secs` from `db_now` (negative = past) so a test can model a
    /// dead/expired gateway without sleeping. The deadline is still DB-time.
    pub async fn set_deadline_for_test(
        &self,
        cell_id: &str,
        executor_id: &str,
        offset_secs: i64,
    ) -> GatewayResult<()> {
        let deadline = db_now_plus(self.pool, offset_secs).await?;
        let sql = portable(
            self.pool,
            "UPDATE executor_gateways SET lease_deadline = ? WHERE cell_id = ? AND executor_id = ?",
        )
        .await?;
        sqlx::query(&sql)
            .bind(&deadline)
            .bind(cell_id)
            .bind(executor_id)
            .execute(self.pool)
            .await?;
        Ok(())
    }
}

fn row_to_gateway(row: &sqlx::any::AnyRow) -> GatewayResult<ExecutorGateway> {
    Ok(ExecutorGateway {
        cell_id: row.try_get("cell_id")?,
        executor_id: row.try_get("executor_id")?,
        owner_node: row.try_get("owner_node")?,
        epoch: row.try_get("epoch")?,
        lease_deadline: row.try_get("lease_deadline")?,
        tenant_id: row.try_get("tenant_id")?,
        svid_serial: row.try_get("svid_serial")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;
    use crate::shards::ServerNodeStore;
    use crate::{IssuedSvidRow, IssuedSvidStore};

    #[tokio::test]
    async fn gateway_claim_then_renew_release_and_reclaim() {
        let db = Database::open_in_memory().await.unwrap();
        let nodes = ServerNodeStore::new(db.pool());
        nodes.register("g1", "v", "e").await.unwrap();
        nodes.register("g2", "v", "e").await.unwrap();
        let store = ExecutorGatewayStore::new(db.pool());

        let claim = store.claim("c", "exec-1", "g1", 300).await.unwrap();
        assert!(claim.claimed);
        assert_eq!(claim.epoch, 1);
        assert_eq!(claim.owner_node.as_deref(), Some("g1"));

        // A live lease is not stealable by a peer.
        let other = store.claim("c", "exec-1", "g2", 300).await.unwrap();
        assert!(!other.claimed);
        assert_eq!(other.owner_node.as_deref(), Some("g1"));

        // Renew is fenced on owner+epoch.
        assert!(store.renew("c", "exec-1", "g1", 1, 300).await.unwrap());
        assert!(!store.renew("c", "exec-1", "g1", 99, 300).await.unwrap());

        // Expire the lease in DB time → a peer reclaims (bumps epoch).
        store.set_deadline_for_test("c", "exec-1", -10).await.unwrap();
        let reclaim = store.claim("c", "exec-1", "g2", 300).await.unwrap();
        assert!(reclaim.claimed);
        assert_eq!(reclaim.epoch, 2);
        assert_eq!(reclaim.owner_node.as_deref(), Some("g2"));

        // Release makes it claimable again.
        assert!(store.release("c", "exec-1", "g2", 2).await.unwrap());
        assert_eq!(store.owner_of("c", "exec-1").await.unwrap(), None);
    }

    /// The owning node may re-affirm its OWN live lease via `claim` (the
    /// documented "already owned by this node" case): on reconnect — e.g. after
    /// a Postgres failover where the lease row survives with a still-future
    /// deadline — the gateway re-claims the executors it already owns. A
    /// re-claim wins (it does not spuriously report a lost claim) and advances
    /// the epoch; a DIFFERENT node still cannot steal a live lease.
    #[tokio::test]
    async fn gateway_owner_reclaims_its_own_live_lease() {
        let db = Database::open_in_memory().await.unwrap();
        let nodes = ServerNodeStore::new(db.pool());
        nodes.register("g1", "v", "e").await.unwrap();
        nodes.register("g2", "v", "e").await.unwrap();
        let store = ExecutorGatewayStore::new(db.pool());

        let first = store.claim("c", "exec-1", "g1", 300).await.unwrap();
        assert!(first.claimed);
        assert_eq!(first.epoch, 1);

        // Same node re-claims its own still-live lease (the failover-reconnect
        // shape) → wins, epoch advances.
        let reaffirm = store.claim("c", "exec-1", "g1", 300).await.unwrap();
        assert!(
            reaffirm.claimed,
            "owner must be able to re-claim its own live lease"
        );
        assert_eq!(reaffirm.epoch, 2);
        assert_eq!(reaffirm.owner_node.as_deref(), Some("g1"));

        // A peer still cannot steal the live lease.
        let thief = store.claim("c", "exec-1", "g2", 300).await.unwrap();
        assert!(!thief.claimed);
        assert_eq!(thief.owner_node.as_deref(), Some("g1"));
    }

    #[tokio::test]
    async fn tenant_placement_requires_live_gateway_and_active_svid() {
        let db = Database::open_in_memory().await.unwrap();
        ServerNodeStore::new(db.pool()).register("g1", "v", "e").await.unwrap();
        let gateways = ExecutorGatewayStore::new(db.pool());
        gateways
            .claim_authorized("c", "exec-a", "g1", 300, "tenant-a", "01")
            .await
            .unwrap();
        IssuedSvidStore::new(db.pool())
            .record_issued(&IssuedSvidRow {
                serial_hex: "01".to_string(),
                tenant: "tenant-a".to_string(),
                project: None,
                vm_id: "exec-a".to_string(),
                spiffe_id: "spiffe://example/ah/executor/exec-a".to_string(),
                issued_at: 100,
                expires_at: 10_000,
                revoked_at: None,
            })
            .await
            .unwrap();

        let selected = gateways
            .active_for_tenant("c", "tenant-a", 1_000, Some("exec-a"))
            .await
            .unwrap()
            .expect("active tenant executor");
        assert_eq!(selected.executor_id, "exec-a");
        assert_eq!(selected.tenant_id.as_deref(), Some("tenant-a"));
        assert_eq!(selected.svid_serial.as_deref(), Some("01"));
        assert!(
            gateways
                .active_for_tenant("c", "tenant-b", 1_000, Some("exec-a"))
                .await
                .unwrap()
                .is_none(),
            "requested ids remain tenant scoped"
        );

        IssuedSvidStore::new(db.pool()).revoke_by_serial("01", 1_001).await.unwrap();
        assert!(
            gateways
                .active_for_tenant("c", "tenant-a", 1_002, None)
                .await
                .unwrap()
                .is_none(),
            "revocation removes the executor from placement"
        );
    }

    #[tokio::test]
    async fn tenant_inventory_uses_exact_placement_authority_and_order() {
        let db = Database::open_in_memory().await.unwrap();
        ServerNodeStore::new(db.pool()).register("g1", "v", "e").await.unwrap();
        let gateways = ExecutorGatewayStore::new(db.pool());
        let svids = IssuedSvidStore::new(db.pool());

        for (executor_id, tenant_id, bound_serial, issued_serial, expires_at, revoked_at) in [
            ("exec-b", "tenant-a", "02", "02", 10_000, None),
            ("exec-a", "tenant-a", "01", "01", 10_000, None),
            ("exec-cross-tenant", "tenant-b", "03", "03", 10_000, None),
            ("exec-revoked", "tenant-a", "04", "04", 10_000, Some(900)),
            ("exec-expired", "tenant-a", "05", "05", 1_000, None),
            (
                "exec-wrong-serial",
                "tenant-a",
                "06-bound",
                "06-issued",
                10_000,
                None,
            ),
            ("exec-stale-lease", "tenant-a", "07", "07", 10_000, None),
        ] {
            gateways
                .claim_authorized("c", executor_id, "g1", 300, tenant_id, bound_serial)
                .await
                .unwrap();
            svids
                .record_issued(&IssuedSvidRow {
                    serial_hex: issued_serial.to_string(),
                    tenant: tenant_id.to_string(),
                    project: None,
                    vm_id: executor_id.to_string(),
                    spiffe_id: format!("spiffe://example/ah/executor/{executor_id}"),
                    issued_at: 100,
                    expires_at,
                    revoked_at,
                })
                .await
                .unwrap();
        }
        gateways.set_deadline_for_test("c", "exec-stale-lease", -10).await.unwrap();

        // A lease without the SVID/tenant binding is not durable placement
        // authority even if an independently active issuance exists.
        gateways.claim("c", "exec-unqualified", "g1", 300).await.unwrap();
        svids
            .record_issued(&IssuedSvidRow {
                serial_hex: "08".to_string(),
                tenant: "tenant-a".to_string(),
                project: None,
                vm_id: "exec-unqualified".to_string(),
                spiffe_id: "spiffe://example/ah/executor/exec-unqualified".to_string(),
                issued_at: 100,
                expires_at: 10_000,
                revoked_at: None,
            })
            .await
            .unwrap();

        let inventory = gateways.list_active_for_tenant("c", "tenant-a", 1_000).await.unwrap();
        let inventory_ids: Vec<&str> =
            inventory.iter().map(|gateway| gateway.executor_id.as_str()).collect();
        assert_eq!(
            inventory_ids,
            ["exec-a", "exec-b"],
            "inventory must use the exact placement predicates and stable executor-id ordering"
        );

        let placed = gateways
            .active_for_tenant("c", "tenant-a", 1_000, None)
            .await
            .unwrap()
            .expect("same authority should make one executor placeable");
        assert_eq!(
            placed.executor_id, inventory[0].executor_id,
            "placement and inventory must select from the same ordered authority set"
        );
    }
}
