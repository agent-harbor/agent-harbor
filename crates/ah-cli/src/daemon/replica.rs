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

/// The variables of a replica's internal endpoint (`specs/CLI/server.md`
/// § "ENVIRONMENT (hub replicas)", FHA-M9 G2).
pub(crate) const INTERNAL_LISTEN_ENV: &str = "AH_INTERNAL_LISTEN";
pub(crate) const INTERNAL_TLS_CERT_ENV: &str = "AH_INTERNAL_TLS_CERT";
pub(crate) const INTERNAL_TLS_KEY_ENV: &str = "AH_INTERNAL_TLS_KEY";
pub(crate) const INTERNAL_TLS_CA_ENV: &str = "AH_INTERNAL_TLS_CA";

/// Where a replica serves its peers, and the mutual-TLS material it does it
/// with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InternalEndpoint {
    pub listen: std::net::SocketAddr,
    pub url: String,
    pub cert: std::path::PathBuf,
    pub key: std::path::PathBuf,
    pub ca: std::path::PathBuf,
}

/// The internal endpoint from the process environment: required in
/// `db-claimed` mode (a replica that cannot forward fails in confusing ways),
/// refused on a single node, where nothing would serve it.
pub(crate) fn internal_endpoint_from_env(
    mode: CoordinationMode,
) -> Result<Option<InternalEndpoint>> {
    // Read through the server-secret store: `AH_INTERNAL_TLS_KEY` names a
    // key, so the server takes it out of its environment at start
    // (`ah_proc_contain::server_secrets::take_at_server_start`) and only
    // `server_secrets::var` still answers it.
    internal_endpoint_from_lookup(mode, |name| ah_proc_contain::server_secrets::var(name).ok())
}

fn internal_endpoint_from_lookup(
    mode: CoordinationMode,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Option<InternalEndpoint>> {
    let names = [
        INTERNAL_LISTEN_ENV,
        ah_domain_types::replica_ids::INTERNAL_URL_ENV,
        INTERNAL_TLS_CERT_ENV,
        INTERNAL_TLS_KEY_ENV,
        INTERNAL_TLS_CA_ENV,
    ];
    let value = |name: &str| lookup(name).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    if !mode.is_multi_replica() {
        if let Some(name) = names.iter().find(|name| value(name).is_some()) {
            anyhow::bail!(
                "{name} applies only to a hub replica ({}=db-claimed); unset it to start this \
                 single node",
                ah_local_db::coordination_mode::COORDINATION_MODE_ENV,
            );
        }
        return Ok(None);
    }
    let missing: Vec<&str> = names.iter().copied().filter(|name| value(name).is_none()).collect();
    if !missing.is_empty() {
        anyhow::bail!(
            "{}=db-claimed requires {}: a replica serves its peers the requests for a daemon or \
             executor connected to it, over mutual TLS with the deployment's internal CA",
            ah_local_db::coordination_mode::COORDINATION_MODE_ENV,
            missing.join(", "),
        );
    }
    let get = |name: &str| value(name).unwrap_or_default();
    let listen = get(INTERNAL_LISTEN_ENV);
    let listen = listen
        .parse()
        .with_context(|| format!("{INTERNAL_LISTEN_ENV}={listen} is not an address:port"))?;
    let url = get(ah_domain_types::replica_ids::INTERNAL_URL_ENV);
    anyhow::ensure!(
        url.starts_with("https://"),
        "{}={url} must be an https:// URL: peers reach it over mutual TLS",
        ah_domain_types::replica_ids::INTERNAL_URL_ENV,
    );
    Ok(Some(InternalEndpoint {
        listen,
        url,
        cert: get(INTERNAL_TLS_CERT_ENV).into(),
        key: get(INTERNAL_TLS_KEY_ENV).into(),
        ca: get(INTERNAL_TLS_CA_ENV).into(),
    }))
}

/// Start this replica's internal endpoint (FHA-M9 G2): load its mutual-TLS
/// material, serve the peer routes on the internal listener only, and make
/// the REST state's daemon channels forward to, and be reachable from, the
/// other replicas. The public listener never serves these routes.
///
/// `local_router` is this replica's own executor router: its routes are
/// recorded as route rows, and a peer's forwarded pull RPC is served from it.
/// Returns the peers handle the REST state's executor router forwards through
/// ([`ah_rest_server::replica_forward::ReplicaExecutorRouter`]).
pub(crate) async fn start_internal_endpoint(
    replica: &ReplicaIdentity,
    state: ah_rest_server::state::AppState,
    local_router: std::sync::Arc<ah_rest_server::executor_routing::StaticExecutorRouter>,
) -> Result<std::sync::Arc<ah_rest_server::replica_forward::ReplicaPeers>> {
    let endpoint = internal_endpoint_from_env(replica.mode)?
        .context("a hub replica needs its internal endpoint")?;
    let read = |path: &std::path::Path| {
        std::fs::read(path).with_context(|| format!("reading {}", path.display()))
    };
    let tls = ah_rest_server::replica_forward::InternalTls::from_pem(
        &read(&endpoint.cert)?,
        &read(&endpoint.key)?,
        &read(&endpoint.ca)?,
    )?;
    let listener = tokio::net::TcpListener::bind(endpoint.listen)
        .await
        .with_context(|| format!("binding {INTERNAL_LISTEN_ENV}={}", endpoint.listen))?;
    let router =
        ah_rest_server::replica_forward::internal_router(state.clone(), Some(local_router.clone()));
    let source: std::sync::Arc<dyn ah_rest_server::tls_serve::ServerTlsSource> =
        std::sync::Arc::new(ah_rest_server::tls_serve::FixedServerTls(tls.server));
    tokio::spawn(async move {
        if let Err(error) = ah_rest_server::tls_serve::serve_tls(
            listener,
            router,
            source,
            true,
            std::future::pending::<()>(),
        )
        .await
        {
            warn!(%error, "this replica's internal listener stopped");
        }
    });
    let peers = ah_rest_server::replica_forward::ReplicaPeers::new(
        replica.node_id.clone(),
        state.db.pool().clone(),
        tls.client,
        replica.node_lease_ttl_secs(),
    );
    state.daemon_channels.install_peers(peers.clone());
    peers.spawn_renewal(state.daemon_channels.clone(), replica.renew_interval());
    if !peers.record_routes(&local_router) {
        warn!(
            "this replica's executor router already reports its routes elsewhere; its peers cannot reach its executors' sessions"
        );
    }
    info!(
        listen = %endpoint.listen,
        url = %endpoint.url,
        "this replica serves its peers on its internal endpoint"
    );
    Ok(peers)
}

/// A single node's default node id: hostname plus PID. Never a replica's
/// (`ah_domain_types::replica_ids`, G7).
pub(crate) fn hostname_pid() -> String {
    format!(
        "{}-{}",
        gethostname::gethostname().to_string_lossy(),
        std::process::id()
    )
}

/// The coordination mode and ids from the process environment, with no
/// database check: the server runs it first thing at start, so nothing that
/// reads `AH_NODE_ID` or `AH_DEPLOYMENT_ID` later in the process can meet
/// `db-claimed` mode without them (G7).
pub(crate) fn identity_from_env() -> Result<ReplicaIdentity> {
    Ok(ReplicaIdentity::from_lookup(
        |name| std::env::var(name).ok(),
        hostname_pid,
    )?)
}

/// This process's node id under the one rule of
/// `ah_domain_types::replica_ids`: never hostname plus PID in `db-claimed`
/// mode.
pub(crate) fn process_node_id() -> Result<String> {
    Ok(ah_domain_types::replica_ids::node_id(
        |name| std::env::var(name).ok(),
        hostname_pid,
    )?)
}

/// This process's deployment id under the one rule of
/// `ah_domain_types::replica_ids`: never `ah-local` in `db-claimed` mode.
pub(crate) fn process_deployment_id() -> Result<String> {
    Ok(ah_domain_types::replica_ids::deployment_id(|name| {
        std::env::var(name).ok()
    })?)
}

/// The file beside the PID file naming the replica a state directory
/// belongs to (`specs/CLI/server.md` § "ENVIRONMENT (hub replicas)", G7).
pub(crate) const NODE_ID_FILE: &str = "node-id";

/// The variable that lets a replica take over a dead replica's state
/// directory, naming the node recorded in it.
pub(crate) const ADOPT_STATE_FROM_NODE_ENV: &str = "AH_ADOPT_STATE_FROM_NODE";

/// What [`claim_state_directory`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StateDirClaim {
    /// A single node: the directory is not claimed.
    SingleNode,
    /// The directory named no node (new, or from before G7) and now names
    /// this one.
    Recorded,
    /// The directory already named this node.
    Own,
    /// The directory named `from`, whose lease had expired, and now names
    /// this node.
    Adopted { from: String },
}

/// Claim `state_dir` for this replica (G7). In `db-claimed` mode a state
/// directory belongs to one node, recorded in [`NODE_ID_FILE`]: a directory
/// naming no node is claimed; one naming another node is refused unless
/// `adopt_from` names exactly that node and the database shows its node lease
/// expired, under the expiry rule of reconciliation. Two replicas therefore
/// never share a directory, even one after the other. The adopted node's
/// sessions need nothing here: [`claim_reconciliation_scope`] adopts every
/// expired node's.
///
/// On a single node nothing is recorded, and `adopt_from` is refused, since
/// adoption has no meaning there. `pool` is the hub database, required in
/// `db-claimed` mode.
pub(crate) async fn claim_state_directory(
    state_dir: &std::path::Path,
    replica: &ReplicaIdentity,
    adopt_from: Option<&str>,
    pool: Option<&sqlx::AnyPool>,
) -> Result<StateDirClaim> {
    if !replica.mode.is_multi_replica() {
        if let Some(adopt_from) = adopt_from {
            anyhow::bail!(
                "{ADOPT_STATE_FROM_NODE_ENV}={adopt_from} applies only to a hub replica \
                 ({}=db-claimed); unset it to start this single node",
                ah_local_db::coordination_mode::COORDINATION_MODE_ENV,
            );
        }
        return Ok(StateDirClaim::SingleNode);
    }
    let path = state_dir.join(NODE_ID_FILE);
    let recorded = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text.trim().to_string()).filter(|id| !id.is_empty()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "reading this state directory's node from {}",
                    path.display()
                )
            });
        }
    };
    let node_id = replica.node_id.as_str();
    let Some(recorded) = recorded else {
        // A new directory, or one a server from before G7 used: it names no
        // node yet, so the first replica to start on it claims it.
        write_node_id(&path, node_id)?;
        info!(
            node_id,
            state_dir = %state_dir.display(),
            "recording node {node_id} for state dir {}",
            state_dir.display()
        );
        return Ok(StateDirClaim::Recorded);
    };
    if recorded == node_id {
        if let Some(adopt_from) = adopt_from {
            warn!(
                node_id,
                adopt_from,
                "{ADOPT_STATE_FROM_NODE_ENV} is set, but the state directory is already this \
                 node's; nothing to adopt"
            );
        }
        return Ok(StateDirClaim::Own);
    }
    let Some(adopt_from) = adopt_from else {
        anyhow::bail!(
            "the state directory {} belongs to hub replica {recorded} ({}), and this server is \
             {node_id}: replicas never share a state directory. If {recorded} is gone for good, \
             set {ADOPT_STATE_FROM_NODE_ENV}={recorded} to take its directory over (accepted once \
             its node lease has expired)",
            state_dir.display(),
            path.display(),
        );
    };
    if adopt_from != recorded {
        anyhow::bail!(
            "{ADOPT_STATE_FROM_NODE_ENV}={adopt_from} does not name the node the state directory \
             {} belongs to, which is {recorded}; set {ADOPT_STATE_FROM_NODE_ENV}={recorded} to \
             take it over",
            state_dir.display(),
        );
    }
    let pool = pool.context("checking a state directory's node needs the hub database")?;
    // A node with no `server_nodes` row at all has no live lease, so its
    // directory may be adopted: that is the same rule reconciliation applies
    // when it adopts such a node's sessions (`SessionOwnerStore::adopt_expired`).
    // Liveness is measured in database time, never on this host's clock.
    let live = ServerNodeStore::new(pool)
        .lease_is_live(&recorded, replica.node_lease_ttl_secs())
        .await
        .with_context(|| format!("reading the node lease of {recorded}"))?;
    if live {
        anyhow::bail!(
            "hub replica {recorded}'s node lease is live, so it may still be running: its state \
             directory {} is not adopted. Stop it and retry once its lease has expired ({} s \
             after its last renewal, in database time), keeping \
             {ADOPT_STATE_FROM_NODE_ENV}={recorded}",
            state_dir.display(),
            replica.node_lease_ttl_secs(),
        );
    }
    write_node_id(&path, node_id)?;
    warn!(
        node_id,
        adopted_from = %recorded,
        state_dir = %state_dir.display(),
        "adopting the state directory of hub replica {recorded}, whose node lease has expired, \
         as {node_id}"
    );
    Ok(StateDirClaim::Adopted { from: recorded })
}

/// Write `node_id` to `path` atomically: a crash leaves the old file or the
/// new one, never a partial id.
fn write_node_id(path: &std::path::Path, node_id: &str) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, format!("{node_id}\n"))
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .with_context(|| format!("recording node {node_id} in {}", path.display()))?;
    Ok(())
}

/// This replica's identity, from the process environment. Refused when the
/// `db-claimed` mode is selected without a node or deployment id, or over a
/// database the replicas cannot share.
pub(crate) fn resolve_replica_identity(hub_database: &HubDatabase) -> Result<ReplicaIdentity> {
    let identity = identity_from_env()?;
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
        .register(
            &replica.node_id,
            env!("CARGO_PKG_VERSION"),
            &ah_domain_types::replica_ids::node_endpoint(NODE_ENDPOINT),
        )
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
            if let Err(error) = nodes
                .register(
                    &node_id,
                    env!("CARGO_PKG_VERSION"),
                    &ah_domain_types::replica_ids::node_endpoint(NODE_ENDPOINT),
                )
                .await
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

/// G7: a state directory belongs to one hub replica. Each test runs the claim
/// against a real database (in-memory SQLite, whose `server_nodes` and
/// database-time expiry are the ones PostgreSQL runs) and a real directory.
#[cfg(test)]
mod state_directory_tests {
    use super::*;
    use ah_local_db::Database;

    fn replica(node_id: &str) -> ReplicaIdentity {
        ReplicaIdentity {
            mode: CoordinationMode::DbClaimed,
            node_id: node_id.to_string(),
            deployment_id: "prod".to_string(),
            node_lease_ttl: Duration::from_secs(30),
        }
    }

    /// A database where `node_id` holds a live node lease.
    async fn database_with_live_node(node_id: &str) -> Database {
        let db = Database::open_in_memory().await.expect("open in-memory database");
        ServerNodeStore::new(db.pool())
            .register(node_id, "v", "e")
            .await
            .expect("register the node");
        db
    }

    /// Age `node_id`'s last renewal by an hour of database time.
    async fn expire(db: &Database, node_id: &str) {
        let hour_ago = ah_local_db::db_time::db_now_plus(db.pool(), -3600).await.unwrap();
        sqlx::query("UPDATE server_nodes SET heartbeat_at = ? WHERE node_id = ?")
            .bind(&hour_ago)
            .bind(node_id)
            .execute(db.pool())
            .await
            .unwrap();
    }

    fn recorded(dir: &std::path::Path) -> String {
        std::fs::read_to_string(dir.join(NODE_ID_FILE)).unwrap().trim().to_string()
    }

    /// Fails if a second replica can start on a directory a first one claimed.
    #[tokio::test]
    async fn a_start_under_another_node_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let db = database_with_live_node("hub-a").await;
        let claim =
            claim_state_directory(dir.path(), &replica("hub-a"), None, Some(db.pool())).await;
        assert_eq!(claim.unwrap(), StateDirClaim::Recorded);
        // Its own restart keeps the directory.
        let again =
            claim_state_directory(dir.path(), &replica("hub-a"), None, Some(db.pool())).await;
        assert_eq!(again.unwrap(), StateDirClaim::Own);

        let refusal = claim_state_directory(dir.path(), &replica("hub-b"), None, Some(db.pool()))
            .await
            .expect_err("hub-b must not start on hub-a's directory");
        let message = format!("{refusal:#}");
        assert!(
            message.contains("hub-a") && message.contains("hub-b"),
            "{message}"
        );
        assert!(
            message.contains(&format!("{ADOPT_STATE_FROM_NODE_ENV}=hub-a")),
            "the refusal names the remedy: {message}"
        );
        assert!(
            !message.contains("delete"),
            "never 'delete the file': {message}"
        );
        assert_eq!(recorded(dir.path()), "hub-a");
    }

    /// Fails if a directory is adopted from a node whose lease is still live,
    /// or under a name that is not the recorded node.
    #[tokio::test]
    async fn adoption_needs_the_recorded_node_and_its_expired_lease() {
        let dir = tempfile::tempdir().unwrap();
        let db = database_with_live_node("hub-a").await;
        claim_state_directory(dir.path(), &replica("hub-a"), None, Some(db.pool()))
            .await
            .unwrap();

        let live = claim_state_directory(
            dir.path(),
            &replica("hub-b"),
            Some("hub-a"),
            Some(db.pool()),
        )
        .await
        .expect_err("hub-a's lease is live");
        assert!(format!("{live:#}").contains("lease is live"), "{live:#}");

        expire(&db, "hub-a").await;
        let wrong = claim_state_directory(
            dir.path(),
            &replica("hub-b"),
            Some("hub-c"),
            Some(db.pool()),
        )
        .await
        .expect_err("hub-c is not the recorded node");
        assert!(format!("{wrong:#}").contains("does not name"), "{wrong:#}");
        assert_eq!(recorded(dir.path()), "hub-a", "a refusal changes nothing");
    }

    /// Fails if an explicit adoption of an expired node's directory is
    /// refused, or leaves the directory naming the old node.
    #[tokio::test]
    async fn adoption_is_accepted_once_the_recorded_nodes_lease_expired() {
        let dir = tempfile::tempdir().unwrap();
        let db = database_with_live_node("hub-a").await;
        claim_state_directory(dir.path(), &replica("hub-a"), None, Some(db.pool()))
            .await
            .unwrap();
        expire(&db, "hub-a").await;

        let claim = claim_state_directory(
            dir.path(),
            &replica("hub-b"),
            Some("hub-a"),
            Some(db.pool()),
        )
        .await;
        assert_eq!(
            claim.unwrap(),
            StateDirClaim::Adopted {
                from: "hub-a".to_string()
            }
        );
        assert_eq!(recorded(dir.path()), "hub-b");
        // hub-a can no longer start there.
        claim_state_directory(dir.path(), &replica("hub-a"), None, Some(db.pool()))
            .await
            .expect_err("the directory is hub-b's now");
    }

    /// Fails if a directory a server from before G7 used (a PID file without
    /// a node id, no node-id file) is not claimed by the first replica, or
    /// stays open to a second one.
    #[tokio::test]
    async fn a_pre_g7_directory_is_claimed_once_then_refuses_another_node() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("server.pid"),
            r#"{"pid":77,"version":"0.6.17","started_at":"2026-11-30T00:00:00Z","control_sock":"/run/ah.sock"}"#,
        )
        .unwrap();
        let db = database_with_live_node("hub-a").await;

        let claim =
            claim_state_directory(dir.path(), &replica("hub-a"), None, Some(db.pool())).await;
        assert_eq!(claim.unwrap(), StateDirClaim::Recorded);
        assert_eq!(recorded(dir.path()), "hub-a");
        claim_state_directory(dir.path(), &replica("hub-b"), None, Some(db.pool()))
            .await
            .expect_err("claimed once, then hub-a's");
    }

    /// Fails if a single node records a node or accepts the adoption variable.
    #[tokio::test]
    async fn a_single_node_claims_nothing_and_refuses_the_adoption_variable() {
        let dir = tempfile::tempdir().unwrap();
        let single = ReplicaIdentity {
            mode: CoordinationMode::SingleNode,
            ..replica("host-42")
        };
        let claim = claim_state_directory(dir.path(), &single, None, None).await;
        assert_eq!(claim.unwrap(), StateDirClaim::SingleNode);
        assert!(!dir.path().join(NODE_ID_FILE).exists());
        let refusal = claim_state_directory(dir.path(), &single, Some("hub-a"), None)
            .await
            .expect_err("adoption outside db-claimed mode");
        assert!(format!("{refusal:#}").contains("db-claimed"), "{refusal:#}");
    }
}

/// FHA-M9 (G2): a replica's internal endpoint is required in `db-claimed`
/// mode and refused on a single node.
#[cfg(test)]
mod internal_endpoint_tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> =
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |name| map.get(name).cloned()
    }

    fn full() -> Vec<(&'static str, &'static str)> {
        vec![
            (INTERNAL_LISTEN_ENV, "127.0.0.1:9443"),
            (
                ah_domain_types::replica_ids::INTERNAL_URL_ENV,
                "https://hub-a.internal:9443",
            ),
            (INTERNAL_TLS_CERT_ENV, "/run/ah/internal.crt"),
            (INTERNAL_TLS_KEY_ENV, "/run/ah/internal.key"),
            (INTERNAL_TLS_CA_ENV, "/run/ah/internal-ca.crt"),
        ]
    }

    /// Fails if a replica starts without its internal endpoint, or a single
    /// node accepts one.
    #[test]
    fn a_replica_needs_its_internal_endpoint_and_a_single_node_refuses_it() {
        let endpoint = internal_endpoint_from_lookup(CoordinationMode::DbClaimed, lookup(&full()))
            .unwrap()
            .expect("a replica's endpoint");
        assert_eq!(endpoint.url, "https://hub-a.internal:9443");
        assert_eq!(endpoint.listen.port(), 9443);

        let mut without_ca = full();
        without_ca.retain(|(name, _)| *name != INTERNAL_TLS_CA_ENV);
        let refusal =
            internal_endpoint_from_lookup(CoordinationMode::DbClaimed, lookup(&without_ca))
                .unwrap_err();
        assert!(
            format!("{refusal:#}").contains(INTERNAL_TLS_CA_ENV),
            "{refusal:#}"
        );

        let mut plain_http = full();
        plain_http[1].1 = "http://hub-a.internal:9443";
        assert!(
            internal_endpoint_from_lookup(CoordinationMode::DbClaimed, lookup(&plain_http))
                .is_err()
        );

        assert_eq!(
            internal_endpoint_from_lookup(CoordinationMode::SingleNode, lookup(&[])).unwrap(),
            None
        );
        let refusal = internal_endpoint_from_lookup(
            CoordinationMode::SingleNode,
            lookup(&[(INTERNAL_LISTEN_ENV, "127.0.0.1:9443")]),
        )
        .unwrap_err();
        assert!(format!("{refusal:#}").contains("db-claimed"), "{refusal:#}");
    }
}
