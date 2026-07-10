// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Non-cooperative server-crash recovery — Task-Resource-Management M9 (§9).
//!
//! A hot upgrade is the *cooperative* case of crash recovery: the outgoing
//! replica publishes a successor and extends the salvage window so in-flight
//! sessions ride through untouched (Durable §6). The **non-cooperative** case —
//! a replica that crashes *without* publishing a successor or extending the
//! window — uses the **same mechanism at the default salvage window**, so crash
//! and upgrade differ only in latency and setting, not in kind (§9).
//!
//! This module is the **pure decision logic** for that non-cooperative path,
//! composed over the REAL fencing/lease/ledger primitives it reuses — it adds no
//! new table and reimplements none of them:
//!
//! - **Lease-expiry takeover (§9).** [`take_over_crashed_shard`] composes the
//!   REAL [`crate::shards::ShardStore`] leaderless claim (`FOR UPDATE SKIP
//!   LOCKED` / the portable conditional `UPDATE`): a peer claims the crashed
//!   owner's shard **only when its `lease_deadline` has expired in database
//!   time**, and the claim atomically **bumps the epoch**. The salvage window
//!   for the ensuing reconcile pass is decided by [`classify_handoff`] over the
//!   REAL [`crate::shards::SalvageWindowStore`]: a still-active coordinated
//!   extension means a *cooperative* handoff (honour the longer window), its
//!   absence means a *non-cooperative crash* (the **default** salvage window).
//!   This is the exact rule the reconciler's `effective_salvage_window` applies,
//!   lifted to the takeover decision.
//! - **Revived crashed owner is fenced (§9 / §8.2 / Durable §4).** The bumped
//!   shard epoch means the revived owner's now-stale epoch is rejected by BOTH
//!   the executor-side [`crate::executor_epoch::ExecutorEpochStore`] and, for a
//!   session the new owner recovered, the session-sink
//!   [`crate::session_fence::SessionEpochStore`] — no server-level split-brain.
//!   This module carries no fence of its own; it drives those real stores.
//! - **In-flight `creating` ops (§9 / §4/§5).** An op the crash left mid-flight
//!   is resolved through the REAL [`crate::operations::OperationsStore`]: a
//!   crashed worker's `running` op (its claim expired in DB time) is reclaimed
//!   to `queued` and re-run under the SAME stable provider idempotency token (a
//!   duplicate provider call is a no-op), and an ambiguous-timeout op is left
//!   `uncertain` for the reconciler's adopt-by-tag resolution — **never** a
//!   blind second create.
//! - **Salvage vs recover (§9).** [`classify_salvage`] decides, for each agent
//!   on the crashed server, whether it re-heartbeat within the (default or
//!   extended) salvage window — [`SalvageDisposition::Salvage`], re-adopt its
//!   lease — or is still unreachable past it —
//!   [`SalvageDisposition::Recover`], hand off to the §8 fence → STONITH →
//!   resume path ([`crate::session_fence::classify_liveness`] /
//!   [`crate::session_fence::RestartCoordinator`]).

use std::time::Duration;

use sqlx::AnyPool;

use crate::db_time::db_now;
use crate::shards::{SalvageWindowStore, ShardError, ShardResult, ShardStore};

/// Which flavour of ownership handoff a peer is performing when it claims a
/// shard whose owner is no longer renewing (§9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffKind {
    /// A **cooperative** hot-upgrade handoff: the outgoing owner pre-published a
    /// successor and DURABLY extended the salvage window for the drain interval
    /// (Durable §6). An extension is still active in database time, so the peer
    /// honours the longer window and in-flight sessions ride through untouched.
    Cooperative,
    /// A **non-cooperative** crash: the owner crashed WITHOUT publishing a
    /// successor or extending the window. No extension is active, so the peer
    /// takes over at the **default** salvage window (§9). This is the counterpart
    /// this module exists for.
    NonCooperative,
}

impl HandoffKind {
    /// `true` for the non-cooperative crash path (no pre-published successor).
    pub fn is_non_cooperative(self) -> bool {
        matches!(self, HandoffKind::NonCooperative)
    }
}

/// The outcome of a peer's attempt to take over a (possibly crashed) owner's
/// shard (§9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeoverOutcome {
    /// `true` when this peer won ownership — the shard was unowned or its lease
    /// had expired in DB time, so the atomic claim applied and bumped the epoch.
    /// `false` when a live peer still holds the lease (no crash to recover from).
    pub took_over: bool,
    /// The shard epoch AFTER the attempt: the bumped epoch on a win (the epoch
    /// the new owner acts under and that fences the revived crashed owner), or
    /// the current owner's epoch when the claim was skipped.
    pub epoch: i64,
    /// The owning node AFTER the attempt.
    pub owner_node: Option<String>,
    /// Whether this was a cooperative handoff or a non-cooperative crash, decided
    /// from the durable salvage-window extension store.
    pub handoff: HandoffKind,
    /// The EFFECTIVE salvage window the ensuing reconcile/salvage pass must use:
    /// the coordinated-upgrade extension while one is active (cooperative), else
    /// the caller-supplied default (non-cooperative crash). Exactly the rule the
    /// reconciler's `effective_salvage_window` applies.
    pub salvage_window: Duration,
}

/// Classify a shard handoff as cooperative vs non-cooperative and compute the
/// effective salvage window, composing the REAL [`SalvageWindowStore`] (§9 /
/// Durable §6).
///
/// A coordinated hot upgrade publishes a durable salvage-window extension for
/// the deployment (via `publish_upgrade_salvage_extension`); while that
/// extension is still active in **database time** the handoff is
/// [`HandoffKind::Cooperative`] and the effective window is `max(default,
/// extended)`. When no extension is active the owner crashed *non-cooperatively*
/// and the effective window is exactly `default_salvage_window` — the §9
/// "default salvage window" the non-cooperative path takes over at.
pub async fn classify_handoff(
    pool: &AnyPool,
    deployment_id: &str,
    default_salvage_window: Duration,
) -> ShardResult<(HandoffKind, Duration)> {
    let salvage = SalvageWindowStore::new(pool);
    match salvage.active_window_secs(deployment_id).await? {
        Some(secs) if secs > 0 => {
            let extended = Duration::from_secs(secs as u64);
            // A cooperative extension only *widens* the window; it never shortens
            // below the configured default (mirrors the reconciler).
            Ok((
                HandoffKind::Cooperative,
                extended.max(default_salvage_window),
            ))
        }
        _ => Ok((HandoffKind::NonCooperative, default_salvage_window)),
    }
}

/// `true` when the shard has an owner whose `lease_deadline` has already expired
/// in **database time** — i.e. the owner is no longer renewing (crashed), so a
/// peer's takeover is warranted (§9). Composes the REAL [`ShardStore`] +
/// [`db_now`]; the expiry comparison is done against database time, never a host
/// clock, exactly like the atomic claim's `WHERE`.
///
/// Returns `false` for a shard that is unowned (nothing to take over from), that
/// has no deadline, or whose owner's lease is still live.
pub async fn shard_owner_lease_expired(
    pool: &AnyPool,
    cell_id: &str,
    shard_id: &str,
) -> ShardResult<bool> {
    let shards = ShardStore::new(pool);
    let shard = shards
        .get(cell_id, shard_id)
        .await?
        .ok_or_else(|| ShardError::NotFound(shard_id.to_string()))?;
    if shard.owner_node.is_none() {
        return Ok(false);
    }
    let Some(deadline) = shard.lease_deadline.as_deref() else {
        return Ok(false);
    };
    let now = db_now(pool).await?;
    // Both are the SAME ISO-8601 database-time string format the table stores,
    // so a lexicographic compare is a chronological compare.
    Ok(deadline < now.as_str())
}

/// **Lease-expiry takeover (§9).** A peer claims a (possibly crashed) owner's
/// shard, bumps the epoch, and reports the salvage window the ensuing
/// reconcile/salvage pass must run under.
///
/// This composes the REAL machinery end to end and adds only the non-cooperative
/// decision on top:
///
/// 1. **Claim leaderlessly** via [`ShardStore::claim`] — the single atomic
///    conditional `UPDATE` that wins ONLY when the shard is unowned or its lease
///    has expired in database time, and that **bumps the epoch** on a win. If a
///    live peer still owns it (`took_over = false`) there is no crash to recover
///    and the epoch is left untouched.
/// 2. **Classify the handoff** via [`classify_handoff`] over the durable
///    [`SalvageWindowStore`]: a still-active coordinated extension → cooperative
///    (honour the longer window); its absence → non-cooperative crash → the
///    `default_salvage_window`.
///
/// The bumped epoch is what fences a revived crashed owner at the executor-side
/// ([`crate::executor_epoch::ExecutorEpochStore`]) and session-sink
/// ([`crate::session_fence::SessionEpochStore`]) gates; this function does not
/// fence anything itself — it drives the real claim and hands the caller the
/// bumped epoch + the window to reconcile under.
pub async fn take_over_crashed_shard(
    pool: &AnyPool,
    cell_id: &str,
    shard_id: &str,
    new_owner: &str,
    lease_ttl_secs: i64,
    deployment_id: &str,
    default_salvage_window: Duration,
) -> ShardResult<TakeoverOutcome> {
    let shards = ShardStore::new(pool);
    // The atomic claim is the authority for "is the lease expired?": it wins iff
    // the shard is unowned / its lease expired in DB time, bumping the epoch.
    let claim = shards.claim(cell_id, shard_id, new_owner, lease_ttl_secs).await?;
    let (handoff, salvage_window) =
        classify_handoff(pool, deployment_id, default_salvage_window).await?;
    Ok(TakeoverOutcome {
        took_over: claim.claimed,
        epoch: claim.epoch,
        owner_node: claim.owner_node,
        handoff,
        salvage_window,
    })
}

/// The disposition of one agent on the crashed server (§9): salvage it (re-adopt
/// its lease under the new owner) or recover it (hand off to the §8 restart
/// path).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SalvageDisposition {
    /// The agent re-heartbeat / reconnected to the new owner **within** the
    /// salvage window — the new owner re-adopts its lease; it is NOT reaped and
    /// NOT restarted (§9). This is the counterpart of the cooperative-upgrade
    /// "do not reap a bounced-but-reconnecting executor" rule at the default
    /// window.
    Salvage,
    /// The agent is still unreachable **past** the salvage window — recover it
    /// via §8 (fence → STONITH → resume), never salvage. Feed this into
    /// [`crate::session_fence::classify_liveness`] /
    /// [`crate::session_fence::RestartCoordinator`].
    Recover,
}

impl SalvageDisposition {
    /// `true` when the agent is salvageable (re-heartbeat within the window).
    pub fn is_salvage(self) -> bool {
        matches!(self, SalvageDisposition::Salvage)
    }
}

/// Decide whether an agent on the crashed server is salvaged or recovered (§9).
///
/// `elapsed_since_last_heartbeat` is measured from the agent's most recent
/// heartbeat/reconnect to the new owner. When it is within `salvage_window` the
/// agent re-heartbeat in time → [`SalvageDisposition::Salvage`]; past the window
/// it is still unreachable → [`SalvageDisposition::Recover`] (the §8 path).
///
/// The `salvage_window` is the EFFECTIVE window from [`take_over_crashed_shard`]
/// (default on a non-cooperative crash, extended on a cooperative handoff), and
/// is constrained `>= reattach_window` upstream, so an agent the presence
/// subsystem still considers reattachable is never pushed onto the recover path.
pub fn classify_salvage(
    elapsed_since_last_heartbeat: Duration,
    salvage_window: Duration,
) -> SalvageDisposition {
    if elapsed_since_last_heartbeat <= salvage_window {
        SalvageDisposition::Salvage
    } else {
        SalvageDisposition::Recover
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;
    use crate::shards::{DEFAULT_CELL_ID, ServerNodeStore, shard_id_for};

    const DEPLOYMENT: &str = "deploy-m9";

    async fn seed_shard(pool: &AnyPool, shard_id: &str, owner: &str) -> i64 {
        ServerNodeStore::new(pool).register(owner, "v", "e").await.unwrap();
        let shards = ShardStore::new(pool);
        shards.ensure(DEFAULT_CELL_ID, shard_id, "org", "0").await.unwrap();
        shards.claim(DEFAULT_CELL_ID, shard_id, owner, 300).await.unwrap().epoch
    }

    #[tokio::test]
    async fn take_over_wins_only_on_expiry_and_bumps_epoch() {
        let db = Database::open_in_memory().await.unwrap();
        let pool = db.pool();
        let sid = shard_id_for("org", "session", "0");
        let owner_epoch = seed_shard(pool, &sid, "owner-crashed").await;
        assert_eq!(owner_epoch, 1);

        // A live owner's lease is not stealable — no takeover, epoch untouched.
        ServerNodeStore::new(pool).register("peer", "v", "e").await.unwrap();
        let live = take_over_crashed_shard(
            pool,
            DEFAULT_CELL_ID,
            &sid,
            "peer",
            300,
            DEPLOYMENT,
            Duration::from_secs(120),
        )
        .await
        .unwrap();
        assert!(
            !live.took_over,
            "a live owner's shard must not be taken over"
        );
        assert_eq!(live.epoch, owner_epoch);
        assert_eq!(live.handoff, HandoffKind::NonCooperative);

        // The owner crashes: force its lease deadline into the past in DB time.
        assert!(!shard_owner_lease_expired(pool, DEFAULT_CELL_ID, &sid).await.unwrap());
        ShardStore::new(pool)
            .set_deadline_for_test(DEFAULT_CELL_ID, &sid, -30)
            .await
            .unwrap();
        assert!(shard_owner_lease_expired(pool, DEFAULT_CELL_ID, &sid).await.unwrap());

        // Now the peer takes over: the claim wins and bumps the epoch.
        let took = take_over_crashed_shard(
            pool,
            DEFAULT_CELL_ID,
            &sid,
            "peer",
            300,
            DEPLOYMENT,
            Duration::from_secs(120),
        )
        .await
        .unwrap();
        assert!(
            took.took_over,
            "the crashed owner's expired shard must be taken over"
        );
        assert_eq!(took.epoch, owner_epoch + 1, "takeover bumps the epoch");
        assert_eq!(took.owner_node.as_deref(), Some("peer"));
        assert_eq!(took.handoff, HandoffKind::NonCooperative);
        assert_eq!(took.salvage_window, Duration::from_secs(120));
    }

    #[tokio::test]
    async fn cooperative_extension_widens_window() {
        let db = Database::open_in_memory().await.unwrap();
        let pool = db.pool();
        let default = Duration::from_secs(60);

        // No extension → non-cooperative crash at the default window.
        let (kind, win) = classify_handoff(pool, DEPLOYMENT, default).await.unwrap();
        assert_eq!(kind, HandoffKind::NonCooperative);
        assert_eq!(win, default);

        // A coordinated upgrade publishes a durable extension → cooperative,
        // window widened to the extension.
        SalvageWindowStore::new(pool)
            .extend(DEPLOYMENT, 600, 600, "successor", "v2")
            .await
            .unwrap();
        let (kind, win) = classify_handoff(pool, DEPLOYMENT, default).await.unwrap();
        assert_eq!(kind, HandoffKind::Cooperative);
        assert_eq!(win, Duration::from_secs(600));
    }

    #[test]
    fn salvage_within_window_recover_past_it() {
        let window = Duration::from_secs(120);
        // Re-heartbeat within the window → salvage.
        assert_eq!(
            classify_salvage(Duration::from_secs(10), window),
            SalvageDisposition::Salvage
        );
        assert!(classify_salvage(Duration::from_secs(120), window).is_salvage());
        // Still silent past the window → recover via §8.
        assert_eq!(
            classify_salvage(Duration::from_secs(121), window),
            SalvageDisposition::Recover
        );
    }
}
