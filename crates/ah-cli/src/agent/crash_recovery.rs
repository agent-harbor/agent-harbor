// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task-Resource-Management **M12** — the *live-wiring* layer that binds the M9
//! non-cooperative server-crash decision logic
//! ([`ah_local_db::crash_recovery`]) into the running daemon's failover /
//! health loop (§9).
//!
//! M9 shipped the pure/DB decision logic and unit-tested it end to end against
//! the real shard / epoch / operations / salvage stores + the real reconciler:
//! [`take_over_crashed_shard`] (leaderless claim + epoch bump on lease expiry +
//! non-cooperative-vs-cooperative window classification), [`classify_salvage`]
//! (salvage-vs-recover), and the reattach/salvage window. What M9 deferred — and
//! what this module closes — is calling that logic **from a live daemon loop** on
//! a running multi-replica fleet:
//!
//! - **Lease-expiry failover (§9).** [`crash_recovery_pass`] scans for shards a
//!   peer owns whose DB-time lease has expired ([`ShardStore::list_expired_owned_by_others`])
//!   and drives [`take_over_crashed_shard`] against each. A won claim **bumps the
//!   shard epoch**, which is what fences the revived crashed owner at the
//!   executor-side [`ah_local_db::ExecutorEpochStore`] accepted-epoch gate — no
//!   server-level split-brain.
//! - **Startup reconcile/salvage under the returned window (§9).** Immediately
//!   after taking over, the pass runs one production [`Reconciler::reconcile_once`]
//!   at the takeover's effective salvage window (the DEFAULT window on a
//!   non-cooperative crash), backed by [`PresenceLiveness`] over the SAME shared
//!   [`ExecutorPresenceRegistry`] the daemon populates — so an agent that
//!   re-heartbeats within the window is **re-adopted (renewed)** and one still
//!   unreachable past it is **recovered (reaped)**.
//! - **§8 restart-coordinator fence from the live health loop (§9 / §8.2).** For
//!   each session the reconcile pass recovered (the agent unreachable past the
//!   salvage window), the pass drives the M8 [`RestartCoordinator`]'s fence step
//!   and **durably bumps the session epoch** ([`SessionEpochStore::bump`]), so a
//!   revived owner's stale-epoch session outputs are rejected at the session-sink
//!   fence too. The reconciler is the salvage/recover authority (it terminates the
//!   abandoned VM); this loop adds the two epoch fences (shard + session) that make
//!   a revived non-cooperative crash provably safe.
//!
//! [`take_over_crashed_shard`]: ah_local_db::take_over_crashed_shard
//! [`classify_salvage`]: ah_local_db::classify_salvage
//! [`ShardStore::list_expired_owned_by_others`]: ah_local_db::ShardStore::list_expired_owned_by_others
//! [`RestartCoordinator`]: ah_local_db::RestartCoordinator
//! [`SessionEpochStore::bump`]: ah_local_db::SessionEpochStore::bump
//! [`ExecutorPresenceRegistry`]: ah_rest_server::executor_presence::ExecutorPresenceRegistry

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ah_cloud_vm::CloudOrchestrator;
use ah_local_db::{
    AnyPool, LeaseStore, LivenessVerdict, RestartCoordinator, SessionEpochFence, SessionEpochStore,
    ShardStore, TakeoverOutcome, take_over_crashed_shard,
};
use ah_rest_server::executor_presence::ExecutorPresenceRegistry;
use tracing::{info, warn};

use crate::agent::reconciler::{PresenceLiveness, ReconcileConfig, Reconciler, SessionLiveness};

/// The outcome of one live crash-recovery pass. Surfaced for observability and
/// asserted directly by the M12 verification tests.
#[derive(Debug, Default, Clone)]
pub struct CrashRecoveryReport {
    /// Shard ids this pass took over from a crashed peer (won the leaderless
    /// claim on DB-time lease expiry).
    pub shards_taken_over: Vec<String>,
    /// `(shard_id, bumped_epoch)` for each taken-over shard — the epoch the
    /// executor-side fence now rejects the revived owner at.
    pub epoch_after: Vec<(String, i64)>,
    /// The effective salvage window the reconcile/salvage pass ran under
    /// (seconds). `None` when no shard was taken over.
    pub salvage_window_secs: Option<u64>,
    /// Leases re-adopted (renewed) because their agent re-heartbeat within the
    /// salvage window (§9 salvage).
    pub salvaged_leases: Vec<String>,
    /// Leases recovered (reaped) because their agent was unreachable past the
    /// salvage window (§9 recover / the §8 restart path's terminal outcome).
    pub recovered_leases: Vec<String>,
    /// Sessions whose durable epoch was bumped by the RestartCoordinator fence
    /// (the recovered agents), so a revived owner's session outputs are stale.
    pub sessions_fenced: Vec<String>,
}

/// Build a production reconciler wired like the M3/M6 daemon path: liveness via
/// the shared presence registry, at the takeover's effective salvage window
/// (clamped `>= reattach_window`).
fn build_reconciler(
    pool: AnyPool,
    orchestrators: HashMap<String, Arc<dyn CloudOrchestrator>>,
    presence: Arc<ExecutorPresenceRegistry>,
    deployment_id: &str,
    deployment_mode: ah_rest_server::config::DeploymentMode,
    salvage_window: Duration,
    with_peers: bool,
) -> Reconciler {
    let reattach = presence.cfg().reattach_window;
    let config =
        ReconcileConfig::new(deployment_id, reattach).with_salvage_window(salvage_window, reattach);
    // FHA-M9 (G2): with peers, an executor that reconnected to another
    // replica is live while its own gateway row is.
    let liveness = if with_peers {
        PresenceLiveness::with_peers(presence, deployment_mode, pool.clone())
    } else {
        PresenceLiveness::new(presence, deployment_mode)
    } as Arc<dyn SessionLiveness>;
    Reconciler::new(pool, orchestrators, liveness, config)
}

/// **One live crash-recovery pass (§9).** Scans for crashed-peer shards, takes
/// each over ([`take_over_crashed_shard`], bumping the shard epoch), runs the
/// production reconcile/salvage pass under the returned window, and fences the
/// recovered sessions' durable epoch via the §8 [`RestartCoordinator`].
///
/// Returns a [`CrashRecoveryReport`] describing what was taken over, salvaged,
/// recovered, and fenced. Best-effort: a store error on one shard is logged and
/// the pass continues.
#[allow(clippy::too_many_arguments)]
pub async fn crash_recovery_pass(
    pool: &AnyPool,
    cell_id: &str,
    node_id: &str,
    deployment_id: &str,
    deployment_mode: ah_rest_server::config::DeploymentMode,
    presence: Arc<ExecutorPresenceRegistry>,
    orchestrators: HashMap<String, Arc<dyn CloudOrchestrator>>,
    lease_ttl_secs: i64,
    default_salvage_window: Duration,
) -> CrashRecoveryReport {
    crash_recovery_pass_as(
        pool,
        cell_id,
        node_id,
        deployment_id,
        deployment_mode,
        presence,
        orchestrators,
        lease_ttl_secs,
        default_salvage_window,
        None,
    )
    .await
}

/// The singleton lease a crash-recovery pass runs under, for fencing its
/// reconcile's effects (FHA-M8 G5): the job, the lease store and the term.
pub struct CrashRecoveryFence {
    pub job: &'static str,
    pub leases: ah_local_db::SingletonLeaseStore,
    pub term: ah_local_db::LeaseTerm,
}

/// [`crash_recovery_pass`] as the holder of crash recovery's singleton lease
/// (FHA-AREQ8, FHA-M8 G5). The shard takeovers are already fenced by the
/// shard epoch they bump; with `fence`, the reconcile/salvage pass that
/// follows also checks the lease's term before each of its effects and stops
/// when a peer has taken the job over (`Reconciler::reconcile_once_as`).
#[allow(clippy::too_many_arguments)]
pub async fn crash_recovery_pass_as(
    pool: &AnyPool,
    cell_id: &str,
    node_id: &str,
    deployment_id: &str,
    deployment_mode: ah_rest_server::config::DeploymentMode,
    presence: Arc<ExecutorPresenceRegistry>,
    orchestrators: HashMap<String, Arc<dyn CloudOrchestrator>>,
    lease_ttl_secs: i64,
    default_salvage_window: Duration,
    fence: Option<CrashRecoveryFence>,
) -> CrashRecoveryReport {
    let mut report = CrashRecoveryReport::default();

    let shards = ShardStore::new(pool);
    let crashed = match shards.list_expired_owned_by_others(node_id).await {
        Ok(v) => v,
        Err(err) => {
            warn!(error = %err, "M12: could not list crashed-peer shards; skipping this pass");
            return report;
        }
    };
    if crashed.is_empty() {
        return report;
    }

    // Take over every crashed-peer shard leaderlessly. Only a claim that WINS
    // (unowned / expired in DB time) counts; a racing peer that got there first
    // leaves `took_over = false` and we simply move on (no split-brain).
    let mut effective_window: Option<Duration> = None;
    for shard in &crashed {
        let outcome: TakeoverOutcome = match take_over_crashed_shard(
            pool,
            cell_id,
            &shard.shard_id,
            node_id,
            lease_ttl_secs,
            deployment_id,
            default_salvage_window,
        )
        .await
        {
            Ok(o) => o,
            Err(err) => {
                warn!(shard = %shard.shard_id, error = %err, "M12: shard takeover failed");
                continue;
            }
        };
        if !outcome.took_over {
            continue;
        }
        info!(
            shard = %shard.shard_id,
            epoch = outcome.epoch,
            handoff = ?outcome.handoff,
            salvage_window_secs = outcome.salvage_window.as_secs(),
            new_owner = %node_id,
            "M12: took over a crashed peer's shard on lease expiry (epoch bumped; revived owner fenced)"
        );
        report.shards_taken_over.push(shard.shard_id.clone());
        report.epoch_after.push((shard.shard_id.clone(), outcome.epoch));
        effective_window = Some(match effective_window {
            Some(w) => w.max(outcome.salvage_window),
            None => outcome.salvage_window,
        });
    }

    let Some(salvage_window) = effective_window else {
        // Every crashed shard was already reclaimed by a racing peer — nothing
        // for this replica to reconcile.
        return report;
    };
    report.salvage_window_secs = Some(salvage_window.as_secs());

    // Run the production reconcile/salvage pass under the effective window: the
    // reconciler re-adopts (renews) agents that re-heartbeat within the window
    // and recovers (reaps) those unreachable past it, over the SAME presence
    // registry the daemon populates.
    let recon = build_reconciler(
        pool.clone(),
        orchestrators,
        presence,
        deployment_id,
        deployment_mode,
        salvage_window,
        fence.is_some(),
    );
    let (recon, term) = match fence {
        Some(fence) => (
            recon.with_fence(fence.job, fence.leases, node_id.to_string()),
            Some(fence.term),
        ),
        None => (recon, None),
    };
    let rr = recon.reconcile_once_as(term).await;
    report.salvaged_leases = rr.renewed.clone();
    report.recovered_leases = rr.reaped.clone();

    // §8 restart-coordinator fence for the recovered sessions. An agent the
    // reconcile pass reaped is, by definition, unreachable past the salvage
    // window — §8.1's `Suspect`. Drive the ordered RestartCoordinator fence step
    // and DURABLY bump the session epoch, so a revived owner's stale-epoch
    // session outputs are rejected at the session-sink fence
    // (`SessionEventStore::append_session_fenced` admits against this mark).
    let leases = LeaseStore::new(pool);
    let epochs = SessionEpochStore::new(pool);
    for lease_id in &rr.reaped {
        let Ok(Some(lease)) = leases.get(lease_id).await else {
            continue;
        };
        let Some(session_id) = lease.session_id.as_deref() else {
            continue;
        };
        // Drive the ordered coordinator (fence-before-replace). The in-memory
        // fence bump mirrors the durable bump below; a Suspect verdict is
        // required to fence (§8.1), which reaping-past-the-window establishes.
        let mut sink = SessionEpochFence::new();
        let mut coord = RestartCoordinator::new(
            session_id,
            lease.vm_id.clone().unwrap_or_default(),
            format!("session-snapshot:{session_id}:pre-recover"),
        );
        if let Err(err) = coord.fence(LivenessVerdict::Suspect, &mut sink) {
            warn!(session = %session_id, error = %err, "M12: restart-coordinator fence rejected");
            continue;
        }
        match epochs.bump(session_id).await {
            Ok(bumped) => {
                info!(
                    session = %session_id,
                    epoch = bumped.value(),
                    "M12: recovered session fenced (durable session epoch bumped; revived owner's session outputs are stale)"
                );
                report.sessions_fenced.push(session_id.to_string());
            }
            Err(err) => {
                warn!(session = %session_id, error = %err, "M12: durable session-epoch bump failed");
            }
        }
    }

    report
}

/// Spawn the live crash-recovery loop as a detached background task (§9). Mirrors
/// the M3/M4/M5 workers in [`crate::daemon::runtime`]: a fixed cadence, errors
/// caught + logged, never panics. Runs one [`crash_recovery_pass`] per tick.
///
/// `lease_ttl_secs` is the renewal TTL the winning claim writes for the shard
/// this replica now owns; `default_salvage_window` is the non-cooperative-crash
/// salvage window (the daemon passes the presence `reattach_window`).
#[allow(clippy::too_many_arguments)]
pub fn spawn_crash_recovery_loop(
    pool: AnyPool,
    cell_id: String,
    node_id: String,
    deployment_id: String,
    deployment_mode: ah_rest_server::config::DeploymentMode,
    presence: Arc<ExecutorPresenceRegistry>,
    orchestrators: HashMap<String, Arc<dyn CloudOrchestrator>>,
    lease_ttl_secs: i64,
    default_salvage_window: Duration,
    interval: Duration,
    gate: crate::daemon::replica::SingletonGate,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            // FHA-M8 (G5): with peers on the database, one replica at a time
            // runs crash recovery, under its singleton lease.
            let Some(term) = gate.held() else {
                continue;
            };
            let fence = gate.fence().map(|(leases, _)| CrashRecoveryFence {
                job: gate.job(),
                leases,
                term,
            });
            let report = crash_recovery_pass_as(
                &pool,
                &cell_id,
                &node_id,
                &deployment_id,
                deployment_mode,
                presence.clone(),
                orchestrators.clone(),
                lease_ttl_secs,
                default_salvage_window,
                fence,
            )
            .await;
            if !report.shards_taken_over.is_empty() {
                info!(
                    shards = ?report.shards_taken_over,
                    salvaged = ?report.salvaged_leases,
                    recovered = ?report.recovered_leases,
                    sessions_fenced = ?report.sessions_fenced,
                    "M12: crash-recovery pass took over crashed-peer shard(s)"
                );
            }
        }
    })
}
