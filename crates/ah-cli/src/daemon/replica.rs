// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! This server as one replica of a hub that several replicas serve from one
//! PostgreSQL database — `specs/Durable-Execution-State-and-HA.md` § 10
//! (FHA-AREQ1, FHA-AREQ7), milestone FHA-M8 of
//! `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`.
//!
//! - [`resolve_replica_identity`] (G7): the coordination mode, node id and
//!   deployment id, resolved once at start-up. The `db-claimed` mode needs
//!   the hub's database to be PostgreSQL, because replicas on different hosts
//!   cannot share a SQLite file.
//! - [`claim_reconciliation_scope`] (G1): before the startup reconciliation,
//!   register this replica's node lease and adopt the sessions of replicas
//!   whose lease has expired; the reconciliation then touches only the
//!   sessions this replica owns.
//! - [`spawn_node_lease_renewal`]: keep the node lease live while the process
//!   runs, so its peers neither adopt its sessions nor take its singleton
//!   jobs.

use std::collections::HashSet;
use std::time::Duration;

use ah_local_db::{CoordinationMode, ReplicaIdentity, ServerNodeStore, SessionOwnerStore};
use anyhow::{Context, Result};
use tracing::{info, warn};

use super::hub_database::HubDatabase;

/// The `endpoint` this replica publishes in `server_nodes`. Peers do not dial
/// it yet: cross-replica routing (FHA-M9) replaces it with the internal
/// endpoint they forward requests to.
const NODE_ENDPOINT: &str = "internal";

/// This replica's identity, from the process environment. Refused when the
/// `db-claimed` mode is selected without a node or deployment id, or over a
/// database the replicas cannot share.
pub(crate) fn resolve_replica_identity(hub_database: &HubDatabase) -> Result<ReplicaIdentity> {
    let identity = ReplicaIdentity::from_lookup(
        |name| std::env::var(name).ok(),
        || {
            format!(
                "{}-{}",
                gethostname::gethostname().to_string_lossy(),
                std::process::id()
            )
        },
    )?;
    if identity.mode == CoordinationMode::DbClaimed && !hub_database.is_single_owner_postgres() {
        anyhow::bail!(
            "{}=db-claimed needs the hub's database in PostgreSQL ({}): replicas cannot share a \
             SQLite file",
            ah_local_db::coordination_mode::COORDINATION_MODE_ENV,
            super::hub_database::HUB_POSTGRES_URL_ENV,
        );
    }
    Ok(identity)
}

/// The sessions one replica's startup reconciliation may touch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ReconciliationScope {
    /// Reconciled at start: the sessions adopted from replicas whose lease
    /// expired, and this replica's own when its previous lease had expired
    /// too (it was down longer than the lease lives).
    pub now: HashSet<String>,
    /// This replica's own sessions when it restarted within its lease's
    /// lifetime. Their lease was live at the start, so their runners and
    /// executors may still be reconnecting: they are reconciled only after
    /// [`Self::grace`], under the same rules (Durable-HA M18's reconnect
    /// grace).
    pub after_grace: HashSet<String>,
    pub grace: Duration,
}

/// The sessions this replica's startup reconciliation may touch: `None` on a
/// single node, which owns every session; otherwise the sessions this replica
/// owns, after registering its node lease and adopting the sessions of every
/// replica whose lease has expired.
pub(crate) async fn claim_reconciliation_scope(
    pool: &sqlx::AnyPool,
    replica: &ReplicaIdentity,
) -> Result<Option<ReconciliationScope>> {
    if !replica.mode.is_multi_replica() {
        return Ok(None);
    }
    let nodes = ServerNodeStore::new(pool);
    // Read before registering: whether this replica's previous incarnation
    // still held a live lease, so its sessions get the reconnect grace.
    let restarted_within_lease = nodes
        .lease_is_live(&replica.node_id, replica.node_lease_ttl_secs())
        .await
        .context("reading this replica's previous node lease")?;
    // Registering renews the lease, so a restart within the lifetime keeps
    // its sessions; a peer that adopted them while it was gone owns them
    // now, and this start leaves them alone.
    nodes
        .register(&replica.node_id, env!("CARGO_PKG_VERSION"), NODE_ENDPOINT)
        .await
        .context("registering this replica's node lease")?;
    let owners = SessionOwnerStore::new(pool);
    let adopted = owners
        .adopt_expired(&replica.node_id, replica.node_lease_ttl_secs())
        .await
        .context("adopting the sessions of replicas whose lease expired")?;
    for adoption in &adopted {
        info!(
            event = "hub_replica_session_adopted",
            session_id = %adoption.session_id,
            previous_owner = %adoption.previous_owner,
            node_id = %replica.node_id,
            "adopted a session whose owner's node lease expired"
        );
    }
    // Running sessions no server ever recorded an owner for: those a
    // single-node hub was running when the deployment cut over to replicas.
    // Their runners may have survived the cutover, so they get the reconnect
    // grace before the usual rules apply.
    let unowned: HashSet<String> = owners
        .adopt_unowned(&replica.node_id)
        .await
        .context("adopting the running sessions no replica owns")?
        .into_iter()
        .collect();
    for session_id in &unowned {
        info!(
            event = "hub_replica_session_adopted",
            session_id = %session_id,
            previous_owner = "",
            node_id = %replica.node_id,
            "adopted a running session that had no owner"
        );
    }
    let owned = owners
        .owned_by(&replica.node_id)
        .await
        .context("listing the sessions this replica owns")?;
    let adopted: HashSet<String> = adopted.into_iter().map(|a| a.session_id).collect();
    let mut scope = if restarted_within_lease {
        ReconciliationScope {
            after_grace: owned.difference(&adopted).cloned().collect(),
            now: adopted,
            grace: replica.node_lease_ttl,
        }
    } else {
        ReconciliationScope {
            now: owned,
            after_grace: HashSet::new(),
            grace: replica.node_lease_ttl,
        }
    };
    for session_id in unowned {
        scope.now.remove(&session_id);
        scope.after_grace.insert(session_id);
    }
    info!(
        node_id = %replica.node_id,
        reconciled_now = scope.now.len(),
        reconciled_after_grace = scope.after_grace.len(),
        grace_secs = scope.grace.as_secs(),
        "the startup reconciliation is limited to this replica's sessions"
    );
    Ok(Some(scope))
}

/// The `running` sessions outside `scope`: owned by another replica, or by
/// none (a direct session, which its origin runs). A reconciliation of
/// `scope` spares them.
pub(crate) async fn running_sessions_outside(
    sessions: &ah_local_db::SessionStore,
    scope: &HashSet<String>,
) -> Result<HashSet<String>> {
    Ok(sessions
        .list_by_status("running")
        .await?
        .into_iter()
        .map(|row| row.id)
        .filter(|id| !scope.contains(id))
        .collect())
}

/// After `scope.grace`, reconcile the sessions whose reconnect grace this
/// start granted ([`ReconciliationScope::after_grace`]) and that `node_id`
/// still owns then, under the startup rules: an active VM session fails, and a running session is interrupted
/// unless its runner lives now, it is a direct session, or its recording
/// still awaits its recorder. `live_runner_sessions` reads the runners that
/// live when the grace ends.
pub(crate) fn spawn_reconciliation_after_grace(
    hub_database: HubDatabase,
    node_id: String,
    scope: &ReconciliationScope,
    recordings_dir: Option<std::path::PathBuf>,
    live_runner_sessions: impl FnOnce() -> HashSet<String> + Send + 'static,
) {
    if scope.after_grace.is_empty() {
        return;
    }
    let deferred = scope.after_grace.clone();
    let grace = scope.grace;
    tokio::spawn(async move {
        tokio::time::sleep(grace).await;
        let tenant = ah_local_db::TenantContext::default();
        let ended_at = chrono::Utc::now().to_rfc3339();
        let outcome: Result<(u64, usize)> = async {
            // Its own pool: the startup pass closed the one it used.
            let db = hub_database.open().await?;
            let pool = db.pool().clone();
            // Only what this replica still owns: during the grace a live
            // replica may have claimed or resumed one of these sessions, and
            // it runs that session now.
            let still_owned = SessionOwnerStore::new(&pool).owned_by(&node_id).await?;
            let deferred: HashSet<String> = deferred.intersection(&still_owned).cloned().collect();
            let sessions = ah_local_db::SessionStore::new(&pool, &tenant);
            let failed = sessions
                .mark_active_vm_sessions_failed_among(&ended_at, Some(&deferred))
                .await?;
            let mut spared = live_runner_sessions();
            spared.extend(running_sessions_outside(&sessions, &deferred).await?);
            let stopped = ah_server::session_adoption::interrupt_persisted_running_sessions(
                &pool,
                &tenant,
                recordings_dir.as_deref(),
                &spared,
                &ended_at,
            )
            .await?;
            for session_id in &stopped {
                info!(
                    event = "daemon_startup_session_marked_stale",
                    session_id = %session_id,
                    pass = "after_reconnect_grace",
                    reason = "no runner reconnected within the reconnect grace",
                    "marked a stale persisted session interrupted"
                );
            }
            db.close().await;
            Ok((failed, stopped.len()))
        }
        .await;
        match outcome {
            Ok((failed_vm_sessions, stopped_sessions)) => info!(
                failed_vm_sessions,
                stopped_sessions, "reconciled this replica's sessions after the reconnect grace"
            ),
            Err(error) => warn!(
                %error,
                "reconciling this replica's sessions after the reconnect grace failed; they are \
                 left running"
            ),
        }
    });
}

/// Renew this replica's node lease every [`ReplicaIdentity::renew_interval`]
/// for as long as the process runs. Nothing on a single node. A failed renewal
/// is logged and retried at the next tick: the lease outlives two missed
/// renewals, and a replica that cannot reach its database cannot serve anyway.
pub(crate) fn spawn_node_lease_renewal(pool: sqlx::AnyPool, replica: &ReplicaIdentity) {
    if !replica.mode.is_multi_replica() {
        return;
    }
    let node_id = replica.node_id.clone();
    let interval = replica.renew_interval();
    tokio::spawn(async move {
        let nodes = ServerNodeStore::new(&pool);
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            // `register` rather than `heartbeat`: it also restores a row a
            // peer or an operator removed, which `heartbeat` would not.
            if let Err(error) =
                nodes.register(&node_id, env!("CARGO_PKG_VERSION"), NODE_ENDPOINT).await
            {
                warn!(node_id = %node_id, %error, "renewing this replica's node lease failed");
            }
        }
    });
}

/// Whether this replica currently runs one singleton job, and under which
/// fencing term (FHA-AREQ8, gap G5). Cheap to clone; a job's loop asks
/// [`Self::held`] at every tick and skips the tick when it holds nothing.
#[derive(Clone)]
pub struct SingletonGate {
    job: &'static str,
    term: tokio::sync::watch::Receiver<Option<ah_local_db::LeaseTerm>>,
    /// The lease store and this replica's node id, for fencing the job's
    /// effects on the held term ([`Self::fence`]); `None` on a single node,
    /// whose effects need no fence.
    fence: Option<(ah_local_db::SingletonLeaseStore, String)>,
}

// Written by hand because the lease store holds a database pool, which has
// no useful `Debug`; the job, the current term and whether effects are
// fenced are what a log line needs.
impl std::fmt::Debug for SingletonGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SingletonGate")
            .field("job", &self.job)
            .field("term", &*self.term.borrow())
            .field("fenced", &self.fence.is_some())
            .finish()
    }
}

impl SingletonGate {
    /// A gate that is always held at term 0: a single node runs every job.
    pub fn always(job: &'static str) -> Self {
        let (_tx, term) = tokio::sync::watch::channel(Some(ah_local_db::LeaseTerm(0)));
        Self {
            job,
            term,
            fence: None,
        }
    }

    /// The term this replica holds the job at, or `None` when a peer runs it.
    pub fn held(&self) -> Option<ah_local_db::LeaseTerm> {
        *self.term.borrow()
    }

    pub fn job(&self) -> &'static str {
        self.job
    }

    /// The lease store and this replica's node id the job's effects are
    /// fenced with (`ah_local_db::SingletonLeaseStore::begin_fenced`), or
    /// `None` on a single node.
    pub fn fence(&self) -> Option<(ah_local_db::SingletonLeaseStore, String)> {
        self.fence.clone()
    }
}

/// The gate of singleton `job`: on a single node always held; otherwise a
/// task claims the job's lease when it is free or expired, renews it every
/// [`ReplicaIdentity::renew_interval`], and publishes the held term. A lost
/// renewal clears the term before the next tick of the job, so a replica that
/// stalled past its deadline stops running the job; a failed database call
/// clears it too, because the replica can no longer prove it holds the lease.
pub(crate) fn singleton_gate(
    pool: sqlx::AnyPool,
    replica: &ReplicaIdentity,
    job: &'static str,
) -> SingletonGate {
    if !replica.mode.is_multi_replica() {
        return SingletonGate::always(job);
    }
    let (tx, term) = tokio::sync::watch::channel(None);
    let leases = ah_local_db::SingletonLeaseStore::new(&pool, replica.deployment_id.clone());
    let node_id = replica.node_id.clone();
    let fence = Some((leases.clone(), node_id.clone()));
    let ttl = replica.node_lease_ttl_secs();
    let interval = replica.renew_interval();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let held = *tx.borrow();
            let next = match held {
                Some(term) => match leases.renew(job, &node_id, term, ttl).await {
                    Ok(true) => Some(term),
                    Ok(false) => {
                        warn!(job, node_id = %node_id, term = term.0, "lost a singleton lease");
                        None
                    }
                    Err(error) => {
                        warn!(job, %error, "renewing a singleton lease failed; pausing the job");
                        None
                    }
                },
                None => match leases.claim(job, &node_id, ttl).await {
                    Ok(Some(term)) => {
                        info!(
                            event = "hub_replica_singleton_claimed",
                            job,
                            node_id = %node_id,
                            term = term.0,
                            "this replica now runs a singleton job"
                        );
                        Some(term)
                    }
                    Ok(None) => None,
                    Err(error) => {
                        warn!(job, %error, "claiming a singleton lease failed");
                        None
                    }
                },
            };
            if next != held {
                let _ = tx.send(next);
            }
            if tx.is_closed() {
                // Every gate was dropped: the job is gone. Give the lease up.
                if let Some(term) = next {
                    let _ = leases.release(job, &node_id, term).await;
                }
                return;
            }
        }
    });
    SingletonGate { job, term, fence }
}
