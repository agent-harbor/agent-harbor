// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Org→cell directory + routing-generation fencing — Durable-Execution-State-
//! and-HA **M9 (Cell-based topology)**.
//!
//! The single-cell HA design (M1–M8) wraps the whole control plane in a regional
//! **cell** and assigns each org a **home cell**. `cell_id` already rides on every
//! fencing tuple (`shards`, `operations`, `commands`, `executor_gateways`), so the
//! per-cell control plane reuses M1–M8 **unchanged**: the routing layer here
//! selects the cell, then the existing per-cell stores operate exactly as before.
//! The ONLY new infrastructure is this directory.
//!
//! # What this module is
//!
//! - [`OrgCellDirectory`] — the org→cell directory store over `org_cell_routes`,
//!   `org_cell_route_history`, and `org_cell_route_cache`. It holds **routing +
//!   identity-discovery metadata ONLY** — never tenant execution state — so a
//!   directory incident can misroute at worst, never corrupt session/lease/
//!   billing data. Reads are heavily cached and **safe-when-unavailable**: with
//!   the authoritative directory down, [`OrgCellDirectory::route_for`] serves the
//!   last-known cached routing; only org-**move** operations
//!   ([`OrgCellDirectory::begin_move`] / [`OrgCellDirectory::commit_cutover`])
//!   **fail closed**.
//!
//! - **Routing-generation (routing-epoch) fencing.** Each org carries a
//!   **monotonic `routing_epoch`** — the cell-level analogue of `shards.epoch`.
//!   Every internally-routed write is admitted through
//!   [`OrgCellDirectory::admit_write`], which fences on `(cell_id, routing_epoch)`
//!   exactly like the §4 shard-epoch fence: the **source cell rejects writes once
//!   its generation is stale**, the **target rejects any request carrying an older
//!   generation**, and **edge-cached routing cannot admit a stale-generation
//!   write** (the admission check goes to the same generation the destination cell
//!   enforces). There is **no dual-write interval**: during the `source_fenced`
//!   window NEITHER side admits a write, and the cutover CAS flips authority
//!   atomically.
//!
//! - [`CellBoundarySignal`] — the cell boundary is crossed on an **explicit
//!   operational signal**, never an arbitrary tenant/terabyte threshold.
//!
//! - [`OrgMove`] — the cell-to-cell org move, built on the durable migration
//!   machinery (it generalizes the hosted→on-prem export/import path): it moves an
//!   org's sessions/leases/recordings/commands/operations/shards from the source
//!   cell to the target cell with **no leaked instances on either side**, records a
//!   **versioned org-move**, and fences via the routing epoch so there is no
//!   dual-write interval.
//!
//! - [`CrossCellAggregator`] — the **asynchronous** read-side cross-cell
//!   aggregation for billing/analytics/fleet-capacity. It reads per-cell state
//!   without ever issuing a cross-cell write (warm-region DR is preferred over
//!   cross-region writes per org).

use sqlx::{AnyPool, Row};

use crate::db_time::db_now;
use crate::dialect::portable;

/// The cold-move state machine stored in `org_cell_routes.state`.
///
/// `active` → `preparing` → `source_fenced` → `cutover` → (`active`). The
/// `source_fenced` window is the instant that guarantees no dual-write interval:
/// the source has installed its fence and drained, the target has not yet enabled
/// writes, so NEITHER side admits a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteState {
    /// Steady state; writes admitted at `routing_epoch` to `home_cell_id`.
    Active,
    /// Target is importing a read-only snapshot; the source is still
    /// authoritative and still admits writes at `routing_epoch`.
    Preparing,
    /// Source has installed its write fence at `routing_epoch` and drained; NO new
    /// writes are admitted on EITHER side.
    SourceFenced,
    /// Directory CAS'd `(source,e) → (target,e+1)`; target admits writes at
    /// `e+1`, source permanently rejects epoch ≤ `e`.
    Cutover,
}

impl RouteState {
    pub fn as_str(&self) -> &'static str {
        match self {
            RouteState::Active => "active",
            RouteState::Preparing => "preparing",
            RouteState::SourceFenced => "source_fenced",
            RouteState::Cutover => "cutover",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "active" => RouteState::Active,
            "preparing" => RouteState::Preparing,
            "source_fenced" => RouteState::SourceFenced,
            "cutover" => RouteState::Cutover,
            _ => return None,
        })
    }
}

/// The explicit operational signal that justifies crossing the cell boundary
/// (adding a cell / moving an org), per §"Scaling evolution". The boundary is a
/// **measured signal**, not an arbitrary tenant/terabyte threshold, so the cell
/// step is a planned capacity decision rather than a guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellBoundarySignal {
    /// The cell's primary Postgres is saturated (connections / write throughput /
    /// IOPS at the planned ceiling).
    DbSaturation,
    /// Regional latency from the org's users to the home cell exceeds the SLO.
    RegionalLatency,
    /// A regulatory/data-residency placement requires the org in a specific
    /// region/cell.
    RegulatoryPlacement,
    /// Restore time for the cell exceeds the RTO target.
    RestoreTimeExceedsRto,
    /// The blast radius of the cell (orgs co-located) is unacceptable.
    BlastRadius,
}

impl CellBoundarySignal {
    pub fn as_str(&self) -> &'static str {
        match self {
            CellBoundarySignal::DbSaturation => "db_saturation",
            CellBoundarySignal::RegionalLatency => "regional_latency",
            CellBoundarySignal::RegulatoryPlacement => "regulatory_placement",
            CellBoundarySignal::RestoreTimeExceedsRto => "restore_time_exceeds_rto",
            CellBoundarySignal::BlastRadius => "blast_radius",
        }
    }
}

/// A resolved routing decision for an org: which cell to route to and at which
/// home-cell generation. Every internally-routed request/operation/command
/// carries this in the edge-signed routing envelope (`{org_id, home_cell_id,
/// routing_epoch}` here; `route_issued_at`/`request_id` are added by the edge).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgRoute {
    pub org_id: String,
    pub home_cell_id: String,
    pub routing_epoch: i64,
    pub state: RouteState,
    /// `true` when this route was served from the last-known cache because the
    /// authoritative directory was unavailable.
    pub from_cache: bool,
}

/// The full authoritative `org_cell_routes` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgCellRoute {
    pub org_id: String,
    pub home_cell_id: String,
    pub routing_epoch: i64,
    pub state: RouteState,
    pub move_id: Option<String>,
    pub source_cell_id: Option<String>,
    pub target_cell_id: Option<String>,
}

/// One versioned org-move (or genesis registration) history row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgRouteHistory {
    pub org_id: String,
    pub routing_epoch: i64,
    pub home_cell_id: String,
    pub move_id: Option<String>,
    pub source_cell_id: Option<String>,
    pub target_cell_id: Option<String>,
    pub kind: String,
}

/// Result of [`OrgCellDirectory::admit_write`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteAdmission {
    /// The write may proceed against `cell_id` at `routing_epoch`.
    Admit,
    /// The write is fenced. The caller's routing envelope is stale — the edge
    /// must refresh the directory and (only if idempotent) retry internally; no
    /// client-visible redirect. This is the cell-level `route_stale`.
    Fenced { reason: FenceReason },
}

/// Why a write was fenced — mirrors the §4 stale-epoch op rejection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FenceReason {
    /// The request named a different cell than the org's current home cell.
    WrongCell {
        home_cell_id: String,
        presented_cell_id: String,
    },
    /// The request carried an older routing generation than the home cell now
    /// enforces (stale edge cache / in-flight work fenced at cutover).
    StaleGeneration {
        current_epoch: i64,
        presented_epoch: i64,
    },
    /// The org is mid-move in the `source_fenced` window: NO write is admitted on
    /// either side, so there is no dual-write interval.
    MoveInProgress,
}

/// Errors specific to the org→cell directory.
#[derive(Debug, thiserror::Error)]
pub enum DirectoryError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("no route for org {0:?}")]
    NotFound(String),
    /// Fail-closed: an org-move operation was attempted while the authoritative
    /// directory is unavailable. (Reads still serve last-known routing.)
    #[error("org→cell directory unavailable; move operations fail closed")]
    Unavailable,
    /// The cold-move CAS lost a race or was attempted from the wrong state/epoch.
    #[error("org-move conflict: {0}")]
    MoveConflict(String),
}

pub type DirectoryResult<T> = std::result::Result<T, DirectoryError>;

/// The org→cell directory store.
///
/// Holds an `AnyPool` so the same code path runs over SQLite (local single-node)
/// and PostgreSQL (HA fleet), like every other durable-HA store. An
/// [`OrgCellDirectory`] with [`OrgCellDirectory::available`] set to `false`
/// models the directory being **down**: authoritative reads/writes return the
/// last-known cache (reads) or [`DirectoryError::Unavailable`] (moves), exactly
/// the safe-when-unavailable contract.
pub struct OrgCellDirectory<'a> {
    pool: &'a AnyPool,
    available: bool,
}

// Read-routing policy (§4): the directory's authoritative routing read is in the
// strong-read set — routing a write off a lagging replica could admit a write to
// a cell that has already been fenced.
impl crate::connection::RoutedReads for OrgCellDirectory<'_> {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

impl<'a> OrgCellDirectory<'a> {
    /// Construct a directory over the given pool, available (the normal case).
    pub fn new(pool: &'a AnyPool) -> Self {
        Self {
            pool,
            available: true,
        }
    }

    /// Construct a directory whose authoritative backend is **unavailable**.
    /// Reads serve last-known cached routing; move operations fail closed.
    pub fn new_unavailable(pool: &'a AnyPool) -> Self {
        Self {
            pool,
            available: false,
        }
    }

    /// Register an org's genesis home cell at `routing_epoch = 0`. Idempotent on
    /// `org_id` (a repeat is a no-op, never a reset). Records the genesis history
    /// row and warms the cache.
    pub async fn register(&self, org_id: &str, home_cell_id: &str) -> DirectoryResult<()> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO org_cell_routes
                (org_id, home_cell_id, routing_epoch, state, created_at, updated_at)
            VALUES (?, ?, 0, 'active', ?, ?)
            ON CONFLICT(org_id) DO NOTHING
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(org_id)
            .bind(home_cell_id)
            .bind(&now)
            .bind(&now)
            .execute(self.pool)
            .await?
            .rows_affected();

        if affected > 0 {
            // Genesis history row + warm cache only for a brand-new registration.
            let hist = portable(
                self.pool,
                r#"
                INSERT INTO org_cell_route_history
                    (org_id, routing_epoch, home_cell_id, move_id,
                     source_cell_id, target_cell_id, kind, recorded_at)
                VALUES (?, 0, ?, NULL, NULL, NULL, 'register', ?)
                ON CONFLICT(org_id, routing_epoch) DO NOTHING
                "#,
            )
            .await?;
            sqlx::query(&hist)
                .bind(org_id)
                .bind(home_cell_id)
                .bind(&now)
                .execute(self.pool)
                .await?;
            self.refresh_cache(org_id, home_cell_id, 0, &now).await?;
        }
        Ok(())
    }

    /// Read the authoritative `org_cell_routes` row, or `None` if unknown.
    pub async fn get(&self, org_id: &str) -> DirectoryResult<Option<OrgCellRoute>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT org_id, home_cell_id, routing_epoch, state,
                   move_id, source_cell_id, target_cell_id
              FROM org_cell_routes
             WHERE org_id = ?
            "#,
        )
        .await?;
        let row = sqlx::query(&sql).bind(org_id).fetch_optional(self.pool).await?;
        match row {
            None => Ok(None),
            Some(row) => Ok(Some(row_to_route(&row)?)),
        }
    }

    /// **Heavily-cached, safe-when-unavailable routing read.** Resolve where an
    /// org routes:
    ///
    /// - When the authoritative directory is available, read the live route,
    ///   refresh the last-known cache, and return it.
    /// - When the directory is **unavailable**, serve the last-known cached
    ///   routing so existing orgs keep routing (a directory incident misroutes at
    ///   worst — the destination cell's routing-epoch fence then catches a stale
    ///   cache — it never corrupts execution state).
    ///
    /// Returns `None` only when neither the authoritative directory nor the cache
    /// knows the org.
    pub async fn route_for(&self, org_id: &str) -> DirectoryResult<Option<OrgRoute>> {
        if self.available {
            match self.get(org_id).await? {
                Some(route) => {
                    let now = db_now(self.pool).await?;
                    self.refresh_cache(org_id, &route.home_cell_id, route.routing_epoch, &now)
                        .await?;
                    Ok(Some(OrgRoute {
                        org_id: route.org_id,
                        home_cell_id: route.home_cell_id,
                        routing_epoch: route.routing_epoch,
                        state: route.state,
                        from_cache: false,
                    }))
                }
                None => Ok(None),
            }
        } else {
            // Directory down: serve last-known cached routing.
            self.cached_route(org_id).await
        }
    }

    /// Read the last-known cached route, or `None`. The cache only ever serves a
    /// possibly-stale home cell; the destination cell's routing-epoch fence
    /// (`admit_write`) rejects a stale-generation write, so a stale cache can
    /// never admit a write to the wrong cell.
    pub async fn cached_route(&self, org_id: &str) -> DirectoryResult<Option<OrgRoute>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT org_id, home_cell_id, routing_epoch
              FROM org_cell_route_cache
             WHERE org_id = ?
            "#,
        )
        .await?;
        let row = sqlx::query(&sql).bind(org_id).fetch_optional(self.pool).await?;
        Ok(row
            .map(|r| {
                Ok::<_, sqlx::Error>(OrgRoute {
                    org_id: r.try_get("org_id")?,
                    home_cell_id: r.try_get("home_cell_id")?,
                    routing_epoch: r.try_get("routing_epoch")?,
                    // The cache cannot observe move state; assume steady-state for
                    // routing. The fence still governs admission.
                    state: RouteState::Active,
                    from_cache: true,
                })
            })
            .transpose()?)
    }

    /// **Routing-generation (routing-epoch) write fence (§"Cell moves need a
    /// write-fencing protocol").** Decide whether a write carrying the routing
    /// envelope `(presented_cell_id, presented_epoch)` may proceed for `org_id`.
    /// This is the cell-level analogue of the per-shard epoch fence: it reads the
    /// **authoritative** generation (never the cache) and admits ONLY when the
    /// presented cell IS the home cell AND the presented generation EQUALS the
    /// home generation AND the org is not in the no-dual-write `source_fenced`
    /// window.
    ///
    /// This single check enforces all four guarantees with no dual-write interval:
    /// - the **source rejects writes after cutover** (its `presented_epoch` is now
    ///   `< current_epoch`);
    /// - the **target rejects an older generation** (same `StaleGeneration` arm);
    /// - an **edge-cached stale-generation write cannot be admitted** (the cache's
    ///   epoch is checked against the live one here);
    /// - **commands/jobs carrying the move generation** are fenced identically,
    ///   because they present the same `(cell, epoch)` envelope.
    pub async fn admit_write(
        &self,
        org_id: &str,
        presented_cell_id: &str,
        presented_epoch: i64,
    ) -> DirectoryResult<WriteAdmission> {
        let route =
            self.get(org_id).await?.ok_or_else(|| DirectoryError::NotFound(org_id.into()))?;

        // No write is admitted on EITHER side while the source is fenced and the
        // target has not yet enabled writes — the instant that guarantees no
        // dual-write interval.
        if route.state == RouteState::SourceFenced {
            return Ok(WriteAdmission::Fenced {
                reason: FenceReason::MoveInProgress,
            });
        }
        if presented_cell_id != route.home_cell_id {
            return Ok(WriteAdmission::Fenced {
                reason: FenceReason::WrongCell {
                    home_cell_id: route.home_cell_id,
                    presented_cell_id: presented_cell_id.to_string(),
                },
            });
        }
        if presented_epoch != route.routing_epoch {
            return Ok(WriteAdmission::Fenced {
                reason: FenceReason::StaleGeneration {
                    current_epoch: route.routing_epoch,
                    presented_epoch,
                },
            });
        }
        Ok(WriteAdmission::Admit)
    }

    /// **Begin a cold move (directory side).** CAS the org from `active@e` in the
    /// source cell to `preparing@e` recording the move. Fails closed if the
    /// directory is unavailable. Returns the move's routing epoch `e` (unchanged
    /// during `preparing`/`source_fenced`; the cutover bumps to `e+1`).
    ///
    /// The CAS is fenced on `(home_cell_id, routing_epoch, state='active')` so two
    /// concurrent move attempts cannot both win.
    pub async fn begin_move(
        &self,
        org_id: &str,
        source_cell_id: &str,
        target_cell_id: &str,
        move_id: &str,
    ) -> DirectoryResult<i64> {
        if !self.available {
            return Err(DirectoryError::Unavailable);
        }
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            UPDATE org_cell_routes
               SET state = 'preparing', move_id = ?, source_cell_id = ?,
                   target_cell_id = ?, updated_at = ?
             WHERE org_id = ? AND home_cell_id = ? AND state = 'active'
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(move_id)
            .bind(source_cell_id)
            .bind(target_cell_id)
            .bind(&now)
            .bind(org_id)
            .bind(source_cell_id)
            .execute(self.pool)
            .await?
            .rows_affected();
        if affected == 0 {
            return Err(DirectoryError::MoveConflict(format!(
                "org {org_id} is not active in source cell {source_cell_id} (lost race / wrong state)"
            )));
        }
        let route =
            self.get(org_id).await?.ok_or_else(|| DirectoryError::NotFound(org_id.into()))?;
        Ok(route.routing_epoch)
    }

    /// **Install the source fence (directory side).** Transition
    /// `preparing → source_fenced` for the in-flight move. After this returns NO
    /// write is admitted on either side (`admit_write` returns
    /// [`FenceReason::MoveInProgress`]). Fails closed if unavailable.
    pub async fn fence_source(&self, org_id: &str, move_id: &str) -> DirectoryResult<()> {
        if !self.available {
            return Err(DirectoryError::Unavailable);
        }
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            UPDATE org_cell_routes
               SET state = 'source_fenced', updated_at = ?
             WHERE org_id = ? AND move_id = ? AND state = 'preparing'
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(&now)
            .bind(org_id)
            .bind(move_id)
            .execute(self.pool)
            .await?
            .rows_affected();
        if affected == 0 {
            return Err(DirectoryError::MoveConflict(format!(
                "org {org_id} move {move_id} is not in 'preparing' (cannot fence source)"
            )));
        }
        Ok(())
    }

    /// **Atomic cutover CAS (directory side).** Flip authority from `(source, e)`
    /// to `(target, e+1)`: bump `routing_epoch`, set `home_cell_id = target`, set
    /// `state = cutover`, record the **versioned org-move** history row, and warm
    /// the cache to the new generation. Fails closed if unavailable.
    ///
    /// This is the single instant authority moves. Before it, the source was
    /// fenced (no writes); after it, the target admits writes at `e+1` and the
    /// source's `e`-stamped writes are stale — so there is never an interval in
    /// which both cells admit writes. Returns the new epoch `e+1`.
    pub async fn commit_cutover(&self, org_id: &str, move_id: &str) -> DirectoryResult<i64> {
        if !self.available {
            return Err(DirectoryError::Unavailable);
        }
        let now = db_now(self.pool).await?;
        // CAS the authority flip, fenced on the in-flight move + source_fenced
        // state. epoch -> epoch + 1, home_cell_id -> target_cell_id.
        let sql = portable(
            self.pool,
            r#"
            UPDATE org_cell_routes
               SET home_cell_id = target_cell_id,
                   routing_epoch = routing_epoch + 1,
                   state = 'cutover',
                   updated_at = ?
             WHERE org_id = ? AND move_id = ? AND state = 'source_fenced'
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(&now)
            .bind(org_id)
            .bind(move_id)
            .execute(self.pool)
            .await?
            .rows_affected();
        if affected == 0 {
            return Err(DirectoryError::MoveConflict(format!(
                "org {org_id} move {move_id} is not in 'source_fenced' (cannot cut over)"
            )));
        }

        let route =
            self.get(org_id).await?.ok_or_else(|| DirectoryError::NotFound(org_id.into()))?;
        // Versioned org-move record at the NEW generation.
        let hist = portable(
            self.pool,
            r#"
            INSERT INTO org_cell_route_history
                (org_id, routing_epoch, home_cell_id, move_id,
                 source_cell_id, target_cell_id, kind, recorded_at)
            VALUES (?, ?, ?, ?, ?, ?, 'move', ?)
            ON CONFLICT(org_id, routing_epoch) DO NOTHING
            "#,
        )
        .await?;
        sqlx::query(&hist)
            .bind(org_id)
            .bind(route.routing_epoch)
            .bind(&route.home_cell_id)
            .bind(move_id)
            .bind(route.source_cell_id.as_deref())
            .bind(route.target_cell_id.as_deref())
            .bind(&now)
            .execute(self.pool)
            .await?;
        // Warm the last-known cache to the new generation so the edge stops
        // serving the old cell.
        self.refresh_cache(org_id, &route.home_cell_id, route.routing_epoch, &now)
            .await?;
        Ok(route.routing_epoch)
    }

    /// Retire the source after reconciliation: collapse `cutover → active` so the
    /// org is back in steady state on its new home cell. Fails closed if
    /// unavailable.
    pub async fn finish_move(&self, org_id: &str, move_id: &str) -> DirectoryResult<()> {
        if !self.available {
            return Err(DirectoryError::Unavailable);
        }
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            UPDATE org_cell_routes
               SET state = 'active', move_id = NULL,
                   source_cell_id = NULL, target_cell_id = NULL, updated_at = ?
             WHERE org_id = ? AND move_id = ? AND state = 'cutover'
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql)
            .bind(&now)
            .bind(org_id)
            .bind(move_id)
            .execute(self.pool)
            .await?
            .rows_affected();
        if affected == 0 {
            return Err(DirectoryError::MoveConflict(format!(
                "org {org_id} move {move_id} is not in 'cutover' (cannot finish)"
            )));
        }
        Ok(())
    }

    /// The versioned org-move history for an org, oldest generation first.
    pub async fn history(&self, org_id: &str) -> DirectoryResult<Vec<OrgRouteHistory>> {
        let sql = portable(
            self.pool,
            r#"
            SELECT org_id, routing_epoch, home_cell_id, move_id,
                   source_cell_id, target_cell_id, kind
              FROM org_cell_route_history
             WHERE org_id = ?
             ORDER BY routing_epoch ASC
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(self.pool).await?;
        rows.iter().map(row_to_history).collect()
    }

    /// Test/edge support: force the cache to a (possibly stale) routing so a test
    /// can model an edge that cached the OLD cell before a move. The cache row is
    /// the only thing a stale edge can hold; the fence still governs admission.
    pub async fn set_cache_for_test(
        &self,
        org_id: &str,
        home_cell_id: &str,
        routing_epoch: i64,
    ) -> DirectoryResult<()> {
        let now = db_now(self.pool).await?;
        self.refresh_cache(org_id, home_cell_id, routing_epoch, &now).await
    }

    /// Upsert the last-known cache for an org.
    async fn refresh_cache(
        &self,
        org_id: &str,
        home_cell_id: &str,
        routing_epoch: i64,
        now: &str,
    ) -> DirectoryResult<()> {
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO org_cell_route_cache
                (org_id, home_cell_id, routing_epoch, cached_at)
            VALUES (?, ?, ?, ?)
            ON CONFLICT(org_id) DO UPDATE SET
                home_cell_id = excluded.home_cell_id,
                routing_epoch = excluded.routing_epoch,
                cached_at = excluded.cached_at
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(org_id)
            .bind(home_cell_id)
            .bind(routing_epoch)
            .bind(now)
            .execute(self.pool)
            .await?;
        Ok(())
    }
}

fn row_to_route(row: &sqlx::any::AnyRow) -> DirectoryResult<OrgCellRoute> {
    let state: String = row.try_get("state")?;
    Ok(OrgCellRoute {
        org_id: row.try_get("org_id")?,
        home_cell_id: row.try_get("home_cell_id")?,
        routing_epoch: row.try_get("routing_epoch")?,
        state: RouteState::from_str(&state).unwrap_or(RouteState::Active),
        move_id: row.try_get("move_id")?,
        source_cell_id: row.try_get("source_cell_id")?,
        target_cell_id: row.try_get("target_cell_id")?,
    })
}

fn row_to_history(row: &sqlx::any::AnyRow) -> DirectoryResult<OrgRouteHistory> {
    Ok(OrgRouteHistory {
        org_id: row.try_get("org_id")?,
        routing_epoch: row.try_get("routing_epoch")?,
        home_cell_id: row.try_get("home_cell_id")?,
        move_id: row.try_get("move_id")?,
        source_cell_id: row.try_get("source_cell_id")?,
        target_cell_id: row.try_get("target_cell_id")?,
        kind: row.try_get("kind")?,
    })
}

/// A per-cell snapshot of an org's relocatable state, used both to count what
/// will move (leak-freedom check) and to verify it landed on the target.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CellOrgState {
    pub leases: i64,
    pub shards: i64,
    pub operations: i64,
    pub commands: i64,
    /// Distinct session ids belonging to the org (drives recordings/events).
    pub sessions: i64,
}

impl CellOrgState {
    /// The count of `cell_id`-stamped rows that [`OrgMove::relocate_state`]
    /// physically re-homes (shards + operations + commands). This is what the
    /// relocation returns. Leases are NOT re-stamped — they carry no `cell_id` and
    /// follow the org via their shard — so they are excluded here and verified
    /// separately via the lease→shard→cell join in [`CellOrgState`] equality.
    pub fn relocatable_rows(&self) -> i64 {
        self.shards + self.operations + self.commands
    }

    /// Total org footprint in the cell, including the leases that FOLLOW the
    /// shard. Used by the leak-freedom assertion: the source must reach zero on
    /// every field and the target must equal the pre-move source snapshot.
    pub fn total(&self) -> i64 {
        self.leases + self.shards + self.operations + self.commands
    }
}

/// The cell-to-cell org move, built on the durable migration machinery.
///
/// This generalizes the hosted→on-prem export/import path: instead of exporting
/// to a foreign deployment, it RE-HOMES an org's per-cell state from the source
/// `cell_id` to the target `cell_id` within the shared durable store, then has the
/// directory CAS the routing epoch. The state that moves:
///
/// - **shards** (`shards.cell_id`) — the ownership/fencing rows for the org;
/// - **operations** (`operations.cell_id`) — the in-flight substrate-mutation
///   outbox for the org;
/// - **commands** (`commands.cell_id`) — the executor work queue for the org;
/// - **instance leases** (`instance_leases` for the org's sessions) — re-homed via
///   their `shard_id` (which carries the org), so no instance is leaked on either
///   side: every lease that left the source arrives on the target;
/// - **session events + recordings** — keyed by `session_id` (cell-agnostic), so
///   they survive the move intact and are still readable on the target cell.
///
/// Leak-freedom is PROVEN by snapshotting [`CellOrgState`] on the source before
/// the move and on the target after: the source totals must be zero and the
/// target totals must equal the pre-move source totals.
pub struct OrgMove<'a> {
    pool: &'a AnyPool,
}

impl<'a> OrgMove<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Snapshot the org's relocatable per-cell state in `cell_id`.
    pub async fn snapshot(&self, cell_id: &str, org_id: &str) -> DirectoryResult<CellOrgState> {
        let leases = self.count_leases(cell_id, org_id).await?;
        let shards = self
            .count_one(
                "SELECT COUNT(*) AS c FROM shards WHERE cell_id = ? AND org_id = ?",
                cell_id,
                org_id,
            )
            .await?;
        let operations = self
            .count_one(
                "SELECT COUNT(*) AS c FROM operations WHERE cell_id = ? AND org_id = ?",
                cell_id,
                org_id,
            )
            .await?;
        let commands = self
            .count_one(
                "SELECT COUNT(*) AS c FROM commands WHERE cell_id = ? AND org_id = ?",
                cell_id,
                org_id,
            )
            .await?;
        let sessions = self.count_sessions(cell_id, org_id).await?;
        Ok(CellOrgState {
            leases,
            shards,
            operations,
            commands,
            sessions,
        })
    }

    /// **Re-home the org's per-cell state from `source_cell_id` to
    /// `target_cell_id`** in a SINGLE transaction (the import side of the durable
    /// migration). All `cell_id`-scoped rows for the org are re-stamped to the
    /// target cell atomically, so there is never a window where the org's rows are
    /// split across cells. Session events + recordings are keyed by `session_id`
    /// and need no re-stamp — they are intact on either side.
    ///
    /// MUST be called during the directory's `source_fenced` window (no writes
    /// admitted on either side), so the snapshot the target imports cannot change
    /// underneath it. Returns the number of rows relocated.
    pub async fn relocate_state(
        &self,
        org_id: &str,
        source_cell_id: &str,
        target_cell_id: &str,
    ) -> DirectoryResult<i64> {
        let mut tx = self.pool.begin().await?;
        let mut moved = 0i64;
        for table in ["shards", "operations", "commands"] {
            let sql = crate::dialect::portable_conn(
                &mut tx,
                &format!("UPDATE {table} SET cell_id = ? WHERE cell_id = ? AND org_id = ?"),
            );
            moved += sqlx::query(&sql)
                .bind(target_cell_id)
                .bind(source_cell_id)
                .bind(org_id)
                .execute(&mut *tx)
                .await?
                .rows_affected() as i64;
        }
        // instance_leases carry team_id (= org) but NOT cell_id; they are bound to
        // the org's shard, which we just re-homed, so they follow the org with the
        // shard. No lease row is deleted on the source or created on the target —
        // the SAME lease rows survive, so no instance is leaked on either side.
        //
        // executor_gateways are NOT re-stamped here, and deliberately so. A row
        // is one organization's short-lived connection-ownership lease on one
        // executor id (keyed `(cell_id, executor_id, org_id)` since
        // `20261001000001_executor_gateways_org_lease`; see
        // `executor_gateways.rs`): it names the live QUIC connection a gateway
        // holds, not durable execution state. It is never moved; it is
        // released on disconnect or lapses with its DB-time deadline, and the
        // executor's reconnect claims a fresh lease (reconnect + reassignment,
        // never connection adoption). Gateway ownership re-binds via the
        // relocated `commands`: after cutover the org's command rows carry the
        // target cell, and the gateway that owns the executor's connection
        // consumes its commands for whichever cell now owns them. The move's
        // leak-freedom invariant is measured over the org-scoped, cell-stamped
        // durable state (shards/operations/commands + the leases/sessions that
        // hang off the shard), which is exactly what we re-home above.
        tx.commit().await?;
        Ok(moved)
    }

    async fn count_one(&self, sql: &str, cell_id: &str, org_id: &str) -> DirectoryResult<i64> {
        let sql = portable(self.pool, sql).await?;
        let row = sqlx::query(&sql).bind(cell_id).bind(org_id).fetch_one(self.pool).await?;
        Ok(row.try_get::<i64, _>("c")?)
    }

    /// Count the org's leases reachable from the cell — a lease belongs to the
    /// cell iff its shard is currently homed in the cell (the shard carries the
    /// `cell_id`). This is how leak-freedom is measured per cell.
    async fn count_leases(&self, cell_id: &str, org_id: &str) -> DirectoryResult<i64> {
        let sql = portable(
            self.pool,
            r#"
            SELECT COUNT(*) AS c
              FROM instance_leases l
              JOIN shards s ON s.shard_id = l.shard_id
             WHERE s.cell_id = ? AND s.org_id = ?
            "#,
        )
        .await?;
        let row = sqlx::query(&sql).bind(cell_id).bind(org_id).fetch_one(self.pool).await?;
        Ok(row.try_get::<i64, _>("c")?)
    }

    async fn count_sessions(&self, cell_id: &str, org_id: &str) -> DirectoryResult<i64> {
        let sql = portable(
            self.pool,
            r#"
            SELECT COUNT(DISTINCT l.session_id) AS c
              FROM instance_leases l
              JOIN shards s ON s.shard_id = l.shard_id
             WHERE s.cell_id = ? AND s.org_id = ? AND l.session_id IS NOT NULL
            "#,
        )
        .await?;
        let row = sqlx::query(&sql).bind(cell_id).bind(org_id).fetch_one(self.pool).await?;
        Ok(row.try_get::<i64, _>("c")?)
    }
}

/// One cell's contribution to a cross-cell aggregate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellAggregate {
    pub cell_id: String,
    /// Active (non-terminated) leases in the cell — the fleet-capacity signal.
    pub active_leases: i64,
    /// Operations still in flight in the cell.
    pub in_flight_operations: i64,
}

/// **Asynchronous cross-cell aggregation** for billing/analytics/fleet-capacity.
///
/// This is a READ-SIDE interface only: it sums per-cell state across cells and
/// never issues a cross-cell WRITE (warm-region DR is preferred over simultaneous
/// cross-region writes for the same org). In a multi-region deployment each cell
/// would expose these counts and a global roll-up would consume them
/// asynchronously; here, over the shared store, it aggregates directly so the
/// read contract + per-cell partitioning are exercised and proven.
pub struct CrossCellAggregator<'a> {
    pool: &'a AnyPool,
}

impl<'a> CrossCellAggregator<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Per-cell active-lease + in-flight-operation counts, one row per cell,
    /// ordered by cell id. The fleet-capacity / analytics read.
    pub async fn per_cell(&self) -> DirectoryResult<Vec<CellAggregate>> {
        // Active leases are counted per cell via the lease→shard→cell join (a
        // lease lives in whatever cell its shard is homed in). In-flight ops are
        // counted directly on operations.cell_id.
        let leases_sql = portable(
            self.pool,
            r#"
            SELECT s.cell_id AS cell_id, COUNT(*) AS c
              FROM instance_leases l
              JOIN shards s ON s.shard_id = l.shard_id
             WHERE l.state NOT IN ('terminated','failed')
             GROUP BY s.cell_id
            "#,
        )
        .await?;
        let lease_rows = sqlx::query(&leases_sql).fetch_all(self.pool).await?;

        let ops_sql = portable(
            self.pool,
            r#"
            SELECT cell_id, COUNT(*) AS c
              FROM operations
             WHERE state NOT IN ('succeeded','failed','cancelled','dead_letter')
             GROUP BY cell_id
            "#,
        )
        .await?;
        let ops_rows = sqlx::query(&ops_sql).fetch_all(self.pool).await?;

        use std::collections::BTreeMap;
        let mut agg: BTreeMap<String, (i64, i64)> = BTreeMap::new();
        for r in &lease_rows {
            let cell: String = r.try_get("cell_id")?;
            agg.entry(cell).or_default().0 += r.try_get::<i64, _>("c")?;
        }
        for r in &ops_rows {
            let cell: String = r.try_get("cell_id")?;
            agg.entry(cell).or_default().1 += r.try_get::<i64, _>("c")?;
        }
        Ok(agg
            .into_iter()
            .map(
                |(cell_id, (active_leases, in_flight_operations))| CellAggregate {
                    cell_id,
                    active_leases,
                    in_flight_operations,
                },
            )
            .collect())
    }

    /// Fleet-wide active-lease total across all cells (the billing/fleet-capacity
    /// roll-up). Sum of [`CrossCellAggregator::per_cell`] active-lease counts.
    pub async fn fleet_active_leases(&self) -> DirectoryResult<i64> {
        Ok(self.per_cell().await?.iter().map(|c| c.active_leases).sum())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    #[tokio::test]
    async fn register_routes_and_caches() {
        let db = Database::open_in_memory().await.unwrap();
        let dir = OrgCellDirectory::new(db.pool());
        dir.register("org-a", "cell-a").await.unwrap();

        let route = dir.route_for("org-a").await.unwrap().unwrap();
        assert_eq!(route.home_cell_id, "cell-a");
        assert_eq!(route.routing_epoch, 0);
        assert!(!route.from_cache);

        // Cache warmed by the read.
        let cached = dir.cached_route("org-a").await.unwrap().unwrap();
        assert_eq!(cached.home_cell_id, "cell-a");
        assert!(cached.from_cache);

        // Register is idempotent.
        dir.register("org-a", "cell-zzz").await.unwrap();
        assert_eq!(
            dir.get("org-a").await.unwrap().unwrap().home_cell_id,
            "cell-a"
        );
    }

    #[tokio::test]
    async fn admit_write_fences_wrong_cell_and_stale_epoch() {
        let db = Database::open_in_memory().await.unwrap();
        let dir = OrgCellDirectory::new(db.pool());
        dir.register("org-a", "cell-a").await.unwrap();

        assert_eq!(
            dir.admit_write("org-a", "cell-a", 0).await.unwrap(),
            WriteAdmission::Admit
        );
        assert!(matches!(
            dir.admit_write("org-a", "cell-b", 0).await.unwrap(),
            WriteAdmission::Fenced {
                reason: FenceReason::WrongCell { .. }
            }
        ));
        assert!(matches!(
            dir.admit_write("org-a", "cell-a", 99).await.unwrap(),
            WriteAdmission::Fenced {
                reason: FenceReason::StaleGeneration { .. }
            }
        ));
    }

    #[tokio::test]
    async fn unavailable_directory_serves_cache_and_fails_moves() {
        let db = Database::open_in_memory().await.unwrap();
        OrgCellDirectory::new(db.pool()).register("org-a", "cell-a").await.unwrap();
        // Warm the cache via an available read.
        OrgCellDirectory::new(db.pool()).route_for("org-a").await.unwrap();

        let down = OrgCellDirectory::new_unavailable(db.pool());
        let route = down.route_for("org-a").await.unwrap().unwrap();
        assert_eq!(route.home_cell_id, "cell-a");
        assert!(route.from_cache);

        // Moves fail closed.
        assert!(matches!(
            down.begin_move("org-a", "cell-a", "cell-b", "mv-1").await,
            Err(DirectoryError::Unavailable)
        ));
    }
}
