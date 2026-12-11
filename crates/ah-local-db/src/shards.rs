// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shard ownership coordinator — Durable-Execution-State-and-HA M4 (§4).
//!
//! The [`ShardStore`] is the leaderless ownership coordinator over the
//! `shards` table (created in M1). It implements axis-1 (team/session)
//! ownership for the active-active fleet:
//!
//! - **Leaderless claim.** Any replica claims an unowned/expired shard with a
//!   single atomic conditional `UPDATE` (the portable equivalent of
//!   `SELECT … FOR UPDATE SKIP LOCKED` — on PostgreSQL the row lock makes the
//!   loser skip; on SQLite the single-writer serialization plus the
//!   claimability predicate in the `WHERE` makes exactly one updater win).
//!   The claim bumps `epoch`, sets `owner_node`, and renews the deadline.
//! - **DB-time lease deadlines (§4).** Deadlines are computed and compared in
//!   **database time** ([`crate::db_time::db_now`]), never on application-host
//!   clocks — a skewed replica clock can therefore neither cause premature
//!   failover nor split ownership. Renewal is a conditional update fenced on
//!   `owner_node` + `epoch`.
//! - **Shard split state machine (§4).** Splitting a hot org's shard quiesces
//!   the old owner at epoch *e* and starts the new partition owners at *e+1*;
//!   an operation carrying epoch ≤ *e* is fenced exactly like a stale-owner
//!   op (see [`crate::operations`]). `split_state` + `split_cutover_epoch`
//!   carry the cutover.
//!
//! The `shard_epoch` of a shard is meaningful **only** within the same
//! `(cell_id, shard_id)`; comparing epochs across shards is never done here.

use sqlx::{AnyPool, Row};

use crate::db_time::{backend_is_postgres, db_now};
use crate::dialect::{portable, to_pg_placeholders};

/// The default cell id for single-cell deployments (§4: `cell_id` rides on
/// every fencing tuple so the move to a cell-based topology — M9 — needs no
/// API change).
pub const DEFAULT_CELL_ID: &str = "default";

/// The default `shard_kind` segment of a `shard_id`. Every org starts at one
/// partition; the routing/schema never assume one-partition-per-org.
pub const DEFAULT_SHARD_KIND: &str = "session";

/// The default `partition_id` for an org that has not been split.
pub const DEFAULT_PARTITION_ID: &str = "0";

/// Split lifecycle marker stored in `shards.split_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitState {
    /// The old owner is quiescing at the cutover epoch; operations carrying an
    /// epoch ≤ `split_cutover_epoch` are fenced.
    Quiescing,
    /// The split has cut over; the new partition owners run at
    /// `split_cutover_epoch + 1`.
    CutOver,
}

impl SplitState {
    pub fn as_str(&self) -> &'static str {
        match self {
            SplitState::Quiescing => "quiescing",
            SplitState::CutOver => "cut_over",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "quiescing" => SplitState::Quiescing,
            "cut_over" => SplitState::CutOver,
            _ => return None,
        })
    }
}

/// Build the canonical `shard_id = org_id : shard_kind : partition_id` (§4).
pub fn shard_id_for(org_id: &str, shard_kind: &str, partition_id: &str) -> String {
    format!("{org_id}:{shard_kind}:{partition_id}")
}

/// A `shards` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shard {
    pub cell_id: String,
    pub shard_id: String,
    pub org_id: String,
    pub partition_id: String,
    pub owner_node: Option<String>,
    pub epoch: i64,
    pub lease_deadline: Option<String>,
    pub split_state: Option<SplitState>,
    pub split_cutover_epoch: Option<i64>,
}

/// Errors specific to the shard coordinator.
#[derive(Debug, thiserror::Error)]
pub enum ShardError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("no shard with id {0:?}")]
    NotFound(String),
}

/// Result alias for shard-coordinator operations.
pub type ShardResult<T> = std::result::Result<T, ShardError>;

/// Outcome of a [`ShardStore::claim`] attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimOutcome {
    /// `true` when this node won the claim (the row was unowned/expired and
    /// this call bumped the epoch + took ownership).
    pub claimed: bool,
    /// The epoch AFTER the attempt (the bumped epoch on a win, or the current
    /// owner's epoch when the claim was skipped because someone else owns it).
    pub epoch: i64,
    /// The owning node AFTER the attempt.
    pub owner_node: Option<String>,
}

/// The backoff of [`ServerNodeStore::register_retrying_while_busy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusyBackoff {
    pub initial: std::time::Duration,
    pub max: std::time::Duration,
}

impl Default for BusyBackoff {
    /// 0.5 s, doubling to 10 s.
    fn default() -> Self {
        Self {
            initial: std::time::Duration::from_millis(500),
            max: std::time::Duration::from_secs(10),
        }
    }
}

/// Whether `error` is the database being busy or locked by another
/// connection (SQLite's `SQLITE_BUSY` 5 and `SQLITE_LOCKED` 6, extended
/// codes included), which a retry can outlast.
fn is_busy(error: &ShardError) -> bool {
    let ShardError::Db(sqlx::Error::Database(database)) = error else {
        return false;
    };
    let primary = database
        .code()
        .and_then(|code| code.parse::<i64>().ok())
        .map(|code| code & 0xff);
    matches!(primary, Some(5 | 6)) || database.message().contains("database is locked")
}

/// `delay` with up to a quarter of it added at random, so restarted
/// replicas do not retry in step.
fn jittered(delay: std::time::Duration) -> std::time::Duration {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.subsec_nanos());
    delay + delay.mul_f64(f64::from(nanos % 1_000) / 4_000.0)
}

/// The server-node registry over the `server_nodes` table (§4).
pub struct ServerNodeStore {
    pool: AnyPool,
}

// Read-routing policy (§4): node liveness participates in shard-ownership
// decisions, a strong/primary read.
impl crate::connection::RoutedReads for ServerNodeStore {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

impl ServerNodeStore {
    pub fn new(pool: &AnyPool) -> Self {
        Self { pool: pool.clone() }
    }

    /// Register (or refresh) this replica's row. Idempotent on `node_id`.
    pub async fn register(&self, node_id: &str, version: &str, endpoint: &str) -> ShardResult<()> {
        let now = db_now(&self.pool).await?;
        let sql = portable(
            &self.pool,
            r#"
            INSERT INTO server_nodes (node_id, version, endpoint, started_at, heartbeat_at)
            VALUES (?, ?, ?, ?, ?)
            ON CONFLICT(node_id) DO UPDATE SET
                version = excluded.version,
                endpoint = excluded.endpoint,
                heartbeat_at = excluded.heartbeat_at
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(node_id)
            .bind(version)
            .bind(endpoint)
            .bind(&now)
            .bind(&now)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// [`Self::register`], retried for as long as the database is busy
    /// (`SQLITE_BUSY` / `SQLITE_LOCKED`, "database is locked"), with a
    /// jittered backoff from `backoff.initial` doubling to `backoff.max`,
    /// each retry logged. Any other error is returned at once.
    ///
    /// A gateway registers after its fleet endpoint is published, when the
    /// clients that waited for its restart arrive together: one statement
    /// waiting out the pool's busy timeout behind them must not end the
    /// process (production, 2026-11-27 09:16: `database is locked` a minute
    /// after a restart, during 452 requests in 70 s).
    pub async fn register_retrying_while_busy(
        &self,
        node_id: &str,
        version: &str,
        endpoint: &str,
        backoff: BusyBackoff,
    ) -> ShardResult<()> {
        let mut delay = backoff.initial;
        let mut attempt = 1_u32;
        loop {
            match self.register(node_id, version, endpoint).await {
                Ok(()) => return Ok(()),
                Err(error) if is_busy(&error) => {
                    let wait = jittered(delay);
                    tracing::warn!(
                        node_id,
                        attempt,
                        retry_in_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
                        error = %error,
                        "registering the server node: the database is busy; retrying"
                    );
                    tokio::time::sleep(wait).await;
                    delay = (delay * 2).min(backoff.max);
                    attempt = attempt.saturating_add(1);
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Whether `node_id`'s node lease is live: it has a row whose
    /// `heartbeat_at` is at most `ttl_secs` behind database time (FHA-M8).
    pub async fn lease_is_live(&self, node_id: &str, ttl_secs: i64) -> ShardResult<bool> {
        let live_after = db_now_plus(&self.pool, -ttl_secs.max(0)).await?;
        let sql = portable(
            &self.pool,
            "SELECT 1 AS live FROM server_nodes WHERE node_id = ? AND heartbeat_at >= ?",
        )
        .await?;
        Ok(sqlx::query(&sql)
            .bind(node_id)
            .bind(&live_after)
            .fetch_optional(&self.pool)
            .await?
            .is_some())
    }

    /// The endpoint `node_id` registered, if its node lease is live in
    /// database time: the internal address its peers forward requests to
    /// (FHA-M9 G2). `None` for a node that is gone, so nothing is forwarded to
    /// a replica that cannot answer.
    pub async fn live_endpoint(&self, node_id: &str, ttl_secs: i64) -> ShardResult<Option<String>> {
        let live_after = db_now_plus(&self.pool, -ttl_secs.max(0)).await?;
        let sql = portable(
            &self.pool,
            "SELECT endpoint FROM server_nodes WHERE node_id = ? AND heartbeat_at >= ?",
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(node_id)
            .bind(&live_after)
            .fetch_optional(&self.pool)
            .await?;
        Ok(match row {
            Some(row) => Some(row.try_get("endpoint")?),
            None => None,
        })
    }

    /// Every other node whose node lease is live in database time, with the
    /// endpoint it registered, in node order: the peers a replica sends what
    /// every replica must see (FHA-M9 G2, the `prompt_delivery` fan-out).
    /// `except` is the asking node itself. A node that registered no endpoint
    /// cannot be reached and is left out.
    pub async fn live_peer_endpoints(
        &self,
        except: &str,
        ttl_secs: i64,
    ) -> ShardResult<Vec<(String, String)>> {
        let live_after = db_now_plus(&self.pool, -ttl_secs.max(0)).await?;
        let sql = portable(
            &self.pool,
            "SELECT node_id, endpoint FROM server_nodes \
             WHERE node_id <> ? AND heartbeat_at >= ? ORDER BY node_id",
        )
        .await?;
        let rows = sqlx::query(&sql).bind(except).bind(&live_after).fetch_all(&self.pool).await?;
        let mut peers = Vec::with_capacity(rows.len());
        for row in rows {
            let node: String = row.try_get("node_id")?;
            let endpoint: String = row.try_get("endpoint")?;
            if !endpoint.is_empty() {
                peers.push((node, endpoint));
            }
        }
        Ok(peers)
    }

    /// Refresh this node's `heartbeat_at` (DB time). Idempotent.
    pub async fn heartbeat(&self, node_id: &str) -> ShardResult<()> {
        let now = db_now(&self.pool).await?;
        let sql = portable(
            &self.pool,
            "UPDATE server_nodes SET heartbeat_at = ? WHERE node_id = ?",
        )
        .await?;
        sqlx::query(&sql).bind(&now).bind(node_id).execute(&self.pool).await?;
        Ok(())
    }
}

/// The coordinated hot-upgrade salvage-window extension over the
/// `salvage_window_extensions` table — Durable-Execution-State-and-HA M6 (§6).
///
/// A hot upgrade is the cooperative case of crash recovery (§6 / Daemon-Hot-
/// Upgrades Phase 4b). The reconciler must NOT reap a `running` lease merely
/// because the server bounced; "salvageable" is defined by the executor
/// re-heartbeating within the salvage window. A **coordinated** upgrade
/// publishes the new version in [`ServerNodeStore`] and **extends the salvage
/// window for the drain interval** so in-flight agent sessions ride through the
/// restart untouched.
///
/// The extension is DURABLE on purpose: it survives the process bounce, so the
/// freshly-started successor's reconciler startup pass reads the still-active
/// extension and honours the longer window BEFORE it admits new launches. The
/// active-until deadline is compared in **database time** (never a host clock),
/// exactly like the §4 shard/gateway lease deadlines.
pub struct SalvageWindowStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> SalvageWindowStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Publish (or refresh) a salvage-window extension for `deployment_id`,
    /// active for `drain_interval_secs` of **database time** from now. While
    /// active, the reconciler uses `max(configured_salvage_window, window_secs)`
    /// so a `running` lease is salvageable for the longer window. Idempotent on
    /// `deployment_id` (a re-extension during a multi-step upgrade upserts).
    pub async fn extend(
        &self,
        deployment_id: &str,
        window_secs: i64,
        drain_interval_secs: i64,
        extended_by_node: &str,
        extended_to_version: &str,
    ) -> ShardResult<()> {
        let now = db_now(self.pool).await?;
        let deadline = db_now_plus(self.pool, drain_interval_secs).await?;
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO salvage_window_extensions
                (deployment_id, window_secs, extended_by_node, extended_to_version,
                 extension_deadline, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(deployment_id) DO UPDATE SET
                window_secs = excluded.window_secs,
                extended_by_node = excluded.extended_by_node,
                extended_to_version = excluded.extended_to_version,
                extension_deadline = excluded.extension_deadline,
                updated_at = excluded.updated_at
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(deployment_id)
            .bind(window_secs)
            .bind(extended_by_node)
            .bind(extended_to_version)
            .bind(&deadline)
            .bind(&now)
            .bind(&now)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Return the extended salvage window (in seconds) for `deployment_id`
    /// **iff** an extension is currently active — its `extension_deadline` is
    /// still in the future in **database time**. Returns `None` once the
    /// extension has elapsed (the reconciler then reverts to its configured
    /// window). The expiry is decided by `extension_deadline > db_now` evaluated
    /// on the database, never against a host clock.
    pub async fn active_window_secs(&self, deployment_id: &str) -> ShardResult<Option<i64>> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            SELECT window_secs
              FROM salvage_window_extensions
             WHERE deployment_id = ?
               AND extension_deadline > ?
            "#,
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(deployment_id)
            .bind(&now)
            .fetch_optional(self.pool)
            .await?;
        Ok(row.map(|r| r.get::<i64, _>("window_secs")))
    }
}

/// Leaderless shard ownership coordinator over the `shards` table.
pub struct ShardStore<'a> {
    pool: &'a AnyPool,
}

// Read-routing policy (§4): shard ownership is in the strong-read set — an
// owner check off a lagging replica could let two replicas believe they own
// the same shard.
impl crate::connection::RoutedReads for ShardStore<'_> {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

impl<'a> ShardStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Ensure a `shards` row exists for `(cell_id, shard_id)`, unowned and at
    /// epoch 0. Idempotent; never resets an existing row.
    pub async fn ensure(
        &self,
        cell_id: &str,
        shard_id: &str,
        org_id: &str,
        partition_id: &str,
    ) -> ShardResult<()> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO shards
                (cell_id, shard_id, org_id, partition_id, owner_node, epoch, lease_deadline)
            VALUES (?, ?, ?, ?, NULL, 0, ?)
            ON CONFLICT(shard_id) DO NOTHING
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(cell_id)
            .bind(shard_id)
            .bind(org_id)
            .bind(partition_id)
            .bind(&now)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// **Leaderless claim (§4).** Claim `shard_id` for `node_id` if it is
    /// unowned, already owned by this node, or its lease has expired in
    /// **database time**. A win bumps `epoch`, sets `owner_node = node_id`,
    /// and renews `lease_deadline = db_now + ttl`.
    ///
    /// The claim is a single atomic conditional `UPDATE` whose `WHERE` carries
    /// the claimability predicate (the portable form of `SELECT … FOR UPDATE
    /// SKIP LOCKED` + bump): on PostgreSQL concurrent claimers contend on the
    /// row write-lock and exactly one's predicate still holds after it commits;
    /// on SQLite the single-writer serialization gives the same "exactly one
    /// winner, epoch bumps once" guarantee. Expiry is decided by
    /// `lease_deadline < db_now` evaluated **on the database**, never against a
    /// host clock.
    pub async fn claim(
        &self,
        cell_id: &str,
        shard_id: &str,
        node_id: &str,
        ttl_secs: i64,
    ) -> ShardResult<ClaimOutcome> {
        let now = db_now(self.pool).await?;
        let deadline = db_now_plus(self.pool, ttl_secs).await?;

        // Atomic claim+bump: claimable iff unowned, owned-by-us, or expired in
        // DB time. `epoch = epoch + 1` so a successful claim bumps exactly
        // once. A re-claim by the SAME owner that still holds the lease does
        // NOT bump (it is a renewal — see `renew`), so we only bump when the
        // shard is genuinely (re)claimed: unowned/expired/owned-by-someone-else
        // -that-expired. Owned-by-us-and-live is handled by `renew`.
        //
        // Fix #7: the reported `epoch`/`owner_node` come from THIS update, not a
        // separate `get()`. On PostgreSQL we use `RETURNING` so the values are
        // the row this UPDATE produced even under a racing concurrent claim; on
        // SQLite (serialized single writer) we read inside the SAME transaction
        // so a sibling claim cannot interleave between the write and the read.
        // Only the reported epoch/owner were racy — the `claimed` bool (rows
        // affected by the conditional update) was already sound.
        if backend_is_postgres(self.pool).await? {
            let sql = to_pg_placeholders(
                r#"
                UPDATE shards
                   SET owner_node = ?,
                       epoch = epoch + 1,
                       lease_deadline = ?
                 WHERE cell_id = ? AND shard_id = ?
                   AND ( owner_node IS NULL
                         OR lease_deadline IS NULL
                         OR lease_deadline < ? )
                RETURNING epoch, owner_node
                "#,
            );
            let returned = sqlx::query(&sql)
                .bind(node_id)
                .bind(&deadline)
                .bind(cell_id)
                .bind(shard_id)
                .bind(&now)
                .fetch_optional(self.pool)
                .await?;
            return match returned {
                // The update applied: epoch/owner are exactly this claim's.
                Some(row) => Ok(ClaimOutcome {
                    claimed: true,
                    epoch: row.try_get("epoch")?,
                    owner_node: row.try_get("owner_node")?,
                }),
                // Not claimable (a live peer owns it): report the current row.
                None => {
                    let shard = self
                        .get(cell_id, shard_id)
                        .await?
                        .ok_or_else(|| ShardError::NotFound(shard_id.to_string()))?;
                    Ok(ClaimOutcome {
                        claimed: false,
                        epoch: shard.epoch,
                        owner_node: shard.owner_node,
                    })
                }
            };
        }

        // SQLite: serialized writers. Do the conditional update and the read of
        // the resulting epoch/owner in ONE transaction so no sibling claim can
        // interleave between them.
        let update_sql = r#"
            UPDATE shards
               SET owner_node = ?,
                   epoch = epoch + 1,
                   lease_deadline = ?
             WHERE cell_id = ? AND shard_id = ?
               AND ( owner_node IS NULL
                     OR lease_deadline IS NULL
                     OR lease_deadline < ? )
            "#;
        let read_sql = "SELECT epoch, owner_node FROM shards WHERE cell_id = ? AND shard_id = ?";
        let mut tx = self.pool.begin().await?;
        let affected = sqlx::query(update_sql)
            .bind(node_id)
            .bind(&deadline)
            .bind(cell_id)
            .bind(shard_id)
            .bind(&now)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        let row = sqlx::query(read_sql)
            .bind(cell_id)
            .bind(shard_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| ShardError::NotFound(shard_id.to_string()))?;
        let epoch: i64 = row.try_get("epoch")?;
        let owner_node: Option<String> = row.try_get("owner_node")?;
        tx.commit().await?;
        Ok(ClaimOutcome {
            claimed: affected > 0,
            epoch,
            owner_node,
        })
    }

    /// **DB-time lease renewal (§4).** Conditional update fenced on
    /// `owner_node` + `epoch`; the new deadline is computed in database time.
    /// Returns `true` when the renewal applied (this node still owns the shard
    /// at the given epoch), `false` when the fence rejected it (a peer
    /// reclaimed it / the epoch moved on). No host-clock comparison anywhere.
    pub async fn renew(
        &self,
        cell_id: &str,
        shard_id: &str,
        node_id: &str,
        epoch: i64,
        ttl_secs: i64,
    ) -> ShardResult<bool> {
        let deadline = db_now_plus(self.pool, ttl_secs).await?;
        let sql = portable(
            self.pool,
            r#"
            UPDATE shards
               SET lease_deadline = ?
             WHERE cell_id = ? AND shard_id = ?
               AND owner_node = ? AND epoch = ?
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(&deadline)
            .bind(cell_id)
            .bind(shard_id)
            .bind(node_id)
            .bind(epoch)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Release ownership of a shard this node owns (graceful drain): clear
    /// `owner_node` and the deadline so a peer can claim immediately. Fenced
    /// on `owner_node` + `epoch`. Returns `true` when it applied.
    pub async fn release(
        &self,
        cell_id: &str,
        shard_id: &str,
        node_id: &str,
        epoch: i64,
    ) -> ShardResult<bool> {
        let sql = portable(
            self.pool,
            r#"
            UPDATE shards
               SET owner_node = NULL, lease_deadline = NULL
             WHERE cell_id = ? AND shard_id = ?
               AND owner_node = ? AND epoch = ?
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(cell_id)
            .bind(shard_id)
            .bind(node_id)
            .bind(epoch)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Begin a **shard split** (§4): the current owner quiesces at the cutover
    /// epoch *e* (its current epoch). Operations carrying epoch ≤ *e* are then
    /// fenced as stale-owner ops. Fenced on `owner_node` + `epoch`. Returns the
    /// cutover epoch on success.
    pub async fn begin_split(
        &self,
        cell_id: &str,
        shard_id: &str,
        node_id: &str,
        epoch: i64,
    ) -> ShardResult<bool> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            UPDATE shards
               SET split_state = ?, split_cutover_epoch = ?, lease_deadline = ?
             WHERE cell_id = ? AND shard_id = ?
               AND owner_node = ? AND epoch = ?
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(SplitState::Quiescing.as_str())
            .bind(epoch)
            .bind(&now)
            .bind(cell_id)
            .bind(shard_id)
            .bind(node_id)
            .bind(epoch)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Complete a split cutover: bump the epoch to *e+1* (the new partition
    /// owners' starting epoch) and mark `split_state = cut_over`. Any op still
    /// carrying epoch ≤ *e* is now stale. Fenced on `owner_node` + the cutover
    /// epoch. Returns the new (post-cutover) epoch on success.
    pub async fn complete_split_cutover(
        &self,
        cell_id: &str,
        shard_id: &str,
        node_id: &str,
        cutover_epoch: i64,
        ttl_secs: i64,
    ) -> ShardResult<Option<i64>> {
        let deadline = db_now_plus(self.pool, ttl_secs).await?;
        let sql = portable(
            self.pool,
            r#"
            UPDATE shards
               SET epoch = ? , split_state = ?, lease_deadline = ?
             WHERE cell_id = ? AND shard_id = ?
               AND owner_node = ? AND epoch = ? AND split_cutover_epoch = ?
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(cutover_epoch + 1)
            .bind(SplitState::CutOver.as_str())
            .bind(&deadline)
            .bind(cell_id)
            .bind(shard_id)
            .bind(node_id)
            .bind(cutover_epoch)
            .bind(cutover_epoch)
            .execute(self.pool)
            .await?
            .rows_affected();
        if affected > 0 {
            Ok(Some(cutover_epoch + 1))
        } else {
            Ok(None)
        }
    }

    /// **Optimistic-concurrency CAS on the shard epoch (§4).** Any replica may
    /// attempt to transition the shard by compare-and-swapping its `epoch`:
    /// the update applies (and bumps `epoch` to `expected_epoch + 1`) ONLY when
    /// the row's epoch still equals `expected_epoch`. Returns `true` for the
    /// single winner of a concurrent race, `false` for the loser whose expected
    /// epoch is stale. No long-lived owner lease is involved — the spec notes
    /// that under the first-release DB-claimed model "the epoch is simply the
    /// CAS version". This is the building block the session-workflow optimistic
    /// transition uses.
    pub async fn cas_bump_epoch(
        &self,
        cell_id: &str,
        shard_id: &str,
        expected_epoch: i64,
    ) -> ShardResult<bool> {
        let sql = portable(
            self.pool,
            r#"
            UPDATE shards SET epoch = epoch + 1
             WHERE cell_id = ? AND shard_id = ? AND epoch = ?
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(cell_id)
            .bind(shard_id)
            .bind(expected_epoch)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(affected > 0)
    }

    /// Test-support: force the shard's `lease_deadline` to a DB-time value
    /// `offset_secs` from `db_now` (negative = in the past), so a test can model
    /// a dead/expired owner without sleeping. The deadline is still computed in
    /// DB time, preserving the §4 discipline.
    pub async fn set_deadline_for_test(
        &self,
        cell_id: &str,
        shard_id: &str,
        offset_secs: i64,
    ) -> ShardResult<()> {
        let deadline = db_now_plus(self.pool, offset_secs).await?;
        let sql = portable(
            self.pool,
            "UPDATE shards SET lease_deadline = ? WHERE cell_id = ? AND shard_id = ?",
        )
        .await?;
        sqlx::query(&sql)
            .bind(&deadline)
            .bind(cell_id)
            .bind(shard_id)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Read a shard row by `(cell_id, shard_id)`.
    pub async fn get(&self, cell_id: &str, shard_id: &str) -> ShardResult<Option<Shard>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT cell_id, shard_id, org_id, partition_id, owner_node, epoch,
                   lease_deadline, split_state, split_cutover_epoch
              FROM shards
             WHERE cell_id = ? AND shard_id = ?
            "#,
        )
        .await?;
        let row = sqlx::query(&sql).bind(cell_id).bind(shard_id).fetch_optional(self.pool).await?;
        match row {
            None => Ok(None),
            Some(row) => Ok(Some(row_to_shard(&row)?)),
        }
    }

    /// The current epoch for `(cell_id, shard_id)`, or `None` if no row. The
    /// fencing key check the operations worker + executor use.
    pub async fn current_epoch(&self, cell_id: &str, shard_id: &str) -> ShardResult<Option<i64>> {
        Ok(self.get(cell_id, shard_id).await?.map(|s| s.epoch))
    }

    /// List shards owned by `node_id`. Used by a peer reclaiming a dead
    /// owner's shards.
    pub async fn list_owned_by(&self, node_id: &str) -> ShardResult<Vec<Shard>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT cell_id, shard_id, org_id, partition_id, owner_node, epoch,
                   lease_deadline, split_state, split_cutover_epoch
              FROM shards
             WHERE owner_node = ?
             ORDER BY shard_id
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).bind(node_id).fetch_all(self.pool).await?;
        rows.iter().map(row_to_shard).collect()
    }

    /// **List crashed-peer shards (§9).** Returns every shard that is owned by a
    /// node OTHER than `node_id` whose `lease_deadline` has already expired in
    /// **database time** — i.e. a peer that is no longer renewing (crashed /
    /// partitioned). This is the enumeration the live crash-recovery loop scans
    /// each pass to find shards a peer must take over
    /// ([`crate::take_over_crashed_shard`]).
    ///
    /// The expiry comparison is done against database time, never a host clock,
    /// exactly like the atomic claim's `WHERE`. Shards that are unowned, owned by
    /// `node_id` itself, or whose owner's lease is still live are excluded.
    pub async fn list_expired_owned_by_others(&self, node_id: &str) -> ShardResult<Vec<Shard>> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            SELECT cell_id, shard_id, org_id, partition_id, owner_node, epoch,
                   lease_deadline, split_state, split_cutover_epoch
              FROM shards
             WHERE owner_node IS NOT NULL
               AND owner_node <> ?
               AND lease_deadline IS NOT NULL
               AND lease_deadline < ?
             ORDER BY shard_id
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).bind(node_id).bind(&now).fetch_all(self.pool).await?;
        rows.iter().map(row_to_shard).collect()
    }
}

/// `db_now + ttl_secs` rendered as the same ISO-8601 string the table stores,
/// computed in **database time** (never on a host clock).
async fn db_now_plus(pool: &AnyPool, ttl_secs: i64) -> ShardResult<String> {
    crate::db_time::db_now_plus(pool, ttl_secs).await.map_err(ShardError::from)
}

fn row_to_shard(row: &sqlx::any::AnyRow) -> ShardResult<Shard> {
    let split_state: Option<String> = row.try_get("split_state")?;
    Ok(Shard {
        cell_id: row.try_get("cell_id")?,
        shard_id: row.try_get("shard_id")?,
        org_id: row.try_get("org_id")?,
        partition_id: row.try_get("partition_id")?,
        owner_node: row.try_get("owner_node")?,
        epoch: row.try_get("epoch")?,
        lease_deadline: row.try_get("lease_deadline")?,
        split_state: split_state.as_deref().and_then(SplitState::from_str),
        split_cutover_epoch: row.try_get("split_cutover_epoch")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    /// A pool over the SQLite file at `url` whose statements wait at most
    /// 200 ms for a lock another connection holds (production's pool waits
    /// 60 s).
    async fn short_busy_pool(url: &str) -> AnyPool {
        sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    sqlx::query("PRAGMA busy_timeout = 200").execute(conn).await.map(|_| ())
                })
            })
            .connect(url)
            .await
            .expect("a short-busy pool")
    }

    /// The production hotfix of 2026-11-27: a gateway's node registration
    /// outlasts another connection holding the write lock past its busy
    /// timeout, retrying until the lock is released, where a plain
    /// registration fails (the revert check) and the gateway exited.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn registering_outlasts_a_write_lock_held_past_the_busy_timeout() {
        use sqlx::Connection as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hub.sqlite");
        let db = Database::open_sqlite_path(
            &path,
            &crate::PoolConfig {
                min_connections: 0,
                max_connections: 2,
                ..crate::PoolConfig::default()
            },
        )
        .await
        .expect("a migrated database");
        let url = format!("sqlite://{}", path.display());
        let short = short_busy_pool(&url).await;
        let nodes = ServerNodeStore::new(&short);

        let mut holder = sqlx::SqliteConnection::connect(&url).await.expect("the holder");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut holder)
            .await
            .expect("hold the write lock");

        // The revert check: the registration the gateway ran fails.
        let plain = nodes.register("n1", "v", "e").await;
        assert!(
            plain.as_ref().is_err_and(is_busy),
            "a plain registration fails while the lock is held: {plain:?}"
        );

        let release = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(1_000)).await;
            sqlx::query("COMMIT").execute(&mut holder).await.expect("release the lock");
        });
        let started = std::time::Instant::now();
        nodes
            .register_retrying_while_busy(
                "n1",
                "v",
                "e",
                BusyBackoff {
                    initial: std::time::Duration::from_millis(50),
                    max: std::time::Duration::from_millis(200),
                },
            )
            .await
            .expect("registered once the lock is released");
        assert!(
            started.elapsed() >= std::time::Duration::from_millis(800),
            "it waited for the release"
        );
        release.await.expect("released");
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM server_nodes WHERE node_id = 'n1'")
                .fetch_one(db.pool())
                .await
                .expect("count");
        assert_eq!(rows, 1);
    }

    /// An error other than a busy database is not retried.
    #[tokio::test]
    async fn registering_returns_another_error_at_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A database without the `server_nodes` table.
        let url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("empty.sqlite").display()
        );
        crate::connection::Database::open_in_memory().await.expect("the drivers");
        let pool = short_busy_pool(&url).await;
        let started = std::time::Instant::now();
        let result = ServerNodeStore::new(&pool)
            .register_retrying_while_busy("n1", "v", "e", BusyBackoff::default())
            .await;
        assert!(
            result.as_ref().is_err_and(|error| !is_busy(error)),
            "{result:?}"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[tokio::test]
    async fn leaderless_claim_then_renew_and_release() {
        let db = Database::open_in_memory().await.unwrap();
        let nodes = ServerNodeStore::new(db.pool());
        nodes.register("n1", "v", "e").await.unwrap();
        nodes.register("n2", "v", "e").await.unwrap();
        let shards = ShardStore::new(db.pool());
        let sid = shard_id_for("org", "session", "0");
        shards.ensure("c", &sid, "org", "0").await.unwrap();

        let claim = shards.claim("c", &sid, "n1", 300).await.unwrap();
        assert!(claim.claimed);
        assert_eq!(claim.epoch, 1);

        // A live lease is not stealable.
        let other = shards.claim("c", &sid, "n2", 300).await.unwrap();
        assert!(!other.claimed);

        // Renew is fenced on owner+epoch.
        assert!(shards.renew("c", &sid, "n1", 1, 300).await.unwrap());
        assert!(!shards.renew("c", &sid, "n1", 99, 300).await.unwrap());

        // Release makes it claimable again.
        assert!(shards.release("c", &sid, "n1", 1).await.unwrap());
        let reclaim = shards.claim("c", &sid, "n2", 300).await.unwrap();
        assert!(reclaim.claimed);
        assert_eq!(reclaim.epoch, 2);
    }

    #[tokio::test]
    async fn split_cutover_bumps_epoch() {
        let db = Database::open_in_memory().await.unwrap();
        ServerNodeStore::new(db.pool()).register("n1", "v", "e").await.unwrap();
        let shards = ShardStore::new(db.pool());
        let sid = shard_id_for("org", "session", "0");
        shards.ensure("c", &sid, "org", "0").await.unwrap();
        let e = shards.claim("c", &sid, "n1", 300).await.unwrap().epoch;
        assert!(shards.begin_split("c", &sid, "n1", e).await.unwrap());
        let new = shards.complete_split_cutover("c", &sid, "n1", e, 300).await.unwrap().unwrap();
        assert_eq!(new, e + 1);
        let shard = shards.get("c", &sid).await.unwrap().unwrap();
        assert_eq!(shard.split_state, Some(SplitState::CutOver));
        assert_eq!(shard.epoch, e + 1);
    }
}
