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
//!
//! ## Pure control plane
//!
//! A row carries no organization or team (Durable-Execution-State-and-HA.md
//! §4 DDL): its tenant binding is `svid_serial`, the exact issued SVID the
//! connection presented, whose `issued_svids.tenant` is the authority. On the
//! hosted backend the relation belongs to the dedicated executor-gateway login
//! ([`hosted_executor_gateway_role`]); the request role holds no privilege on
//! it and reads its own organization's rows only through the SECURITY DEFINER
//! presence resolver [`HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION`] (see
//! [`ExecutorGatewayStore::list_active_for_team_on`]).

use sha2::{Digest, Sha256};
use sqlx::{AnyPool, Row};

use crate::connection::{Database, DatabaseBackend};
use crate::db_time::{backend_is_postgres, conn_is_postgres, db_now, db_now_conn, db_now_plus};
use crate::dialect::{portable, portable_conn, to_pg_placeholders};

/// Derive the dedicated hosted executor-gateway database login.
///
/// Durable-Execution-State-and-HA.md §4 runs the executor gateway as its own
/// deployment pool with its own database connection budget, separate from the
/// HTTP/API replicas and from the operations/command workers. On the hosted
/// backend it therefore connects (`AH_GATEWAY_DATABASE_URL`) as this
/// product-owned LOGIN role, which `ah-migrate` converges with every privileged
/// attribute disabled, no parent role (in particular not the platform worker,
/// whose cross-organization authority spans sessions, tasks, channel secrets
/// and tenant data keys) and exactly the control-plane privileges the gateway
/// uses: `server_nodes`, `executor_gateways`, by-serial `issued_svids`
/// lookups, `commands` claiming and `executor_features` writes.
///
/// Production keeps a readable stable name; isolated fixtures derive a bounded
/// digest from their platform worker role, exactly like
/// [`crate::hosted_session_delivery_worker_role`], so parallel fixtures never
/// share the cluster-global role.
pub fn hosted_executor_gateway_role(platform_worker_role: &str) -> crate::Result<String> {
    if platform_worker_role.is_empty()
        || !platform_worker_role
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(crate::Error::generic(
            "platform worker role must be a non-empty ASCII SQL identifier",
        ));
    }
    if platform_worker_role == "ah_worker" {
        return Ok("ah_executor_gateway".to_string());
    }
    let digest = format!("{:x}", Sha256::digest(platform_worker_role.as_bytes()));
    Ok(format!("ah_executor_gateway_{}", &digest[..16]))
}

/// The hosted gateway's policy on `executor_gateways`: `ALL`, scoped to the
/// gateway login, `USING (true) WITH CHECK (true)`. The relation carries no
/// tenant column; connection ownership is keyed by `executor_id` alone.
pub const HOSTED_EXECUTOR_GATEWAY_POLICY: &str = "ah_executor_gateway";

/// The SELECT-only policy on `executor_gateways` through which the owner of
/// the presence resolver ([`HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION`], the
/// platform schema-owner role) reads it. It never applies to the request role.
pub const HOSTED_EXECUTOR_GATEWAY_PRESENCE_POLICY: &str = "ah_owner_executor_gateway_presence";

/// The hosted gateway's SELECT-only policy on `issued_svids`. The gateway
/// looks up the SVID a connection presents by serial before it knows the
/// organization, so it reads every organization's rows; it can write none.
pub const HOSTED_ISSUED_SVIDS_GATEWAY_POLICY: &str = "ah_executor_gateway_svid_lookup";

/// The hosted gateway's policy on the platform-registered `commands` queue:
/// `ALL`, scoped to the gateway login, `USING (true) WITH CHECK (true)`. Its
/// privileges bound it further (SELECT, DELETE and UPDATE of
/// [`HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS`] only).
pub const HOSTED_COMMANDS_GATEWAY_POLICY: &str = "ah_executor_gateway_dispatch";

/// The `commands` columns the gateway may update: the claim, dispatch and
/// result bookkeeping of [`crate::CommandStore`] (claim, `mark_sent`,
/// terminal marks, `record_failure`, TTL dead-lettering and expired-claim
/// reclaim). Sorted. The command's identity, organization, executor, fencing
/// tuple, verb and payload are not among them.
pub const HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS: [&str; 8] = [
    "attempt_count",
    "claim_deadline",
    "claim_owner",
    "completed_at",
    "error_class",
    "next_attempt_at",
    "result",
    "state",
];

/// Name of the hosted presence resolver: a SECURITY DEFINER function in
/// `public`, owned by the platform schema-owner role, with a pinned
/// `search_path` and EXECUTE granted only to the request role. It returns the
/// `executor_gateways` rows bound to an issued SVID of the calling
/// transaction's signed organization, and nothing without a signed
/// organization. `ah-migrate` converges it and the real-hosted boot check in
/// ah-rest-server refuses startup when its hardening drifts.
pub const HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION: &str = "executor_gateway_presence";

/// The presence resolver's result type as `pg_get_function_result` prints it:
/// the connection-ownership columns only.
pub const HOSTED_EXECUTOR_GATEWAY_PRESENCE_RESULT: &str = "TABLE(cell_id text, executor_id text, \
     owner_node text, epoch integer, lease_deadline text, svid_serial text)";

/// The presence resolver's pinned `search_path` (`pg_catalog` first, so no
/// object in `public` can shadow a built-in operator or function in its body).
pub const HOSTED_EXECUTOR_GATEWAY_PRESENCE_SEARCH_PATH: &str = "pg_catalog, public";

/// The presence resolver's exact SQL body, for the platform security schema
/// `security_schema` (an already-quoted identifier).
///
/// A gateway row is returned only when its `svid_serial` names an
/// `issued_svids` row for the row's own `executor_id` whose `tenant` is the
/// signed organization. The organization predicate is explicit and is the
/// boundary, not a convenience: the resolver runs as the schema-owner role,
/// which the platform makes a member of the maintenance role, so the gated
/// `ah_maintenance_read` policy on `issued_svids` applies to it and would
/// otherwise open every organization's SVIDs to a caller that sets the
/// `ah.maintenance` setting. Without a signed organization
/// `current_org_id()` is NULL and nothing matches. Liveness, revocation,
/// expiry and the team predicate are the caller's (see
/// [`ExecutorGatewayStore::list_active_for_team_on`]), in the same signed
/// transaction.
pub fn hosted_executor_gateway_presence_body(security_schema: &str) -> String {
    format!(
        "
    SELECT gateway.cell_id, gateway.executor_id, gateway.owner_node, gateway.epoch,
           gateway.lease_deadline, gateway.svid_serial
    FROM public.executor_gateways AS gateway
    JOIN public.issued_svids AS svid
      ON svid.serial_hex = gateway.svid_serial
     AND svid.vm_id = gateway.executor_id
    WHERE svid.tenant = {security_schema}.current_org_id()
"
    )
}

/// Every table privilege the hosted executor gateway exercises, as
/// `(relation, privilege)`: node registration and heartbeat, connection
/// ownership, the presented SVID's by-serial lookup, command claiming,
/// dispatch bookkeeping and retention, and the capability inventory it
/// replaces on `Hello` and clears on disconnect. `commands` UPDATE is
/// column-scoped ([`HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS`]) and checked
/// separately.
const EXECUTOR_GATEWAY_TABLE_PRIVILEGES: [(&str, &str); 12] = [
    ("server_nodes", "SELECT"),
    ("server_nodes", "INSERT"),
    ("server_nodes", "UPDATE"),
    ("executor_gateways", "SELECT"),
    ("executor_gateways", "INSERT"),
    ("executor_gateways", "UPDATE"),
    ("issued_svids", "SELECT"),
    ("commands", "SELECT"),
    ("commands", "DELETE"),
    ("executor_features", "SELECT"),
    ("executor_features", "INSERT"),
    ("executor_features", "DELETE"),
];

/// Startup probe of the shared fleet database for the production executor
/// gateway (`ah server executor-gateway`, `AH_GATEWAY_DATABASE_URL`).
///
/// It fails fast, before the gateway accepts a connection, when the login
/// cannot run the gateway: every relation the gateway reads must exist in its
/// current shape and be readable, and the login must hold every privilege the
/// gateway later exercises ([`EXECUTOR_GATEWAY_TABLE_PRIVILEGES`] and UPDATE of
/// each [`HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS`] column). On a converged
/// hosted catalog only the dedicated gateway login
/// ([`hosted_executor_gateway_role`]) passes: the request role holds nothing on
/// `server_nodes` or `executor_gateways`, and the session delivery worker and
/// the platform worker hold nothing on the gateway's relations.
///
/// A SQLite database (the workstation access point) has no roles, so the probe
/// is a no-op there.
pub async fn verify_executor_gateway_database(database: &Database) -> crate::Result<()> {
    if database.backend() != DatabaseBackend::Postgres {
        return Ok(());
    }
    let pool = database.pool();
    for statement in [
        "SELECT node_id FROM server_nodes WHERE 1 = 0",
        "SELECT executor_id, svid_serial FROM executor_gateways WHERE 1 = 0",
        "SELECT serial_hex, tenant, revoked_at FROM issued_svids WHERE 1 = 0",
        "SELECT command_id, org_id, state FROM commands WHERE 1 = 0",
        "SELECT executor_id, org_id FROM executor_features WHERE 1 = 0",
    ] {
        sqlx::query(statement).execute(pool).await.map_err(|error| {
            crate::Error::generic(format!(
                "shared fleet database schema/permissions are not ready for the executor \
                 gateway (`{statement}`): {error}"
            ))
        })?;
    }
    // `sqlx::Any` binds no arrays, so every privilege is its own probe; this
    // runs once, at gateway startup.
    let mut missing = Vec::new();
    for (relation, privilege) in EXECUTOR_GATEWAY_TABLE_PRIVILEGES {
        let held: bool = sqlx::query_scalar("SELECT has_table_privilege($1, $2)")
            .bind(relation)
            .bind(privilege)
            .fetch_one(pool)
            .await
            .map_err(|error| {
                crate::Error::generic(format!(
                    "inspect the executor gateway's {privilege} privilege on {relation}: {error}"
                ))
            })?;
        if !held {
            missing.push(format!("{privilege} on {relation}"));
        }
    }
    for column in HOSTED_COMMANDS_GATEWAY_UPDATE_COLUMNS {
        let held: bool =
            sqlx::query_scalar("SELECT has_column_privilege('commands', $1, 'UPDATE')")
                .bind(column)
                .fetch_one(pool)
                .await
                .map_err(|error| {
                    crate::Error::generic(format!(
                        "inspect the executor gateway's UPDATE privilege on commands.{column}: \
                         {error}"
                    ))
                })?;
        if !held {
            missing.push(format!("UPDATE on commands.{column}"));
        }
    }
    if !missing.is_empty() {
        return Err(crate::Error::generic(format!(
            "the shared fleet database login cannot run the executor gateway; it lacks {}. \
             Connect AH_GATEWAY_DATABASE_URL as the dedicated executor-gateway login \
             (`ah_executor_gateway`)",
            missing.join(", ")
        )));
    }
    Ok(())
}

/// A `executor_gateways` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutorGateway {
    pub cell_id: String,
    pub executor_id: String,
    pub owner_node: Option<String>,
    pub epoch: i64,
    pub lease_deadline: Option<String>,
    /// Exact issued-SVID serial on the current connection: the row's tenant
    /// binding. The organization it authorizes is that serial's
    /// `issued_svids.tenant`.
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
    /// exact active SVID used at the mTLS handshake. Placement only considers
    /// these bound rows, never an unqualified executor id, and derives the
    /// organization from the bound serial's `issued_svids.tenant`.
    pub async fn claim_authorized(
        &self,
        cell_id: &str,
        executor_id: &str,
        node_id: &str,
        ttl_secs: i64,
        svid_serial: &str,
    ) -> GatewayResult<GatewayClaim> {
        let claim = self.claim(cell_id, executor_id, node_id, ttl_secs).await?;
        if claim.claimed {
            let sql = portable(
                self.pool,
                r#"
                UPDATE executor_gateways
                   SET svid_serial = ?
                 WHERE cell_id = ? AND executor_id = ?
                   AND owner_node = ? AND epoch = ?
                "#,
            )
            .await?;
            let affected = sqlx::query(&sql)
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
                   svid_serial = NULL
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
                   svid_serial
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

    /// Select one live, non-revoked executor authorized for `org_id`, ignoring
    /// any team refinement (org-level selection). Retained as a thin wrapper over
    /// [`Self::active_for_team`] with `team_id = None` for callers that carry no
    /// active team (and for the pre-OT5 tests).
    pub async fn active_for_tenant(
        &self,
        cell_id: &str,
        org_id: &str,
        now_unix: i64,
        requested_executor_id: Option<&str>,
    ) -> GatewayResult<Option<ExecutorGateway>> {
        self.active_for_team(cell_id, org_id, None, now_unix, requested_executor_id)
            .await
    }

    /// Select one live, non-revoked executor authorized for `org_id` and the
    /// active `team_id` (Org/Team separation OT5).
    ///
    /// Placement is derived entirely from durable authority: a current DB-time
    /// gateway lease plus at least one unexpired, non-revoked issuance row whose
    /// `vm_id` matches the gateway's `executor_id`. The optional requested id is
    /// still tenant-checked by the same query, so a caller cannot select another
    /// tenant's executor by guessing its id.
    ///
    /// Team predicate (applied only when `team_id` is `Some`): the executor is
    /// **org-enrolled** (its issuance `team_id` is NULL, i.e. the org-wide shared
    /// pool), **team-enrolled** for the active team (issuance `team_id` matches),
    /// or **authorized-for-team** via an `executor_team_authorizations` row. With
    /// `team_id == None` no team refinement is applied (org-level selection sees
    /// every executor enrolled for the org).
    ///
    /// Runs on a pooled connection with no org context and reads the
    /// `executor_gateways` relation directly: the local (SQLite) deployment and
    /// privileged harnesses. On a converged hosted database the request role
    /// holds no privilege on that relation, so this fails closed there; a
    /// hosted request uses [`Self::active_for_team_on`] (see
    /// [`Self::list_active_for_team_on`]).
    pub async fn active_for_team(
        &self,
        cell_id: &str,
        org_id: &str,
        team_id: Option<&str>,
        now_unix: i64,
        requested_executor_id: Option<&str>,
    ) -> GatewayResult<Option<ExecutorGateway>> {
        let mut conn = self.pool.acquire().await?;
        Ok(Self::query_active_for_team_on(
            &mut conn,
            GatewayRows::Relation,
            cell_id,
            org_id,
            team_id,
            now_unix,
            requested_executor_id,
            true,
        )
        .await?
        .into_iter()
        .next())
    }

    /// [`Self::active_for_team`] on a caller-owned connection, normally the
    /// requesting organization's signed transaction
    /// ([`crate::Database::begin_tenant_tx`]); see
    /// [`Self::list_active_for_team_on`].
    pub async fn active_for_team_on(
        conn: &mut sqlx::AnyConnection,
        cell_id: &str,
        org_id: &str,
        team_id: Option<&str>,
        now_unix: i64,
        requested_executor_id: Option<&str>,
    ) -> GatewayResult<Option<ExecutorGateway>> {
        let rows = GatewayRows::for_connection(conn);
        Ok(Self::query_active_for_team_on(
            conn,
            rows,
            cell_id,
            org_id,
            team_id,
            now_unix,
            requested_executor_id,
            true,
        )
        .await?
        .into_iter()
        .next())
    }

    /// List every live, non-revoked executor authorized for `org_id`, without a
    /// team refinement. Retained for org-level callers.
    ///
    /// This is the inventory counterpart to [`Self::active_for_tenant`]: it
    /// returns the complete org-scoped set in executor-id order.
    pub async fn list_active_for_tenant(
        &self,
        cell_id: &str,
        org_id: &str,
        now_unix: i64,
    ) -> GatewayResult<Vec<ExecutorGateway>> {
        self.list_active_for_team(cell_id, org_id, None, now_unix).await
    }

    /// List every live, non-revoked executor authorized for `org_id` and the
    /// optional active team, using the exact same durable placement predicates
    /// as [`Self::active_for_team`].
    ///
    /// Runs on a pooled connection with no org context and reads the relation
    /// directly, like [`Self::active_for_team`]; a hosted request uses
    /// [`Self::list_active_for_team_on`].
    pub async fn list_active_for_team(
        &self,
        cell_id: &str,
        org_id: &str,
        team_id: Option<&str>,
        now_unix: i64,
    ) -> GatewayResult<Vec<ExecutorGateway>> {
        let mut conn = self.pool.acquire().await?;
        Self::query_active_for_team_on(
            &mut conn,
            GatewayRows::Relation,
            cell_id,
            org_id,
            team_id,
            now_unix,
            None,
            false,
        )
        .await
    }

    /// [`Self::list_active_for_team`] on a caller-owned connection, normally the
    /// requesting organization's signed transaction
    /// ([`crate::Database::begin_tenant_tx`]).
    ///
    /// On the hosted (PostgreSQL) backend the gateway rows come from the
    /// SECURITY DEFINER presence resolver
    /// [`HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION`]: the request role holds no
    /// privilege on `executor_gateways`, and the resolver returns only the rows
    /// bound to an issued SVID of the transaction's signed organization, so an
    /// unsigned connection sees none. `issued_svids` is under forced tenant
    /// row-level security keyed on `tenant`, and the team predicate reads
    /// `executor_team_authorizations`, forced on `org_id`: in the signed
    /// transaction each holds exactly the org's rows. Every query of the
    /// selection (the database clock included) runs on `conn`, and the org is
    /// also an explicit predicate on the issued SVID (`issued_svids.tenant`)
    /// and on the authorization, so the answer does not depend on row security
    /// alone. Locally (SQLite) the same predicates read `executor_gateways`
    /// directly.
    pub async fn list_active_for_team_on(
        conn: &mut sqlx::AnyConnection,
        cell_id: &str,
        org_id: &str,
        team_id: Option<&str>,
        now_unix: i64,
    ) -> GatewayResult<Vec<ExecutorGateway>> {
        let rows = GatewayRows::for_connection(conn);
        Self::query_active_for_team_on(conn, rows, cell_id, org_id, team_id, now_unix, None, false)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn query_active_for_team_on(
        conn: &mut sqlx::AnyConnection,
        rows: GatewayRows,
        cell_id: &str,
        org_id: &str,
        team_id: Option<&str>,
        now_unix: i64,
        requested_executor_id: Option<&str>,
        limit_one: bool,
    ) -> GatewayResult<Vec<ExecutorGateway>> {
        let now = db_now_conn(conn).await?;
        // "org-enrolled OR team-enrolled-for-team OR authorized-for-team", applied
        // inside the issuance-authority EXISTS so it reads the same durable row.
        let team_clause = if team_id.is_some() {
            r#"
                          AND (
                               s.team_id IS NULL
                            OR s.team_id = ?
                            OR EXISTS (
                                   SELECT 1
                                    FROM executor_team_authorizations a
                                    WHERE a.executor_id = g.executor_id
                                      AND CAST(a.org_id AS TEXT) = ?
                                      AND a.team_id = ?
                               )
                          )"#
        } else {
            ""
        };
        let requested_clause = if requested_executor_id.is_some() {
            " AND g.executor_id = ?"
        } else {
            ""
        };
        let limit_clause = if limit_one { " LIMIT 1" } else { "" };
        let relation = rows.relation();
        let sql = portable_conn(
            conn,
            &format!(
                r#"
                SELECT g.cell_id, g.executor_id, g.owner_node, g.epoch, g.lease_deadline,
                       g.svid_serial
                  FROM {relation} g
                 WHERE g.cell_id = ?
                   AND g.owner_node IS NOT NULL
                   AND g.lease_deadline IS NOT NULL
                   AND g.lease_deadline > ?
                   AND g.svid_serial IS NOT NULL
                   AND EXISTS (
                       SELECT 1
                        FROM issued_svids s
                        WHERE s.vm_id = g.executor_id
                          AND s.tenant = ?
                          AND s.serial_hex = g.svid_serial
                          AND s.revoked_at IS NULL
                          AND s.expires_at > ?
                          {team_clause}
                 )
                   {requested_clause}
                 ORDER BY g.executor_id
                 {limit_clause}
                "#
            ),
        );
        let mut query = sqlx::query(&sql).bind(cell_id).bind(&now).bind(org_id).bind(now_unix);
        if let Some(team_id) = team_id {
            query = query.bind(team_id).bind(org_id).bind(team_id);
        }
        if let Some(executor_id) = requested_executor_id {
            query = query.bind(executor_id);
        }
        let rows = query.fetch_all(&mut *conn).await?;
        rows.iter().map(row_to_gateway).collect()
    }

    /// List the gateway entries owned by `node_id`.
    pub async fn list_owned_by(&self, node_id: &str) -> GatewayResult<Vec<ExecutorGateway>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT cell_id, executor_id, owner_node, epoch, lease_deadline,
                   svid_serial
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

/// Where [`ExecutorGatewayStore::query_active_for_team_on`] reads the gateway
/// rows from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GatewayRows {
    /// The `executor_gateways` relation itself (SQLite, and privileged
    /// connections on a genesis-only PostgreSQL database).
    Relation,
    /// The hosted presence resolver
    /// [`HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION`].
    PresenceResolver,
}

impl GatewayRows {
    /// The resolver on PostgreSQL, the relation on SQLite.
    fn for_connection(conn: &mut sqlx::AnyConnection) -> Self {
        if conn_is_postgres(conn) {
            Self::PresenceResolver
        } else {
            Self::Relation
        }
    }

    /// The FROM item the selection reads, before its `g` alias.
    fn relation(self) -> String {
        match self {
            Self::Relation => "executor_gateways".to_string(),
            Self::PresenceResolver => format!("{HOSTED_EXECUTOR_GATEWAY_PRESENCE_FUNCTION}()"),
        }
    }
}

fn row_to_gateway(row: &sqlx::any::AnyRow) -> GatewayResult<ExecutorGateway> {
    Ok(ExecutorGateway {
        cell_id: row.try_get("cell_id")?,
        executor_id: row.try_get("executor_id")?,
        owner_node: row.try_get("owner_node")?,
        epoch: row.try_get("epoch")?,
        lease_deadline: row.try_get("lease_deadline")?,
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

    /// Production keeps the readable gateway login name; fixtures get a
    /// bounded, per-worker-role name distinct from the delivery worker's, and
    /// an unsafe identifier is refused before it reaches SQL.
    #[test]
    fn hosted_executor_gateway_role_is_stable_bounded_and_distinct() {
        assert_eq!(
            hosted_executor_gateway_role("ah_worker").unwrap(),
            "ah_executor_gateway"
        );
        let fixture = hosted_executor_gateway_role("m0b_worker_1234").unwrap();
        assert!(fixture.starts_with("ah_executor_gateway_") && fixture.len() <= 63);
        assert_ne!(
            fixture,
            crate::hosted_session_delivery_worker_role("m0b_worker_1234").unwrap()
        );
        assert_ne!(
            fixture,
            hosted_executor_gateway_role("m0b_worker_5678").unwrap()
        );
        for unsafe_role in ["", "ah-worker", "ah_worker; DROP ROLE x", "\"quoted\""] {
            assert!(
                hosted_executor_gateway_role(unsafe_role).is_err(),
                "{unsafe_role:?}"
            );
        }
    }

    /// The presence resolver's body names the security schema it is given
    /// and scopes every row to the signed organization through the bound SVID.
    #[test]
    fn presence_resolver_body_joins_the_bound_svid_of_the_signed_org() {
        let body = hosted_executor_gateway_presence_body("\"ah_security\"");
        assert!(body.contains("ON svid.serial_hex = gateway.svid_serial"));
        assert!(body.contains("AND svid.vm_id = gateway.executor_id"));
        assert!(body.contains("WHERE svid.tenant = \"ah_security\".current_org_id()"));
    }

    #[tokio::test]
    async fn tenant_placement_requires_live_gateway_and_active_svid() {
        let db = Database::open_in_memory().await.unwrap();
        ServerNodeStore::new(db.pool()).register("g1", "v", "e").await.unwrap();
        let gateways = ExecutorGatewayStore::new(db.pool());
        gateways.claim_authorized("c", "exec-a", "g1", 300, "01").await.unwrap();
        IssuedSvidStore::new(db.pool())
            .record_issued(&IssuedSvidRow {
                serial_hex: "01".to_string(),
                tenant: "tenant-a".to_string(),
                team_id: None,
                owner_user_id: None,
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
}
