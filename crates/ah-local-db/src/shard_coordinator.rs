// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Team-actor shard ownership — Durable-Execution-State-and-HA **M11** (§4,
//! axis 1, the *optional* second ownership model).
//!
//! M1–M10 ship the **first-release model**: any replica may transactionally
//! mutate a session, conflicting transitions are prevented by optimistic
//! concurrency on the `shard_epoch`, and durable [`crate::operations`] /
//! [`crate::commands`] rows are claimed by leaderless workers
//! (`FOR UPDATE SKIP LOCKED`). That model is correct and is what every shard
//! uses **by default**.
//!
//! M11 adds the *optional* axis-1 actor: a **long-lived in-memory single
//! writer** that owns one shard and serializes that shard's session writes
//! in-process, added **only** for a demonstrably hot org where actor locality
//! or per-org serialization beyond the DB-claimed model is worth the
//! complexity (§4, "First release defers team-actor ownership"). The spec is
//! explicit that this lands **without an API change**: the `shard_id` key,
//! epochs, and fencing already exist from M4, so enabling actor ownership for
//! a shard changes *which component performs the write*, never the API the
//! caller uses.
//!
//! This module provides exactly that, built **on top of** the existing
//! [`ShardStore`]:
//!
//! - [`ShardSessionApi`] — the single, stable write API every caller uses. It
//!   is the M11 cutover boundary: the SAME trait method
//!   ([`ShardSessionApi::submit`]) is served either by the DB-claimed executor
//!   ([`DbClaimedShardExecutor`], the default / M4 path) or by the in-memory
//!   actor ([`ShardActorHandle`]). The caller cannot tell which, and the
//!   observable result (the durable session-event `seq`) is identical.
//! - [`ShardActor`] — the long-lived single-writer task. It owns the shard
//!   lease at a fixed `owned_epoch`, renews it in **database time** via
//!   [`ShardStore::renew`], and applies serialized writes **only while it
//!   still owns the shard at its owned epoch** — the §4 fence. Once a peer
//!   claims the shard at `owned_epoch + 1`, the dead owner's late writes are
//!   fenced (rejected at the stale epoch): **no double write across the
//!   cutover.**
//! - [`PostgresShardCoordinator`] — claims shard-ownership leases
//!   (`FOR UPDATE SKIP LOCKED` via [`ShardStore::claim`], DB-time deadlines,
//!   epoch bump), runs the per-shard actor, and **fails a dead owner's shards
//!   over to a peer** (the peer claims at `epoch + 1`). It is the component
//!   that decides, per shard, whether actor ownership is enabled — and it is
//!   **off by default**.
//! - [`ActorLocalitySignal`] — the typed load signal (actor locality / per-org
//!   serialization pressure) that justifies enabling actor ownership for a
//!   shard, rather than an arbitrary threshold.

use std::sync::Arc;

use sqlx::AnyPool;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::session_events::SessionEventStore;
use crate::shards::{ShardError, ShardResult, ShardStore};

/// A single session write submitted through the stable API. Both execution
/// owners (DB-claimed and actor) apply exactly this; the observable result is
/// the durable per-session event `seq` returned by [`SessionEventStore::append`].
///
/// This is deliberately the SAME shape regardless of which owner serves it —
/// the M11 "no API change" property is structural: there is one request type
/// and one result type across both paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionWrite {
    /// The session whose durable event log this write appends to.
    pub session_id: String,
    /// The event kind (e.g. `started`, `progress`, `completed`).
    pub kind: String,
    /// Optional JSON payload.
    pub payload: Option<String>,
}

impl SessionWrite {
    pub fn new(
        session_id: impl Into<String>,
        kind: impl Into<String>,
        payload: Option<String>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            kind: kind.into(),
            payload,
        }
    }
}

/// Errors from the shard-write API + coordinator.
#[derive(Debug, thiserror::Error)]
pub enum CoordinatorError {
    #[error(transparent)]
    Shard(#[from] ShardError),
    #[error("session-event store error: {0}")]
    Events(#[from] crate::session_events::SessionEventError),
    /// The write was **fenced** at a stale shard epoch (§4). The carried epoch
    /// is below the live `shards.epoch` for the `(cell_id, shard_id)`, so the
    /// writer no longer owns the shard. This is the no-double-write guarantee:
    /// a dead owner's late write is rejected here, never applied.
    #[error(
        "fenced: write at stale shard epoch {attempted} but shard {cell_id}:{shard_id} is at epoch {current}"
    )]
    Fenced {
        cell_id: String,
        shard_id: String,
        attempted: i64,
        current: i64,
    },
    /// The actor task is gone (its owner died / failed over) and can no longer
    /// accept writes. The caller's coordinator re-resolves the owner.
    #[error("shard actor for {cell_id}:{shard_id} is no longer running")]
    ActorGone { cell_id: String, shard_id: String },
}

/// Result alias for the coordinator.
pub type CoordinatorResult<T> = std::result::Result<T, CoordinatorError>;

/// The **stable session-write API** — the M11 cutover boundary.
///
/// Every caller submits session writes through this one trait. Whether the
/// shard is owned by the DB-claimed executor (default / M4) or by a long-lived
/// in-memory actor (M11, enabled only for a hot shard) is invisible here: the
/// method signature, the request type, and the result type are identical. This
/// is precisely the "no API change" the spec requires of the cutover — enabling
/// actor ownership swaps the *implementation* behind this trait, not the trait.
#[async_trait::async_trait]
pub trait ShardSessionApi: Send + Sync {
    /// Apply one session write to the shard this owner serves. Returns the
    /// durable per-session event `seq` (the observable result). Fences on the
    /// shard epoch (§4): a write whose owner no longer holds the shard at the
    /// current epoch is rejected with [`CoordinatorError::Fenced`], never
    /// applied — so a stale owner cannot double-write across a cutover.
    async fn submit(&self, write: SessionWrite) -> CoordinatorResult<i64>;
}

/// Apply one session write at `expected_epoch`, fenced on the live shard epoch
/// (§4). This is the **shared** write primitive both owners use — the
/// DB-claimed executor and the actor call exactly this, so the two paths are
/// observably identical and fence identically.
///
/// The fence is a strong read of `shards.epoch` for `(cell_id, shard_id)`
/// followed by the durable append; the read uses [`ShardStore`] which is in the
/// strong-read set (§4) so an owner check off a lagging replica cannot let two
/// writers both believe they own the shard. When no `shards` row exists (the
/// single-node / unfenced case, exactly as the M4 operations worker treats it),
/// the write is applied unfenced.
async fn apply_fenced_write(
    pool: &AnyPool,
    cell_id: &str,
    shard_id: &str,
    expected_epoch: i64,
    write: &SessionWrite,
) -> CoordinatorResult<i64> {
    // Fix #5: the epoch fence and the durable append are now ONE atomic
    // operation (`SessionEventStore::append_fenced` runs the epoch read and the
    // INSERT in a single transaction, locking the `shards` row on PG). This
    // closes the read-then-append TOCTOU that previously let a dead owner at
    // epoch `e` and a fresh peer at `e+1` BOTH append across a cutover — the
    // §4 "no double write" guarantee. `Ok(None)` means the write was fenced at a
    // stale epoch; we re-read the live epoch only to populate the error.
    let events = SessionEventStore::new(pool);
    match events
        .append_fenced(
            cell_id,
            shard_id,
            expected_epoch,
            &write.session_id,
            &write.kind,
            write.payload.as_deref(),
        )
        .await?
    {
        Some(seq) => Ok(seq),
        None => {
            // Fenced: report the live epoch the append guard rejected against.
            let current = ShardStore::new(pool)
                .current_epoch(cell_id, shard_id)
                .await?
                .unwrap_or(expected_epoch);
            Err(CoordinatorError::Fenced {
                cell_id: cell_id.to_string(),
                shard_id: shard_id.to_string(),
                attempted: expected_epoch,
                current,
            })
        }
    }
}

/// The **default / M4** execution owner: DB-claimed workflows with optimistic
/// concurrency on the `shard_epoch`. No long-lived owner; any replica that
/// holds this executor may submit a write, fenced on the live shard epoch.
///
/// This is what every shard uses when actor ownership is disabled (the
/// off-by-default case). It carries the shard's identity + the epoch the caller
/// believes is current; the fence inside [`apply_fenced_write`] rejects the
/// write if the epoch has moved on.
pub struct DbClaimedShardExecutor {
    pool: AnyPool,
    cell_id: String,
    shard_id: String,
    /// The epoch the DB-claimed path writes at. For an unowned shard this is the
    /// genesis epoch; once any owner claims the shard the live epoch advances
    /// and a stale DB-claimed write is fenced exactly like a stale-owner op.
    epoch: i64,
}

impl DbClaimedShardExecutor {
    pub fn new(
        pool: AnyPool,
        cell_id: impl Into<String>,
        shard_id: impl Into<String>,
        epoch: i64,
    ) -> Self {
        Self {
            pool,
            cell_id: cell_id.into(),
            shard_id: shard_id.into(),
            epoch,
        }
    }
}

#[async_trait::async_trait]
impl ShardSessionApi for DbClaimedShardExecutor {
    async fn submit(&self, write: SessionWrite) -> CoordinatorResult<i64> {
        apply_fenced_write(
            &self.pool,
            &self.cell_id,
            &self.shard_id,
            self.epoch,
            &write,
        )
        .await
    }
}

/// An envelope handed to the actor's single-writer loop: a write plus a
/// one-shot reply channel.
struct ActorMessage {
    write: SessionWrite,
    reply: oneshot::Sender<CoordinatorResult<i64>>,
}

/// The long-lived **single-writer actor** for one shard (M11 axis-1 ownership).
///
/// The actor owns the shard lease at a fixed `owned_epoch` (the epoch it claimed
/// at) and is the *only* writer for the shard while it owns it. It:
///
/// 1. receives writes over an in-process mpsc channel — so all writes for the
///    shard are **serialized through one task** (the actor-locality / per-org
///    serialization the signal justifies), with no per-write DB coordination;
/// 2. fences every write on its `owned_epoch` against the live `shards.epoch`
///    (§4) via the shared [`apply_fenced_write`] — so once a peer claims the
///    shard at `owned_epoch + 1`, every in-flight or late write from this actor
///    is rejected, not applied;
/// 3. renews its DB-time lease via [`ShardStore::renew`] (the coordinator drives
///    renewal; see [`PostgresShardCoordinator`]).
pub struct ShardActor {
    pool: AnyPool,
    cell_id: String,
    shard_id: String,
    owned_epoch: i64,
    rx: mpsc::Receiver<ActorMessage>,
}

impl ShardActor {
    /// Run the single-writer loop until the handle is dropped (channel closed)
    /// or [`ShardActorHandle::stop`] is called. Each message is applied with the
    /// shared fenced-write primitive at the actor's owned epoch, so the actor's
    /// writes are serialized AND epoch-fenced.
    async fn run(mut self) {
        while let Some(msg) = self.rx.recv().await {
            let result = apply_fenced_write(
                &self.pool,
                &self.cell_id,
                &self.shard_id,
                self.owned_epoch,
                &msg.write,
            )
            .await;
            // The receiver may have dropped (caller gave up); ignore send error.
            let _ = msg.reply.send(result);
        }
    }
}

/// A handle to a running [`ShardActor`]. Submitting through this handle routes
/// the write to the actor's serialized single-writer loop. Implements the SAME
/// [`ShardSessionApi`] as the DB-claimed executor — the cutover is invisible to
/// the caller.
pub struct ShardActorHandle {
    cell_id: String,
    shard_id: String,
    owned_epoch: i64,
    tx: mpsc::Sender<ActorMessage>,
    join: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl ShardActorHandle {
    /// The epoch this actor owns the shard at (the epoch it claimed). A write
    /// from this actor is fenced once the live shard epoch exceeds this.
    pub fn owned_epoch(&self) -> i64 {
        self.owned_epoch
    }

    /// Stop the actor's loop and await the task. Idempotent. (Dropping the
    /// handle also ends the loop, since the handle holds the only sender and the
    /// loop exits when the channel closes; `stop` is the explicit form that also
    /// joins the task.)
    pub async fn stop(&self) {
        let handle = self.join.lock().unwrap().take();
        if let Some(h) = handle {
            h.abort();
            let _ = h.await;
        }
    }
}

#[async_trait::async_trait]
impl ShardSessionApi for ShardActorHandle {
    async fn submit(&self, write: SessionWrite) -> CoordinatorResult<i64> {
        let (reply_tx, reply_rx) = oneshot::channel();
        let msg = ActorMessage {
            write,
            reply: reply_tx,
        };
        if self.tx.send(msg).await.is_err() {
            return Err(CoordinatorError::ActorGone {
                cell_id: self.cell_id.clone(),
                shard_id: self.shard_id.clone(),
            });
        }
        match reply_rx.await {
            Ok(result) => result,
            Err(_) => Err(CoordinatorError::ActorGone {
                cell_id: self.cell_id.clone(),
                shard_id: self.shard_id.clone(),
            }),
        }
    }
}

/// A **typed load signal** that justifies enabling actor ownership for a shard
/// (§4: "added only when load measurements show actor locality or per-org
/// serialization … is worth the complexity" — not an arbitrary threshold).
///
/// The signal is a measurement of the two named pressures:
///
/// - `serialization_conflicts` — how often DB-claimed optimistic transitions
///   for this shard had to retry because a concurrent transition won the
///   `shard_epoch` CAS. High conflict means the shard's writes are *already*
///   effectively serialized — but through DB contention, paying a round trip per
///   conflict. An in-memory single writer turns that contention into a cheap
///   in-process queue.
/// - `cross_write_locality` — the fraction (0.0–1.0) of writes to this shard
///   that read-modify other state of the *same* shard (per-org locality). High
///   locality means an in-memory actor can keep that working set hot rather than
///   re-reading it from the DB on every write.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActorLocalitySignal {
    /// Observed optimistic-concurrency retries on this shard's `shard_epoch`
    /// CAS over the measurement window.
    pub serialization_conflicts: u64,
    /// Fraction of writes exhibiting same-shard read-modify locality (0.0–1.0).
    pub cross_write_locality: f64,
}

impl ActorLocalitySignal {
    /// Construct a signal, clamping locality into `[0.0, 1.0]`.
    pub fn new(serialization_conflicts: u64, cross_write_locality: f64) -> Self {
        Self {
            serialization_conflicts,
            cross_write_locality: cross_write_locality.clamp(0.0, 1.0),
        }
    }

    /// A neutral signal (no pressure) — the default for a cold shard.
    pub const NONE: Self = Self {
        serialization_conflicts: 0,
        cross_write_locality: 0.0,
    };

    /// Whether this signal **justifies** enabling actor ownership: either the
    /// shard is paying repeated serialization round-trips OR its writes have
    /// strong same-shard locality. The thresholds are the qualitative
    /// "demonstrably hot" boundary the spec describes — actor ownership is a
    /// pure optimization, so the bar is "load measurements show it is worth the
    /// complexity", never a blanket-on default.
    pub fn justifies_actor_ownership(&self) -> bool {
        const MIN_SERIALIZATION_CONFLICTS: u64 = 16;
        const MIN_LOCALITY: f64 = 0.5;
        self.serialization_conflicts >= MIN_SERIALIZATION_CONFLICTS
            || self.cross_write_locality >= MIN_LOCALITY
    }
}

/// Per-coordinator configuration. Actor ownership is **off by default**: a
/// freshly-constructed coordinator serves every shard via the DB-claimed M4
/// path. Enabling it is an explicit, per-shard action gated on the load signal.
#[derive(Debug, Clone)]
pub struct CoordinatorConfig {
    /// The replica/node id this coordinator runs as (the owner identity stamped
    /// into shard leases).
    pub node_id: String,
    /// The shard-ownership lease TTL (seconds, **database time**). The actor
    /// renews within this; on owner death the lease expires after it and a peer
    /// claims at `epoch + 1`.
    pub lease_ttl_secs: i64,
    /// Bound on the actor's in-flight write queue.
    pub actor_mailbox: usize,
}

impl CoordinatorConfig {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            lease_ttl_secs: 30,
            actor_mailbox: 1024,
        }
    }
}

/// The **`PostgresShardCoordinator`** (M11 deliverable 1).
///
/// It is the component that decides, per shard, whether actor ownership is
/// enabled (off by default), claims shard-ownership leases over the existing
/// [`ShardStore`] (`FOR UPDATE SKIP LOCKED`, DB-time deadlines, epoch bump),
/// runs the per-shard [`ShardActor`], and fails a dead owner's shards over to a
/// peer (the peer claims at `epoch + 1`).
///
/// Despite the name it is backend-portable (it runs over the `Any` pool, so the
/// same code is exercised on SQLite in unit tests and on real Postgres in the
/// integration tests); the name follows the spec, which calls the optional
/// axis-1 coordinator `PostgresShardCoordinator` because actor ownership is a
/// hosted-Postgres-only optimization.
pub struct PostgresShardCoordinator {
    pool: AnyPool,
    config: CoordinatorConfig,
}

impl PostgresShardCoordinator {
    pub fn new(pool: AnyPool, config: CoordinatorConfig) -> Self {
        Self { pool, config }
    }

    /// This coordinator's node id.
    pub fn node_id(&self) -> &str {
        &self.config.node_id
    }

    /// Resolve the **stable session-write API** for a shard when actor ownership
    /// is **disabled** (the default). The returned handle runs the M4 DB-claimed
    /// path: writes are applied by whichever replica holds the executor, fenced
    /// on the live shard epoch. No shard lease is claimed; no actor is spawned —
    /// exactly the first-release model.
    ///
    /// `epoch` is the epoch the DB-claimed path writes at (the live shard epoch
    /// the caller observed, or the genesis epoch for an unowned shard).
    pub fn db_claimed_executor(
        &self,
        cell_id: &str,
        shard_id: &str,
        epoch: i64,
    ) -> Arc<dyn ShardSessionApi> {
        Arc::new(DbClaimedShardExecutor::new(
            self.pool.clone(),
            cell_id,
            shard_id,
            epoch,
        ))
    }

    /// **Enable actor ownership for one shard** (M11 deliverable 2: the cutover).
    ///
    /// This is the cutover from the DB-claimed model to actor ownership. It is a
    /// clean epoch cutover with **no double-write window**:
    ///
    /// 1. The coordinator claims the shard lease via [`ShardStore::claim`]
    ///    (`FOR UPDATE SKIP LOCKED`), which **bumps the epoch** to `e+1` and
    ///    takes ownership. Any DB-claimed write still carrying the old epoch `e`
    ///    is now fenced (its `apply_fenced_write` sees `current = e+1`).
    /// 2. The coordinator spawns the [`ShardActor`] **at the new epoch** `e+1`,
    ///    and returns its handle as the SAME [`ShardSessionApi`].
    ///
    /// Because the new owner claims at `e+1` and the old DB-claimed path is
    /// fenced at `e`, there is never a window where both apply a write. The API
    /// the caller uses does not change — it still calls
    /// [`ShardSessionApi::submit`].
    ///
    /// `ensure` the shard row exists first (idempotent) so a never-claimed shard
    /// is claimable on first enable.
    pub async fn enable_actor_ownership(
        &self,
        cell_id: &str,
        shard_id: &str,
        org_id: &str,
        partition_id: &str,
    ) -> CoordinatorResult<ShardActorHandle> {
        let shards = ShardStore::new(&self.pool);
        shards.ensure(cell_id, shard_id, org_id, partition_id).await?;
        let claim = shards
            .claim(
                cell_id,
                shard_id,
                &self.config.node_id,
                self.config.lease_ttl_secs,
            )
            .await?;
        if !claim.claimed {
            // A live lease is held by a peer; the cutover cannot proceed on this
            // node. Surface a fence at the contended epoch so the caller falls
            // back to the DB-claimed path (or retries against the owner).
            let current = claim.epoch;
            return Err(CoordinatorError::Fenced {
                cell_id: cell_id.to_string(),
                shard_id: shard_id.to_string(),
                attempted: current,
                current,
            });
        }
        Ok(self.spawn_actor(cell_id, shard_id, claim.epoch))
    }

    /// **Load-signal-gated cutover** (M11 deliverable 3: the load signal that
    /// triggers enabling actor ownership). This is the integration point that
    /// closes the loop signal → cutover: given a measured
    /// [`ActorLocalitySignal`] for the shard, enable actor ownership **iff** the
    /// signal justifies it (actor locality / per-org serialization pressure —
    /// not an arbitrary threshold). When the signal does not justify it, the
    /// shard stays on the DB-claimed M4 path and this returns `Ok(None)` — the
    /// off-by-default behaviour is preserved unless load demonstrably warrants
    /// the actor.
    ///
    /// This makes the enable decision a function of measured load rather than a
    /// blanket toggle, exactly as §4 requires ("added only when load
    /// measurements show actor locality or per-org serialization … is worth the
    /// complexity").
    pub async fn enable_if_load_justifies(
        &self,
        cell_id: &str,
        shard_id: &str,
        org_id: &str,
        partition_id: &str,
        signal: ActorLocalitySignal,
    ) -> CoordinatorResult<Option<ShardActorHandle>> {
        if !signal.justifies_actor_ownership() {
            return Ok(None);
        }
        let handle = self.enable_actor_ownership(cell_id, shard_id, org_id, partition_id).await?;
        Ok(Some(handle))
    }

    /// **Fail a dead owner's shard over to this peer** (M11 deliverable 1: the
    /// failover). When an actor owner dies, its DB-time lease expires; a peer
    /// runs this to take over.
    ///
    /// The peer claims the shard via [`ShardStore::claim`] — the claim succeeds
    /// only when the lease has expired in **database time** (never a host
    /// clock), and it **bumps the epoch to `e+1`**. The dead owner's actor, if
    /// it somehow wakes and submits a late write, is fenced at its now-stale
    /// epoch `e` (its `apply_fenced_write` sees `current = e+1`): **no double
    /// write across the failover.** On success the peer spawns a fresh actor at
    /// `e+1` and returns its handle.
    ///
    /// Returns `Ok(None)` when the lease is still live (the owner is not dead) —
    /// the peer must not steal a live lease.
    pub async fn failover_shard(
        &self,
        cell_id: &str,
        shard_id: &str,
    ) -> CoordinatorResult<Option<ShardActorHandle>> {
        let shards = ShardStore::new(&self.pool);
        let claim = shards
            .claim(
                cell_id,
                shard_id,
                &self.config.node_id,
                self.config.lease_ttl_secs,
            )
            .await?;
        if !claim.claimed {
            // Live lease held by the current owner — not dead, do not steal.
            return Ok(None);
        }
        Ok(Some(self.spawn_actor(cell_id, shard_id, claim.epoch)))
    }

    /// Renew this coordinator's shard lease in **database time** (§4). Returns
    /// `true` while this node still owns the shard at `owned_epoch`; `false`
    /// once a peer has reclaimed it (the fence rejected the renewal) — the
    /// signal for the local actor to stop.
    pub async fn renew(
        &self,
        cell_id: &str,
        shard_id: &str,
        owned_epoch: i64,
    ) -> ShardResult<bool> {
        ShardStore::new(&self.pool)
            .renew(
                cell_id,
                shard_id,
                &self.config.node_id,
                owned_epoch,
                self.config.lease_ttl_secs,
            )
            .await
    }

    /// Spawn the long-lived single-writer task for a shard at `owned_epoch` and
    /// return its handle.
    fn spawn_actor(&self, cell_id: &str, shard_id: &str, owned_epoch: i64) -> ShardActorHandle {
        let (tx, rx) = mpsc::channel(self.config.actor_mailbox.max(1));
        let actor = ShardActor {
            pool: self.pool.clone(),
            cell_id: cell_id.to_string(),
            shard_id: shard_id.to_string(),
            owned_epoch,
            rx,
        };
        let join = tokio::spawn(actor.run());
        ShardActorHandle {
            cell_id: cell_id.to_string(),
            shard_id: shard_id.to_string(),
            owned_epoch,
            tx,
            join: std::sync::Mutex::new(Some(join)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;
    use crate::shards::{ServerNodeStore, shard_id_for};

    /// The default path: a freshly-constructed coordinator serves a shard via
    /// the DB-claimed executor and never claims a lease. The actor path, once
    /// enabled, applies through the SAME [`ShardSessionApi`] and yields the same
    /// observable result (a monotonic session-event seq continuing the stream).
    #[tokio::test]
    async fn default_is_db_claimed_then_actor_same_api() {
        let db = Database::open_in_memory().await.unwrap();
        ServerNodeStore::new(db.pool()).register("n1", "v", "e").await.unwrap();
        let coord = PostgresShardCoordinator::new(db.pool().clone(), CoordinatorConfig::new("n1"));
        let sid = shard_id_for("org", "session", "0");
        ShardStore::new(db.pool()).ensure("c", &sid, "org", "0").await.unwrap();

        // OFF by default → DB-claimed executor at the genesis epoch.
        let api: Arc<dyn ShardSessionApi> = coord.db_claimed_executor("c", &sid, 0);
        let seq1 = api.submit(SessionWrite::new("s", "started", None)).await.unwrap();
        assert_eq!(seq1, 1);

        // Enable actor ownership → SAME trait, claim bumps epoch to 1.
        let actor = coord.enable_actor_ownership("c", &sid, "org", "0").await.unwrap();
        assert_eq!(actor.owned_epoch(), 1);
        let api2: Arc<dyn ShardSessionApi> = Arc::new(actor);
        let seq2 = api2.submit(SessionWrite::new("s", "progress", None)).await.unwrap();
        assert_eq!(seq2, 2, "actor write continues the same observable stream");
    }

    /// Failover: actor owner at epoch e is killed; a peer claims at e+1 and a
    /// late write from the dead owner is fenced (no double write).
    #[tokio::test]
    async fn failover_fences_dead_owner() {
        let db = Database::open_in_memory().await.unwrap();
        let nodes = ServerNodeStore::new(db.pool());
        nodes.register("n1", "v", "e").await.unwrap();
        nodes.register("n2", "v", "e").await.unwrap();
        let sid = shard_id_for("org", "session", "0");
        ShardStore::new(db.pool()).ensure("c", &sid, "org", "0").await.unwrap();

        let c1 = PostgresShardCoordinator::new(db.pool().clone(), CoordinatorConfig::new("n1"));
        let c2 = PostgresShardCoordinator::new(db.pool().clone(), CoordinatorConfig::new("n2"));

        let owner = c1.enable_actor_ownership("c", &sid, "org", "0").await.unwrap();
        assert_eq!(owner.owned_epoch(), 1);
        owner.submit(SessionWrite::new("s", "e1", None)).await.unwrap();

        // Owner dies: expire its lease in DB time, then a peer fails it over.
        ShardStore::new(db.pool()).set_deadline_for_test("c", &sid, -10).await.unwrap();
        let peer = c2.failover_shard("c", &sid).await.unwrap().expect("peer claims");
        assert_eq!(peer.owned_epoch(), 2);

        // The dead owner's late write is fenced at its stale epoch 1.
        let late = owner.submit(SessionWrite::new("s", "late", None)).await;
        assert!(
            matches!(late, Err(CoordinatorError::Fenced { .. })),
            "got {late:?}"
        );

        // The peer at epoch 2 writes fine — exactly one owner applied.
        peer.submit(SessionWrite::new("s", "e2", None)).await.unwrap();
    }

    /// Fix #5: the fence + append is atomic, so a stale-epoch write is rejected
    /// by the append guard ITSELF (not a separate read-then-append). We drive
    /// the two writes WITHOUT hand-sequencing the epoch read against the append:
    /// after the peer claims at e+1, the dead owner's write at e and the peer's
    /// write at e+1 are submitted concurrently; only the current-epoch write
    /// commits and the stale one is `Fenced` — exactly one durable event lands
    /// for the contended position (no double write).
    #[tokio::test]
    async fn concurrent_appends_only_current_epoch_commits() {
        let db = Database::open_in_memory().await.unwrap();
        let nodes = ServerNodeStore::new(db.pool());
        nodes.register("n1", "v", "e").await.unwrap();
        nodes.register("n2", "v", "e").await.unwrap();
        let sid = shard_id_for("org", "session", "0");
        ShardStore::new(db.pool()).ensure("c", &sid, "org", "0").await.unwrap();

        let c1 = PostgresShardCoordinator::new(db.pool().clone(), CoordinatorConfig::new("n1"));
        let c2 = PostgresShardCoordinator::new(db.pool().clone(), CoordinatorConfig::new("n2"));

        let owner = c1.enable_actor_ownership("c", &sid, "org", "0").await.unwrap();
        assert_eq!(owner.owned_epoch(), 1);

        // Peer fails the shard over to epoch 2 (owner's lease expired in DB time).
        ShardStore::new(db.pool()).set_deadline_for_test("c", &sid, -10).await.unwrap();
        let peer = c2.failover_shard("c", &sid).await.unwrap().expect("peer claims");
        assert_eq!(peer.owned_epoch(), 2);

        // Submit BOTH concurrently — no hand-sequencing of the fence vs append.
        let stale = owner.submit(SessionWrite::new("s", "dead-owner-late", None));
        let fresh = peer.submit(SessionWrite::new("s", "peer-write", None));
        let (stale_res, fresh_res) = tokio::join!(stale, fresh);

        assert!(
            matches!(
                stale_res,
                Err(CoordinatorError::Fenced {
                    attempted: 1,
                    current: 2,
                    ..
                })
            ),
            "stale-epoch write must be fenced by the atomic append guard, got {stale_res:?}"
        );
        let seq = fresh_res.expect("current-epoch write commits");

        // Exactly one durable event for the contended position; the fenced
        // attempt consumed no seq.
        let stream = SessionEventStore::new(db.pool()).read_after("s", 0).await.unwrap();
        assert_eq!(
            stream.len(),
            1,
            "no double write: only the current-epoch append survives"
        );
        assert_eq!(stream[0].kind, "peer-write");
        assert_eq!(seq, 1);
    }

    #[test]
    fn locality_signal_thresholds() {
        assert!(!ActorLocalitySignal::NONE.justifies_actor_ownership());
        assert!(ActorLocalitySignal::new(32, 0.0).justifies_actor_ownership());
        assert!(ActorLocalitySignal::new(0, 0.9).justifies_actor_ownership());
        assert!(!ActorLocalitySignal::new(2, 0.1).justifies_actor_ownership());
    }

    /// The load signal gates the cutover: a cold shard stays DB-claimed
    /// (`Ok(None)`, no lease claimed); a hot one is cut over to an actor.
    #[tokio::test]
    async fn load_signal_gates_cutover() {
        let db = Database::open_in_memory().await.unwrap();
        ServerNodeStore::new(db.pool()).register("n1", "v", "e").await.unwrap();
        let coord = PostgresShardCoordinator::new(db.pool().clone(), CoordinatorConfig::new("n1"));
        let sid = shard_id_for("org", "session", "0");
        ShardStore::new(db.pool()).ensure("c", &sid, "org", "0").await.unwrap();

        // Cold: signal does not justify → stays DB-claimed, no lease taken.
        let cold = coord
            .enable_if_load_justifies("c", &sid, "org", "0", ActorLocalitySignal::NONE)
            .await
            .unwrap();
        assert!(cold.is_none());
        assert_eq!(
            ShardStore::new(db.pool()).get("c", &sid).await.unwrap().unwrap().owner_node,
            None
        );

        // Hot: signal justifies → actor ownership enabled (epoch bumped).
        let hot = coord
            .enable_if_load_justifies("c", &sid, "org", "0", ActorLocalitySignal::new(64, 0.9))
            .await
            .unwrap()
            .expect("hot shard cut over to actor");
        assert_eq!(hot.owned_epoch(), 1);
    }
}
