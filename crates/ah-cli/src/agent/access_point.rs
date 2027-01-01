// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal ACP access-point that forwards each incoming ACP connection on a
//! Unix-domain socket to a freshly spawned ACP-capable agent process.
//! The agent command can be supplied multiple times via `--acp-agent-cmd`.
//! When `--acp-standard-agents` is enabled (default), the access point will
//! auto-discover well-known ACP agents (`opencode-local`, `goose`) and add them to
//! the launch list if found on PATH.
//!
//! Usage example:
//! `ah agent access-point --acp-uds /tmp/ah-acp.sock --acp-standard-agents false --acp-agent-cmd "mock-agent --scenario /tmp/foo.yaml"`

use ah_access_pointd::{FleetInventory, inventory_snapshot};
use ah_acp_bridge::parsing::is_terminal_create;
use ah_acp_bridge::{default_uds_path, ensure_uds_parent};
use ah_agents::agent_init::{
    AgentInitConfig, refuse_another_program_named_cursor_agent, spawn_and_initialize,
};
use ah_agents::message_router::{MessageRoutingContext, spawn_message_router_task};
use ah_agents::session_entry::UnifiedSessionEntry;
use ah_agents::shared_process::SharedAgentProcess;
use ah_agents::terminal_interceptor::{AccessPointHandler, intercept_terminal_create_with_handler};
use ah_config_types::fleetctl::FleetFollowers;
use ah_connectivity::control_messages::{
    ControlMessage, FeaturesReannounceRequest, FeaturesReannounceResponse, Hello, HelloAck,
    HelloRefusal, OpenTunnel,
};
use ah_connectivity::install_default_crypto_provider;
use ah_core::task_manager::SessionEvent;
use ah_domain_types::{AcpLaunchCommand, AgentSoftware, SessionState};
use ah_identity_provider::spiffe_provider::SpiffeIdentityProvider;
use ah_identity_provider::{FilesIdentityProvider, IdentityProvider, PeerPolicy, TlsMaterials};
use ah_local_db::{Database, DatabaseBackend, ExecutorFeaturesStore, PoolConfig};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use chrono::Utc;
use clap::{Args, ValueEnum};
use futures_util::{SinkExt, future::try_join};
use quinn::{Endpoint, ServerConfig};
use rcgen::generate_simple_self_signed;
use rustls::DigitallySignedStruct;
use rustls::client::danger::HandshakeSignatureValid;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DistinguishedName, Error as RustlsError};

use ah_core::acp_probing::{ModelInfo, probe_agent_models};
use ah_ipc::{BoxedIpcStream, IpcListener};
use serde_json::{Value, json};
use std::net::{IpAddr, SocketAddr};
use std::time::Instant;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::{
    io::{ReadHalf, WriteHalf},
    process::ChildStdout,
    sync::{Mutex, RwLock, broadcast},
    time::Duration,
};
use tokio_stream::StreamExt;
use tokio_util::codec::{FramedRead, FramedWrite, LinesCodec};
use tracing::{debug, error, info, warn};

use crate::agent::access_point_session_ids::AdapterSessionIds;
use crate::agent::workspace::WorkspaceCleanupArgs;
use crate::sandbox::prepare_workspace_with_fallback;
use crate::tui::FsSnapshotsType;

/// A shared agent process entry that pairs an AgentDescriptor with SharedAgentProcess
///
/// This thin wrapper associates metadata about the agent (from AgentDescriptor)
/// with the shared process infrastructure (from SharedAgentProcess).
/// It allows the access point to track which agent binary is running while
/// delegating all process management to the shared implementation.
struct AgentProcess {
    /// Agent descriptor (for identification and model prefixing)
    agent: AgentDescriptor,

    /// Shared agent process (handles stdin/stdout, session tracking, etc.)
    shared_process: Arc<SharedAgentProcess>,

    /// The client-facing id of each session this adapter serves, mapped to
    /// the adapter's own id, both ways (`specs/ACP.md` § "Session ids").
    /// A `std` lock: it is never held across an `.await`.
    session_ids: std::sync::Mutex<AdapterSessionIds>,

    /// The adapter's key in its pool.
    key: AdapterPoolKey,

    /// The pool the adapter belongs to, told when its last session leaves.
    /// Weak: the pool owns its adapters.
    pool: std::sync::Weak<PoolShared>,

    /// Changed by every session that joins or leaves the adapter: an idle
    /// retirement scheduled when the last session left proceeds only if it
    /// has not changed since (`specs/ACP.md` § "Adapter Process Lifetime").
    session_generation: std::sync::atomic::AtomicU64,

    /// The adapter's process group and its watchdog, until the adapter is
    /// retired; `take`n by whichever retires it, so it is retired once.
    #[cfg(unix)]
    group: std::sync::Mutex<Option<AdapterGroup>>,
}

/// The process group an adapter leads, and the watchdog that retires it if
/// the access point is killed (`ah_agents::agent_process_group::watchdog`).
#[cfg(unix)]
struct AdapterGroup {
    registration: ah_agents::agent_process_group::ProcessGroupRegistration,
    watchdog: Option<ah_agents::agent_process_group::watchdog::GroupWatchdog>,
}

#[cfg(unix)]
impl AdapterGroup {
    /// Retire the group: through its watchdog, which waits
    /// [`ah_agents::agent_process_group::INPUT_CLOSE_GRACE`] for the leader,
    /// then `SIGTERM`, [`ah_agents::agent_process_group::TERMINATION_GRACE`],
    /// `SIGKILL`; directly if the watchdog does not finish in that bound (its
    /// group is then `SIGTERM`ed and `SIGKILL`ed from here, which reaches it
    /// only while the leader is unreaped). A group started without a
    /// watchdog gets the same escalation from here, the input grace
    /// included.
    async fn retire(mut self) {
        use ah_agents::agent_process_group::{
            INPUT_CLOSE_GRACE, RETIREMENT_BOUND, TERMINATION_GRACE,
        };
        if let Some(mut watchdog) = self.watchdog.take() {
            if watchdog.retire(RETIREMENT_BOUND + WATCHDOG_RETIREMENT_SLACK).await {
                return;
            }
            warn!(
                group = self.registration.group_id(),
                "the adapter's group watchdog did not finish; retiring the group directly"
            );
            watchdog.kill().await;
        } else {
            // The leader's input is already closed (`AgentProcess::retire`):
            // give it its grace to exit on its own before any signal.
            let deadline = tokio::time::Instant::now() + INPUT_CLOSE_GRACE;
            while self.registration.leader_running() && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        self.registration.retire(TERMINATION_GRACE).await;
    }
}

/// What a group watchdog may take beyond its own retirement bound before the
/// access point retires the group itself: the watchdog's start-up and polling.
#[cfg(unix)]
const WATCHDOG_RETIREMENT_SLACK: Duration = Duration::from_secs(2);

impl AgentProcess {
    /// Create a new agent process entry with a shared process
    fn new(
        agent: AgentDescriptor,
        shared_process: Arc<SharedAgentProcess>,
        key: AdapterPoolKey,
        pool: std::sync::Weak<PoolShared>,
    ) -> Self {
        Self {
            agent,
            shared_process,
            session_ids: std::sync::Mutex::new(AdapterSessionIds::default()),
            key,
            pool,
            session_generation: std::sync::atomic::AtomicU64::new(0),
            #[cfg(unix)]
            group: std::sync::Mutex::new(None),
        }
    }

    /// Keep the adapter's process group (and watchdog) for its retirement.
    #[cfg(unix)]
    fn keep_group(&self, group: AdapterGroup) {
        *self.group.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(group);
    }

    /// Retire the adapter (`specs/ACP.md` § "Adapter Process Lifetime"):
    /// close its standard input, then retire its process group. Returns once
    /// the group is gone, at most about
    /// [`ah_agents::agent_process_group::RETIREMENT_BOUND`] later. Retiring
    /// an adapter twice does nothing the second time.
    async fn retire(&self) {
        // Counted among the pool's retirements in flight, so a concurrent
        // stop waits for this one ([`PoolShared::retirements`]).
        let pool = self.pool.upgrade();
        let _in_flight = match &pool {
            Some(pool) => Some(pool.retirements.read().await),
            None => None,
        };
        self.retire_counted().await;
    }

    /// [`Self::retire`] for a caller that already holds a read guard of its
    /// pool's [`PoolShared::retirements`] (taken before it removed the
    /// adapter from the pool). A second read guard is never taken: Tokio's
    /// lock queues a reader behind a waiting writer, which would deadlock.
    async fn retire_counted(&self) {
        self.shared_process.close_input().await;
        #[cfg(unix)]
        {
            let group = self.group.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
            if let Some(group) = group {
                group.retire().await;
            }
        }
    }

    /// The adapter's session ids, recovered when a holder panicked: the map
    /// is consistent after each of its own methods returns.
    fn session_ids(&self) -> std::sync::MutexGuard<'_, AdapterSessionIds> {
        self.session_ids.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Expect the adapter's answer to the `session/new` forwarded with
    /// `request_id`, for the client-facing session `client_id`: the router
    /// learns the adapter's id from it ([`Self::learn_session_id`]).
    fn expect_session_new(&self, request_id: &str, client_id: &str) {
        self.session_ids().expect_session_new(request_id, client_id);
    }

    /// Record the adapter's own session id from `line`, when it answers a
    /// `session/new` this adapter expects. Runs in the adapter's message
    /// router before the next line is read, so a notification sent right
    /// after the answer is routed to its session.
    fn learn_session_id(&self, line: &str) {
        let Ok(response) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if let Some((client_id, adapter_id)) =
            self.session_ids().record_session_new_response(&response)
        {
            if client_id != adapter_id {
                info!(
                    prefix = %self.agent.prefix,
                    session_id = %client_id,
                    adapter_session_id = %adapter_id,
                    "the adapter chose its own session id; translating between the two"
                );
            }
        }
    }

    /// The client-facing session id of the adapter's id or client-facing id
    /// `session_id`: the adapter's messages carry its own, and a response
    /// routed by its request id carries the client-facing one.
    fn client_session_id(&self, session_id: &str) -> String {
        self.session_ids().to_client(session_id).unwrap_or(session_id).to_string()
    }

    /// Register a pending request that expects a response
    /// Returns a unique internal request ID (UUID) to use for this request
    async fn register_pending_request(
        &self,
        original_request_id: serde_json::Value,
        tx: tokio::sync::oneshot::Sender<String>,
    ) -> String {
        self.shared_process.register_pending_request(original_request_id, tx).await
    }

    /// Try to complete a pending request with a response
    /// If found, restores the original request ID in the response and sends it through the channel
    /// Returns true if a pending request was found and completed
    async fn try_complete_pending_request(
        &self,
        internal_id: &serde_json::Value,
        response_line: String,
    ) -> bool {
        self.shared_process
            .try_complete_pending_request(internal_id, response_line)
            .await
    }

    /// Register a request ID to session ID mapping for response routing
    async fn register_request_session(&self, request_id: String, session_id: String) {
        self.shared_process.register_request_session(request_id, session_id).await
    }

    /// Look up and remove a session ID by request ID
    /// Returns the session ID if found
    async fn take_request_session(&self, request_id: &str) -> Option<String> {
        self.shared_process.take_request_session(request_id).await
    }

    /// Count `session_id` among the adapter's sessions. Called under the
    /// pool's spawn lock when a session joins (`AgentProcessPool::get_or_spawn`),
    /// so an idle retirement, which decides under the same lock, sees it.
    async fn add_session(&self, session_id: String) {
        self.shared_process.add_session(session_id).await;
        self.session_generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    /// The session `session_id` left the adapter; when it was the last, the
    /// adapter's idle retirement is scheduled.
    async fn remove_session(self: &Arc<Self>, session_id: &str) {
        let last = self.shared_process.remove_session(session_id).await;
        self.session_ids().forget(session_id);
        let generation =
            self.session_generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
        if last {
            if let Some(pool) = self.pool.upgrade() {
                PoolShared::schedule_idle_retirement(pool, self.clone(), generation);
            }
        }
    }

    async fn session_count(&self) -> usize {
        self.shared_process.session_count().await
    }

    async fn update_activity(&self) {
        self.shared_process.update_activity().await;
    }

    /// Send a message to the agent process
    async fn send_message(&self, message: String) -> Result<()> {
        self.shared_process.send_message(&message).await
    }
}

/// The key of a pooled adapter process: the agent (its prefix) and the account
/// it carries. Sessions on different accounts never share one adapter
/// (`specs/ACP.md` § "Credentials").
type AdapterPoolKey = (String, crate::agent::launch_credentials::AccountKey);

/// Pool of shared agent processes
///
/// Manages agent process instances, allowing multiple sessions to share
/// the same agent process. Each (agent binary, account) pair has at most one
/// running process at a time (`specs/ACP.md` § "Credentials"). The pool owns
/// the lifetime of every adapter it starts (`specs/ACP.md` § "Adapter Process
/// Lifetime"): it retires an adapter whose last session left once
/// [`PoolShared::idle_timeout`] passes with no session joining, one whose
/// process exited on its own, and every adapter when the access point stops
/// ([`Self::retire_all`]).
///
/// Note: Access Point stores AgentProcess (AgentDescriptor + SharedAgentProcess)
/// whereas ACP Pool stores only SharedAgentProcess. Both use similar pooling logic
/// but with different value types, so we maintain separate implementations.
#[derive(Clone)]
struct AgentProcessPool {
    shared: Arc<PoolShared>,
}

/// The state an [`AgentProcessPool`] shares with its adapters' idle timers.
struct PoolShared {
    /// Map of (agent prefix, account) to agent process (descriptor + shared process)
    processes: RwLock<HashMap<AdapterPoolKey, Arc<AgentProcess>>>,

    /// Held while a session selects its account and finds or starts the
    /// adapter for it, so two sessions selecting the same account start one
    /// adapter, and an account's login is prepared (a claude.ai token
    /// refreshed) by one start at a time. An idle retirement decides under it
    /// too, so a session joins an adapter either before the retirement
    /// decides (and keeps it) or after it is out of the pool (and starts a
    /// fresh one).
    spawn_lock: tokio::sync::Mutex<()>,

    /// How long an adapter with no sessions is kept before it is retired.
    idle_timeout: Duration,

    /// Set when the access point stops: no adapter is started or pooled after
    /// it.
    stopping: std::sync::atomic::AtomicBool,

    /// Held for the whole of [`AgentProcessPool::retire_all`], so a second
    /// call returns only once the first has retired every adapter.
    retiring: tokio::sync::Mutex<()>,

    /// Read-held by every adapter retirement while it runs, whoever started
    /// it (an idle timer, the exit of the adapter's process, a refused
    /// start); [`AgentProcessPool::retire_all`] takes it for writing last, so
    /// a stop also waits for retirements that began outside it and the access
    /// point exits only once every adapter it retired is gone.
    retirements: tokio::sync::RwLock<()>,

    /// The executable that serves the adapters' group watchdogs (this
    /// process's own; `None` starts none).
    group_watchdog: Option<PathBuf>,

    /// The operator's account pin (`--account`): every session's adapter
    /// runs on this account or the session is not started (`specs/ACP.md`
    /// § "An operator's account pin"). `None` selects per session.
    account_pin: Option<String>,
}

impl PoolShared {
    /// Retire `adapter` once `idle_timeout` has passed since its last session
    /// left (`generation`), if no session joined or left it meanwhile.
    fn schedule_idle_retirement(pool: Arc<Self>, adapter: Arc<AgentProcess>, generation: u64) {
        tokio::spawn(async move {
            tokio::time::sleep(pool.idle_timeout).await;
            let decide = pool.spawn_lock.lock().await;
            let unchanged =
                adapter.session_generation.load(std::sync::atomic::Ordering::Acquire) == generation;
            if !unchanged || adapter.session_count().await != 0 {
                return;
            }
            // Counted as in flight before it leaves the pool, so a stop that
            // drains the pool after this point waits for it.
            let _in_flight = pool.retirements.read().await;
            let retired = pool.remove_if_pooled(&adapter).await;
            drop(decide);
            if retired {
                info!(
                    prefix = %adapter.agent.prefix,
                    account = %adapter.key.1,
                    idle_timeout_secs = pool.idle_timeout.as_secs(),
                    "retiring an adapter with no sessions"
                );
                adapter.retire_counted().await;
            }
        });
    }

    /// Remove `adapter` from the pool if the pool still holds it (and not a
    /// newer adapter under its key); whether it did.
    async fn remove_if_pooled(&self, adapter: &Arc<AgentProcess>) -> bool {
        let mut processes = self.processes.write().await;
        let pooled =
            processes.get(&adapter.key).is_some_and(|current| Arc::ptr_eq(current, adapter));
        if pooled {
            processes.remove(&adapter.key);
        }
        pooled
    }
}

impl AgentProcessPool {
    fn new(
        idle_timeout: Duration,
        group_watchdog: Option<PathBuf>,
        account_pin: Option<String>,
    ) -> Self {
        Self {
            shared: Arc::new(PoolShared {
                processes: RwLock::new(HashMap::new()),
                spawn_lock: tokio::sync::Mutex::new(()),
                idle_timeout,
                stopping: std::sync::atomic::AtomicBool::new(false),
                retiring: tokio::sync::Mutex::new(()),
                retirements: tokio::sync::RwLock::new(()),
                group_watchdog,
                account_pin,
            }),
        }
    }

    /// Get or spawn the agent process that serves a new session, and count
    /// the session among its sessions.
    ///
    /// The session's account is selected first, in every case
    /// ([`crate::agent::launch_credentials::select_for_adapter`]), on the
    /// operator's pinned account when there is one: an adapter
    /// already carrying that account is reused; otherwise a new one is
    /// started with that account's credentials. A selection that fails fails
    /// the session and starts nothing; a pin is never replaced by another
    /// account. The session_registry is used for
    /// message routing.
    async fn get_or_spawn(
        &self,
        agent: &AgentDescriptor,
        init_params: &Value,
        session_registry: &SessionRegistry,
        cwd: Option<&Path>,
        session_id: &str,
    ) -> Result<Arc<AgentProcess>> {
        // Asked for every session, also one that joins an adapter that runs.
        crate::shield_refusal::refuse_an_agent_without_the_proxy(cwd, "the access point")?;
        let prefix = &agent.prefix;
        let pool = &self.shared;
        let _spawning = pool.spawn_lock.lock().await;
        if pool.stopping.load(std::sync::atomic::Ordering::Acquire) {
            bail!("the access point is stopping; no session is started");
        }

        let selection = crate::agent::launch_credentials::select_for_adapter(
            crate::agent::launch_credentials::AdapterSelectionRequest {
                adapter: &agent.cmd,
                cwd,
                session_id,
                account: pool.account_pin.as_deref(),
            },
        )
        .await?;
        let key: AdapterPoolKey = (prefix.clone(), selection.pool_key().clone());

        // Check if an adapter of this account already exists in the pool
        let pooled = pool.processes.read().await.get(&key).cloned();
        if let Some(agent_proc) = pooled {
            // The session's account, recorded where an access-point
            // session is recorded: it has no session row
            // (`specs/ACP.md` § "Credentials").
            info!(
                session_id = %session_id,
                prefix = %prefix,
                account = %key.1,
                "access-point session joins the adapter of its account"
            );
            // Counted under the spawn lock: an idle retirement of this
            // adapter, which decides under it, now keeps it.
            agent_proc.add_session(session_id.to_string()).await;
            return Ok(agent_proc);
        }

        // Spawn new agent process using shared initialization logic
        info!(prefix = %prefix, account = %key.1, "spawning new agent process");

        let launch = selection.prepare_launch().await?;
        info!(
            session_id = %session_id,
            prefix = %prefix,
            mode = %key.1.mode.as_str(),
            selected = %key.1,
            account = %launch.account.as_deref().unwrap_or("<agent's own login>"),
            "access-point session starts an adapter on its account"
        );

        let mut init_config = AgentInitConfig::new()
            .client_capabilities(init_params.clone())
            .env_vars(launch.env_vars)
            .env_remove(launch.env_remove);
        if let Some(program) = &pool.group_watchdog {
            init_config = init_config.group_watchdog(program);
        }

        let init_result = spawn_and_initialize(&launch.command, &init_config)
            .await
            .context("spawn and initialize agent")?;

        debug!(prefix = %prefix, "agent initialized successfully");

        // Create SharedAgentProcess with the child and stdin_writer
        let shared_process = Arc::new(SharedAgentProcess::new(
            init_result.child,
            init_result.stdin_writer,
            prefix.clone(),
        ));

        // Wrap SharedAgentProcess with AgentDescriptor
        let agent_process = Arc::new(AgentProcess::new(
            agent.clone(),
            shared_process.clone(),
            key.clone(),
            Arc::downgrade(pool),
        ));
        // The adapter's group stays registered, with its watchdog, until the
        // adapter is retired (`specs/ACP.md` § "Adapter Process Lifetime").
        #[cfg(unix)]
        agent_process.keep_group(AdapterGroup {
            registration: init_result.process_group,
            watchdog: init_result.group_watchdog,
        });

        // Spawn message router task for this agent using the stdout_reader from initialization
        // (stdout was already taken and framed during spawn_and_initialize)
        spawn_agent_message_router(
            agent_process.clone(),
            init_result.stdout_reader,
            session_registry.clone(),
        );

        // Register in pool so subsequent sessions on this account reuse this
        // agent, unless the access point began stopping meanwhile: its
        // retirement drains the pool after setting `stopping`, so an adapter
        // pooled before it is retired with the rest, and one refused here is
        // retired now.
        {
            let mut processes = pool.processes.write().await;
            if pool.stopping.load(std::sync::atomic::Ordering::Acquire) {
                drop(processes);
                agent_process.retire().await;
                bail!("the access point is stopping; no session is started");
            }
            processes.insert(key, agent_process.clone());
        }
        agent_process.add_session(session_id.to_string()).await;

        Ok(agent_process)
    }

    /// Retire every adapter the pool holds, concurrently, and start no other
    /// (`specs/ACP.md` § "Adapter Process Lifetime"). Returns once every
    /// adapter's group is gone, at most about
    /// [`ah_agents::agent_process_group::RETIREMENT_BOUND`] later.
    async fn retire_all(&self) -> usize {
        let _retiring = self.shared.retiring.lock().await;
        let started = Instant::now();
        self.shared.stopping.store(true, std::sync::atomic::Ordering::Release);
        let adapters: Vec<Arc<AgentProcess>> = self
            .shared
            .processes
            .write()
            .await
            .drain()
            .map(|(_, adapter)| adapter)
            .collect();
        let count = adapters.len();
        futures_util::future::join_all(adapters.iter().map(|adapter| adapter.retire())).await;
        // Retirements that began elsewhere (an idle timer, an adapter that
        // exited) took their adapters out of the pool before this drained
        // it; wait for them too. One that begins later belongs to an adapter
        // whose start the stop refused, and its group watchdog finishes it if
        // the process exits first.
        drop(self.shared.retirements.write().await);
        // Logged while the stop still holds `retiring`, so a concurrent
        // stop that waited for this one returns (and the process may exit)
        // only after the line is written.
        if count > 0 {
            info!(
                adapters = count,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "retired the access point's adapters"
            );
        }
        count
    }

    /// The number of adapter processes the pool holds.
    #[allow(dead_code)]
    async fn len(&self) -> usize {
        self.shared.processes.read().await.len()
    }
}

/// Routing context for Access Point message routing.
///
/// This struct implements `MessageRoutingContext` for the access point architecture,
/// which includes complex logic for terminal interception, message rewriting, session
/// state tracking, and broadcast channel routing.
struct AccessPointRoutingContext {
    /// Reference to the agent process
    agent_process: Arc<AgentProcess>,

    /// Session registry for looking up sessions
    session_registry: SessionRegistry,

    /// Agent name and prefix for logging
    agent_name: Option<String>,
    agent_prefix: String,
}

#[async_trait]
impl MessageRoutingContext for AccessPointRoutingContext {
    async fn update_activity(&self) {
        self.agent_process.update_activity().await;
    }

    async fn try_complete_pending_request(&self, response_id: &Value, line: String) -> bool {
        // A `session/new` answer names the adapter's own session id; record it
        // before the router reads the adapter's next line.
        self.agent_process.learn_session_id(&line);
        self.agent_process.try_complete_pending_request(response_id, line).await
    }

    async fn take_request_session(&self, request_id: &str) -> Option<String> {
        self.agent_process.take_request_session(request_id).await
    }

    async fn route_to_session(&self, session_id: &str, line: String) -> Result<()> {
        // The adapter's messages carry its own session id, which may differ
        // from the client-facing one the registry is keyed by
        // (`specs/ACP.md` § "Session ids"). Only this adapter's map is
        // consulted to translate it.
        let session_id = self.agent_process.client_session_id(session_id);
        let session_id = session_id.as_str();
        // The registry holds every adapter's sessions. A session another
        // adapter serves (another agent, or another account) is unknown to
        // this one: an adapter that names its id, by accident or not, must
        // not reach that session's client.
        let Some(session_entry) = self
            .session_registry
            .get(session_id)
            .await
            .filter(|entry| Arc::ptr_eq(&entry.agent_process, &self.agent_process))
        else {
            anyhow::bail!("Session not found: {}", session_id);
        };

        // Parse message for access_point-specific processing
        let mut val: Value = serde_json::from_str(&line).context("parse message for processing")?;
        // Present the session to the client under the id the client knows.
        let session_id_rewritten = self.agent_process.session_ids().rewrite_to_client(&mut val);

        // Track state changes based on message content
        let method = val.get("method").and_then(|m| m.as_str()).map(|s| s.to_string());
        let is_terminal_create_msg = is_terminal_create(&val);
        let is_permission_request = method.as_deref() == Some("session/request_permission");

        if is_terminal_create_msg {
            debug!(
                session_id = %session_id,
                workspace = ?session_entry.entry.workspace_dir(),
                socket_dir = ?session_entry.entry.session_socket_dir(),
                "Received terminal/create for session"
            );
        }

        if is_permission_request {
            session_entry.set_state(SessionState::WaitingForInput).await?;
        } else if let Some(update) = val.get("params").and_then(|p| p.get("update")) {
            if session_entry.get_state().await == SessionState::WaitingForInput {
                if let Some(session_update) = update.get("sessionUpdate").and_then(|s| s.as_str()) {
                    if session_update == "tool_call_update" {
                        session_entry.set_state(SessionState::Active).await?;
                    }
                }
            }
        }

        // Intercept terminal/create requests using the unified interception layer
        let mut modified_val = val;
        let mut terminal_create_rewritten = false;
        if is_terminal_create_msg {
            // Get the working directory for this session
            let working_dir = session_entry
                .entry
                .workspace_dir()
                .cloned()
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("/"));

            // Create an AccessPointHandler for this request
            let mut handler = AccessPointHandler::new();

            // Use the shared terminal interception logic
            let executor_arc = session_entry.entry.executor();
            let mut executor = executor_arc.lock().await;
            if let Some(intercept_result) = intercept_terminal_create_with_handler(
                &modified_val,
                &mut executor,
                session_id,
                &working_dir,
                &mut handler,
            )
            .await
            {
                match intercept_result {
                    Ok(result) => {
                        // handler_data contains the rewritten params from AccessPointHandler
                        if let Some(rewritten_params) = result.handler_data {
                            // Apply the rewritten params to the message
                            if let Some(params_obj) =
                                modified_val.get_mut("params").and_then(|p| p.as_object_mut())
                            {
                                if let Some(command) =
                                    rewritten_params.get("command").and_then(|c| c.as_str())
                                {
                                    params_obj.insert("command".to_string(), json!(command));
                                }
                                if let Some(args) = rewritten_params.get("args") {
                                    params_obj.insert("args".to_string(), args.clone());
                                }

                                debug!(
                                    session_id = %session_id,
                                    execution_id = %result.execution_id,
                                    "Rewrote terminal/create with follower command using unified interception"
                                );
                                terminal_create_rewritten = true;
                            }
                        }
                    }
                    Err(e) => {
                        warn!(
                            session_id = %session_id,
                            error = %e,
                            "Terminal interceptor failed, forwarding original terminal/create"
                        );
                        // Don't rewrite the terminal/create if interceptor failed
                        // The original command will be sent to the client
                    }
                }
            }
        }

        // Handle bidirectional request ID rewriting and sessionId rewriting using MessageRewriter
        let mut broadcast_line = line.clone();
        let mut needs_serialization = terminal_create_rewritten || session_id_rewritten;

        // Use MessageRewriter to handle agent->client message rewriting
        // This handles both sessionId rewriting and request ID translation
        let rewriter_arc = session_entry.entry.rewriter();
        let mut rewriter = rewriter_arc.lock().await;
        let rewritten = rewriter.rewrite_agent_message(&mut modified_val);
        if rewritten {
            needs_serialization = true;
        }

        // Serialize modified message if needed
        if needs_serialization {
            broadcast_line = serde_json::to_string(&modified_val).unwrap_or(line);
        }

        // Add to backlog and broadcast
        session_entry.add_to_backlog(broadcast_line.clone()).await;
        session_entry
            .agent_broadcast
            .send(broadcast_line)
            .map_err(|e| anyhow::anyhow!("Failed to broadcast message: {}", e))?;

        Ok(())
    }

    async fn on_unknown_session(&self, session_id: &str, line: &str) {
        warn!(
            agent = ?self.agent_name,
            prefix = %self.agent_prefix,
            session_id = %session_id,
            "message for unknown session"
        );
        debug!(
            agent = ?self.agent_name,
            prefix = %self.agent_prefix,
            session_id = %session_id,
            message = %line.chars().take(100).collect::<String>(),
            "Message for unknown session"
        );
    }
}

/// Spawns a background task that routes agent messages to the appropriate sessions
///
/// This task reads all messages from the shared agent process stdout and demultiplexes
/// them by sessionId, forwarding each message to the correct session's broadcast channel.
/// It also tracks session state transitions based on message content.
///
/// Unlike the simpler `spawn_message_router_task`, this also handles process exit
/// notifications and session cleanup.
fn spawn_agent_message_router(
    agent_process: Arc<AgentProcess>,
    agent_reader: FramedRead<ChildStdout, LinesCodec>,
    session_registry: SessionRegistry,
) {
    tokio::spawn(async move {
        let agent_name = agent_process.agent.agent_name.clone();
        let agent_prefix = agent_process.agent.prefix.clone();

        // Create routing context for this agent process
        let routing_ctx = AccessPointRoutingContext {
            agent_process: agent_process.clone(),
            session_registry: session_registry.clone(),
            agent_name: agent_name.clone(),
            agent_prefix: agent_prefix.clone(),
        };

        // Use the shared message routing task helper
        // It returns a JoinHandle that completes when stdout closes
        let router_handle = spawn_message_router_task(routing_ctx, agent_reader);

        // Wait for the router to finish (which happens when stdout closes)
        let _ = router_handle.await;

        // Agent stdout closed - process has exited
        info!(agent = ?agent_name, prefix = %agent_prefix, "agent process stdout closed");

        // Wait for process to fully exit and get status
        let exit_status = {
            let child_handle = agent_process.shared_process.child_handle();
            let mut process_guard = child_handle.lock().await;
            let process = process_guard.as_mut().expect("child process should exist");
            match process.wait().await {
                Ok(status) => status,
                Err(err) => {
                    error!(agent = ?agent_name, prefix = %agent_prefix, "error waiting for agent process: {}", err);

                    // Notify all active sessions of the error
                    let sessions = agent_process.shared_process.active_sessions.read().await;
                    for session_id in sessions.iter() {
                        if let Some(session_entry) = session_registry.get(session_id).await {
                            let cleanup_error = session_entry
                                .set_state(SessionState::Failed)
                                .await
                                .err()
                                .map(|error| format!("; workspace cleanup failed: {error:#}"))
                                .unwrap_or_default();

                            let error_msg = json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": session_id,
                                    "update": {
                                        "sessionUpdate": "session_ended",
                                        "reason": "process_error",
                                        "message": format!("Agent process error: {}{}", err, cleanup_error)
                                    }
                                }
                            })
                            .to_string();

                            session_entry.add_to_backlog(error_msg.clone()).await;
                            let _ = session_entry.agent_broadcast.send(error_msg);
                        }
                    }
                    drop(sessions);
                    retire_exited_adapter(&agent_process).await;

                    return;
                }
            }
        };

        // Notify all active sessions of process completion
        let final_state = if exit_status.success() {
            SessionState::Completed
        } else {
            SessionState::Failed
        };

        let sessions = agent_process.shared_process.active_sessions.read().await;
        for session_id in sessions.iter() {
            if let Some(session_entry) = session_registry.get(session_id).await {
                let cleanup_error = session_entry
                    .set_state(final_state)
                    .await
                    .err()
                    .map(|error| format!("workspace cleanup failed: {error:#}"));
                let success = exit_status.success() && cleanup_error.is_none();

                let completion_msg = json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": session_id,
                        "update": {
                            "sessionUpdate": "session_ended",
                            "exitCode": exit_status.code(),
                            "success": success,
                            "message": cleanup_error
                        }
                    }
                })
                .to_string();

                session_entry.add_to_backlog(completion_msg.clone()).await;
                let _ = session_entry.agent_broadcast.send(completion_msg);
            }
        }

        drop(sessions);
        retire_exited_adapter(&agent_process).await;

        // Notify via exit notifier
        let _ = agent_process.shared_process.exit_notifier().send(());
    });
}

/// An adapter whose process exited on its own: out of the pool, so the next
/// session of its account starts a fresh one, and its process group retired,
/// which ends whatever the exited leader left in it (`specs/ACP.md`
/// § "Adapter Process Lifetime").
async fn retire_exited_adapter(adapter: &Arc<AgentProcess>) {
    let pool = adapter.pool.upgrade();
    // Counted as in flight before it leaves the pool, so a stop that drains
    // the pool after this point waits for it ([`PoolShared::retirements`]).
    let _in_flight = match &pool {
        Some(pool) => {
            let in_flight = pool.retirements.read().await;
            pool.remove_if_pooled(adapter).await;
            Some(in_flight)
        }
        None => None,
    };
    adapter.retire_counted().await;
}

/// Registry tracking active agent sessions for multi-client support
///
/// This registry allows multiple IDE clients to connect to and observe the same
/// agent session, enabling collaborative workflows and session persistence across
/// client disconnections.
#[derive(Clone)]
struct SessionRegistry {
    /// Map of session ID to session entry
    sessions: Arc<RwLock<HashMap<String, Arc<SessionEntry>>>>,

    /// Default idle timeout for sessions with no attached clients
    idle_timeout: Duration,
}

impl SessionRegistry {
    fn new(idle_timeout: Duration) -> Self {
        Self {
            sessions: Arc::new(RwLock::new(HashMap::new())),
            idle_timeout,
        }
    }

    async fn insert(&self, session_id: String, entry: SessionEntry) {
        let mut sessions = self.sessions.write().await;
        sessions.insert(session_id, Arc::new(entry));
    }

    async fn get(&self, session_id: &str) -> Option<Arc<SessionEntry>> {
        let sessions = self.sessions.read().await;
        sessions.get(session_id).cloned()
    }

    async fn remove(&self, session_id: &str) -> Option<Arc<SessionEntry>> {
        let mut sessions = self.sessions.write().await;
        sessions.remove(session_id)
    }

    /// Atomically detach a session only if it is still idle. Detaching before
    /// cleanup prevents a client from re-attaching while its workspace is
    /// being terminated; a failed cleanup is restored for the next retry.
    async fn take_if_stale(&self, session_id: &str) -> Option<Arc<SessionEntry>> {
        let mut sessions = self.sessions.write().await;
        let entry = sessions.get(session_id)?.clone();
        let idle_duration =
            Instant::now().saturating_duration_since(entry.entry.last_activity().await);
        if idle_duration <= self.idle_timeout {
            return None;
        }
        sessions.remove(session_id)
    }

    async fn restore_after_failed_cleanup(
        &self,
        session_id: String,
        entry: Arc<SessionEntry>,
    ) -> Result<()> {
        let mut sessions = self.sessions.write().await;
        if sessions.contains_key(&session_id) {
            bail!("cannot restore stale session {session_id}: id was reused during cleanup");
        }
        sessions.insert(session_id, entry);
        Ok(())
    }
}

/// Entry for a single agent session with potentially multiple attached clients
struct SessionEntry {
    /// Unified session entry (shared state with ACP Pool architecture)
    entry: UnifiedSessionEntry,

    /// Shared agent process (multiple sessions may use the same agent)
    agent_process: Arc<AgentProcess>,

    /// Broadcast channel for agent stdout messages
    /// All attached clients subscribe to this channel
    agent_broadcast: broadcast::Sender<String>,

    /// Agent descriptor (for model prefixing)
    agent: AgentDescriptor,

    /// Creation timestamp
    #[allow(dead_code)]
    created_at: Instant,

    /// Exact cleanup obligation for an ephemeral isolated workspace.
    /// Taking it before execution makes terminal-state and stale-session
    /// cleanup idempotent even when both paths race.
    workspace_cleanup: Mutex<Option<WorkspaceCleanupArgs>>,

    /// Serializes terminal state publication with every path that can discharge
    /// the workspace obligation. A cleanup slot is temporarily empty while the
    /// provider call is in flight, so the slot mutex alone cannot prove that a
    /// second terminal/stale path waited for confirmed teardown.
    lifecycle_transition: Mutex<()>,
}

impl SessionEntry {
    fn new(
        session_id: String,
        agent_process: Arc<AgentProcess>,
        agent: AgentDescriptor,
        workspace_dir: Option<PathBuf>,
        workspace_cleanup: Option<WorkspaceCleanupArgs>,
        agent_session_id: Option<String>,
    ) -> Self {
        let (broadcast_tx, _) = broadcast::channel(1024);

        // The session's terminal executions serve their follower sockets in
        // the directory `ah session attach|view` and the daemon's socket
        // resolver discover them in (`session_cmd::local_session_socket_dir`:
        // `$XDG_RUNTIME_DIR/ah-sess/<short-id>/`, else a per-user directory
        // under `/tmp`, short enough for the 104-byte `sun_path` of macOS).
        // It is created private to this user; a directory that cannot be is
        // reported, and the terminal executions fail to start with that error
        // rather than create sockets where another account could reach them.
        let session_socket_dir =
            match crate::session_cmd::ensure_local_session_socket_dir(&session_id) {
                Ok(dir) => dir,
                Err(error) => {
                    let dir = crate::session_cmd::local_session_socket_dir(&session_id);
                    warn!(
                        session_id = %session_id,
                        dir = %dir.display(),
                        error = %error,
                        "cannot create the session's socket directory; its terminal \
                         executions will fail to start"
                    );
                    dir
                }
            };

        // Create unified session entry
        let entry = UnifiedSessionEntry::builder(&session_id)
            .workspace_dir(workspace_dir.clone())
            .session_socket_dir(session_socket_dir)
            // No sandbox config: Access Point sessions rely on workspace isolation
            // via prepare_workspace_with_fallback() above. Terminal commands execute
            // in isolated workspaces but are not sandboxed. For sandbox enforcement,
            // run the agent itself under `ah sandbox` or configure sandbox
            // settings in the agent's launch command.
            .sandbox_config(None)
            .max_backlog(1000)
            .max_events(1000)
            .pty_cols(120)
            .pty_rows(40)
            .initial_state(SessionState::Active)
            .agent_session_id(agent_session_id)
            .build();

        Self {
            entry,
            agent_process,
            agent_broadcast: broadcast_tx,
            agent,
            created_at: Instant::now(),
            workspace_cleanup: Mutex::new(workspace_cleanup),
            lifecycle_transition: Mutex::new(()),
        }
    }

    async fn update_activity(&self) {
        self.entry.update_activity().await;
    }

    async fn get_state(&self) -> SessionState {
        self.entry.state().await
    }

    async fn set_state(&self, new_state: SessionState) -> Result<()> {
        let _transition = self.lifecycle_transition.lock().await;
        let old_state = self.entry.state().await;
        if matches!(new_state, SessionState::Completed | SessionState::Failed) {
            if let Err(error) = self.cleanup_workspace_inner().await {
                self.entry.set_state(SessionState::Failed).await;
                return Err(
                    error.context("terminal access-point workspace cleanup remains retryable")
                );
            }
        }
        if old_state != new_state {
            info!(
                session_id = %self.entry.session_id(),
                old_state = ?old_state,
                new_state = ?new_state,
                "session state transition"
            );
            self.entry.set_state(new_state).await;
        }
        Ok(())
    }

    async fn cleanup_workspace(&self) -> Result<()> {
        let _transition = self.lifecycle_transition.lock().await;
        self.cleanup_workspace_inner().await
    }

    async fn cleanup_workspace_inner(&self) -> Result<()> {
        run_retryable_access_point_cleanup(&self.workspace_cleanup).await
    }

    async fn add_to_backlog(&self, message: String) {
        // Use the unified helper to store raw JSON and translate to SessionEvents
        // This handles backlog addition, parsing, translation, and event caching
        self.entry.add_message_with_translation(&message).await;
    }

    async fn get_backlog(&self) -> Vec<String> {
        self.entry.get_backlog().await
    }

    /// Get translated SessionEvent representations of backlog messages for semantic querying
    ///
    /// This method returns the translated events that have been parsed from the
    /// raw JSON backlog messages. These events can be filtered, queried, and analyzed
    /// for semantic understanding of the session history.
    ///
    /// # Example Use Cases
    /// - Filter events by type (e.g., only tool calls, only thoughts)
    /// - Count specific event types (e.g., number of completed tools)
    /// - Extract semantic information (e.g., all file edits)
    /// - Build session statistics and summaries
    #[allow(dead_code)]
    async fn get_translated_events(&self) -> Vec<SessionEvent> {
        self.entry.get_events().await
    }
}

async fn run_retryable_access_point_cleanup(
    workspace_cleanup: &Mutex<Option<WorkspaceCleanupArgs>>,
) -> Result<()> {
    let cleanup = workspace_cleanup.lock().await.take();
    if let Some(cleanup) = cleanup {
        if let Err(error) = cleanup.clone().run(None).await {
            let mut pending = workspace_cleanup.lock().await;
            if pending.is_none() {
                *pending = Some(cleanup);
            }
            return Err(error);
        }
    }
    Ok(())
}

// =============================================================================
// Fleet Executor Registry (M11.1)
// =============================================================================

/// Information about an enrolled executor connection.
///
/// This struct represents a fleet executor that has successfully connected
/// via QUIC and sent a valid Hello message. It tracks the executor's identity,
/// capabilities, connection, and current status.
///
/// # Security
///
/// The executor's org_id MUST be validated against the SPIFFE certificate
/// or enrollment token before an EnrolledExecutor entry is created.
#[derive(Debug)]
struct EnrolledExecutor {
    /// Unique identifier for this executor (from Hello message)
    executor_id: String,

    /// The organization this executor's validated SVID authorizes (never the
    /// cleartext `Hello` claim): the other half of its [`ExecutorRegistry`]
    /// key.
    org_id: String,

    /// The QUIC connection handle for this executor
    ///
    /// Used to send commands/heartbeat responses back to the executor.
    /// Also used to detect when the executor disconnects.
    connection: quinn::Connection,

    /// Executor resource capabilities (e.g., "cpu": "4", "memory": "16G")
    ///
    /// Stored for future use in task placement decisions.
    #[allow(dead_code)]
    resources: HashMap<String, String>,

    /// Labels for task placement/selection (e.g., "os": "linux", "region": "us-west")
    labels: HashMap<String, String>,

    /// Protocol version reported by the executor
    ///
    /// Stored for protocol compatibility checks in future command dispatch.
    #[allow(dead_code)]
    version: String,

    /// Timestamp when this executor connected
    ///
    /// Stored for connection age tracking and metrics.
    #[allow(dead_code)]
    connected_at: chrono::DateTime<chrono::Utc>,

    /// Timestamp of the last heartbeat received
    last_heartbeat: chrono::DateTime<chrono::Utc>,

    /// Number of currently running tasks on this executor
    running_tasks: usize,

    /// Number of available task slots
    free_slots: usize,
}

impl EnrolledExecutor {
    /// Create a new enrolled executor from a validated Hello message.
    ///
    /// # Arguments
    ///
    /// * `hello` - The validated Hello message from the executor
    /// * `connection` - The QUIC connection handle
    ///
    /// # Security
    ///
    /// The caller MUST validate the Hello message's org_id against the
    /// connection's SPIFFE certificate or enrollment token before calling
    /// this, and MUST have bound `hello.executor_id` to the verified SVID
    /// `vm_id`. `authoritative_tenant_id` is the server-side authoritative
    /// tenant (NOT the cleartext Hello claim) — it is what gets stored.
    fn from_hello(
        hello: &Hello,
        authoritative_tenant_id: &str,
        connection: quinn::Connection,
    ) -> Self {
        Self {
            executor_id: hello.executor_id.clone(),
            org_id: authoritative_tenant_id.to_string(),
            connection,
            resources: hello.resources.clone(),
            labels: hello.labels.clone(),
            version: hello.version.clone(),
            connected_at: hello.connected_at,
            last_heartbeat: hello.connected_at,
            running_tasks: 0,
            free_slots: 10, // Default slot count; will be updated via heartbeat
        }
    }

    /// Check if this executor matches the given label selector.
    ///
    /// Returns true if all selector labels match this executor's labels.
    #[allow(dead_code)]
    fn matches_labels(&self, selector: &HashMap<String, String>) -> bool {
        selector.iter().all(|(k, v)| self.labels.get(k) == Some(v))
    }

    /// Check if this executor has available capacity for new tasks.
    #[allow(dead_code)]
    fn has_capacity(&self) -> bool {
        self.free_slots > 0
    }

    /// Check if the underlying QUIC connection is still active.
    fn is_connected(&self) -> bool {
        self.connection.close_reason().is_none()
    }
}

/// The key of one live connection in the [`ExecutorRegistry`]: the executor id
/// and the organization the connection's validated SVID authorizes.
///
/// An executor id alone does not name one executor: an attested id is the
/// cloud instance id, which is not unique across organizations, so two
/// organizations' executors can be connected to one gateway under one id at
/// once, each holding its own ownership lease
/// (Durable-Execution-State-and-HA.md §4).
type ExecutorKey = (String, String);

/// The registry key of `executor_id`'s connection bound to `org_id`.
fn executor_key(executor_id: &str, org_id: &str) -> ExecutorKey {
    (executor_id.to_string(), org_id.to_string())
}

/// What an executor-id lookup that names no organization found (the HTTP
/// CONNECT relay's: its bearer token is the deployment's, not an
/// organization's).
enum ExecutorLookup {
    /// No connected executor answers to the id.
    Missing,
    /// Exactly one connected executor answers to it.
    Unique(Arc<RwLock<EnrolledExecutor>>),
    /// More than one connected executor answers to it (under one executor id
    /// that means executors of more than one organization); the lookup
    /// refuses to pick one.
    Ambiguous,
}

impl ExecutorLookup {
    fn from_matches(mut matches: Vec<Arc<RwLock<EnrolledExecutor>>>) -> Self {
        match matches.len() {
            0 => Self::Missing,
            1 => Self::Unique(matches.remove(0)),
            _ => Self::Ambiguous,
        }
    }
}

/// Thread-safe registry tracking all enrolled executors.
///
/// The registry provides methods to add, conditionally remove, list, and query executors.
/// It is designed for concurrent access from multiple tasks handling QUIC
/// connections and command dispatch.
///
/// # Security
///
/// Every entry is keyed by `(executor_id, org_id)` ([`ExecutorKey`]), the
/// organization being the one the connection's validated SVID authorizes, so
/// two organizations' executors under one id are two entries: each keeps its
/// own heartbeat counters and its own connection, and one's disconnect never
/// removes the other. A lookup that names no organization (the HTTP CONNECT
/// relay) answers only when the id names exactly one connected executor.
#[derive(Clone, Default)]
pub struct ExecutorRegistry {
    /// Map of `(executor_id, org_id)` to enrolled executor entry.
    executors: Arc<RwLock<HashMap<ExecutorKey, Arc<RwLock<EnrolledExecutor>>>>>,
}

impl ExecutorRegistry {
    /// Create a new empty executor registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a new executor to the registry, under its executor id and the
    /// organization it is bound to. A same-organization reconnect replaces
    /// that organization's entry only.
    ///
    /// # Security
    ///
    /// The executor MUST have been validated before calling this method.
    async fn add(&self, executor: EnrolledExecutor) {
        let key = executor_key(&executor.executor_id, &executor.org_id);
        let mut executors = self.executors.write().await;
        executors.insert(key, Arc::new(RwLock::new(executor)));
    }

    /// Remove only the entry of `(executor_id, org_id)` backed by `expected`. A
    /// same-node reconnect can replace the map entry before the stale
    /// connection finishes teardown, and another organization's executor under
    /// the same id is a different entry altogether.
    async fn remove_if_connection_matches(
        &self,
        executor_id: &str,
        org_id: &str,
        expected: &quinn::Connection,
    ) -> Option<Arc<RwLock<EnrolledExecutor>>> {
        let current = self.get_in(executor_id, org_id).await?;
        if current.read().await.connection.stable_id() != expected.stable_id() {
            return None;
        }
        let key = executor_key(executor_id, org_id);
        let mut executors = self.executors.write().await;
        if executors.get(&key).is_some_and(|entry| Arc::ptr_eq(entry, &current)) {
            executors.remove(&key)
        } else {
            None
        }
    }

    /// Get `org_id`'s executor under `executor_id`.
    async fn get_in(
        &self,
        executor_id: &str,
        org_id: &str,
    ) -> Option<Arc<RwLock<EnrolledExecutor>>> {
        let executors = self.executors.read().await;
        executors.get(&executor_key(executor_id, org_id)).cloned()
    }

    /// The connected executor `executor_id` names when the caller names no
    /// organization: the one entry under that id, or nothing when there is
    /// none or more than one ([`ExecutorLookup::Ambiguous`]).
    async fn lookup_unique(&self, executor_id: &str) -> ExecutorLookup {
        let executors = self.executors.read().await;
        ExecutorLookup::from_matches(
            executors
                .iter()
                .filter(|((id, _), _)| id == executor_id)
                .map(|(_, entry)| entry.clone())
                .collect(),
        )
    }

    /// List every distinct executor id currently enrolled, sorted. An id that
    /// two organizations' executors share is listed once; see
    /// [`Self::list_bindings`].
    ///
    /// Available for fleet inventory queries, command dispatch, and
    /// integration tests asserting registration outcomes.
    pub async fn list_ids(&self) -> Vec<String> {
        let executors = self.executors.read().await;
        let mut ids: Vec<String> = executors.keys().map(|(id, _)| id.clone()).collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// List every enrolled `(executor_id, org_id)` binding, sorted.
    pub async fn list_bindings(&self) -> Vec<(String, String)> {
        let executors = self.executors.read().await;
        let mut bindings: Vec<(String, String)> = executors.keys().cloned().collect();
        bindings.sort();
        bindings
    }

    /// The `(running_tasks, free_slots)` the last heartbeat of `org_id`'s
    /// executor under `executor_id` reported, if it is enrolled.
    pub async fn load_of(&self, executor_id: &str, org_id: &str) -> Option<(usize, usize)> {
        let entry = self.get_in(executor_id, org_id).await?;
        let executor = entry.read().await;
        Some((executor.running_tasks, executor.free_slots))
    }

    /// Count the number of enrolled executors.
    async fn count(&self) -> usize {
        let executors = self.executors.read().await;
        executors.len()
    }

    /// Remove disconnected executors from the registry.
    ///
    /// This method scans all executors and removes those whose QUIC
    /// connections have been closed.
    async fn prune_disconnected(&self) {
        let to_remove: Vec<ExecutorKey> = {
            let executors = self.executors.read().await;
            let mut disconnected = Vec::new();
            for (key, executor_lock) in executors.iter() {
                let executor = executor_lock.read().await;
                if !executor.is_connected() {
                    disconnected.push(key.clone());
                }
            }
            disconnected
        };

        if !to_remove.is_empty() {
            let mut executors = self.executors.write().await;
            for key in &to_remove {
                executors.remove(key);
                info!(executor_id = %key.0, "pruned disconnected executor");
            }
        }
    }
}

// =============================================================================
// QUIC Server Configuration & Identity
// =============================================================================

struct FleetServerTls {
    server_config: ServerConfig,
    rotator: Option<ServerTlsRotator>,
    /// The leaf certificate the listener serves, kept current across
    /// rotations; cloud launches derive their guests' server TLS pin from it
    /// (`crate::agent::cloud_callbacks`).
    leaf: crate::agent::cloud_callbacks::ServerLeafCertificate,
}

/// A [`ServerLeafCertificate`](crate::agent::cloud_callbacks::ServerLeafCertificate)
/// holding `chain`'s leaf (its first certificate).
fn leaf_of(chain: &[CertificateDer<'_>]) -> crate::agent::cloud_callbacks::ServerLeafCertificate {
    let leaf = crate::agent::cloud_callbacks::ServerLeafCertificate::default();
    leaf.set(chain.first().map(|c| c.as_ref().to_vec()));
    leaf
}

struct ServerTlsRotator {
    provider: Arc<dyn IdentityProvider>,
    peer_policy: PeerPolicy,
    leaf: crate::agent::cloud_callbacks::ServerLeafCertificate,
}

impl ServerTlsRotator {
    fn new(
        provider: Arc<dyn IdentityProvider>,
        peer_policy: PeerPolicy,
        leaf: crate::agent::cloud_callbacks::ServerLeafCertificate,
    ) -> Self {
        Self {
            provider,
            peer_policy,
            leaf,
        }
    }

    fn spawn(self, endpoint: Endpoint) {
        tokio::spawn(async move {
            let mut stream = self.provider.watch();
            while let Some(update) = stream.next().await {
                match update {
                    Ok(materials) => {
                        match build_quic_server_config(&materials, &self.peer_policy) {
                            Ok(config) => {
                                info!(
                                    component = "ah-access-pointd",
                                    "server TLS materials rotated successfully"
                                );
                                endpoint.set_server_config(Some(config));
                                self.leaf
                                    .set(materials.cert_chain.first().map(|c| c.as_ref().to_vec()));
                            }
                            Err(err) => {
                                warn!(
                                    component = "ah-access-pointd",
                                    error = %err,
                                    "failed to rebuild server config from rotated TLS materials"
                                );
                            }
                        }
                    }
                    Err(err) => {
                        warn!(
                            component = "ah-access-pointd",
                            error = %err,
                            "server identity provider watch error"
                        );
                    }
                }
            }
        });
    }
}

fn build_quic_server_config(
    materials: &TlsMaterials,
    peer_policy: &PeerPolicy,
) -> Result<ServerConfig> {
    let roots = Arc::new(materials.ca_roots.clone());
    let base_verifier = WebPkiClientVerifier::builder(roots)
        .build()
        .context("build client certificate verifier from CA roots")?;
    let verifier = Arc::new(PeerPolicyClientVerifier::new(
        base_verifier,
        peer_policy.clone(),
    ));

    let mut crypto = rustls::ServerConfig::builder()
        .with_client_cert_verifier(verifier)
        .with_single_cert(materials.cert_chain.clone(), materials.key.clone_key())
        .context("construct rustls server config from TLS materials")?;
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];

    let quic = quinn::crypto::rustls::QuicServerConfig::try_from(crypto)
        .context("convert rustls server config into QUIC config")?;

    let mut server_config = ServerConfig::with_crypto(Arc::new(quic));
    server_config.transport_config(ah_executor_control_proto::executor_control_transport_config());
    Ok(server_config)
}

#[derive(Debug)]
struct PeerPolicyClientVerifier {
    inner: Arc<dyn ClientCertVerifier>,
    policy: PeerPolicy,
}

impl PeerPolicyClientVerifier {
    fn new(inner: Arc<dyn ClientCertVerifier>, policy: PeerPolicy) -> Self {
        Self { inner, policy }
    }
}

impl ClientCertVerifier for PeerPolicyClientVerifier {
    fn offer_client_auth(&self) -> bool {
        // Force the server to REQUEST a client certificate (CertificateRequest)
        // regardless of what the inner webpki verifier would offer. Combined with
        // `client_auth_mandatory() == true`, this makes the QUIC mTLS handshake
        // REJECT a client that presents no certificate — so an anonymous executor
        // connection is refused at the handshake (defense-in-depth with the
        // app-layer SVID-SAN binding in `executor_identity_from_peer_cert`).
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        self.inner.root_hint_subjects()
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, RustlsError> {
        self.inner.verify_client_cert(end_entity, intermediates, now)?;
        self.policy
            .validate_peer_cert(end_entity.as_ref())
            .map_err(|err| RustlsError::General(err.to_string()))?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// Generate a self-signed TLS certificate and server configuration for QUIC.
///
/// This creates a development/testing configuration with a self-signed certificate.
/// Production deployments should use proper CA-signed certificates with mTLS.
///
/// # Returns
///
/// A tuple of (ServerConfig, CertificateDer) where:
/// - ServerConfig: The quinn server configuration ready for use
/// - CertificateDer: The server's certificate (for client configuration in tests)
///
/// # Panics
///
/// Panics if certificate generation fails (should not happen with valid parameters).
/// SC3: derive a fleet QUIC server TLS config from the shared in-process
/// [`SvidIssuer`]. The minted leaf SVID's DNS-SAN list includes
/// `"localhost"` and the hostname/IP the access point binds to so an
/// in-VM client that dials the daemon by either name accepts the cert
/// at the rustls `ServerName` check. The CA root the rustls
/// [`WebPkiClientVerifier`] anchors against is the issuer's CA — i.e.
/// the SAME root the in-VM client receives in `ca_cert_pem` from
/// `POST /api/v1/executors/enroll`, so the in-VM client's leaf SVID
/// chains back successfully.
///
/// `bind_addr` is the access-point's `--fleet-listen` value (host:port).
/// `None` keeps only the `localhost` / `127.0.0.1` SAN set, which is the
/// right default for the smoke test (`--fleet-listen 127.0.0.1:0`).
/// Test/wiring helper: SC3 — build a QUIC `ServerConfig` from a shared
/// in-process [`SvidIssuer`]. Public so the SC3 fleet-QUIC smoke test
/// can drive a server-only QUIC endpoint with the same materials the
/// access point uses at runtime.
pub fn build_server_tls_from_shared_issuer(
    issuer: &ah_rest_server::enrollment::svid::SvidIssuer,
    bind_addr: Option<&str>,
    peer_policy: &PeerPolicy,
) -> Result<ServerConfig> {
    let inner = build_server_tls_from_shared_issuer_inner(issuer, bind_addr, peer_policy)?;
    Ok(inner.server_config)
}

fn build_server_tls_from_shared_issuer_inner(
    issuer: &ah_rest_server::enrollment::svid::SvidIssuer,
    bind_addr: Option<&str>,
    peer_policy: &PeerPolicy,
) -> Result<FleetServerTls> {
    install_default_crypto_provider();

    // Resolve a stable host string to anchor the SPIFFE ID at.
    let host_hint = std::env::var("AH_FLEET_SERVER_HOST_HINT").ok();
    let hostname = match host_hint.as_deref() {
        Some(h) if !h.is_empty() => h.to_string(),
        _ => gethostname::gethostname()
            .into_string()
            .unwrap_or_else(|_| "ah-server".to_string()),
    };
    let spiffe_id = format!("spiffe://ah.local/ah/serve/{}", hostname);

    let gateway_url = std::env::var("AH_EXECUTOR_GATEWAY_URL").ok();
    let extra_sans = std::env::var("AH_FLEET_SERVER_EXTRA_SANS").ok();
    let sans = fleet_server_sans(
        &hostname,
        bind_addr,
        gateway_url.as_deref(),
        extra_sans.as_deref(),
    );

    // No expiry (specs/Identity-Lifetimes.md): the leaf is minted at every
    // start and never re-minted while the hub runs, so a lifetime would strand
    // every executor of a hub that stays up longer than it.
    let ttl_secs = i64::MAX;
    let issued = issuer
        .issue_leaf(&spiffe_id, &sans, ttl_secs)
        .context("issue_leaf for fleet QUIC server SVID")?;

    let cert_chain: Vec<CertificateDer<'static>> =
        rustls_pemfile::certs(&mut issued.cert_pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .context("parse leaf cert PEM minted by shared issuer")?;
    if cert_chain.is_empty() {
        anyhow::bail!("shared issuer returned empty cert chain");
    }
    let key = rustls_pemfile::private_key(&mut issued.key_pem.as_bytes())
        .context("parse leaf key PEM minted by shared issuer")?
        .context("no private key in leaf PEM minted by shared issuer")?;

    let mut ca_roots = rustls::RootCertStore::empty();
    let ca_certs: Vec<CertificateDer<'static>> =
        rustls_pemfile::certs(&mut issued.ca_cert_pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .context("parse CA cert PEM from shared issuer")?;
    for cert in ca_certs {
        ca_roots
            .add(cert)
            .context("add shared-issuer CA cert to fleet QUIC root store")?;
    }

    let materials = TlsMaterials {
        cert_chain,
        key,
        ca_roots,
        peer_policy: peer_policy.clone(),
    };
    let server_config = build_quic_server_config(&materials, peer_policy)?;
    Ok(FleetServerTls {
        server_config,
        rotator: None,
        leaf: leaf_of(&materials.cert_chain),
    })
}

/// QUIC application error code of the CONNECTION_CLOSE a hub sends its
/// executors when it shuts down in an orderly way. `0` is "no error": the
/// executor treats it like any other lost connection and reconnects.
const FLEET_SHUTDOWN_CLOSE_CODE: u32 = 0;

/// Reason phrase of [`FLEET_SHUTDOWN_CLOSE_CODE`].
const FLEET_SHUTDOWN_CLOSE_REASON: &[u8] = b"hub shutting down";

/// How long an orderly shutdown waits for the fleet CONNECTION_CLOSE frames to
/// be delivered before the process exits regardless.
const FLEET_SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);

/// The fleet QUIC endpoint, published by [`AccessPointArgs::run_fleet_service`]
/// once it is bound, so the process can close it when it shuts down.
///
/// Self-Hosted-Fleet M3: an executor only learns that its hub went away from a
/// QUIC CONNECTION_CLOSE, a stateless reset, or its idle timeout (hours). A hub
/// with `--server-token-key` can reset stale connections after a restart; one
/// without it cannot, so on SIGTERM/SIGINT the hub closes every fleet
/// connection with an application close ([`Self::close_gracefully`]) before
/// it exits, and executors reconnect as soon as a hub is back.
#[derive(Clone, Default)]
struct FleetEndpointHandle(Arc<std::sync::OnceLock<Endpoint>>);

impl FleetEndpointHandle {
    fn publish(&self, endpoint: &Endpoint) {
        // Set once per process; a second fleet listener is not a thing.
        let _ = self.0.set(endpoint.clone());
    }

    /// Close every fleet connection with an application close (RFC 9000
    /// §10.2, <https://www.rfc-editor.org/rfc/rfc9000#section-10.2>) and wait,
    /// at most `drain_timeout`, until the CONNECTION_CLOSE frames are sent.
    /// A no-op when the endpoint was never bound.
    async fn close_gracefully(&self, drain_timeout: Duration) {
        let Some(endpoint) = self.0.get() else {
            return;
        };
        let open = endpoint.open_connections();
        endpoint.close(
            quinn::VarInt::from_u32(FLEET_SHUTDOWN_CLOSE_CODE),
            FLEET_SHUTDOWN_CLOSE_REASON,
        );
        if tokio::time::timeout(drain_timeout, endpoint.wait_idle()).await.is_err() {
            warn!(
                open_connections = open,
                "fleet connections did not drain before shutdown; executors will reconnect \
                 when their connection times out"
            );
        } else {
            info!(
                closed_connections = open,
                "closed fleet executor connections for shutdown"
            );
        }
    }
}

/// Log how the unified REST/daemon runtime ended inside a service `select!`.
/// It returns `Ok` only after an orderly shutdown request (SIGTERM/SIGINT),
/// which is not an error worth alarming an operator with.
fn log_unified_runtime_exit(result: Result<()>) -> Result<()> {
    match &result {
        Ok(()) => info!("unified REST/daemon runtime stopped; shutting down the fleet services"),
        Err(_) => error!("Unified REST/daemon runtime terminated unexpectedly"),
    }
    result
}

/// HMAC-SHA256 key for QUIC stateless resets (RFC 9000 §10.3,
/// <https://www.rfc-editor.org/rfc/rfc9000#section-10.3>), implementing
/// quinn's [`quinn::crypto::HmacKey`] without pulling in a second crypto
/// backend. quinn derives each connection ID's reset token by signing the ID
/// with this key; keeping the key stable across restarts is what lets a
/// restarted hub's resets be accepted (see
/// `TokenSigningKey::quic_stateless_reset_key`).
struct StatelessResetKey {
    key: [u8; 32],
}

impl StatelessResetKey {
    fn new(key: &[u8; 32]) -> Self {
        Self { key: *key }
    }

    fn mac(&self) -> hmac::Hmac<sha2::Sha256> {
        use hmac::Mac as _;
        hmac::Hmac::<sha2::Sha256>::new_from_slice(&self.key)
            .expect("HMAC-SHA256 accepts any key length")
    }
}

impl Drop for StatelessResetKey {
    fn drop(&mut self) {
        // Best-effort scrub; the derived key is secret.
        self.key.iter_mut().for_each(|byte| *byte = 0);
    }
}

impl quinn::crypto::HmacKey for StatelessResetKey {
    fn sign(&self, data: &[u8], signature_out: &mut [u8]) {
        use hmac::Mac as _;
        let mut mac = self.mac();
        mac.update(data);
        let tag = mac.finalize().into_bytes();
        let len = signature_out.len().min(tag.len());
        signature_out[..len].copy_from_slice(&tag[..len]);
    }

    fn signature_len(&self) -> usize {
        32
    }

    fn verify(&self, data: &[u8], signature: &[u8]) -> Result<(), quinn::crypto::CryptoError> {
        use hmac::Mac as _;
        let mut mac = self.mac();
        mac.update(data);
        mac.verify_slice(signature).map_err(|_| quinn::crypto::CryptoError)
    }
}

/// Random 8-byte connection IDs without per-process validation — the
/// behavior of quinn's `RandomConnectionIdGenerator`, which quinn does not
/// re-export. The default `HashedConnectionIdGenerator` only answers packets
/// whose CID it signed itself, so after a restart it would drop an executor's
/// packets for the old connection instead of sending the stateless reset that
/// tells the executor to reconnect. Resets stay rate-limited by quinn
/// (`EndpointConfig::min_reset_interval`) and are always smaller than the
/// packet that provoked them, so they cannot be used for amplification.
struct UnvalidatedCidGenerator;

impl quinn::ConnectionIdGenerator for UnvalidatedCidGenerator {
    fn generate_cid(&mut self) -> quinn::ConnectionId {
        let mut bytes = [0u8; 8];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut bytes);
        quinn::ConnectionId::new(&bytes)
    }

    fn cid_len(&self) -> usize {
        8
    }

    fn cid_lifetime(&self) -> Option<Duration> {
        None
    }
}

/// The names the fleet QUIC server certificate is valid for.
///
/// An executor verifies the server certificate against the host of the
/// fleet URL it dials, so every name an executor may be given must be here:
///
/// - `localhost`, `127.0.0.1` (loopback development), and the QEMU
///   user-networking host gateway `10.0.2.2` (VM sessions rewrite loopback
///   fleet URLs to it);
/// - the machine's host name (`hostname`);
/// - the `--fleet-listen` host, unless it is a wildcard;
/// - the host of the advertised gateway URL (`AH_EXECUTOR_GATEWAY_URL`) —
///   Self-Hosted-Fleet M3: a hub listening on `0.0.0.0` hands executors this
///   URL, often an IP address, and the certificate must cover it or every
///   enrollment by IP fails the TLS name check;
/// - `extra_sans` (`AH_FLEET_SERVER_EXTRA_SANS`, comma-separated) for names
///   nothing above can infer.
///
/// IP literals become IP-address SANs and everything else DNS SANs (rcgen's
/// `CertificateParams::new` makes that split).
fn fleet_server_sans(
    hostname: &str,
    bind_addr: Option<&str>,
    gateway_url: Option<&str>,
    extra_sans: Option<&str>,
) -> Vec<String> {
    let mut sans: Vec<String> = Vec::new();
    let mut push = |name: String| {
        if !name.is_empty() && !sans.contains(&name) {
            sans.push(name);
        }
    };
    for default in ["localhost", "127.0.0.1", "10.0.2.2"] {
        push(default.to_string());
    }
    push(hostname.to_string());
    if let Some(host) = bind_addr.and_then(parse_bind_host) {
        if host != "0.0.0.0" && host != "::" {
            push(host);
        }
    }
    if let Some(host) = gateway_url.and_then(gateway_url_host) {
        push(host);
    }
    for extra in extra_sans.unwrap_or_default().split(',') {
        push(extra.trim().to_string());
    }
    sans
}

/// The host of a gateway URL as a certificate name: a bare IP literal (IPv6
/// without brackets) or a DNS name. `None` for an unparsable URL or one
/// without a host; the server still starts, and executors dialing that URL
/// fail the TLS name check exactly as before.
fn gateway_url_host(url: &str) -> Option<String> {
    match url::Url::parse(url.trim()).ok()?.host()? {
        url::Host::Domain(domain) => Some(domain.to_string()),
        url::Host::Ipv4(ip) => Some(ip.to_string()),
        url::Host::Ipv6(ip) => Some(ip.to_string()),
    }
}

fn parse_bind_host(addr_str: &str) -> Option<String> {
    // Accept "host:port", "[ipv6]:port", or "host" alone. We only need
    // the host portion for SAN derivation.
    if let Some(closing) = addr_str.strip_prefix('[').and_then(|s| s.find(']').map(|i| (s, i))) {
        let (after_bracket, end) = closing;
        return Some(after_bracket[..end].to_string());
    }
    if let Some(idx) = addr_str.rfind(':') {
        return Some(addr_str[..idx].to_string());
    }
    Some(addr_str.to_string())
}

fn gen_fleet_server_config() -> (ServerConfig, CertificateDer<'static>) {
    install_default_crypto_provider();

    // Generate a self-signed certificate for "ap.fleet" (access point fleet service)
    let rcgen::CertifiedKey { cert, key_pair } =
        generate_simple_self_signed(vec!["ap.fleet".into()])
            .expect("certificate generation should not fail");

    let cert_der: CertificateDer<'static> = cert.der().clone();
    let key_der = key_pair.serialize_der();
    let priv_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));

    // Build rustls server configuration with no client auth (for development)
    // Production: Add client certificate verification for mTLS
    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], priv_key)
        .expect("server config with self-signed cert should not fail");

    // Use HTTP/3 draft-29 ALPN identifier (same as ah-connectivity tests)
    crypto.alpn_protocols = vec![b"hq-29".to_vec()];

    let mut server_config = ServerConfig::with_crypto(Arc::new(
        quinn::crypto::rustls::QuicServerConfig::try_from(crypto)
            .expect("QUIC server config should not fail"),
    ));
    server_config.transport_config(ah_executor_control_proto::executor_control_transport_config());

    (server_config, cert_der)
}

#[derive(Debug, Clone, ValueEnum, PartialEq, Eq)]
pub enum FleetServerIdentityMode {
    /// Development mode: generate a self-signed certificate and disable client mTLS.
    Dev,
    /// Load TLS identity materials from PEM files (cert, key, CA bundle).
    Files,
    /// Fetch TLS identity materials from the SPIFFE Workload API.
    Spiffe,
}

#[derive(Debug, Clone, Args)]
pub struct FleetServerIdentityArgs {
    /// Identity provider used for the fleet QUIC service (dev/files/spiffe).
    #[arg(
        long = "server-identity",
        value_enum,
        default_value_t = FleetServerIdentityMode::Dev
    )]
    pub mode: FleetServerIdentityMode,

    /// Path to the PEM-encoded server certificate (files mode).
    #[arg(long = "server-cert", requires = "server_key")]
    pub server_cert: Option<PathBuf>,

    /// Path to the PEM-encoded private key (files mode).
    #[arg(long = "server-key", requires = "server_cert")]
    pub server_key: Option<PathBuf>,

    /// Path to the PEM-encoded CA bundle used to verify executors (files mode).
    #[arg(long = "server-ca")]
    pub server_ca: Option<PathBuf>,

    /// Persistent executor SVID CA certificate (PEM). With
    /// `--server-ca-key`, the CA that signs the SVIDs handed out via
    /// `POST /api/v1/executors/enroll` and the fleet QUIC server
    /// certificate is loaded from these files instead of being
    /// generated per process, so enrollments survive restarts and
    /// upgrades (Self-Hosted-Fleet.md §3.3). When both files are absent
    /// the server generates them on first start (mode 0600); a
    /// certificate whose key is missing is refused. Honored in every
    /// identity mode.
    #[arg(long = "server-ca-cert")]
    pub server_ca_cert: Option<PathBuf>,

    /// Private key (PEM) of the persistent executor CA. Required with
    /// `--server-ca-cert`.
    #[arg(long = "server-ca-key", requires = "server_ca_cert")]
    pub server_ca_key: Option<PathBuf>,

    /// Persistent token-signing key file. Bootstrap tokens (and, on an
    /// API-key server without `AH_JWT_SECRET`, exchanged login sessions)
    /// are signed with keys derived from it, so they stay valid across
    /// restarts. Generated on first start (mode 0600) when absent. Without
    /// this flag, an API-key server uses `token-signing.key` in its state
    /// directory instead (Self-Hosted-Fleet.md §3.3).
    #[arg(long = "server-token-key")]
    pub server_token_key: Option<PathBuf>,

    /// Set by roles that must share operator-provisioned identity material
    /// (the production executor gateway): absent CA or token-key files are
    /// an error there instead of being generated.
    #[arg(skip)]
    pub require_existing_identity: bool,

    /// Path to the SPIFFE Workload API Unix socket (spiffe mode).
    #[arg(long = "server-spiffe-socket")]
    pub spiffe_socket: Option<PathBuf>,

    /// Expected SPIFFE ID for the access point's own SVID (spiffe mode).
    #[arg(long = "server-spiffe-id")]
    pub spiffe_server_id: Option<String>,
}

/// File name of the token-signing key an API-key hub provisions when
/// `--server-token-key` is absent (Self-Hosted-Fleet.md §3.3).
const DEFAULT_TOKEN_SIGNING_KEY_FILE: &str = "token-signing.key";

/// The token-signing key file a server given no `--server-token-key` uses, or
/// `None` when it has none: an API-key hub with no `AH_JWT_SECRET` uses
/// [`default_token_signing_key_path`], so its exchanged sessions are signed
/// with a key that survives restarts (Self-Hosted-Fleet.md §3.3); a server
/// with no API-key authentication gets no file. Shared with `ah daemon
/// serve`, the on-demand spawn, so that it signs as `ah server start
/// --no-access-point-loop` does.
fn implicit_token_signing_key_path() -> Result<Option<PathBuf>> {
    if crate::daemon::runtime::nonempty_env("AH_JWT_SECRET").is_some()
        || !crate::daemon::runtime::api_key_auth_configured_from_env()
    {
        return Ok(None);
    }
    default_token_signing_key_path().map(Some)
}

/// The token-signing key of a per-user daemon started with no identity
/// options (`ah daemon serve`, the on-demand spawn): the one `ah server start
/// --no-access-point-loop` loads with the same environment
/// ([`implicit_token_signing_key_path`], generated when absent).
pub(crate) async fn per_user_daemon_token_signing_key()
-> Result<Option<Arc<ah_rest_server::enrollment::persistent::TokenSigningKey>>> {
    load_token_signing_key_at(
        implicit_token_signing_key_path()?,
        ah_rest_server::enrollment::persistent::GenerationPolicy::GenerateIfAbsent,
    )
    .await
}

/// Load the token-signing key at `path` (generating it under `policy`), or
/// none when there is no `path`.
async fn load_token_signing_key_at(
    path: Option<PathBuf>,
    policy: ah_rest_server::enrollment::persistent::GenerationPolicy,
) -> Result<Option<Arc<ah_rest_server::enrollment::persistent::TokenSigningKey>>> {
    use ah_rest_server::enrollment::persistent::{MaterialOrigin, TokenSigningKey};

    let Some(path) = path else {
        return Ok(None);
    };
    let (key, origin) = tokio::task::spawn_blocking({
        let path = path.clone();
        move || TokenSigningKey::load_or_generate(&path, policy)
    })
    .await
    .context("join token-signing key loader")?
    .with_context(|| {
        format!(
            "token-signing key {} could not be loaded or generated; pass \
             --server-token-key <PATH> to use another file",
            path.display()
        )
    })?;
    if origin == MaterialOrigin::Generated {
        info!(path = %path.display(), "generated a persistent token-signing key (first start)");
    } else {
        info!(path = %path.display(), "loaded the persistent token-signing key");
    }
    Ok(Some(Arc::new(key)))
}

/// The default token-signing key path: [`DEFAULT_TOKEN_SIGNING_KEY_FILE`] in
/// the agent-harbor state directory, resolved by the same
/// `ah_domain_types::ah_state_base_dir` that places the state database
/// (State-Persistence.md). `$AH_HOME` is honoured, so a test or a relocated
/// hub keeps its key with its database.
fn default_token_signing_key_path() -> Result<PathBuf> {
    let base = ah_domain_types::ah_state_base_dir().context(
        "no agent-harbor state directory to hold the default token-signing key; set AH_HOME or \
         pass --server-token-key <PATH>",
    )?;
    Ok(base.join(DEFAULT_TOKEN_SIGNING_KEY_FILE))
}

#[derive(Debug, Clone, Args, Default)]
pub struct ExecutorPolicyArgs {
    /// DNS names permitted in executor certificates (can include wildcards).
    #[arg(long = "executor-san-dns", action = clap::ArgAction::Append)]
    pub san_dns: Vec<String>,

    /// URI SAN entries permitted in executor certificates (supports '*' suffix).
    #[arg(long = "executor-san-uri", action = clap::ArgAction::Append)]
    pub san_uris: Vec<String>,

    /// Convenience helper for SPIFFE IDs (appends '/*' automatically).
    #[arg(long = "executor-spiffe-prefix", action = clap::ArgAction::Append)]
    pub spiffe_prefixes: Vec<String>,
}

impl FleetServerIdentityArgs {
    /// Whether absent persistent identity material may be generated.
    fn generation_policy(&self) -> ah_rest_server::enrollment::persistent::GenerationPolicy {
        use ah_rest_server::enrollment::persistent::GenerationPolicy;
        if self.require_existing_identity {
            GenerationPolicy::RequireExisting
        } else {
            GenerationPolicy::GenerateIfAbsent
        }
    }

    fn default_executor_spiffe_pattern(&self) -> Option<String> {
        if self.mode != FleetServerIdentityMode::Spiffe {
            return None;
        }
        let server_id = self.spiffe_server_id.as_deref()?;
        derive_executor_spiffe_prefix(server_id)
    }
}

impl ExecutorPolicyArgs {
    fn build_peer_policy(&self, default_uri: Option<String>) -> PeerPolicy {
        let allowed_dns = self.san_dns.clone();
        let mut allowed_uris = self.san_uris.clone();

        for prefix in &self.spiffe_prefixes {
            if prefix.ends_with('*') {
                allowed_uris.push(prefix.clone());
            } else if prefix.ends_with('/') {
                allowed_uris.push(format!("{prefix}*"));
            } else {
                allowed_uris.push(format!("{prefix}/*"));
            }
        }

        if allowed_dns.is_empty() && allowed_uris.is_empty() {
            if let Some(default) = default_uri {
                allowed_uris.push(default);
            }
        }

        if allowed_dns.is_empty() && allowed_uris.is_empty() {
            PeerPolicy::WebPki
        } else {
            PeerPolicy::SanAllowlist {
                allowed_dns,
                allowed_uris,
            }
        }
    }
}

fn derive_executor_spiffe_prefix(server_id: &str) -> Option<String> {
    let rest = server_id.strip_prefix("spiffe://")?;
    let mut parts = rest.splitn(2, '/');
    let trust_domain = parts.next()?;
    Some(format!("spiffe://{trust_domain}/ah/executor/*"))
}

/// See [`AccessPointArgs::recording_upload_signer`].
pub type RecordingUploadSignerCell =
    Arc<std::sync::OnceLock<Option<ah_rest_server::recording_upload_auth::RecordingUploadTokens>>>;

#[derive(Debug, Clone, Args)]
pub struct AccessPointArgs {
    /// Unix-domain socket path to bind for ACP clients (default: platform path)
    #[arg(long = "acp-uds", alias = "acp-sock")]
    pub acp_uds: Option<PathBuf>,

    /// External ACP agent command (repeatable). Each value is parsed with shell-style splitting.
    #[arg(long = "acp-agent-cmd", value_name = "CMD", action = clap::ArgAction::Append)]
    pub acp_agent_cmd: Vec<String>,

    /// Auto-discover standard ACP agents (opencode-local, goose) when present on PATH.
    #[arg(
        long = "acp-standard-agents",
        default_value_t = true,
        action = clap::ArgAction::Set,
        value_name = "BOOL"
    )]
    pub acp_standard_agents: bool,

    /// The operator's account pin. Only `ah agent access-point` sets it
    /// ([`AgentAccessPointArgs::account`]); `ah server` has no `--account`
    /// (`specs/ACP.md` § "An operator's account pin").
    #[arg(skip)]
    pub account: Option<String>,

    // --- Fleet service flags (M11.1) ---
    /// Address to listen for fleet executor connections (e.g., "0.0.0.0:4433").
    /// When provided, enables fleet services alongside ACP.
    #[arg(long = "fleet-listen")]
    pub fleet_listen: Option<String>,

    /// Serve the hub's Prometheus metrics at `GET /metrics` on this address
    /// (e.g. "127.0.0.1:39031"), on a listener of its own. Off by default.
    /// The endpoint has no authentication and carries no credential or
    /// per-session label: bind it to loopback or to a network only the
    /// metrics collector reaches.
    #[arg(long = "metrics-listen", value_name = "ADDR:PORT")]
    pub metrics_listen: Option<std::net::SocketAddr>,

    /// Fleet name for this access point (used in inventory responses).
    #[arg(long = "fleet-name")]
    pub fleet_name: Option<String>,

    /// Path to fleet configuration file (YAML/JSON).
    /// Contains fleet follower definitions for inventory resolution.
    #[arg(long = "fleet-config")]
    pub fleet_config: Option<PathBuf>,

    /// Path to the SQLite database file used to persist fleet state
    /// (M8.d: executor feature inventory; M8.e: feature-set hashes and
    /// per-feature health updates).
    ///
    /// When omitted, the access point runs without a persistence
    /// backend: enrolled executors' advertised features are still
    /// validated in-memory for the lifetime of the connection but are
    /// not stored in the `executor_features` table, and the
    /// hash-mismatch / re-announce code paths are skipped. This keeps
    /// existing ACP-only deployments unaffected by M8.e.
    #[arg(long = "db-path")]
    pub db_path: Option<PathBuf>,

    /// Shared database URL used by a production executor-gateway pool.
    ///
    /// Unlike `--db-path`, this accepts PostgreSQL and can coordinate durable
    /// gateway ownership and commands across replicas. Also read from
    /// `AH_GATEWAY_DATABASE_URL`.
    ///
    /// On a hosted database it must authenticate as the dedicated
    /// executor-gateway login `ah_executor_gateway`, which `ah-migrate`
    /// creates (without a password; provision its credential out of band) and
    /// grants exactly the gateway's control plane
    /// (Durable-Execution-State-and-HA.md §4). The startup probe
    /// ([`ah_local_db::verify_executor_gateway_database`]) refuses any other
    /// login: the request role and the background workers hold none of it.
    #[arg(
        long = "db-url",
        env = "AH_GATEWAY_DATABASE_URL",
        conflicts_with = "db_path"
    )]
    pub db_url: Option<String>,

    // --- HTTP CONNECT tunnel flags ---
    /// Address to listen for HTTP CONNECT requests (e.g., "0.0.0.0:8443").
    /// Enables SSH tunneling to enrolled executors via HTTP CONNECT proxy.
    ///
    /// Clients can use this endpoint with standard SSH ProxyCommand:
    ///   ssh -o ProxyCommand="nc -X connect -x <addr> %h %p" executor-hostname
    #[arg(long = "fleet-connect-listen")]
    pub fleet_connect_listen: Option<String>,

    /// Bearer token required by HTTP CONNECT SSH tunnel clients.
    ///
    /// Prefer `--fleet-connect-token-file` or `AH_FLEET_CONNECT_TOKEN_FILE`
    /// so the secret is not exposed through shell history or process lists.
    #[arg(long = "fleet-connect-token", env = "AH_FLEET_CONNECT_TOKEN")]
    pub fleet_connect_token: Option<String>,

    /// File containing the bearer token required by HTTP CONNECT clients.
    ///
    /// Surrounding whitespace is trimmed before validation.
    #[arg(long = "fleet-connect-token-file", env = "AH_FLEET_CONNECT_TOKEN_FILE")]
    pub fleet_connect_token_file: Option<PathBuf>,

    /// Server identity configuration (dev/files/spiffe) for fleet QUIC endpoint.
    #[command(flatten)]
    pub fleet_identity: FleetServerIdentityArgs,

    /// Executor identity validation policy for incoming QUIC connections.
    #[command(flatten)]
    pub executor_policy: ExecutorPolicyArgs,

    /// Filesystem snapshot provider for workspace isolation.
    /// Use "disable" to skip workspace snapshotting (useful for tests).
    #[arg(long = "fs-snapshots", value_enum, default_value_t = FsSnapshotsType::Auto)]
    pub fs_snapshots: FsSnapshotsType,

    /// Default LLM provider URL for all spawned agents.
    /// When set, tasks without an explicit llmProvider will use this URL.
    /// Used in E2E tests to route all agents through the LlmMockServer.
    #[arg(long = "default-llm-provider-url")]
    pub default_llm_provider_url: Option<String>,

    /// Dump the OpenAPI specification to stdout and exit.
    ///
    /// Generates the OpenAPI 3.x JSON from the ah-rest-api-contract types
    /// and prints it to stdout. Useful for publishing the API spec to the
    /// public repository or for client code generation.
    #[arg(long = "dump-openapi")]
    pub dump_openapi: bool,

    // --- Unified-server REST flags (SC2: `ah server start` hosts the
    // REST/SSE service in the same process as the fleet QUIC service so
    // both anchor at the same in-process SVID CA). ---
    /// REST host. Honors `AH_REST_HOST`; defaults to `127.0.0.1`.
    #[arg(long = "rest-host", default_value = "127.0.0.1")]
    pub rest_host: IpAddr,

    /// REST port. Honors `AH_REST_PORT`; when unset, the unified
    /// server allocates the first free port starting at 3001.
    #[arg(long = "rest-port")]
    pub rest_port: Option<u16>,

    /// Serve the REST listener over HTTPS from `<DIR>/server-chain.crt` and
    /// `<DIR>/server.key` (the layout `ah server tls-internal` writes).
    /// Honors `AH_REST_TLS_DIR`. The files are re-read when their
    /// modification time changes. Specified in `specs/CLI/server.md`
    /// (M7, approved 2026-11-29 by operator, relayed by fm-mgr).
    #[arg(long = "rest-tls-dir", value_name = "DIR", env = "AH_REST_TLS_DIR")]
    pub rest_tls_dir: Option<PathBuf>,

    /// Allow a non-loopback `--rest-host` without TLS on a hub serving the
    /// bootstrap-token redemption (`AH_HUB_STATE_DIR` set); refused without
    /// this flag because the token and the owner key would cross the wire in
    /// the clear.
    #[arg(long = "rest-allow-plain-http")]
    pub rest_allow_plain_http: bool,

    /// Disable the REST listener. The process still binds the ACP UDS
    /// (and the fleet QUIC service when `--fleet-listen` is set). The
    /// daemon's legacy `webui.pid` shim is NOT written.
    ///
    /// This flag exists for test/dev configurations that only want the
    /// fleet listener; everyday `ah server start` invocations should
    /// leave it off so REST + fleet QUIC are reachable on the same
    /// process.
    #[arg(long = "no-rest", hide = true)]
    pub no_rest: bool,

    /// Skip the access-point ACP+fleet listener loops; run only the
    /// unified server (REST + control socket + recording aggregator +
    /// PID file + the daemon's ACP-bridge socket).
    ///
    /// SC2: the auto-daemonization spawn path (`webui`, `tui`, `acp`
    /// fallbacks) needs the daemon-style services but NOT the
    /// access-point ACP multi-agent listener (which requires
    /// `--acp-agent-cmd` or standard agents on PATH). Setting this
    /// flag makes `ah server start` behave the way the spawned daemon
    /// used to: REST + control + recording, nothing else.
    ///
    /// Hidden because end users always want the full surface; this is
    /// strictly an internal seam for the spawner.
    #[arg(long = "no-access-point-loop", hide = true)]
    pub no_access_point_loop: bool,

    /// Idle-shutdown timer in seconds of the per-user daemon
    /// (`--no-access-point-loop`), overriding `daemon.idle-timeout-secs`
    /// (matches `ah daemon serve --idle-timeout`; `0` disables idle
    /// shutdown). Ignored by the full server, which never idles out.
    /// Hidden — `ah acp --idle-timeout` and tests set it.
    #[arg(long = "idle-timeout", hide = true)]
    pub idle_timeout: Option<u64>,

    /// Upstream URL the daemon's ACP gateway forwards to when
    /// `--no-access-point-loop` is set (matches
    /// `ah daemon serve --remote-server`). Hidden — only the
    /// auto-daemonization spawner sets this.
    #[arg(long = "remote-server", hide = true)]
    pub remote_server: Option<String>,

    /// Internal: marks the process as a background server child spawned by
    /// the auto-daemonize path or hot upgrade.
    #[arg(long = "daemon-child", hide = true)]
    pub daemon_child: bool,

    /// Internal: set only by the per-user startup service (`ah server
    /// autostart`). The run-at-startup setting (`daemon.autostart`) is read
    /// first, and unless it is true the process exits 0 without starting a
    /// daemon (CLI/server.md § `ah server start`). On-demand spawns and
    /// hot-upgrade successors never pass it.
    #[arg(long = "at-startup", hide = true)]
    pub at_startup: bool,

    /// Override the PID file path (test/dev helper). When unset, the
    /// platform-specific default from `ah_server::paths` is used.
    #[arg(long = "pid-file", hide = true)]
    pub pid_file: Option<PathBuf>,

    /// Override the control socket path (test/dev helper). When unset,
    /// the platform-specific default is used.
    #[arg(long = "control-sock", hide = true)]
    pub control_sock: Option<PathBuf>,

    /// Override the legacy `webui.pid` shim path (test/dev helper).
    #[arg(long = "webui-pid-file", hide = true)]
    pub webui_pid_file: Option<PathBuf>,

    /// Disable the ACP IPC listener. When set the server does not bind
    /// `acp_sock` and the PID file's `acp_sock` field is left unset.
    #[arg(long = "no-acp", hide = true)]
    pub no_acp: bool,

    /// Override the recording aggregator's task-manager IPC path
    /// (test/dev helper).
    #[arg(long = "task-manager-sock", hide = true)]
    pub task_manager_sock: Option<PathBuf>,

    /// Disable the recording aggregator's task-manager UDS listener.
    #[arg(long = "no-recording", hide = true)]
    pub no_recording: bool,

    /// Override the recordings root directory (test/dev helper).
    #[arg(long = "recordings-dir", hide = true)]
    pub recordings_dir: Option<PathBuf>,

    /// Internal/test helper for server hot upgrades. When set, a live
    /// server recorded in this PID file is asked to drain and
    /// this process takes over the same advertised sockets after it exits.
    #[arg(long = "upgrade-from", hide = true)]
    pub upgrade_from: Option<PathBuf>,

    /// Target tokens-per-second value reported in the tray feed.
    #[arg(long = "target-tokens-per-sec", hide = true)]
    pub target_tokens_per_sec: Option<f64>,

    /// How long the Manager's event forks live (`[manager]` Section).
    #[command(flatten)]
    pub manager_forks: crate::manager_session_agent::ManagerForkFlags,

    /// The signer of enrolled executors' recording-upload tokens, resolved
    /// once ([`Self::recording_upload_tokens`]) and shared by this process's
    /// fleet gateway (which issues them) and REST stack (which verifies them).
    /// Shared across clones so both halves see the same per-process key.
    #[arg(skip)]
    pub recording_upload_signer: RecordingUploadSignerCell,

    /// The server `[llm-proxy]` section from the configuration `ah server`
    /// loaded (`ServerArgs::run`); `None` (the hidden `ah agent access-point`
    /// alias) loads it when the REST stack starts.
    #[arg(skip)]
    pub server_llm_proxy: Option<ah_rest_server::config::TomlLlmProxyConfig>,
}

/// `ah agent access-point`: the access point's flags, and the operator's
/// account pin, which only this command takes (`specs/ACP.md` § "An
/// operator's account pin", approved 2026-11-17). `ah server` and
/// `ah server start` take [`AccessPointArgs`] alone and so have no
/// `--account`: a server may start many sessions on different accounts.
#[derive(Debug, Clone, Args)]
pub struct AgentAccessPointArgs {
    /// The access point's own flags, shared with `ah server`.
    #[command(flatten)]
    pub access_point: AccessPointArgs,

    /// Pin every session's adapter to this stored account: its name or
    /// alias, or the `<agent>:<name>` label `ah accounts list` prints, as
    /// `ah agent start --account` takes it. Never falls back: a session whose
    /// adapter cannot run on it fails, and no other account is tried
    /// (`specs/ACP.md` § "An operator's account pin"). Default: the account is
    /// selected per session.
    #[arg(
        long = "account",
        value_name = "NAME",
        conflicts_with = "no_access_point_loop"
    )]
    pub account: Option<String>,
}

impl AgentAccessPointArgs {
    /// Run the access point with the pin, if one was given.
    pub async fn run(self) -> Result<()> {
        let mut access_point = self.access_point;
        access_point.account = self.account;
        access_point.run().await
    }
}

impl AccessPointArgs {
    fn executor_peer_policy(&self) -> PeerPolicy {
        let default_uri = self.fleet_identity.default_executor_spiffe_pattern();
        self.executor_policy.build_peer_policy(default_uri)
    }

    fn resolve_fleet_connect_token(&self) -> Result<String> {
        if self.fleet_connect_token.is_some() && self.fleet_connect_token_file.is_some() {
            bail!(
                "use only one of --fleet-connect-token or --fleet-connect-token-file for HTTP CONNECT authentication"
            );
        }

        let token = if let Some(path) = &self.fleet_connect_token_file {
            std::fs::read_to_string(path)
                .with_context(|| format!("read fleet CONNECT token file {}", path.display()))?
        } else if let Some(token) = &self.fleet_connect_token {
            token.clone()
        } else {
            bail!(
                "--fleet-connect-listen requires a bearer token via --fleet-connect-token-file, --fleet-connect-token, AH_FLEET_CONNECT_TOKEN_FILE, or AH_FLEET_CONNECT_TOKEN"
            );
        };

        let token = token.trim().to_string();
        if token.is_empty() {
            bail!("fleet CONNECT bearer token must not be empty");
        }
        Ok(token)
    }

    /// Run the dedicated production executor-gateway role.
    ///
    /// Production gateways are deliberately stricter than the workstation
    /// `server start` path: they require shared PostgreSQL state, a stable node
    /// id, and operator-managed TLS identity, and they never expose browser/API
    /// HTTP traffic.
    pub async fn run_executor_gateway(mut self) -> Result<()> {
        let database_url = self
            .db_url
            .as_deref()
            .context("ah server executor-gateway requires --db-url or AH_GATEWAY_DATABASE_URL")?;
        if !database_url.starts_with("postgres://") && !database_url.starts_with("postgresql://") {
            bail!("ah server executor-gateway requires a PostgreSQL --db-url");
        }
        self.fleet_listen
            .as_ref()
            .context("ah server executor-gateway requires --fleet-listen")?;
        let node_id = std::env::var("AH_NODE_ID")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .context("ah server executor-gateway requires a stable AH_NODE_ID")?;
        if matches!(self.fleet_identity.mode, FleetServerIdentityMode::Dev) {
            bail!(
                "ah server executor-gateway refuses --server-identity dev; configure files or spiffe identity"
            );
        }
        if matches!(self.fleet_identity.mode, FleetServerIdentityMode::Files)
            && (self.fleet_identity.server_cert.is_none()
                || self.fleet_identity.server_key.is_none()
                || self.fleet_identity.server_ca.is_none())
        {
            bail!(
                "ah server executor-gateway with files identity requires --server-cert, --server-key, and --server-ca"
            );
        }

        // Executors redeem their commands' credential references here, and
        // a durable command never carries a credential value, so a gateway
        // without the deployment's credential key could run no credentialed
        // command (Durable-Execution-State-and-HA.md §4).
        executor_credential_key_from_env()?.with_context(|| {
            format!(
                "ah server executor-gateway requires {} (the key every REST replica seals \
                 executor credential grants with)",
                ah_local_db::EXECUTOR_CREDENTIAL_KEY_ENV
            )
        })?;

        self.no_rest = true;
        self.no_access_point_loop = true;
        // A gateway pool shares the deployment's CA; a gateway that minted its
        // own because a path was mistyped would reject every executor.
        self.fleet_identity.require_existing_identity = true;
        info!(%node_id, "starting dedicated production executor-gateway role");
        self.run().await
    }

    async fn open_fleet_database(&self) -> Result<Option<Arc<Database>>> {
        // Single-owner PostgreSQL mode (`AH_HUB_POSTGRES_URL`): the fleet
        // service's durable state (`executor_gateways`, `issued_svids`, ...)
        // shares the hub's own database, as it shares `--db-path`'s file on the
        // SQLite hub, so one database holds the hub's state whichever backend
        // it is. The shared fleet-gateway URL is a different database for a
        // different deployment; the two are not combined.
        let hub_database = crate::daemon::hub_database::HubDatabase::from_process_env(
            self.db_path.clone().unwrap_or_else(ah_server::recorder::default_daemon_db_path),
        )
        .context("resolving the hub database")?;
        if hub_database.is_single_owner_postgres() {
            if self.db_url.is_some() {
                bail!(
                    "--db-url (the shared fleet-gateway database) cannot be combined with {} \
                     (the hub's own PostgreSQL database)",
                    crate::daemon::hub_database::HUB_POSTGRES_URL_ENV
                );
            }
            let db = hub_database.open().await.with_context(|| {
                format!(
                    "open the hub's single-owner PostgreSQL database {}",
                    hub_database.redacted_url()
                )
            })?;
            info!(
                database = %hub_database.redacted_url(),
                "Fleet state shares the hub's single-owner PostgreSQL database"
            );
            return Ok(Some(Arc::new(db)));
        }
        match (&self.db_url, &self.db_path) {
            (Some(url), None) => {
                let db = Database::connect_existing_postgres(url, &PoolConfig::default())
                    .await
                    .context("connect to already-migrated shared fleet database")?;
                ah_local_db::verify_executor_gateway_database(&db)
                    .await
                    .context("shared fleet database schema/permissions are not ready")?;
                info!(backend = ?db.backend(), "Shared fleet database opened");
                Ok(Some(Arc::new(db)))
            }
            (None, Some(path)) => {
                let url = format!("sqlite:{}", path.display());
                let db = Database::open(&url, &PoolConfig::default())
                    .await
                    .with_context(|| format!("open access-point database at {}", path.display()))?;
                info!(
                    db_path = %path.display(),
                    "Access-point database opened (local fleet persistence)"
                );
                Ok(Some(Arc::new(db)))
            }
            (None, None) => {
                info!("No fleet database supplied; durable fleet state is disabled");
                Ok(None)
            }
            (Some(_), Some(_)) => bail!("--db-url and --db-path are mutually exclusive"),
        }
    }

    pub async fn run(self) -> Result<()> {
        // Handle --dump-openapi: print OpenAPI spec and exit immediately
        if self.dump_openapi {
            let schema = ah_rest_api_contract::openapi_schema();
            let json = serde_json::to_string_pretty(&schema)
                .context("failed to serialize OpenAPI schema")?;
            #[allow(clippy::disallowed_methods)] // CLI flag intentionally prints to stdout
            {
                println!("{json}");
            }
            return Ok(());
        }

        // SC2: when the auto-daemonization spawner invokes us with
        // `--no-access-point-loop`, run ONLY the unified server
        // (REST + control socket + recording aggregator + ACP-bridge
        // socket + PID file). This is the spawn target used by the
        // legacy `ah daemon serve` flow now that auto-daemonization
        // routes through `ah server start`.
        if self.no_access_point_loop {
            if let Some(fleet_listen_addr) = self.fleet_listen.clone() {
                return self.run_daemon_mode_with_fleet(fleet_listen_addr).await;
            }
            // No shared in-process peer needs the CA in this mode —
            // pass `None` so the REST stack keeps its existing
            // fresh-CA-per-process default.
            let mut config =
                self.unified_server_config_for_daemon_mode(None, None, None, None).await?;
            // The per-user daemon: every listener it owns is one an in-place
            // exec passes, so it takes in-place hand-overs
            // (`crate::daemon::exec_in_place`).
            config.exec_in_place = true;
            // It reports its build at `GET /metrics` on its REST listener,
            // for a collector on the same host; a hub (with a fleet
            // listener, above) does not.
            config.build_info_component = Some("daemon");
            return crate::daemon::runtime::run_unified_server(config).await;
        }

        // SDS3 item 11: key `daemon.sqlite` before the fleet service below
        // opens it (`run_daemon_mode_with_fleet` says why).
        crate::daemon::runtime::key_daemon_database_before_opening().await?;
        let uds = self.acp_uds.clone().unwrap_or_else(default_uds_path);
        ensure_uds_parent(&uds)?;
        #[cfg(unix)]
        if uds.exists() {
            let _ = std::fs::remove_file(&uds);
        }

        // A malformed pin stops the server before it listens; whether the
        // account exists and serves the adapter's agent is decided by each
        // session's selection (`specs/ACP.md` § "An operator's account pin").
        if let Some(account) = &self.account {
            crate::agent::account_resolution::LaunchAccount::parse(account)
                .context("the access point's --account pin")?;
            info!(account = %account, "every access-point session is pinned to this account");
        }
        let commands = build_agent_commands(&self)?;
        let agents = build_agent_descriptors(commands).await?;

        debug!(?uds, agents = agents.len(), "access-point configured");

        let listener = IpcListener::bind(&uds)
            .with_context(|| format!("bind ACP access point at {}", uds.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&uds, std::fs::Permissions::from_mode(0o600));
        }
        info!("ACP access point listening on {}", uds.display());

        let agents = Arc::new(agents);
        let idx = Arc::new(Mutex::new(0usize));

        // Create session registry for multi-client session support
        let session_idle_timeout =
            timeout_from_env(SESSION_IDLE_TIMEOUT_ENV, DEFAULT_SESSION_IDLE_TIMEOUT);
        let registry = SessionRegistry::new(session_idle_timeout);
        info!(
            idle_timeout_secs = session_idle_timeout.as_secs(),
            "Session registry initialized"
        );

        // Create agent process pool for sharing agent processes across
        // sessions. Each adapter's group gets a watchdog, served by this very
        // executable, that retires it if this process is killed
        // (`specs/ACP.md` § "Adapter Process Lifetime").
        let adapter_idle_timeout =
            timeout_from_env(ADAPTER_IDLE_TIMEOUT_ENV, DEFAULT_ADAPTER_IDLE_TIMEOUT);
        #[cfg(unix)]
        let group_watchdog = Some(
            ah_proc_contain::command_supervisor::executable()
                .context("locate this executable to serve the adapters' group watchdogs")?,
        );
        #[cfg(not(unix))]
        let group_watchdog = None;
        let agent_pool =
            AgentProcessPool::new(adapter_idle_timeout, group_watchdog, self.account.clone());
        info!(
            idle_timeout_secs = adapter_idle_timeout.as_secs(),
            "Agent process pool initialized"
        );
        // Every adapter is retired however the access point stops below.
        let adapters_to_retire = agent_pool.clone();

        // Spawn cleanup task for stale sessions
        let registry_cleanup = registry.clone();
        tokio::spawn(async move {
            cleanup_stale_sessions(registry_cleanup).await;
        });

        // If fleet services are enabled, start them concurrently with ACP
        if let Some(fleet_listen_addr) = &self.fleet_listen {
            info!(
                fleet_listen = %fleet_listen_addr,
                fleet_name = ?self.fleet_name,
                fleet_config = ?self.fleet_config,
                fleet_connect_listen = ?self.fleet_connect_listen,
                "Fleet services enabled"
            );

            // SC2: construct the shared in-process SVID CA before either
            // the REST stack or the fleet QUIC service start. Both will
            // receive a clone of this Arc so any leaf SVID handed out
            // through `POST /api/v1/executors/enroll` chains back to a
            // CA the fleet QUIC verifier trusts.
            //
            // Self-Hosted-Fleet M3: when the operator passes
            // `--server-ca-cert` + `--server-ca-key` (any identity mode),
            // the CA is the persistent one at those paths — generated on
            // first start — instead of a fresh self-signed CA per process,
            // so enrollments survive restarts.
            let shared_svid_issuer = std::sync::Arc::new(
                self.build_shared_svid_issuer().await.context("construct shared SvidIssuer")?,
            );

            // SC3 / LR4: construct the ExecutorPresenceRegistry once and
            // share it across (a) the REST stack via `UnifiedServerConfig`
            // so the `/vm-sessions/launch` handler polls it, and (b) the
            // fleet-side `handle_executor_connection` so an in-VM
            // daemon's `Hello` registers a row the REST handler sees.
            let shared_executor_presence = std::sync::Arc::new(
                ah_rest_server::executor_presence::ExecutorPresenceRegistry::new(
                    ah_rest_server::executor_presence::PresenceConfig::production(),
                ),
            );

            // SC22 D1: construct the `StaticExecutorRouter` here so the
            // SAME instance is shared between the REST stack (via
            // `UnifiedServerConfig::executor_session_router`) and the
            // fleet QUIC accept loop's `handle_executor_connection`.
            // Without the shared instance, the disconnect-side
            // `forget_routes_for_executor` would mutate a router the
            // REST handlers never consult and stale session routes
            // would survive an executor tear-down.
            let shared_executor_router =
                std::sync::Arc::new(ah_rest_server::executor_routing::StaticExecutorRouter::new());

            // One assignment host registry, shared between the REST stack and
            // the fleet accept loop — same reason as the two above. A connected
            // executor has to become visible to the code resolving
            // `fleet.requiredHosts`; two instances would register it where
            // nothing reads, which is the defect this closes.
            let shared_host_registry =
                std::sync::Arc::new(ah_rest_server::fleet_assignment::DynamicHostRegistry::new());

            // Load fleet configuration if provided
            let fleet_config = self.load_fleet_config()?;
            let fleet_name = self.fleet_name.clone().unwrap_or_else(|| "default".to_string());

            // Create fleet inventory from configuration
            let inventory = inventory_snapshot(&fleet_name, &fleet_config);
            info!(
                fleet = %inventory.fleet,
                host_count = inventory.hosts.len(),
                "Fleet inventory initialized"
            );

            // Share inventory for fleet service handlers
            let fleet_inventory = Arc::new(RwLock::new(inventory));

            // Create executor registry for tracking enrolled executors
            // This is shared between the fleet service (for enrollment) and
            // the HTTP CONNECT service (for tunnel routing)
            let executor_registry = ExecutorRegistry::new();

            // Spawn a background task to periodically prune disconnected executors
            let registry_for_cleanup = executor_registry.clone();
            tokio::spawn(async move {
                let cleanup_interval = Duration::from_secs(30);
                loop {
                    tokio::time::sleep(cleanup_interval).await;
                    registry_for_cleanup.prune_disconnected().await;
                }
            });

            // The unified runtime stops in order on SIGTERM and SIGINT; a
            // hang-up stops it the same way (`specs/ACP.md` § "Adapter
            // Process Lifetime").
            #[cfg(unix)]
            forward_hangup_as_terminate();
            // The adapters are retired as soon as a stop is requested, while
            // the unified runtime drains, so their retirement overlaps the
            // drain instead of following it; whatever ends the runtime, they
            // are retired again (a no-op once done) before this returns.
            {
                let pool = adapters_to_retire.clone();
                tokio::spawn(async move {
                    let signal = termination_requested().await;
                    info!(
                        signal,
                        "server told to stop; retiring the access point's adapters"
                    );
                    retire_adapters_on_stop(&pool).await;
                });
            }

            // Run ACP and fleet services concurrently
            let acp_future = self.run_acp_loop(listener, agents, idx, registry, agent_pool);
            let server_tls = self
                .build_server_tls(
                    Some(shared_svid_issuer.clone()),
                    Some(fleet_listen_addr.as_str()),
                )
                .await?;

            // SC2: build the unified-server config and spawn the REST
            // listener (plus control socket + recording aggregator + PID
            // file) alongside the ACP and fleet services. Honors
            // `--no-rest` (the resulting config skips the REST bind +
            // legacy `webui.pid` shim but still publishes the PID file).
            let mut unified_config = self
                .unified_server_config(
                    Some(shared_svid_issuer.clone()),
                    Some(shared_executor_presence.clone()),
                    Some(shared_executor_router.clone()),
                    Some(shared_host_registry.clone()),
                )
                .await?;
            unified_config.fleet_server_leaf = server_tls.leaf.clone();
            let pid_file_path = unified_config.pid_file_path.clone();
            // The fleet listener adds its endpoint to the PID file the unified
            // server writes at the end of its startup; it waits for this notice.
            let (pid_file_written_tx, pid_file_written) = tokio::sync::watch::channel(false);
            unified_config.pid_file_written = Some(pid_file_written_tx);
            let unified_future = crate::daemon::runtime::run_unified_server(unified_config);

            // Open either the local SQLite developer store or the shared
            // PostgreSQL production store used by a gateway pool.
            let database = self.open_fleet_database().await?;

            let fleet_endpoint = FleetEndpointHandle::default();

            let fleet_future = self.run_fleet_service(
                fleet_listen_addr.clone(),
                fleet_inventory.clone(),
                executor_registry.clone(),
                shared_executor_presence.clone(),
                server_tls,
                database.clone(),
                Some(shared_executor_router.clone()),
                Some(shared_host_registry.clone()),
                pid_file_path,
                pid_file_written,
                fleet_endpoint.clone(),
            );

            // Optionally start HTTP CONNECT service for SSH tunneling
            let result = if let Some(connect_addr) = &self.fleet_connect_listen {
                let connect_auth_token = self.resolve_fleet_connect_token()?;
                let connect_future = self.run_http_connect_service(
                    connect_addr.clone(),
                    executor_registry.clone(),
                    Arc::<str>::from(connect_auth_token),
                );

                // Run all four services concurrently
                tokio::select! {
                    result = acp_future => {
                        error!("ACP service terminated unexpectedly");
                        result
                    }
                    result = fleet_future => {
                        error!("Fleet service terminated unexpectedly");
                        result
                    }
                    result = connect_future => {
                        error!("HTTP CONNECT service terminated unexpectedly");
                        result
                    }
                    result = unified_future => log_unified_runtime_exit(result),
                }
            } else {
                // Use tokio::select! to run all three services concurrently.
                // Either service failing will cause the access point to shut down.
                tokio::select! {
                    result = acp_future => {
                        error!("ACP service terminated unexpectedly");
                        result
                    }
                    result = fleet_future => {
                        error!("Fleet service terminated unexpectedly");
                        result
                    }
                    result = unified_future => log_unified_runtime_exit(result),
                }
            };
            fleet_endpoint.close_gracefully(FLEET_SHUTDOWN_DRAIN_TIMEOUT).await;
            retire_adapters_on_stop(&adapters_to_retire).await;
            result
        } else {
            // ACP-only mode (backward compatible). A termination signal stops
            // it in order: the adapters are retired and their projections
            // released before the process exits (status 0).
            let result = tokio::select! {
                result = self.run_acp_loop(listener, agents, idx, registry, agent_pool) => result,
                signal = termination_requested() => {
                    info!(signal, "access point told to stop; retiring its adapters");
                    Ok(())
                }
            };
            retire_adapters_on_stop(&adapters_to_retire).await;
            // Re-import what the adapters refreshed and remove the
            // projection homes made for them (`specs/ACP.md`
            // § "Credentials"); a home left behind is reclaimed later.
            crate::agent::launch_credentials::release_adapter_projections().await;
            result
        }
    }

    /// Build the [`crate::daemon::runtime::UnifiedServerConfig`] for
    /// this access-point invocation.
    ///
    /// SC2: when `ah server start` runs the access-point, it also
    /// hosts the REST/SSE listener (the "unified server") in the same
    /// process. This helper translates the access-point's REST flags +
    /// the inherited daemon defaults into a `UnifiedServerConfig` and
    /// disables the daemon's own ACP gateway socket (the access-point
    /// already binds an ACP UDS at `--acp-uds`, which serves a
    /// different protocol — multi-agent prefix routing — than the
    /// daemon's ACP-bridge socket).
    ///
    /// The `shared_svid_issuer` parameter, when `Some`, is injected
    /// into the REST stack's `EnrollmentService` so leaf SVIDs handed
    /// out via `POST /api/v1/executors/enroll` chain to the same
    /// in-process CA the fleet QUIC service will validate executor
    /// SVIDs against.
    async fn unified_server_config(
        &self,
        shared_svid_issuer: Option<std::sync::Arc<ah_rest_server::enrollment::svid::SvidIssuer>>,
        shared_executor_presence: Option<
            std::sync::Arc<ah_rest_server::executor_presence::ExecutorPresenceRegistry>,
        >,
        shared_executor_router: Option<
            std::sync::Arc<ah_rest_server::executor_routing::StaticExecutorRouter>,
        >,
        shared_host_registry: Option<
            std::sync::Arc<ah_rest_server::fleet_assignment::DynamicHostRegistry>,
        >,
    ) -> Result<crate::daemon::runtime::UnifiedServerConfig> {
        use crate::daemon::{resolve_control_socket_path, resolve_pid_file_path};

        let pid_file_path = resolve_pid_file_path(self.pid_file.as_deref());
        let control_sock_path = resolve_control_socket_path(self.control_sock.as_deref());
        let task_manager_sock_path = if self.no_recording {
            None
        } else {
            Some(
                self.task_manager_sock
                    .clone()
                    .unwrap_or_else(ah_core::task_manager_wire::task_manager_socket_path),
            )
        };

        // Honor `AH_REST_HOST` / `AH_REST_PORT` to match the
        // `ah daemon serve` resolution order. The clap default for
        // `rest_host` is `127.0.0.1`; without the env var we keep it
        // as-is.
        let rest_host = if let Ok(s) = std::env::var("AH_REST_HOST") {
            s.parse::<IpAddr>()
                .with_context(|| format!("invalid AH_REST_HOST value: {s}"))?
        } else {
            self.rest_host
        };
        let rest_port_pref = if let Ok(s) = std::env::var("AH_REST_PORT") {
            s.parse::<u16>().ok()
        } else {
            self.rest_port
        };

        let target_tokens_per_sec = self.target_tokens_per_sec.unwrap_or_else(|| {
            std::env::var("AH_TARGET_TOKENS_PER_SEC")
                .ok()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0)
        });

        let token_signing_key = self.load_token_signing_key().await?;
        let recording_upload_tokens = self.recording_upload_tokens(token_signing_key.as_deref());
        Ok(crate::daemon::runtime::UnifiedServerConfig {
            pid_file_path,
            startup_service: self.at_startup,
            control_sock_path,
            // The access-point ACP UDS (`--acp-uds`) is bound separately
            // by `AccessPointArgs::run`; the daemon's ACP-bridge socket
            // is intentionally disabled here to avoid double-binding.
            acp_sock_path: None,
            task_manager_sock_path,
            rest_host,
            rest_port_pref,
            no_rest: self.no_rest,
            rest_tls_dir: self.rest_tls_dir.clone().filter(|dir| !dir.as_os_str().is_empty()),
            rest_allow_plain_http: self.rest_allow_plain_http,
            webui_pid_file: self.webui_pid_file.clone(),
            recordings_dir: self.recordings_dir.clone(),
            remote_server: self.remote_server.clone(),
            target_tokens_per_sec,
            manager_forks: self.manager_forks.clone(),
            idle_shutdown: self.idle_shutdown_policy(),
            upgrade_from: self.upgrade_from.clone(),
            svid_issuer: shared_svid_issuer,
            executor_presence: shared_executor_presence,
            host_registry: shared_host_registry,
            executor_session_router: shared_executor_router,
            token_signing_key,
            recording_upload_tokens,
            // `ah server start` is a server: it never runs the account limits
            // refresh scheduler (AL10, spec § Refresh scheduler).
            account_limits_scheduler: false,
            llm_proxy: self.server_llm_proxy.clone(),
            // Set by the caller once the fleet listener's TLS is built.
            fleet_server_leaf: Default::default(),
            // Set by the caller that runs a fleet listener beside it.
            pid_file_written: None,
            // Set by the per-user daemon mode only (no fleet listener).
            exec_in_place: false,
            metrics_listen: self.metrics_listen,
            build_info_component: None,
        })
    }

    /// Whether this daemon-mode invocation (`--no-access-point-loop`) is the
    /// per-user **device daemon**, which runs the account limits refresh
    /// scheduler (AL10, `specs/Account-Limits-Dashboard.md` § Refresh
    /// scheduler), rather than a hosted server role that reuses daemon mode.
    ///
    /// Daemon mode is shared by the auto-daemonization spawn targets (the
    /// workstation daemon, with or without the VM-session fleet listener, and
    /// the hot-upgrade successor) and by two server roles:
    ///
    /// * the OSS fleet hub (`nix/nixos-modules/ah-fleet-hub.nix`), which
    ///   passes a durable `--db-path` and a durable fleet identity
    ///   (`--server-ca-cert`, `--server-token-key`);
    /// * `ah server executor-gateway`, which sets `--no-rest`, a PostgreSQL
    ///   `--db-url` and an operator-managed identity.
    ///
    /// No auto-daemonization spawner passes any of those, so each marks a
    /// server: a server never runs the scheduler, because it would poll the
    /// accounts a second time and usually holds no account credentials.
    fn is_device_daemon(&self) -> bool {
        let identity = &self.fleet_identity;
        self.db_url.is_none()
            && self.db_path.is_none()
            && !self.no_rest
            && identity.mode == FleetServerIdentityMode::Dev
            && identity.server_ca_cert.is_none()
            && identity.server_token_key.is_none()
    }

    /// Build a [`crate::daemon::runtime::UnifiedServerConfig`] for the
    /// "daemon-mode" invocation (`--no-access-point-loop`).
    ///
    /// This mode matches what `ah daemon serve` used to do: REST +
    /// control socket + recording aggregator + the daemon's own
    /// ACP-bridge socket (forwarded to `--remote-server` when set, or
    /// to the inline ACP gateway otherwise). The access-point ACP
    /// multi-agent listener and the fleet QUIC service are NOT bound.
    async fn unified_server_config_for_daemon_mode(
        &self,
        shared_svid_issuer: Option<std::sync::Arc<ah_rest_server::enrollment::svid::SvidIssuer>>,
        shared_executor_presence: Option<
            std::sync::Arc<ah_rest_server::executor_presence::ExecutorPresenceRegistry>,
        >,
        shared_executor_router: Option<
            std::sync::Arc<ah_rest_server::executor_routing::StaticExecutorRouter>,
        >,
        shared_host_registry: Option<
            std::sync::Arc<ah_rest_server::fleet_assignment::DynamicHostRegistry>,
        >,
    ) -> Result<crate::daemon::runtime::UnifiedServerConfig> {
        use crate::daemon::{resolve_control_socket_path, resolve_pid_file_path};

        let pid_file_path = resolve_pid_file_path(self.pid_file.as_deref());
        let control_sock_path = resolve_control_socket_path(self.control_sock.as_deref());
        let task_manager_sock_path = if self.no_recording {
            None
        } else {
            Some(
                self.task_manager_sock
                    .clone()
                    .unwrap_or_else(ah_core::task_manager_wire::task_manager_socket_path),
            )
        };
        // In daemon-mode we DO bind the daemon's own ACP-bridge socket
        // — that is what `ah daemon serve` always did, and consumers
        // of the legacy auto-daemonization path expect it to be
        // present. `--acp-uds` is otherwise unused in daemon-mode, so
        // honor it here as the daemon ACP bridge socket override.
        let acp_sock_path = if self.no_acp {
            None
        } else {
            Some(self.acp_uds.clone().unwrap_or_else(ah_acp_bridge::default_uds_path))
        };

        let rest_host = if let Ok(s) = std::env::var("AH_REST_HOST") {
            s.parse::<IpAddr>()
                .with_context(|| format!("invalid AH_REST_HOST value: {s}"))?
        } else {
            self.rest_host
        };
        let rest_port_pref = if let Ok(s) = std::env::var("AH_REST_PORT") {
            s.parse::<u16>().ok()
        } else {
            self.rest_port
        };
        let target_tokens_per_sec = self.target_tokens_per_sec.unwrap_or_else(|| {
            std::env::var("AH_TARGET_TOKENS_PER_SEC")
                .ok()
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0)
        });

        let token_signing_key = self.load_token_signing_key().await?;
        let recording_upload_tokens = self.recording_upload_tokens(token_signing_key.as_deref());
        Ok(crate::daemon::runtime::UnifiedServerConfig {
            pid_file_path,
            startup_service: self.at_startup,
            control_sock_path,
            acp_sock_path,
            task_manager_sock_path,
            rest_host,
            rest_port_pref,
            no_rest: self.no_rest,
            rest_tls_dir: self.rest_tls_dir.clone().filter(|dir| !dir.as_os_str().is_empty()),
            rest_allow_plain_http: self.rest_allow_plain_http,
            webui_pid_file: self.webui_pid_file.clone(),
            recordings_dir: self.recordings_dir.clone(),
            remote_server: self.remote_server.clone(),
            target_tokens_per_sec,
            manager_forks: self.manager_forks.clone(),
            idle_shutdown: self.idle_shutdown_policy(),
            upgrade_from: self.upgrade_from.clone(),
            svid_issuer: shared_svid_issuer,
            executor_presence: shared_executor_presence,
            host_registry: shared_host_registry,
            executor_session_router: shared_executor_router,
            token_signing_key,
            recording_upload_tokens,
            // The auto-daemonization spawn target is the device daemon: it
            // runs the account limits refresh scheduler (AL10). The server
            // roles that reuse daemon mode do not.
            account_limits_scheduler: self.is_device_daemon(),
            llm_proxy: self.server_llm_proxy.clone(),
            // Set by the caller once the fleet listener's TLS is built.
            fleet_server_leaf: Default::default(),
            // Set by the caller that runs a fleet listener beside it.
            pid_file_written: None,
            // Set by the per-user daemon mode only (no fleet listener).
            exec_in_place: false,
            metrics_listen: self.metrics_listen,
            build_info_component: None,
        })
    }

    /// Run daemon-mode services plus the fleet QUIC listener.
    ///
    /// `--no-access-point-loop` normally means "REST/control/recording
    /// only". VM/devcontainer session launch also needs the fleet QUIC
    /// endpoint so in-guest executors can enroll. This helper keeps the
    /// ACP multi-agent loop disabled while sharing the same SVID issuer,
    /// executor-presence registry, and executor router between REST and
    /// fleet.
    async fn run_daemon_mode_with_fleet(&self, fleet_listen_addr: String) -> Result<()> {
        // SDS3 item 11: key `daemon.sqlite` before anything here opens it —
        // the fleet service's database below is `--db-path`'s file on a SQLite
        // hub — so the unified server's start-time conversion does not find it
        // held by this very process.
        crate::daemon::runtime::key_daemon_database_before_opening().await?;
        info!(
            fleet_listen = %fleet_listen_addr,
            fleet_name = ?self.fleet_name,
            fleet_config = ?self.fleet_config,
            fleet_connect_listen = ?self.fleet_connect_listen,
            "Daemon-mode fleet services enabled"
        );

        let shared_svid_issuer = std::sync::Arc::new(
            self.build_shared_svid_issuer().await.context("construct shared SvidIssuer")?,
        );
        let shared_executor_presence = std::sync::Arc::new(
            ah_rest_server::executor_presence::ExecutorPresenceRegistry::new(
                ah_rest_server::executor_presence::PresenceConfig::production(),
            ),
        );
        let shared_executor_router =
            std::sync::Arc::new(ah_rest_server::executor_routing::StaticExecutorRouter::new());
        // Shared with the REST stack so a connected executor becomes an
        // assignable host (see the same construction in the non-daemon path).
        let shared_host_registry =
            std::sync::Arc::new(ah_rest_server::fleet_assignment::DynamicHostRegistry::new());

        let fleet_config = self.load_fleet_config()?;
        let fleet_name = self.fleet_name.clone().unwrap_or_else(|| "default".to_string());
        let inventory = inventory_snapshot(&fleet_name, &fleet_config);
        info!(
            fleet = %inventory.fleet,
            host_count = inventory.hosts.len(),
            "Daemon-mode fleet inventory initialized"
        );
        let fleet_inventory = Arc::new(RwLock::new(inventory));
        let executor_registry = ExecutorRegistry::new();

        let registry_for_cleanup = executor_registry.clone();
        tokio::spawn(async move {
            let cleanup_interval = Duration::from_secs(30);
            loop {
                tokio::time::sleep(cleanup_interval).await;
                registry_for_cleanup.prune_disconnected().await;
            }
        });

        let server_tls = self
            .build_server_tls(
                Some(shared_svid_issuer.clone()),
                Some(fleet_listen_addr.as_str()),
            )
            .await?;
        let mut unified_config = self
            .unified_server_config_for_daemon_mode(
                Some(shared_svid_issuer.clone()),
                Some(shared_executor_presence.clone()),
                Some(shared_executor_router.clone()),
                Some(shared_host_registry.clone()),
            )
            .await?;
        unified_config.fleet_server_leaf = server_tls.leaf.clone();
        let pid_file_path = unified_config.pid_file_path.clone();
        // See `run`: the fleet listener waits for the PID-file notice.
        let (pid_file_written_tx, pid_file_written) = tokio::sync::watch::channel(false);
        unified_config.pid_file_written = Some(pid_file_written_tx);
        let unified_future = crate::daemon::runtime::run_unified_server(unified_config);

        let database = self.open_fleet_database().await?;

        let fleet_endpoint = FleetEndpointHandle::default();

        let fleet_future = self.run_fleet_service(
            fleet_listen_addr,
            fleet_inventory,
            executor_registry.clone(),
            shared_executor_presence,
            server_tls,
            database,
            Some(shared_executor_router),
            Some(shared_host_registry),
            pid_file_path,
            pid_file_written,
            fleet_endpoint.clone(),
        );

        let result = if let Some(connect_addr) = &self.fleet_connect_listen {
            let connect_auth_token = self.resolve_fleet_connect_token()?;
            let connect_future = self.run_http_connect_service(
                connect_addr.clone(),
                executor_registry,
                Arc::<str>::from(connect_auth_token),
            );

            tokio::select! {
                result = fleet_future => {
                    error!("Fleet service terminated unexpectedly");
                    result
                }
                result = connect_future => {
                    error!("HTTP CONNECT service terminated unexpectedly");
                    result
                }
                result = unified_future => log_unified_runtime_exit(result),
            }
        } else {
            tokio::select! {
                result = fleet_future => {
                    error!("Fleet service terminated unexpectedly");
                    result
                }
                result = unified_future => log_unified_runtime_exit(result),
            }
        };
        // Self-Hosted-Fleet M3: an orderly stop (the unified runtime returns
        // after SIGTERM/SIGINT) tells every connected executor, so it
        // reconnects as soon as a hub is back instead of after its idle timeout.
        fleet_endpoint.close_gracefully(FLEET_SHUTDOWN_DRAIN_TIMEOUT).await;
        result
    }

    /// Run the ACP IPC listener loop
    async fn run_acp_loop(
        &self,
        mut listener: IpcListener,
        agents: Arc<Vec<AgentDescriptor>>,
        idx: Arc<Mutex<usize>>,
        registry: SessionRegistry,
        agent_pool: AgentProcessPool,
    ) -> Result<()> {
        let fs_snapshots = self.fs_snapshots;
        loop {
            let stream = listener.accept().await?;
            let cmds = agents.clone();
            let idx = idx.clone();
            let registry = registry.clone();
            let pool = agent_pool.clone();
            tokio::spawn(async move {
                debug!("accepted ACP client connection");
                if let Err(err) =
                    handle_connection(stream, cmds, idx, registry, pool, fs_snapshots).await
                {
                    warn!(?err, "access-point connection closed with error");
                }
            });
        }
    }

    /// Load fleet configuration from the provided config file path
    fn load_fleet_config(&self) -> Result<Vec<FleetFollowers>> {
        match &self.fleet_config {
            Some(config_path) => {
                let content = std::fs::read_to_string(config_path)
                    .with_context(|| format!("read fleet config from {}", config_path.display()))?;

                // Try YAML first (which is a superset of JSON)
                let config: serde_json::Value =
                    serde_yaml::from_str(&content).with_context(|| {
                        format!("parse fleet config from {}", config_path.display())
                    })?;

                // Extract fleet-followers array from config
                let followers =
                    config.get("fleet-followers").cloned().unwrap_or_else(|| serde_json::json!([]));

                serde_json::from_value(followers).context("deserialize fleet-followers from config")
            }
            None => {
                // No config file provided, return empty configuration
                // This will cause inventory_snapshot to use default fallback behavior
                Ok(Vec::new())
            }
        }
    }

    /// Run the fleet service for executor enrollment and inventory queries.
    ///
    /// This method implements the QUIC listener for fleet executor connections (M11.1).
    /// It provides:
    /// - QUIC server endpoint for executor connections
    /// - Executor enrollment via Hello/HelloAck protocol
    /// - Connection tracking via ExecutorRegistry
    /// - Fleet inventory exposure via shared state
    ///
    /// # Protocol Flow
    ///
    /// 1. Executor connects via QUIC (TLS handshake)
    /// 2. Executor opens control stream and sends Hello message
    /// 3. Access point validates Hello (org_id, capabilities)
    /// 4. Access point sends HelloAck and adds executor to registry
    /// 5. Executor sends periodic Heartbeat messages
    /// 6. On disconnect, executor is removed from registry
    ///
    /// # Security
    ///
    /// For development, this uses self-signed certificates. Production deployments
    /// should use proper CA-signed certificates with mTLS to validate executor
    /// identity via SPIFFE certificates.
    #[allow(clippy::too_many_arguments)]
    async fn run_fleet_service(
        &self,
        listen_addr: String,
        fleet_inventory: Arc<RwLock<FleetInventory>>,
        executor_registry: ExecutorRegistry,
        executor_presence: Arc<ah_rest_server::executor_presence::ExecutorPresenceRegistry>,
        server_tls: FleetServerTls,
        database: Option<Arc<Database>>,
        // SC22 D1: the static router shared with the REST stack so
        // disconnects can drop matching session_id → executor_id
        // routes. `None` is accepted (legacy callers) but production
        // wiring always passes `Some` for SC9-era environments.
        executor_router: Option<Arc<ah_rest_server::executor_routing::StaticExecutorRouter>>,
        // The fleet-assignment host registry. An executor that has claimed its
        // gateway is a machine a task can be placed on, and until it is registered
        // here `fleet.required_hosts` cannot name it: assignment reads this
        // registry and nothing else. `None` is accepted for callers with no REST
        // stack (tests, legacy wiring).
        host_registry: Option<Arc<ah_rest_server::fleet_assignment::DynamicHostRegistry>>,
        pid_file_path: PathBuf,
        // Turns `true` once the unified server of this process has written the
        // PID file this listener adds its endpoint to.
        pid_file_written: tokio::sync::watch::Receiver<bool>,
        // Receives the bound endpoint so an orderly shutdown can close the
        // executors' connections ([`FleetEndpointHandle`]).
        endpoint_handle: FleetEndpointHandle,
    ) -> Result<()> {
        // Log the fleet inventory on startup
        let org_id = {
            let inventory = fleet_inventory.read().await;
            debug!(
                fleet = %inventory.fleet,
                hosts = ?inventory.hosts.iter().map(|h| &h.name).collect::<Vec<_>>(),
                org_id = %inventory.org_id,
                "Fleet inventory available"
            );
            inventory.org_id.clone()
        };

        // Parse the listen address
        let parsed_addr: SocketAddr = listen_addr
            .parse()
            .with_context(|| format!("parse fleet listen address: {}", listen_addr))?;

        let FleetServerTls {
            server_config,
            rotator,
            leaf: _,
        } = server_tls;

        // Create QUIC server endpoint. With a persistent hub key, the endpoint's
        // stateless-reset key is derived from it (Self-Hosted-Fleet M3), so a
        // restarted hub can tell executors their old connection is gone and
        // they reconnect at once instead of after the QUIC idle timeout.
        let hub_key = self.load_token_signing_key().await?;
        // Self-Hosted-Fleet M5: the gateway issues enrolled executors their
        // recording-upload tokens with the signer the in-process REST stack
        // verifies them with ([`Self::recording_upload_tokens`]).
        let recording_upload_tokens = self.recording_upload_tokens(hub_key.as_deref());
        let endpoint = match hub_key {
            Some(hub_key) => {
                let socket = std::net::UdpSocket::bind(parsed_addr)
                    .with_context(|| format!("bind QUIC endpoint at {}", listen_addr))?;
                let runtime =
                    quinn::default_runtime().context("no async runtime for the QUIC endpoint")?;
                let mut endpoint_config = quinn::EndpointConfig::new(Arc::new(
                    StatelessResetKey::new(&hub_key.quic_stateless_reset_key()),
                ));
                // quinn's default CID generator validates incoming CIDs with a
                // per-process key, so a restarted endpoint would silently drop the
                // old connection's packets instead of resetting them.
                endpoint_config.cid_generator(|| Box::new(UnvalidatedCidGenerator));
                Endpoint::new(endpoint_config, Some(server_config), socket, runtime)
                    .with_context(|| format!("start QUIC endpoint at {}", listen_addr))?
            }
            None => Endpoint::server(server_config, parsed_addr)
                .with_context(|| format!("bind QUIC endpoint at {}", listen_addr))?,
        };

        if let Some(rotator) = rotator {
            rotator.spawn(endpoint.clone());
        }
        endpoint_handle.publish(&endpoint);

        let local_addr = endpoint.local_addr()?;
        info!(
            listen_addr = %local_addr,
            "Fleet QUIC service listening"
        );
        Self::publish_fleet_endpoint_once_pid_file_written(
            &pid_file_path,
            local_addr,
            pid_file_written,
        )
        .await?;

        // Every gateway runs the leaderless durable command worker. It only
        // claims commands for executor connections present in this replica's
        // registry, and those connections are published only after the fenced
        // gateway-ownership claim succeeds.
        if let Some(db) = database.as_deref() {
            let node_id = gateway_node_id();
            // Registered while the clients that waited for this start
            // arrive: a busy database is waited out (retried with backoff,
            // logged), never a reason to exit; another error still is.
            ah_local_db::ServerNodeStore::new(db.pool())
                .register_retrying_while_busy(
                    &node_id,
                    env!("CARGO_PKG_VERSION"),
                    // FHA-M9 (G2): on a hub replica, every registration of the
                    // node records its internal URL, which peers forward to.
                    &ah_domain_types::replica_ids::node_endpoint(&local_addr.to_string()),
                    ah_local_db::BusyBackoff::default(),
                )
                .await
                .context("register executor-gateway node in durable state")?;
            let heartbeat_pool = db.pool().clone();
            let heartbeat_node = node_id.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(5));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    interval.tick().await;
                    if let Err(error) = ah_local_db::ServerNodeStore::new(&heartbeat_pool)
                        .heartbeat(&heartbeat_node)
                        .await
                    {
                        warn!(node_id = %heartbeat_node, error = %error, "executor-gateway node heartbeat failed");
                    }
                }
            });
            crate::agent::command_dispatch_worker::spawn_command_dispatch_worker(
                db.pool().clone(),
                executor_presence.clone(),
                node_id,
                Duration::from_millis(250),
                None,
            );
        }

        // Every accepted connection is served against the same gateway-wide
        // registries and store; each task gets its own clone of the handles.
        let connection_context = ExecutorConnectionContext {
            registry: executor_registry,
            presence: Some(executor_presence),
            expected_tenant_id: org_id,
            database,
            executor_router,
            host_registry,
            credential_key: executor_credential_key_from_env()?,
            recording_upload_tokens,
        };

        // Accept incoming QUIC connections in a loop
        while let Some(connecting) = endpoint.accept().await {
            let context = connection_context.clone();

            tokio::spawn(async move {
                match connecting.await {
                    Ok(connection) => {
                        let remote_addr = connection.remote_address();
                        debug!(
                            remote = %remote_addr,
                            "Accepted fleet executor connection"
                        );

                        if let Err(err) = handle_executor_connection(connection, context).await {
                            warn!(
                                remote = %remote_addr,
                                error = %err,
                                "Fleet executor connection error"
                            );
                        }
                    }
                    Err(err) => {
                        warn!(error = %err, "Failed to establish fleet connection");
                    }
                }
            });
        }

        // Endpoint closed (should not happen in normal operation)
        bail!("QUIC endpoint closed unexpectedly")
    }

    /// Add this process's fleet QUIC endpoint to its daemon PID file once the
    /// unified server running beside the listener has written that file.
    ///
    /// The PID file is written by the same process, at the end of the unified
    /// server's startup (database migrations, the REST stack, the IPC
    /// sockets). That is an in-process event, not a peer becoming reachable, so
    /// it gets no wall-clock deadline: this waits for `pid_file_written` for as
    /// long as the startup takes. It used to poll the file under the
    /// cross-process discovery timeout (120 s) and ended the hub with "PID file
    /// is not ready" whenever startup ran longer, which it does by an order of
    /// magnitude under a recorder (`specs/Auto-Daemonization.md` § "Startup:
    /// what the PID file waits for").
    ///
    /// When the notice is dropped unset, the unified server ended before it
    /// wrote the PID file, and its own result is what ends the hub (the
    /// caller selects over both). This then never returns, so a second
    /// "fleet service terminated" error cannot race the real one.
    async fn publish_fleet_endpoint_once_pid_file_written(
        pid_file_path: &Path,
        local_addr: SocketAddr,
        mut pid_file_written: tokio::sync::watch::Receiver<bool>,
    ) -> Result<()> {
        let endpoint = Self::fleet_endpoint_from_socket_addr(local_addr);
        if !*pid_file_written.borrow() {
            info!(
                pid_file = %pid_file_path.display(),
                fleet_host = %endpoint.host,
                fleet_port = endpoint.port,
                "waiting for the daemon PID file before publishing the fleet QUIC endpoint"
            );
        }
        if pid_file_written.wait_for(|written| *written).await.is_err() {
            debug!(
                pid_file = %pid_file_path.display(),
                "the unified server ended before writing its PID file; not publishing the fleet endpoint"
            );
            return std::future::pending().await;
        }
        Self::publish_fleet_endpoint_to_pid_file(pid_file_path, &endpoint)?;
        info!(
            pid_file = %pid_file_path.display(),
            fleet_host = %endpoint.host,
            fleet_port = endpoint.port,
            "published fleet QUIC endpoint in daemon PID file"
        );
        Ok(())
    }

    fn publish_fleet_endpoint_to_pid_file(
        pid_file_path: &Path,
        endpoint: &crate::daemon::RestEndpoint,
    ) -> Result<()> {
        let mut contents = crate::daemon::read_pid_file_opt(pid_file_path)?
            .with_context(|| format!("PID file is not ready: {}", pid_file_path.display()))?;
        if contents.pid != std::process::id() {
            bail!(
                "refusing to publish fleet endpoint to PID file owned by pid {}",
                contents.pid
            );
        }
        contents.fleet = Some(endpoint.clone());
        crate::daemon::write_pid_file_atomic(pid_file_path, &contents)
            .with_context(|| format!("writing fleet endpoint to {}", pid_file_path.display()))?;
        Self::publish_fleet_endpoint_to_legacy_pid_file_if_needed(pid_file_path, &contents);
        Ok(())
    }

    fn publish_fleet_endpoint_to_legacy_pid_file_if_needed(
        pid_file_path: &Path,
        contents: &crate::daemon::DaemonPidFile,
    ) {
        let default_pid_path = ah_server::paths::default_pid_file_path();
        if pid_file_path != default_pid_path {
            return;
        }

        let legacy_pid_path = ah_server::paths::legacy_default_pid_file_path();
        if legacy_pid_path == pid_file_path {
            return;
        }

        let mut legacy_contents = match crate::daemon::read_pid_file_opt(&legacy_pid_path) {
            Ok(Some(existing)) if existing.pid == contents.pid => existing,
            Ok(Some(existing)) => {
                debug!(
                    path = %legacy_pid_path.display(),
                    pid = existing.pid,
                    current_pid = contents.pid,
                    "not updating legacy daemon PID shim because it belongs to another process"
                );
                return;
            }
            Ok(None) => contents.clone(),
            Err(err) => {
                warn!(
                    path = %legacy_pid_path.display(),
                    error = %err,
                    "failed to read legacy daemon PID shim while publishing fleet endpoint"
                );
                return;
            }
        };
        legacy_contents.fleet = contents.fleet.clone();
        if let Err(err) = crate::daemon::write_pid_file_atomic(&legacy_pid_path, &legacy_contents) {
            warn!(
                path = %legacy_pid_path.display(),
                error = %err,
                "failed to update legacy daemon PID shim with fleet endpoint"
            );
        }
    }

    fn fleet_endpoint_from_socket_addr(local_addr: SocketAddr) -> crate::daemon::RestEndpoint {
        let host = match local_addr.ip() {
            IpAddr::V4(addr) if addr.is_unspecified() => "127.0.0.1".to_string(),
            IpAddr::V6(addr) if addr.is_unspecified() => "::1".to_string(),
            ip => ip.to_string(),
        };
        crate::daemon::RestEndpoint {
            host,
            port: local_addr.port(),
        }
    }

    /// Run the HTTP CONNECT service for SSH tunneling via enrolled executors.
    ///
    /// This method implements an HTTP CONNECT proxy that allows native SSH clients
    /// to tunnel through the access point to reach enrolled executors. The flow is:
    ///
    /// 1. SSH client sends `CONNECT executor-hostname:22 HTTP/1.1`
    /// 2. Access point parses the request and extracts the target hostname
    /// 3. Access point looks up the executor in the registry by hostname/executor_id
    /// 4. Access point opens a new QUIC bidirectional stream to the executor
    /// 5. Access point sends `OpenTunnel` message requesting TCP connection to localhost:22
    /// 6. Executor connects to its local sshd and responds with `TunnelReady`
    /// 7. Access point sends `HTTP/1.1 200 Connection Established` to the client
    /// 8. Access point bridges the TCP socket and QUIC stream bidirectionally
    ///
    /// # Client Configuration
    ///
    /// Clients can use this with standard SSH ProxyCommand:
    /// ```bash
    /// ssh -o ProxyCommand="nc -X connect -x access-point:8443 %h %p" executor-hostname
    /// ```
    ///
    /// Or in ~/.ssh/config:
    /// ```text
    /// Host executor-*
    ///   ProxyCommand nc -X connect -x access-point:8443 %h %p
    ///   HostKeyAlias %h
    /// ```
    async fn run_http_connect_service(
        &self,
        listen_addr: String,
        executor_registry: ExecutorRegistry,
        required_auth_token: Arc<str>,
    ) -> Result<()> {
        let parsed_addr: SocketAddr = listen_addr
            .parse()
            .with_context(|| format!("parse HTTP CONNECT listen address: {}", listen_addr))?;

        let listener = TcpListener::bind(parsed_addr)
            .await
            .with_context(|| format!("bind TCP listener at {}", listen_addr))?;

        let local_addr = listener.local_addr()?;
        info!(
            listen_addr = %local_addr,
            "HTTP CONNECT service listening for SSH tunneling"
        );

        loop {
            match listener.accept().await {
                Ok((stream, peer_addr)) => {
                    let registry = executor_registry.clone();
                    let required_auth_token = required_auth_token.clone();
                    tokio::spawn(async move {
                        debug!(peer = %peer_addr, "accepted HTTP CONNECT client");
                        if let Err(err) =
                            handle_http_connect(stream, registry, required_auth_token).await
                        {
                            warn!(
                                peer = %peer_addr,
                                error = %err,
                                "HTTP CONNECT request failed"
                            );
                        }
                    });
                }
                Err(err) => {
                    warn!(error = %err, "failed to accept TCP connection");
                }
            }
        }
    }

    /// Construct the in-process SVID issuer that BOTH the REST
    /// `/api/v1/executors/enroll` endpoint and the fleet QUIC listener
    /// anchor against.
    ///
    /// When `--server-ca-cert` + `--server-ca-key` are set (in any identity
    /// mode), the issuer is the persistent CA at those paths, generated on
    /// first start unless this role requires existing material
    /// (Self-Hosted-Fleet.md §3.3; see
    /// [`ah_rest_server::enrollment::persistent::load_or_generate_svid_ca`]).
    /// An operator-provisioned pair from the earlier `files`/`spiffe`
    /// configuration is loaded unchanged, so that deployment keeps its
    /// enrollments across the upgrade. Without the flags the issuer is a
    /// fresh self-signed CA per process — the historical `dev` behavior,
    /// under which every restart invalidates every enrollment.
    async fn build_shared_svid_issuer(
        &self,
    ) -> Result<ah_rest_server::enrollment::svid::SvidIssuer> {
        use ah_rest_server::enrollment::persistent::{MaterialOrigin, load_or_generate_svid_ca};
        use ah_rest_server::enrollment::svid::SvidIssuer;

        match (
            self.fleet_identity.server_ca_cert.as_ref(),
            self.fleet_identity.server_ca_key.as_ref(),
        ) {
            (Some(cert_path), Some(key_path)) => {
                let policy = self.fleet_identity.generation_policy();
                let (cert_path, key_path) = (cert_path.clone(), key_path.clone());
                let (issuer, origin) = tokio::task::spawn_blocking({
                    let (cert_path, key_path) = (cert_path.clone(), key_path.clone());
                    move || load_or_generate_svid_ca(&cert_path, &key_path, policy)
                })
                .await
                .context("join executor CA loader")??;
                match origin {
                    MaterialOrigin::Generated => info!(
                        ca_cert = %cert_path.display(),
                        ca_key = %key_path.display(),
                        "generated a persistent executor CA (first start)"
                    ),
                    MaterialOrigin::RepairedCertificate => warn!(
                        ca_cert = %cert_path.display(),
                        "executor CA certificate was missing; re-derived it from the persisted key"
                    ),
                    MaterialOrigin::Loaded => info!(
                        ca_cert = %cert_path.display(),
                        "loaded the persistent executor CA"
                    ),
                }
                Ok(issuer)
            }
            (None, None) => {
                info!(
                    "--server-ca-cert/--server-ca-key not provided; using an ephemeral executor \
                     CA, so enrollments do not survive a restart"
                );
                Ok(SvidIssuer::new_self_signed_ca("AH Server Start Shared CA"))
            }
            _ => bail!("--server-ca-cert and --server-ca-key must be supplied together"),
        }
    }

    /// Load (or, on first start, generate) the persistent token-signing key
    /// named by `--server-token-key`, or the default one on an API-key hub
    /// ([`Self::token_signing_key_path`]). `None` when the server has none.
    /// The signer of enrolled executors' recording-upload tokens
    /// (Self-Hosted-Fleet.md §3.5), resolved on first use and then shared by
    /// the fleet gateway and the in-process REST stack.
    ///
    /// With a session signing secret (`AH_JWT_SECRET`, or derived from
    /// `--server-token-key` on an API-key hub) the key is derived from it.
    /// Without one, a hub that serves REST and runs the fleet gateway in this
    /// process signs with a per-process random key, so a placed session's
    /// recording still reaches the hub (tokens issued before a restart are
    /// refused after it, and the executor asks for new ones). A dedicated
    /// gateway without a secret issues none: no REST replica could verify a
    /// key of its own.
    fn recording_upload_tokens(
        &self,
        token_signing_key: Option<&ah_rest_server::enrollment::persistent::TokenSigningKey>,
    ) -> Option<ah_rest_server::recording_upload_auth::RecordingUploadTokens> {
        use ah_rest_server::recording_upload_auth::{
            RecordingUploadSignerOrigin, RecordingUploadTokens,
        };
        self.recording_upload_signer
            .get_or_init(|| {
                let secret = crate::daemon::runtime::session_signing_secret(
                    token_signing_key,
                    crate::daemon::runtime::api_key_auth_configured_from_env(),
                );
                let rest_in_process = !self.no_rest && self.fleet_listen.is_some();
                match RecordingUploadTokens::for_hub(secret.as_deref(), rest_in_process) {
                    Some((tokens, RecordingUploadSignerOrigin::SessionSecret)) => Some(tokens),
                    Some((tokens, RecordingUploadSignerOrigin::Ephemeral)) => {
                        info!(
                            "no session signing secret (AH_JWT_SECRET or --server-token-key): \
                             enrolled executors' recording-upload tokens are signed with a \
                             per-process key and re-issued after a restart"
                        );
                        Some(tokens)
                    }
                    None => {
                        if self.fleet_listen.is_some() {
                            warn!(
                                "no session signing secret (AH_JWT_SECRET or --server-token-key) \
                                 and no in-process REST server: this gateway issues no \
                                 recording-upload tokens, so placed sessions' recordings stay \
                                 on their executors"
                            );
                        }
                        None
                    }
                }
            })
            .clone()
    }

    /// The token-signing key file this server uses, or `None` when it has none.
    ///
    /// An explicit `--server-token-key` always wins. Without it, an API-key
    /// hub with no `AH_JWT_SECRET` uses [`default_token_signing_key_path`], so
    /// its exchanged sessions are signed with a key that survives restarts
    /// (Self-Hosted-Fleet.md §3.3). A hub with no API-key authentication gets
    /// no file. The executor gateway never provisions the default: it never
    /// generates identity material.
    fn token_signing_key_path(&self) -> Result<Option<PathBuf>> {
        if let Some(path) = self.fleet_identity.server_token_key.clone() {
            return Ok(Some(path));
        }
        if self.fleet_identity.require_existing_identity {
            return Ok(None);
        }
        implicit_token_signing_key_path()
    }

    /// Whether this process idles out (Auto-Daemonization.md §_Activity and
    /// idle shutdown_).
    ///
    /// The per-user daemon (`--no-access-point-loop`) does, after
    /// `--idle-timeout` or `daemon.idle-timeout-secs`, with or without
    /// `--fleet-listen` (the VM-session path adds it); a tracked executor on
    /// its fleet listener holds it up instead. Only the full server, the fleet
    /// access point, never idles out, and an `--idle-timeout` given to it is
    /// reported as ignored rather than silently dropped.
    fn idle_shutdown_policy(&self) -> crate::daemon::idle::IdleShutdownPolicy {
        if self.no_access_point_loop {
            return crate::daemon::idle::IdleShutdownPolicy::PerUserDaemon {
                timeout_override_secs: self.idle_timeout,
            };
        }
        if let Some(secs) = self.idle_timeout {
            warn!(
                idle_timeout_secs = secs,
                "--idle-timeout is ignored without --no-access-point-loop: the full server \
                 never idles out"
            );
        }
        crate::daemon::idle::IdleShutdownPolicy::Never
    }

    async fn load_token_signing_key(
        &self,
    ) -> Result<Option<Arc<ah_rest_server::enrollment::persistent::TokenSigningKey>>> {
        load_token_signing_key_at(
            self.token_signing_key_path()?,
            self.fleet_identity.generation_policy(),
        )
        .await
    }

    async fn build_server_tls(
        &self,
        shared_svid_issuer: Option<Arc<ah_rest_server::enrollment::svid::SvidIssuer>>,
        fleet_listen_addr: Option<&str>,
    ) -> Result<FleetServerTls> {
        let peer_policy = self.executor_peer_policy();
        match self.fleet_identity.mode {
            FleetServerIdentityMode::Dev => {
                // SC3: when a shared in-process `SvidIssuer` is available
                // (i.e. `ah server start` consolidates the REST stack and
                // the fleet QUIC service in one process), derive the
                // fleet server's TLS leaf cert from that issuer rather
                // than minting a throwaway self-signed key. The CA root
                // we anchor against is the SAME one the REST
                // `/executors/enroll` endpoint hands out to in-VM
                // enrollment daemons, so the in-VM client's leaf SVID
                // chains back to a trust anchor the server already has
                // in scope — completing the mTLS handshake without
                // operator-managed PEM files in dev mode.
                if let Some(issuer) = shared_svid_issuer.as_ref() {
                    let server_tls = build_server_tls_from_shared_issuer_inner(
                        issuer,
                        fleet_listen_addr,
                        &peer_policy,
                    )
                    .context("SC3: derive fleet QUIC server cert from shared SvidIssuer")?;
                    return Ok(server_tls);
                }
                let (server_config, cert_der) = gen_fleet_server_config();
                Ok(FleetServerTls {
                    server_config,
                    rotator: None,
                    leaf: leaf_of(std::slice::from_ref(&cert_der)),
                })
            }
            FleetServerIdentityMode::Files => {
                // SC22 D2: when the operator supplies the shared CA
                // materials (--server-ca-cert / --server-ca-key) AND
                // omits --server-cert / --server-key, mint a fresh
                // fleet QUIC leaf from the same SvidIssuer the REST
                // stack will use. This matches the `dev` mode's
                // "leaf chains to the shared issuer" topology with
                // operator-managed CA material.
                let has_explicit_leaf = self.fleet_identity.server_cert.is_some();
                if !has_explicit_leaf
                    && self.fleet_identity.server_ca_cert.is_some()
                    && self.fleet_identity.server_ca_key.is_some()
                {
                    if let Some(issuer) = shared_svid_issuer.as_ref() {
                        let server_tls = build_server_tls_from_shared_issuer_inner(
                            issuer,
                            fleet_listen_addr,
                            &peer_policy,
                        )
                        .context(
                            "SC22 D2: derive fleet QUIC leaf from --server-ca-cert/--server-ca-key",
                        )?;
                        return Ok(server_tls);
                    }
                    bail!(
                        "SC22 D2: --server-ca-cert/--server-ca-key supplied without an active \
                         shared SvidIssuer (this is an internal wiring bug — please report)"
                    );
                }

                let cert_path = self
                    .fleet_identity
                    .server_cert
                    .as_ref()
                    .context("server identity mode 'files' requires --server-cert")?;
                let key_path = self
                    .fleet_identity
                    .server_key
                    .as_ref()
                    .context("server identity mode 'files' requires --server-key")?;
                let ca_path = self.fleet_identity.server_ca.as_ref().context(
                    "server identity mode 'files' requires --server-ca for executor validation",
                )?;

                let provider: Arc<dyn IdentityProvider> = Arc::new(FilesIdentityProvider::new(
                    cert_path,
                    key_path,
                    Some(ca_path.clone()),
                    PeerPolicy::WebPki,
                ));
                let materials = provider
                    .load()
                    .await
                    .context("load TLS materials from --server-cert/--server-key/--server-ca")?;
                let server_config = build_quic_server_config(&materials, &peer_policy)?;
                let leaf = leaf_of(&materials.cert_chain);
                Ok(FleetServerTls {
                    server_config,
                    rotator: Some(ServerTlsRotator::new(provider, peer_policy, leaf.clone())),
                    leaf,
                })
            }
            FleetServerIdentityMode::Spiffe => {
                let socket = self
                    .fleet_identity
                    .spiffe_socket
                    .as_ref()
                    .context("server identity mode 'spiffe' requires --server-spiffe-socket")?;
                let server_id = self
                    .fleet_identity
                    .spiffe_server_id
                    .as_ref()
                    .context("server identity mode 'spiffe' requires --server-spiffe-id")?
                    .clone();

                let provider: Arc<dyn IdentityProvider> =
                    Arc::new(SpiffeIdentityProvider::new(socket, Some(server_id)));
                let materials =
                    provider.load().await.context("load SPIFFE TLS materials from Workload API")?;
                let server_config = build_quic_server_config(&materials, &peer_policy)?;
                let leaf = leaf_of(&materials.cert_chain);
                Ok(FleetServerTls {
                    server_config,
                    rotator: Some(ServerTlsRotator::new(provider, peer_policy, leaf.clone())),
                    leaf,
                })
            }
        }
    }
}

// =============================================================================
// HTTP CONNECT Proxy Handler
// =============================================================================

/// Parsed HTTP CONNECT request.
#[derive(Debug, Clone)]
struct ConnectRequest {
    /// Target hostname (executor_id to look up)
    pub host: String,
    /// Target port (typically 22 for SSH)
    pub port: u16,
    /// Optional authorization token
    pub auth_token: Option<String>,
}

impl ConnectRequest {
    /// Parse an HTTP CONNECT request from the first line and headers.
    ///
    /// Expected format:
    /// ```text
    /// CONNECT hostname:port HTTP/1.1\r\n
    /// Host: hostname:port\r\n
    /// Proxy-Authorization: Bearer <token>\r\n  (optional)
    /// \r\n
    /// ```
    fn parse(request_line: &str, headers: &[(String, String)]) -> Result<Self> {
        // Parse CONNECT line: "CONNECT host:port HTTP/1.x"
        let parts: Vec<&str> = request_line.split_whitespace().collect();
        if parts.len() < 3 {
            bail!("malformed CONNECT request line");
        }

        if parts[0].to_uppercase() != "CONNECT" {
            bail!("expected CONNECT method, got {}", parts[0]);
        }

        // Parse authority (host:port)
        let authority = parts[1];
        let (host, port) = parse_authority(authority)?;

        // Extract optional Proxy-Authorization header
        let auth_token = headers.iter().find_map(|(name, value)| {
            if name.eq_ignore_ascii_case("proxy-authorization") {
                // Expected format: "Bearer <token>"
                let value = value.trim();
                parse_bearer_token(value)
            } else {
                None
            }
        });

        Ok(ConnectRequest {
            host,
            port,
            auth_token,
        })
    }
}

fn parse_bearer_token(value: &str) -> Option<String> {
    let mut parts = value.trim().splitn(2, char::is_whitespace);
    let scheme = parts.next()?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = parts.next()?.trim();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

/// Parse a host:port authority string.
fn parse_authority(authority: &str) -> Result<(String, u16)> {
    // Handle IPv6 addresses like [::1]:22
    if authority.starts_with('[') {
        if let Some(bracket_end) = authority.find(']') {
            let host = &authority[1..bracket_end];
            let rest = &authority[bracket_end + 1..];
            let port = if let Some(port_str) = rest.strip_prefix(':') {
                port_str.parse().context("invalid port number")?
            } else {
                22 // Default SSH port
            };
            return Ok((host.to_string(), port));
        } else {
            bail!("malformed IPv6 authority: {}", authority);
        }
    }

    // Handle host:port or just host
    if let Some(colon_pos) = authority.rfind(':') {
        let host = &authority[..colon_pos];
        let port_str = &authority[colon_pos + 1..];
        let port = port_str.parse().context("invalid port number")?;
        Ok((host.to_string(), port))
    } else {
        // No port specified, default to 22
        Ok((authority.to_string(), 22))
    }
}

/// Handle an incoming HTTP CONNECT request.
///
/// This function:
/// 1. Reads and parses the HTTP CONNECT request
/// 2. Looks up the target executor in the registry
/// 3. Opens a tunnel stream to the executor
/// 4. Sends the appropriate HTTP response
/// 5. Bridges the connection bidirectionally
async fn handle_http_connect(
    mut stream: tokio::net::TcpStream,
    registry: ExecutorRegistry,
    required_auth_token: Arc<str>,
) -> Result<()> {
    let peer_addr = stream.peer_addr()?;

    // Read the HTTP request line and headers
    let (request, headers) = read_http_request(&mut stream).await?;

    // Parse the CONNECT request
    let connect_req = ConnectRequest::parse(&request, &headers)?;

    if !connect_request_authorized(&connect_req, &required_auth_token) {
        debug!(
            peer = %peer_addr,
            has_auth = connect_req.auth_token.is_some(),
            "rejected unauthorized HTTP CONNECT request"
        );
        write_proxy_auth_required(&mut stream).await?;
        bail!("missing or invalid HTTP CONNECT bearer token");
    }

    debug!(
        peer = %peer_addr,
        host = %connect_req.host,
        port = connect_req.port,
        has_auth = connect_req.auth_token.is_some(),
        "parsed CONNECT request"
    );

    // Look up the executor by executor_id, then by hostname label. The relay's
    // bearer token is the deployment's, not an organization's, so an id that
    // names more than one organization's connected executor is refused rather
    // than resolved to one of them.
    let executor = match registry.lookup_unique(&connect_req.host).await {
        ExecutorLookup::Unique(exec) => exec,
        ExecutorLookup::Ambiguous => {
            return refuse_ambiguous_connect(&mut stream, &connect_req.host).await;
        }
        ExecutorLookup::Missing => {
            // Try finding by label (e.g., hostname label)
            match find_executor_by_hostname(&registry, &connect_req.host).await {
                ExecutorLookup::Unique(exec) => exec,
                ExecutorLookup::Ambiguous => {
                    return refuse_ambiguous_connect(&mut stream, &connect_req.host).await;
                }
                ExecutorLookup::Missing => {
                    // Send 502 Bad Gateway response
                    let response = format!(
                        "HTTP/1.1 502 Bad Gateway\r\n\
                         Content-Type: text/plain\r\n\
                         Content-Length: {}\r\n\
                         \r\n\
                         Executor not found: {}",
                        25 + connect_req.host.len(),
                        connect_req.host
                    );
                    stream.write_all(response.as_bytes()).await?;
                    bail!("executor not found: {}", connect_req.host);
                }
            }
        }
    };

    // Get the executor's QUIC connection
    let (quic_connection, executor_id) = {
        let exec = executor.read().await;
        if !exec.is_connected() {
            // Send 503 Service Unavailable
            let response = "HTTP/1.1 503 Service Unavailable\r\n\
                           Content-Type: text/plain\r\n\
                           Content-Length: 22\r\n\
                           \r\n\
                           Executor disconnected";
            stream.write_all(response.as_bytes()).await?;
            bail!("executor {} is disconnected", exec.executor_id);
        }
        (exec.connection.clone(), exec.executor_id.clone())
    };

    debug!(
        peer = %peer_addr,
        executor_id = %executor_id,
        target_port = connect_req.port,
        "opening tunnel to executor"
    );

    // Open a new bidirectional stream to the executor for this tunnel
    let (mut quic_send, mut quic_recv) =
        quic_connection.open_bi().await.context("open QUIC stream to executor")?;

    // Send OpenTunnel request to the executor
    let open_tunnel = OpenTunnel::new("127.0.0.1", connect_req.port).with_reason("ssh");
    let tunnel_reason = open_tunnel.reason.clone().unwrap_or_else(|| "not reported".to_string());
    let tunnel_msg = ControlMessage::OpenTunnel(open_tunnel);
    let tunnel_json = serde_json::to_vec(&tunnel_msg).context("serialize OpenTunnel")?;

    quic_send.write_all(&tunnel_json).await.context("send OpenTunnel to executor")?;
    quic_send.flush().await.context("flush OpenTunnel")?;

    // Read the response from the executor
    let response_msg = read_tunnel_response(&mut quic_recv).await?;

    match response_msg {
        ControlMessage::TunnelReady(ready) => {
            // specs/Fleet-Observability.md § 3.4: the relay's tunnel carries no
            // session, so the executor it reaches names it.
            info!(
                event = "session_tunnel_opened",
                executor_id = %executor_id,
                peer = %peer_addr,
                reason = %tunnel_reason,
                target_port = connect_req.port,
                "tunnel to the executor opened"
            );
            debug!(connected_to = %ready.connected_to, "the executor connected the tunnel");
            let opened_at = std::time::Instant::now();

            // The close is logged however the tunnel ends, so every opened
            // tunnel has its closed line.
            let bridged = async {
                // Send HTTP 200 Connection Established to the client
                let response = "HTTP/1.1 200 Connection Established\r\n\r\n";
                stream.write_all(response.as_bytes()).await.context("send 200 response")?;

                // Bridge the TCP stream and QUIC stream bidirectionally
                let (tcp_read, tcp_write) = stream.into_split();
                let (quic_read, quic_write) = (quic_recv, quic_send);

                bridge_streams(tcp_read, tcp_write, quic_read, quic_write, &executor_id).await
            }
            .await;

            // `reason` is the tunnel's purpose, as on `_opened`; `outcome` says
            // whether it ended or failed, and `error` why it failed.
            let outcome = if bridged.is_ok() { "ended" } else { "failed" };
            let error = bridged
                .as_ref()
                .err()
                .map_or_else(|| "none".to_string(), |error| format!("{error:#}"));
            info!(
                event = "session_tunnel_closed",
                executor_id = %executor_id,
                peer = %peer_addr,
                reason = %tunnel_reason,
                outcome,
                error = %error,
                duration_ms = u64::try_from(opened_at.elapsed().as_millis()).unwrap_or(u64::MAX),
                "tunnel to the executor closed"
            );
            bridged?;
        }
        ControlMessage::TunnelError(err) => {
            warn!(
                peer = %peer_addr,
                executor_id = %executor_id,
                reason = %err.reason,
                code = ?err.code,
                "executor rejected tunnel"
            );

            // Send 502 Bad Gateway with error details
            let body = format!("Tunnel failed: {}", err.reason);
            let response = format!(
                "HTTP/1.1 502 Bad Gateway\r\n\
                 Content-Type: text/plain\r\n\
                 Content-Length: {}\r\n\
                 \r\n\
                 {}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).await?;
            bail!("tunnel rejected: {}", err.reason);
        }
        other => {
            warn!(
                peer = %peer_addr,
                executor_id = %executor_id,
                message_type = ?std::mem::discriminant(&other),
                "unexpected response from executor"
            );

            let response = "HTTP/1.1 502 Bad Gateway\r\n\
                           Content-Type: text/plain\r\n\
                           Content-Length: 28\r\n\
                           \r\n\
                           Unexpected executor response";
            stream.write_all(response.as_bytes()).await?;
            bail!("unexpected executor response");
        }
    }

    Ok(())
}

/// Refuse an HTTP CONNECT whose host names more than one connected executor
/// (`409 Conflict`). The body names the requested host only, never an
/// organization.
async fn refuse_ambiguous_connect(stream: &mut tokio::net::TcpStream, host: &str) -> Result<()> {
    let body = format!("Executor id is ambiguous: {host}");
    let response = format!(
        "HTTP/1.1 409 Conflict\r\n\
         Content-Type: text/plain\r\n\
         Content-Length: {}\r\n\
         \r\n\
         {body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    bail!("executor id {host} names more than one organization's executor")
}

fn connect_request_authorized(request: &ConnectRequest, required_token: &str) -> bool {
    match request.auth_token.as_deref() {
        Some(token) => constant_time_compare(required_token.as_bytes(), token.as_bytes()),
        None => false,
    }
}

async fn write_proxy_auth_required(stream: &mut tokio::net::TcpStream) -> Result<()> {
    let body = "Proxy authentication required";
    let response = format!(
        "HTTP/1.1 407 Proxy Authentication Required\r\n\
         Proxy-Authenticate: Bearer realm=\"ah-fleet-connect\"\r\n\
         Content-Type: text/plain\r\n\
         Content-Length: {}\r\n\
         \r\n\
         {}",
        body.len(),
        body
    );
    stream.write_all(response.as_bytes()).await?;
    Ok(())
}

fn constant_time_compare(a: &[u8], b: &[u8]) -> bool {
    let mut result = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        let a_byte = a.get(i).copied().unwrap_or_default() as usize;
        let b_byte = b.get(i).copied().unwrap_or_default() as usize;
        result |= a_byte ^ b_byte;
    }

    result == 0
}

/// Read HTTP request line and headers from a TCP stream.
///
/// Returns the request line and a vector of (header-name, header-value) tuples.
async fn read_http_request(
    stream: &mut tokio::net::TcpStream,
) -> Result<(String, Vec<(String, String)>)> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    let mut headers = Vec::new();

    // Read the request line
    reader.read_line(&mut request_line).await.context("read request line")?;

    if request_line.is_empty() {
        bail!("empty request");
    }

    // Remove trailing CRLF
    let request_line = request_line.trim_end().to_string();

    // Read headers until empty line
    loop {
        let mut header_line = String::new();
        reader.read_line(&mut header_line).await.context("read header")?;

        let header_line = header_line.trim_end();
        if header_line.is_empty() {
            break;
        }

        // Parse header: "Name: Value"
        if let Some(colon_pos) = header_line.find(':') {
            let name = header_line[..colon_pos].trim().to_string();
            let value = header_line[colon_pos + 1..].trim().to_string();
            headers.push((name, value));
        }

        // Limit number of headers to prevent DoS
        if headers.len() > 100 {
            bail!("too many headers");
        }
    }

    Ok((request_line, headers))
}

/// Find an executor by hostname label.
///
/// Some executors may be registered with an executor_id that differs from their
/// hostname. This function searches for executors with a matching "hostname"
/// label, or an executor id matching case-insensitively, and answers only when
/// exactly one connected executor matches.
async fn find_executor_by_hostname(registry: &ExecutorRegistry, hostname: &str) -> ExecutorLookup {
    let executors = registry.executors.read().await;
    let mut matches = Vec::new();
    for executor_lock in executors.values() {
        let executor = executor_lock.read().await;
        let label_matches = executor.labels.get("hostname").is_some_and(|label| label == hostname);
        if label_matches || executor.executor_id.eq_ignore_ascii_case(hostname) {
            matches.push(executor_lock.clone());
        }
    }
    ExecutorLookup::from_matches(matches)
}

/// Open an `AttachSessionTerminal` stream to an executor (Fleet-Connect M9/M10).
///
/// The server's half of the attach path. It opens a stream on the executor's
/// existing enrollment connection, states what it wants, and hands back the
/// stream once the executor accepts — after which the server is a byte pump
/// and nothing here looks at a frame again.
///
/// Returns the stream halves plus the negotiated size, or the executor's
/// refusal. A refusal is a VALUE rather than an error because the codes are
/// the ones the client renders: `session_not_found` and `no_live_execution`
/// mean different things to a user, and collapsing them into "attach failed"
/// throws that away.
pub use ah_connectivity::attach_client::open_attach_stream;

/// Read a tunnel response message from a QUIC receive stream.
async fn read_tunnel_response(recv: &mut quinn::RecvStream) -> Result<ControlMessage> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];

    // Read with timeout to prevent hanging
    let timeout = Duration::from_secs(30);
    let read_fut = async {
        loop {
            match recv.read(&mut chunk).await {
                Ok(Some(0)) => break,
                Ok(Some(n)) => {
                    buf.extend_from_slice(&chunk[..n]);
                    // Try to parse - JSON messages are newline-delimited or complete objects
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(&buf) {
                        return Ok(msg);
                    }
                    // Limit message size
                    if buf.len() > 64 * 1024 {
                        bail!("tunnel response too large");
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    bail!("read error: {}", err);
                }
            }
        }

        if buf.is_empty() {
            bail!("empty tunnel response");
        }

        serde_json::from_slice(&buf).context("parse tunnel response")
    };

    tokio::time::timeout(timeout, read_fut)
        .await
        .context("tunnel response timeout")?
}

/// Bridge TCP and QUIC streams bidirectionally.
///
/// This function copies data in both directions until either side closes.
/// Uses proper half-close handling to propagate shutdown.
async fn bridge_streams(
    tcp_read: tokio::net::tcp::OwnedReadHalf,
    mut tcp_write: tokio::net::tcp::OwnedWriteHalf,
    mut quic_read: quinn::RecvStream,
    mut quic_write: quinn::SendStream,
    executor_id: &str,
) -> Result<()> {
    // Convert TCP read half to a stream we can use with copy
    let mut tcp_read = tokio::io::BufReader::new(tcp_read);

    // Copy TCP -> QUIC
    let tcp_to_quic = async {
        let mut buf = [0u8; 8192];
        loop {
            let n = tcp_read.read(&mut buf).await?;
            if n == 0 {
                // TCP client closed, signal to QUIC
                let _ = quic_write.finish();
                break;
            }
            quic_write.write_all(&buf[..n]).await?;
            quic_write.flush().await?;
        }
        Result::<(), anyhow::Error>::Ok(())
    };

    // Copy QUIC -> TCP
    let quic_to_tcp = async {
        let mut buf = [0u8; 8192];
        loop {
            match quic_read.read(&mut buf).await {
                Ok(Some(n)) => {
                    if n == 0 {
                        // QUIC stream closed
                        let _ = tcp_write.shutdown().await;
                        break;
                    }
                    tcp_write.write_all(&buf[..n]).await?;
                    tcp_write.flush().await?;
                }
                Ok(None) => {
                    // QUIC stream closed
                    let _ = tcp_write.shutdown().await;
                    break;
                }
                Err(err) => {
                    debug!(executor_id = %executor_id, error = %err, "QUIC read error");
                    let _ = tcp_write.shutdown().await;
                    break;
                }
            }
        }
        Result::<(), anyhow::Error>::Ok(())
    };

    // Run both directions concurrently
    let _ = tokio::join!(tcp_to_quic, quic_to_tcp);

    Ok(())
}

/// DB-time gateway lease. The live owner renews every five seconds; after a
/// process/network death a peer can take over in at most fifteen seconds.
const GATEWAY_LEASE_TTL_SECS: i64 = 15;
const GATEWAY_LEASE_RENEW_INTERVAL: Duration = Duration::from_secs(5);

/// Durable-Execution-State-and-HA M5: this replica's gateway node id, used as the
/// `owner_node` of the `executor_gateways` entries it claims. Matches the
/// operations-worker / server_nodes convention (`AH_NODE_ID` env, else
/// hostname-pid on a single node) so a replica's gateway ownership and its
/// `server_nodes` row agree on identity. In `db-claimed` mode it is
/// `AH_NODE_ID` only, never hostname-pid (`ah_domain_types::replica_ids`,
/// FHA-M8 G7); the server refuses to start there without it.
pub fn gateway_node_id() -> String {
    ah_domain_types::replica_ids::node_id_from_env(crate::daemon::replica::hostname_pid)
}

/// Authoritative executor identity proven by the peer's verified mTLS
/// end-entity (SVID) certificate.
///
/// This is the security anchor for executor enrollment: the values here
/// come from the SPIFFE URI SAN of a certificate whose chain has ALREADY
/// been verified against the AH CA by the QUIC mTLS handshake (see
/// [`build_quic_server_config`] / [`PeerPolicyClientVerifier`]). The
/// `Hello` message is therefore treated only as an *authenticated hint*:
/// any field that grants authority (the executor identity, the tenant)
/// must be cross-checked against this struct, never trusted from the
/// cleartext Hello alone.
#[derive(Debug, Clone)]
pub struct ExecutorCertIdentity {
    /// The SPIFFE `vm_id` — the trailing path segment of the SVID URI
    /// SAN (`spiffe://<trust-domain>/ah/executor/<vm_id>`). By the LR2
    /// convention `vm_id == executor_id`, so this is the value the
    /// `Hello.executor_id` claim MUST equal.
    pub vm_id: String,
    /// SPIFFE trust domain (URI authority component). The tenant the
    /// connection is authorized for must be governed by this trust
    /// domain.
    pub trust_domain: String,
    /// Full SPIFFE ID URI, retained for logging / diagnostics.
    pub spiffe_id: String,
    /// Lowercase, separator-free X.509 serial. The hosted gateway resolves
    /// this exact issuance row in PostgreSQL to enforce tenant scope and
    /// revocation before accepting `Hello`.
    pub serial_hex: String,
}

/// Extract the executor's authoritative identity from the verified peer
/// (client) certificate of a QUIC connection.
///
/// Fails closed: returns `Err` when there is no verified peer cert, when
/// the cert cannot be parsed, when it carries no SPIFFE (`spiffe://…`)
/// URI SAN, or when that SAN is malformed (missing trust domain or
/// `vm_id`). The chain itself is already verified to the AH CA by the
/// mTLS handshake before this code runs — this helper only *reads* the
/// already-trusted identity out of the leaf.
///
/// The quinn API surface used: `connection.peer_identity()` returns a
/// `Box<dyn Any>` that, for the rustls backend, downcasts to
/// `Vec<CertificateDer>` (the peer's verified cert chain, leaf first).
fn executor_identity_from_peer_cert(
    connection: &quinn::Connection,
) -> Result<ExecutorCertIdentity> {
    use x509_parser::extensions::GeneralName;
    use x509_parser::prelude::FromDer;

    let identity = connection
        .peer_identity()
        .context("no verified peer certificate on QUIC connection (client mTLS cert required)")?;
    let certs = identity
        .downcast_ref::<Vec<CertificateDer<'static>>>()
        .context("peer identity is not an X.509 certificate chain")?;
    let leaf = certs.first().context("verified peer certificate chain is empty")?;

    let (_, cert) = x509_parser::certificate::X509Certificate::from_der(leaf.as_ref())
        .map_err(|e| anyhow::anyhow!("failed to parse peer end-entity certificate: {e}"))?;

    let san = cert
        .subject_alternative_name()
        .map_err(|e| anyhow::anyhow!("failed to parse peer certificate SAN extension: {e}"))?
        .context("peer certificate has no Subject Alternative Name extension")?;

    // Find the SPIFFE URI SAN.
    let spiffe_id = san
        .value
        .general_names
        .iter()
        .filter_map(|gn| match gn {
            GeneralName::URI(uri) => Some(uri.to_string()),
            _ => None,
        })
        .find(|uri: &String| uri.starts_with("spiffe://"))
        .context("peer certificate has no spiffe:// URI SAN")?;

    let (trust_domain, vm_id) = parse_executor_spiffe_id(&spiffe_id)?;
    let serial_hex = cert.raw_serial_as_string().to_ascii_lowercase().replace(':', "");
    Ok(ExecutorCertIdentity {
        vm_id,
        trust_domain,
        spiffe_id,
        serial_hex,
    })
}

/// Parse a SPIFFE ID URI into `(trust_domain, vm_id)`.
///
/// The executor SVID SAN format issued at enrollment is
/// `spiffe://<trust-domain>/ah/executor/<vm_id>` (see
/// `ah_rest_server::enrollment::EnrollmentService::spiffe_id_for_vm`).
/// The trust domain is the URI authority; the `vm_id` (== executor_id by
/// the LR2 convention) is the trailing path segment. Returns `Err` on a
/// missing authority or an empty/missing final path segment.
fn parse_executor_spiffe_id(spiffe_id: &str) -> Result<(String, String)> {
    let rest = spiffe_id
        .strip_prefix("spiffe://")
        .context("SPIFFE ID does not start with spiffe://")?;
    let mut parts = rest.splitn(2, '/');
    let trust_domain = parts.next().filter(|s| !s.is_empty()).with_context(|| {
        format!("SPIFFE ID '{spiffe_id}' has no trust-domain authority component")
    })?;
    let path = parts
        .next()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("SPIFFE ID '{spiffe_id}' has no path component"))?;
    let vm_id =
        path.rsplit('/').next().filter(|s| !s.is_empty()).with_context(|| {
            format!("SPIFFE ID '{spiffe_id}' has an empty trailing path segment")
        })?;
    Ok((trust_domain.to_string(), vm_id.to_string()))
}

/// How long the access point waits for an executor to acknowledge receipt of a
/// `HelloAck` that refused its `Hello`.
///
/// A refusing `HelloAck` is a control message whose *delivery* matters: the
/// SVID refusal is the executor's only signal to re-run the §2.4.2 mint rather
/// than retry forever with material the server will never accept again, and
/// every other refusal's message is what the executor reports. `finish()` only
/// queues the FIN, and closing the connection (which [`refuse_hello`] does
/// next) abandons whatever is still unsent, so the refusal could be lost and
/// the precise answer downgraded to a bare close. The bound is short because a
/// peer that is not reading is not going to recover from this connection
/// anyway.
const HELLO_REFUSAL_ACK_TIMEOUT: Duration = Duration::from_secs(2);

/// Refuse an executor's `Hello` (`specs/Executor-Enrollment.md` §4.2.1).
///
/// When `nack` is given (a stream to answer on and the refusing `HelloAck`),
/// it is sent first and given a bounded chance ([`HELLO_REFUSAL_ACK_TIMEOUT`])
/// to be acknowledged by the executor. Then the connection is closed with the
/// refusal's application close code and fixed reason
/// ([`HelloRefusal::close_code`], [`HelloRefusal::close_reason`]), so the
/// executor sees *which* refusal it met even when it never reads the
/// `HelloAck`. Before this, a refused connection was simply dropped, which
/// closes it with code 0 and no reason whatever the cause.
///
/// Closing explicitly, rather than relying on the drop when the handler
/// returns, also ends the connection at once: a clone held elsewhere would
/// otherwise keep it open.
async fn refuse_hello(
    connection: &quinn::Connection,
    refusal: HelloRefusal,
    nack: Option<(&mut quinn::SendStream, HelloAck)>,
) {
    if let Some((send, nack)) = nack {
        if send_control_message(send, &ControlMessage::HelloAck(nack)).await.is_ok() {
            // `stopped()` resolves once the peer has acknowledged every byte of
            // the finished stream (or stopped it); either way the refusal has
            // been seen.
            let _ = tokio::time::timeout(HELLO_REFUSAL_ACK_TIMEOUT, send.stopped()).await;
        }
    }
    connection.close(
        quinn::VarInt::from_u32(refusal.close_code()),
        refusal.close_reason().as_bytes(),
    );
}

/// A refusing `HelloAck` for `org_id`, carrying `message`.
fn refusing_hello_ack(org_id: &str, message: String) -> HelloAck {
    HelloAck {
        org_id: org_id.to_string(),
        authorized: false,
        message: Some(message),
        authorized_at: Utc::now(),
    }
}

/// What the issuance store says about the SVID a connection presented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSvid {
    /// The organization the SVID authorizes: its issuance row's tenant on
    /// PostgreSQL, the local fleet's tenant otherwise.
    pub tenant: String,
    /// Executor-Enrollment §3.1.1: the session a session-scoped identity (a
    /// per-session VM's) serves. Such a connection is delivered nothing but
    /// that session's work. `None` for an executor of the fleet, and for a
    /// serial the local store does not know.
    pub session: Option<ah_local_db::SvidSessionScope>,
}

/// When the organization of the SVID with serial `serial_hex` enrolled the
/// executor it names: the first SVID that organization issued to that
/// executor id ([`ah_local_db::IssuedSvidStore::first_issued_at_for_tenant_and_vm`]).
/// A rotation or renewal adds a later row, so a machine that reconnects keeps
/// its first instant. `None` when the issuance store does not hold the serial
/// (a workstation gateway admits such an executor under its local tenant) or
/// cannot be read: an unknown enrollment verifies no compute order.
async fn executor_enrolled_at(
    database: &Database,
    serial_hex: &str,
) -> Option<chrono::DateTime<Utc>> {
    let store = ah_local_db::IssuedSvidStore::new(database.pool());
    let presented = match store.get_by_serial(serial_hex).await {
        Ok(Some(row)) => row,
        Ok(None) => return None,
        Err(error) => {
            debug!(serial = %serial_hex, error = %error, "the SVID issuance store could not be read for the enrollment instant");
            return None;
        }
    };
    match store
        .first_issued_at_for_tenant_and_vm(&presented.tenant, &presented.vm_id)
        .await
    {
        Ok(first) => first.and_then(|seconds| chrono::DateTime::<Utc>::from_timestamp(seconds, 0)),
        Err(error) => {
            debug!(serial = %serial_hex, error = %error, "the first SVID issuance could not be read");
            None
        }
    }
}

/// Check the SVID a connection presents (or, after a renewal, answers for)
/// against the issuance store, and resolve the organization it authorizes.
///
/// Liveness is checked on **every** database backend (Fleet Connect M3): a
/// serial the store knows must be unrevoked, unexpired and bound to the
/// certificate's own `vm_id`. Before this was split from the tenant question,
/// revocation held only on hosted PostgreSQL: `revoke_executor`'s promise that
/// "future QUIC reconnects fail the authoritative SVID lookup" held nowhere
/// else, and §6.7.1's "the reaped executor's SVID is revoked so a stale
/// process resurfacing on the original host can't re-attach as the same
/// identity" had nothing behind it.
///
/// The tenant: hosted gateways use PostgreSQL as the authority and also
/// reject an unknown serial or one whose SPIFFE id differs from the
/// certificate's. SQLite and database-less modes keep the single-fleet tenant
/// fallback for local development and workstation tests: a serial the store
/// has never heard of is left alone there (development certificates and the
/// pre-enrollment fixtures register nothing; the mTLS chain check already
/// ran).
///
/// The gateway calls this at `Hello`, and again on the live connection
/// ([`recheck_live_identity`]).
pub async fn check_presented_svid(
    database: Option<&Database>,
    cert: &ExecutorCertIdentity,
    local_fallback_tenant: &str,
) -> Result<LiveSvid> {
    let Some(database) = database else {
        return Ok(LiveSvid {
            tenant: local_fallback_tenant.to_string(),
            session: None,
        });
    };
    let hosted = database.backend() == DatabaseBackend::Postgres;
    let row = ah_local_db::IssuedSvidStore::new(database.pool())
        .get_by_serial(&cert.serial_hex)
        .await
        .context("look up presented executor SVID serial")?;
    let Some(row) = row else {
        anyhow::ensure!(
            !hosted,
            "executor SVID serial {} is not registered",
            cert.serial_hex
        );
        return Ok(LiveSvid {
            tenant: local_fallback_tenant.to_string(),
            session: None,
        });
    };
    anyhow::ensure!(row.revoked_at.is_none(), "executor SVID has been revoked");
    anyhow::ensure!(
        row.expires_at > Utc::now().timestamp(),
        "executor SVID issuance row has expired"
    );
    anyhow::ensure!(
        row.vm_id == cert.vm_id,
        "executor SVID issuance vm_id does not match certificate"
    );
    if hosted {
        anyhow::ensure!(
            row.spiffe_id == cert.spiffe_id,
            "executor SVID issuance SPIFFE ID does not match certificate"
        );
    }
    Ok(LiveSvid {
        tenant: if hosted {
            row.tenant
        } else {
            local_fallback_tenant.to_string()
        },
        session: row.session,
    })
}

/// Re-check, on a live connection, the SVID it answers for
/// (Executor-Enrollment §3.1.1, "A live connection follows its SVID"): it must
/// still pass [`check_presented_svid`] and still authorize the organization
/// and the session scope the connection was admitted with. The gateway runs
/// it with its lease renewal and before it releases anything on the
/// connection: a credential grant, a recording-upload or session-import
/// token. The command dispatcher re-checks the lease's bound serial before
/// every command it delivers (`command_dispatch_worker`).
pub async fn recheck_live_identity(
    database: Option<&Database>,
    cert: &ExecutorCertIdentity,
    tenant: &str,
    session: Option<&ah_local_db::SvidSessionScope>,
) -> Result<()> {
    let live = check_presented_svid(database, cert, tenant).await?;
    anyhow::ensure!(
        live.tenant == tenant,
        "executor SVID now authorizes another organization"
    );
    anyhow::ensure!(
        live.session.as_ref() == session,
        "executor SVID's session scope changed"
    );
    Ok(())
}

/// Close an executor's connection because the SVID it answers for is no
/// longer active, with the close code and reason that say so
/// ([`ah_connectivity::control_messages::SVID_NOT_ACTIVE_CLOSE_CODE`]).
/// Closing, not just leaving the connection's control loop, is what ends
/// every stream on it at once: a delivery task still holding the connection
/// (a long-running `ExecuteAgent`) would otherwise keep it open.
pub fn close_for_inactive_svid(connection: &quinn::Connection) {
    // The same code and reason a `Hello` presenting an inactive SVID is
    // refused with, so both say the same thing about the identity.
    let refusal = HelloRefusal::SvidNotActive;
    connection.close(
        quinn::VarInt::from_u32(refusal.close_code()),
        refusal.close_reason().as_bytes(),
    );
}

/// Adopt `renewed_serial` as the SVID a live connection answers for, after
/// the executor renewed it (`ControlMessage::SvidRenewed`; Executor-Enrollment
/// §3.1.1). The serial must be an issuance the store knows, on every backend
/// (an unknown one would escape every later re-check), of the same executor
/// id and SPIFFE id, live, of the same organization and session scope; and
/// the lease this gateway holds is rebound to it, so placement reads the
/// renewed SVID. Returns the identity to re-check from now on.
async fn adopt_renewed_svid(
    database: Option<&Database>,
    gateway_claim: Option<&(Arc<Database>, String, i64)>,
    cert: &ExecutorCertIdentity,
    tenant: &str,
    session: Option<&ah_local_db::SvidSessionScope>,
    renewed_serial: &str,
) -> Result<ExecutorCertIdentity> {
    let database = database.context("this gateway keeps no issuance store")?;
    let (lease_db, node_id, epoch) =
        gateway_claim.context("this gateway holds no lease for the connection")?;
    anyhow::ensure!(
        !renewed_serial.is_empty()
            && renewed_serial.len() <= 64
            && renewed_serial
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "the renewed serial is not a lowercase hex serial"
    );
    let row = ah_local_db::IssuedSvidStore::new(database.pool())
        .get_by_serial(renewed_serial)
        .await
        .context("look up the renewed executor SVID serial")?
        .context("the renewed serial is not an issuance this deployment knows")?;
    anyhow::ensure!(
        row.vm_id == cert.vm_id && row.spiffe_id == cert.spiffe_id,
        "the renewed serial is another executor's"
    );
    let mut renewed = cert.clone();
    renewed.serial_hex = renewed_serial.to_string();
    recheck_live_identity(Some(database), &renewed, tenant, session).await?;
    let rebound = ah_local_db::ExecutorGatewayStore::new(lease_db.pool())
        .rebind_serial(
            ah_local_db::DEFAULT_CELL_ID,
            &cert.vm_id,
            tenant,
            node_id,
            *epoch,
            renewed_serial,
        )
        .await
        .context("rebind the executor-gateway lease to the renewed SVID")?;
    anyhow::ensure!(
        rebound,
        "this gateway no longer holds the connection's lease"
    );
    Ok(renewed)
}

/// Whether a session-scoped connection may redeem the credential grant of
/// `command_id`: the command must be one delivered to this executor of this
/// organization, for the connection's own session (Executor-Enrollment
/// §3.1.1). Read on the gateway's own login from the durable command.
async fn command_is_for_session(
    database: Option<&Database>,
    executor_id: &str,
    org_id: &str,
    command_id: &str,
    session: &ah_local_db::SvidSessionScope,
) -> bool {
    let Some(database) = database else {
        return false;
    };
    match ah_local_db::CommandStore::new(database.pool())
        .delivery_of(command_id, executor_id, org_id)
        .await
    {
        Ok(Some((verb, payload))) => {
            crate::agent::command_dispatch_worker::request_of(&verb, payload.as_deref())
                .is_some_and(|request| request.session_id() == Some(session.session_id.as_str()))
        }
        Ok(None) => false,
        Err(error) => {
            warn!(
                executor_id = %executor_id,
                command_id = %command_id,
                error = %error,
                "could not read the command a credential redemption names"
            );
            false
        }
    }
}

/// The gateway-wide state every executor connection is served against.
///
/// One value is built per fleet listener and cloned into each accepted
/// connection's task: every field is a cheap handle onto state shared by all
/// connections of the gateway (and, for the optional registries, with the REST
/// stack), so a connection registering itself in one of them is visible to
/// every other reader of that same instance.
#[derive(Clone)]
pub struct ExecutorConnectionContext {
    /// The executor registry a connected executor is added to and removed
    /// from on disconnect.
    pub registry: ExecutorRegistry,
    /// The REST stack's executor presence registry, fed by the connection's
    /// heartbeats. `None` for callers that run no presence alerting.
    pub presence: Option<Arc<ah_rest_server::executor_presence::ExecutorPresenceRegistry>>,
    /// The org_id this gateway serves; a `Hello` for any other tenant is
    /// refused.
    pub expected_tenant_id: String,
    /// The durable store (SVID issuance rows, gateway ownership claims,
    /// feature inventory). `None` for database-less local modes.
    pub database: Option<Arc<Database>>,
    /// SC22 D1: optional static-route registry. When set, this is the
    /// same `StaticExecutorRouter` instance the REST stack consults to
    /// decide between local AgentHarborFS dispatch and executor pull-RPC
    /// dispatch; on disconnect we drop every route that targeted this
    /// executor so the next dispatch attempt routes-fresh through the
    /// launch endpoint instead of pulling against a torn-down QUIC
    /// connection.
    pub executor_router: Option<Arc<ah_rest_server::executor_routing::StaticExecutorRouter>>,
    /// The fleet-assignment host registry. A connected executor holding its
    /// gateway is a machine a task can be placed on, and assignment reads this
    /// registry and nothing else. `None` for callers with no REST stack.
    pub host_registry: Option<Arc<ah_rest_server::fleet_assignment::DynamicHostRegistry>>,
    /// The deployment's executor credential key (`AH_EXECUTOR_CREDENTIAL_KEY`),
    /// with which this gateway opens the credential grant an executor redeems
    /// for its command ([`redeem_executor_credentials`]). `None`: every
    /// redemption is refused.
    pub credential_key: Option<ah_local_db::ExecutorCredentialKey>,
    /// Signs the recording-upload tokens this gateway issues to enrolled
    /// executors ([`issue_recording_upload_token`], Self-Hosted-Fleet.md §3.5).
    /// `None` (no session signing secret): every request is refused.
    pub recording_upload_tokens:
        Option<ah_rest_server::recording_upload_auth::RecordingUploadTokens>,
}

/// The deployment's executor credential key from `AH_EXECUTOR_CREDENTIAL_KEY`,
/// if one is set. A value that does not decode is an error, never a silently
/// absent key.
pub fn executor_credential_key_from_env() -> Result<Option<ah_local_db::ExecutorCredentialKey>> {
    match ah_proc_contain::server_secrets::var(ah_local_db::EXECUTOR_CREDENTIAL_KEY_ENV) {
        Ok(raw) if !raw.trim().is_empty() => {
            ah_local_db::ExecutorCredentialKey::decode(&raw).map(Some).with_context(|| {
                format!(
                    "{} must be exactly 32 bytes as hex or base64",
                    ah_local_db::EXECUTOR_CREDENTIAL_KEY_ENV
                )
            })
        }
        _ => Ok(None),
    }
}

/// Answer an executor's [`ControlMessage::RedeemCredentials`]: release the
/// credentials of the command it names, burning the grant
/// (`specs/Durable-Execution-State-and-HA.md` §4, "No long-lived secrets in
/// durable payloads").
///
/// The executor and the organization are this connection's: the executor id
/// its certificate proved and the organization its issued SVID authorizes,
/// never anything the message says. The store releases a grant only when it is
/// bound to exactly those and to the named command, the reference matches,
/// the grant is unspent and unexpired, and the command is still in flight
/// ([`ah_local_db::ExecutorCredentialGrantStore::redeem`]). Every refusal is
/// answered identically, so a peer learns nothing about grants it may not
/// redeem; the reason is audited here, and no reference or credential value is
/// ever logged.
pub async fn redeem_executor_credentials(
    database: Option<&Database>,
    key: Option<&ah_local_db::ExecutorCredentialKey>,
    executor_id: &str,
    org_id: &str,
    request: &ah_connectivity::control_messages::RedeemCredentials,
) -> ControlMessage {
    let refused = |reason: &str| {
        warn!(
            target: "ah_audit",
            event = "executor_credential_redemption_refused",
            executor_id = %executor_id,
            org_id = %org_id,
            command_id = %request.command_id,
            reason = %reason,
            "refused an executor's credential redemption"
        );
        ControlMessage::CredentialRedemptionRefused(
            ah_connectivity::control_messages::CredentialRedemptionRefused {
                code: ah_executor_control_proto::CREDENTIALS_REFUSED_CODE.to_string(),
                message: None,
            },
        )
    };
    let (Some(database), Some(key)) = (database, key) else {
        return refused(
            "this gateway has no durable store or no AH_EXECUTOR_CREDENTIAL_KEY to redeem with",
        );
    };
    let binding = ah_local_db::GrantBinding {
        org_id,
        executor_id,
        command_id: &request.command_id,
    };
    let plaintext = match ah_local_db::ExecutorCredentialGrantStore::new(database.pool())
        .redeem(key, &binding, &request.reference)
        .await
    {
        Ok(plaintext) => plaintext,
        Err(error) => return refused(&error.to_string()),
    };
    match serde_json::from_slice::<ah_executor_control_proto::CredentialBundle>(&plaintext) {
        Ok(bundle) => {
            info!(
                target: "ah_audit",
                event = "executor_credential_redeemed",
                executor_id = %executor_id,
                org_id = %org_id,
                command_id = %request.command_id,
                credential_env = bundle.credential_env.len(),
                credential_files = bundle.credential_files.len(),
                "an executor redeemed its command's credential grant"
            );
            ControlMessage::CredentialsRedeemed(
                ah_connectivity::control_messages::CredentialsRedeemed { bundle },
            )
        }
        Err(_) => refused("the redeemed credential bundle does not decode"),
    }
}

/// The single refusal code of [`issue_recording_upload_token`]; the reason is
/// audited here and never told to the peer.
pub const RECORDING_UPLOAD_REFUSED_CODE: &str = "recording_upload_refused";

/// Answer an executor's [`ControlMessage::IssueRecordingUploadToken`]
/// (Self-Hosted-Fleet.md §3.5, "The executor's recording credential").
///
/// `executor_id` and `org_id` are this connection's SVID-proven identity. The
/// token is issued only for a session the hub placed on that executor
/// ([`ah_rest_server::recording_upload_auth::issue_recording_upload_token`]),
/// and lets the executor append to and finalize that session's recording, and
/// nothing else. No token value is ever logged.
pub async fn issue_recording_upload_token(
    database: Option<&Database>,
    tokens: Option<&ah_rest_server::recording_upload_auth::RecordingUploadTokens>,
    executor_id: &str,
    org_id: &str,
    request: &ah_connectivity::control_messages::IssueRecordingUploadToken,
) -> ControlMessage {
    use ah_connectivity::control_messages::{
        RecordingUploadTokenIssued, RecordingUploadTokenRefused,
    };
    match ah_rest_server::recording_upload_auth::issue_recording_upload_token(
        database,
        tokens,
        executor_id,
        org_id,
        &request.session_id,
    )
    .await
    {
        Ok((token, expires_in_secs)) => {
            info!(
                target: "ah_audit",
                event = "recording_upload_token_issued",
                executor_id = %executor_id,
                org_id = %org_id,
                session_id = %request.session_id,
                expires_in_secs,
                "issued an executor its session's recording-upload token"
            );
            ControlMessage::RecordingUploadTokenIssued(RecordingUploadTokenIssued {
                token,
                expires_in_secs,
            })
        }
        Err(reason) => {
            warn!(
                target: "ah_audit",
                event = "recording_upload_token_refused",
                executor_id = %executor_id,
                org_id = %org_id,
                session_id = %request.session_id,
                reason = %reason,
                "refused an executor's recording-upload token"
            );
            ControlMessage::RecordingUploadTokenRefused(RecordingUploadTokenRefused {
                code: RECORDING_UPLOAD_REFUSED_CODE.to_string(),
            })
        }
    }
}

/// Answer an executor's [`ControlMessage::IssueSessionImportToken`]
/// (Fleet-Session-Archive.md §3, "Authentication").
///
/// `executor_id`, `org_id` and `svid_serial_hex` are this connection's
/// SVID-proven identity. The token carries the SVID's owner and lets the
/// executor register the native sessions it imports and upload their
/// recordings, and nothing else
/// ([`ah_rest_server::recording_upload_auth::issue_session_import_token`]).
/// Every refusal is answered identically and audited here. No token value is
/// ever logged.
pub async fn issue_session_import_token(
    database: Option<&Database>,
    tokens: Option<&ah_rest_server::recording_upload_auth::RecordingUploadTokens>,
    executor_id: &str,
    org_id: &str,
    svid_serial_hex: &str,
) -> ControlMessage {
    use ah_connectivity::control_messages::{
        RecordingUploadTokenIssued, RecordingUploadTokenRefused,
    };
    match ah_rest_server::recording_upload_auth::issue_session_import_token(
        database,
        tokens,
        executor_id,
        org_id,
        svid_serial_hex,
    )
    .await
    {
        Ok((token, expires_in_secs)) => {
            info!(
                target: "ah_audit",
                event = "session_import_token_issued",
                executor_id = %executor_id,
                org_id = %org_id,
                expires_in_secs,
                "issued an executor its session-import token"
            );
            ControlMessage::RecordingUploadTokenIssued(RecordingUploadTokenIssued {
                token,
                expires_in_secs,
            })
        }
        Err(reason) => {
            warn!(
                target: "ah_audit",
                event = "session_import_token_refused",
                executor_id = %executor_id,
                org_id = %org_id,
                reason = %reason,
                "refused an executor's session-import token"
            );
            ControlMessage::RecordingUploadTokenRefused(RecordingUploadTokenRefused {
                code: RECORDING_UPLOAD_REFUSED_CODE.to_string(),
            })
        }
    }
}

/// Answer an executor's [`ControlMessage::IssueChatHistoryImportToken`]
/// (`specs/Hub-Synced-Session-Search.md` § "How a device obtains the import
/// token").
///
/// `executor_id` and `org_id` are this connection's SVID-proven identity. The
/// token lets the device send its chats to the hub's chat-history ingestion
/// route, and nothing else; a multi-tenant server, which does not serve that
/// route, refuses it
/// ([`ah_rest_server::recording_upload_auth::issue_chat_history_import_token`]).
/// Every refusal is answered identically and audited here. No token value is
/// ever logged.
pub async fn issue_chat_history_import_token(
    database: Option<&Database>,
    tokens: Option<&ah_rest_server::recording_upload_auth::RecordingUploadTokens>,
    executor_id: &str,
    org_id: &str,
) -> ControlMessage {
    use ah_connectivity::control_messages::RecordingUploadTokenIssued;
    match ah_rest_server::recording_upload_auth::issue_chat_history_import_token(
        database,
        tokens,
        executor_id,
        org_id,
    )
    .await
    {
        Ok((token, expires_in_secs)) => {
            info!(
                target: "ah_audit",
                event = "chat_history_import_token_issued",
                executor_id = %executor_id,
                org_id = %org_id,
                expires_in_secs,
                "issued an executor its chat-history import token"
            );
            ControlMessage::RecordingUploadTokenIssued(RecordingUploadTokenIssued {
                token,
                expires_in_secs,
            })
        }
        Err(reason) => refuse_chat_history_import_token(executor_id, org_id, &reason.to_string()),
    }
}

/// The audited refusal of a chat-history import token.
fn refuse_chat_history_import_token(
    executor_id: &str,
    org_id: &str,
    reason: &str,
) -> ControlMessage {
    warn!(
        target: "ah_audit",
        event = "chat_history_import_token_refused",
        executor_id = %executor_id,
        org_id = %org_id,
        reason = %reason,
        "refused an executor's chat-history import token"
    );
    ControlMessage::RecordingUploadTokenRefused(
        ah_connectivity::control_messages::RecordingUploadTokenRefused {
            code: RECORDING_UPLOAD_REFUSED_CODE.to_string(),
        },
    )
}

/// Handle a single executor QUIC connection.
///
/// This function implements the executor enrollment protocol:
/// 1. Accept the control stream from the executor
/// 2. Read and validate the Hello message
/// 3. Send HelloAck response
/// 4. Add executor to the registry
/// 5. Handle ongoing heartbeats until disconnect
///
/// # Arguments
///
/// * `connection` - The established QUIC connection
/// * `context` - The gateway-wide registries, store and tenant the
///   connection is served against (see [`ExecutorConnectionContext`])
///
/// # Security
///
/// The executor's identity is derived from the verified mTLS client
/// (SVID) certificate via [`executor_identity_from_peer_cert`], NOT from
/// the cleartext `Hello`. The `Hello.executor_id` claim is rejected
/// unless it matches the cert-derived `vm_id`, defeating cross-executor
/// impersonation (a holder of any valid SVID claiming a victim's
/// executor_id). The tenant is validated as an additional guard.
pub async fn handle_executor_connection(
    connection: quinn::Connection,
    context: ExecutorConnectionContext,
) -> Result<()> {
    let ExecutorConnectionContext {
        registry,
        presence,
        expected_tenant_id,
        database,
        executor_router,
        host_registry,
        credential_key,
        recording_upload_tokens,
    } = context;
    let expected_tenant_id = expected_tenant_id.as_str();
    let remote_addr = connection.remote_address();

    // Every refusal below closes the connection with its own application
    // close code and fixed reason (`refuse_hello`; Executor-Enrollment
    // §4.2.1), after delivering the refusing `HelloAck` where there is one.

    // Accept the first bidirectional stream (control stream)
    let (mut send, mut recv) = match connection.accept_bi().await {
        Ok(streams) => streams,
        Err(err) => {
            // In practice the connection is already lost, and closing it is a
            // no-op; done anyway so that no refusal path leaves it to a drop.
            refuse_hello(&connection, HelloRefusal::NoControlStream, None).await;
            return Err(err).context("accept control stream");
        }
    };

    // Read the Hello message from the executor
    let hello = match read_control_message(&mut recv).await {
        Ok(message) => message,
        Err(err) => {
            warn!(
                remote = %remote_addr,
                error = %format!("{err:#}"),
                refusal = HelloRefusal::Unreadable.name(),
                "rejecting executor connection: its first control message is unreadable"
            );
            refuse_hello(&connection, HelloRefusal::Unreadable, None).await;
            return Err(err).context("read Hello message");
        }
    };

    // Validate that we received a Hello message
    let hello_data = match hello {
        ControlMessage::Hello(h) => h,
        other => {
            let err_msg = format!("expected Hello, got {:?}", std::mem::discriminant(&other));
            warn!(
                remote = %remote_addr,
                error = %err_msg,
                refusal = HelloRefusal::NotHello.name(),
                "invalid enrollment message"
            );
            refuse_hello(&connection, HelloRefusal::NotHello, None).await;
            bail!("{}", err_msg);
        }
    };

    // SECURITY (executor-impersonation defense): the authoritative
    // executor identity is the SPIFFE `vm_id` in the verified mTLS client
    // (SVID) cert — NOT the cleartext `Hello.executor_id`. The mTLS
    // handshake (see `build_quic_server_config`) already verified the
    // cert chain to the AH CA and enforced the SAN allowlist; here we
    // bind the *specific* claimed identity to the cert so a holder of
    // any valid in-tenant SVID cannot register under a victim's
    // executor_id. Fail closed: no/invalid cert, absent/malformed SAN,
    // or a mismatch all reject the connection before it touches the
    // ExecutorRegistry / presence registry / feature store.
    let mut cert_identity = match executor_identity_from_peer_cert(&connection) {
        Ok(identity) => identity,
        Err(err) => {
            warn!(
                remote = %remote_addr,
                claimed_executor_id = %hello_data.executor_id,
                error = %format!("{err:#}"),
                "rejecting executor connection: could not establish identity from verified peer SVID cert"
            );
            refuse_hello(&connection, HelloRefusal::IdentityUnreadable, None).await;
            bail!("executor SVID identity required: {err:#}");
        }
    };

    if cert_identity.vm_id != hello_data.executor_id {
        warn!(
            remote = %remote_addr,
            claimed_executor_id = %hello_data.executor_id,
            cert_vm_id = %cert_identity.vm_id,
            cert_spiffe_id = %cert_identity.spiffe_id,
            "rejecting executor connection: Hello.executor_id does not match verified SVID identity (impersonation attempt)"
        );
        // Mirror the existing rejection shape so the executor sees a NACK.
        // Both ids are the executor's own: the one it claimed and the one its
        // own certificate names.
        let nack = refusing_hello_ack(
            &hello_data.authz_context.org_id,
            format!(
                "executor_id '{}' does not match verified SVID identity '{}'",
                hello_data.executor_id, cert_identity.vm_id
            ),
        );
        refuse_hello(
            &connection,
            HelloRefusal::Impersonation,
            Some((&mut send, nack)),
        )
        .await;
        bail!(
            "executor impersonation rejected: Hello.executor_id '{}' != SVID vm_id '{}'",
            hello_data.executor_id,
            cert_identity.vm_id
        );
    }

    // Fleet Connect M3: liveness of the presented identity, on every backend,
    // and the tenant it authorizes. The refusal message is the shared
    // `HELLO_ACK_SVID_NOT_ACTIVE` marker, which is what lets the executor tell
    // "re-run the mint" from "retry with what you have" (§2.4.1 long absence).
    let (authoritative_tenant_id, bound_session) =
        match check_presented_svid(database.as_deref(), &cert_identity, expected_tenant_id).await {
            Ok(live) => (live.tenant, live.session),
            Err(err) => {
                warn!(
                    remote = %remote_addr,
                    executor_id = %hello_data.executor_id,
                    serial = %cert_identity.serial_hex,
                    error = %err,
                    "rejecting executor connection: SVID is not active in the issuance store"
                );
                let nack = refusing_hello_ack(
                    &hello_data.authz_context.org_id,
                    ah_connectivity::control_messages::HELLO_ACK_SVID_NOT_ACTIVE.to_string(),
                );
                refuse_hello(
                    &connection,
                    HelloRefusal::SvidNotActive,
                    Some((&mut send, nack)),
                )
                .await;
                return Err(err);
            }
        };

    // Validate org_id (additional guard; the cert SAN is the primary
    // authority for *identity*, while the expected-tenant check binds the
    // connection to the fleet's tenant). The cert's trust domain governs
    // the tenant namespace.
    if let Err(err) = hello_data.validate_tenant(&authoritative_tenant_id) {
        warn!(
            remote = %remote_addr,
            executor_id = %hello_data.executor_id,
            error = %err,
            "tenant validation failed"
        );
        // Send rejection via HelloAck. The message names the organization
        // the executor claimed and the one its own SVID authorizes.
        let nack = refusing_hello_ack(
            &hello_data.authz_context.org_id,
            format!("tenant validation failed: {}", err),
        );
        refuse_hello(
            &connection,
            HelloRefusal::TenantMismatch,
            Some((&mut send, nack)),
        )
        .await;
        bail!("tenant validation failed: {}", err);
    }

    // Create enrolled executor entry. The tenant stored is the
    // server-side authoritative value, never the cleartext Hello claim.
    let executor =
        EnrolledExecutor::from_hello(&hello_data, &authoritative_tenant_id, connection.clone());
    let executor_id = executor.executor_id.clone();
    // The presence identity of this connection: the executor id AND the
    // organization its validated SVID authorizes. Its heartbeats, its
    // disconnect and its command claims name exactly this binding.
    let presence_binding =
        ah_local_db::OwnedExecutor::in_org(executor_id.clone(), authoritative_tenant_id.clone());

    info!(
        executor_id = %executor_id,
        remote = %remote_addr,
        org_id = %hello_data.authz_context.org_id,
        version = %hello_data.version,
        labels = ?hello_data.labels,
        feature_count = hello_data.features.len(),
        feature_set_hash = hello_data.feature_set_hash,
        "Executor enrolled successfully"
    );

    // M8.d wire-up: persist the executor's advertised feature set on
    // Hello receipt. Non-fatal on persistence errors — the executor is
    // still operational; we just lose capability-aware placement for
    // it until the next successful write.
    //
    // The rows are stamped with the server-side authoritative tenant (the
    // org of the exact SVID validated above), never the Hello claim. On
    // hosted PostgreSQL that stamp is the inventory's forced-RLS tenant key:
    // only this org's signed placement transactions can see these rows.
    if let Some(db) = database.as_deref() {
        if !hello_data.features.is_empty() {
            let store = ExecutorFeaturesStore::new(db.pool());
            match store
                .replace_features_for_org(
                    &hello_data.executor_id,
                    &authoritative_tenant_id,
                    &hello_data.features,
                )
                .await
            {
                Ok(()) => {
                    info!(
                        executor_id = %executor_id,
                        feature_count = hello_data.features.len(),
                        "Persisted executor features on Hello"
                    );
                }
                Err(err) => {
                    warn!(
                        executor_id = %executor_id,
                        error = %err,
                        "Failed to persist executor features on Hello (continuing without persistence)"
                    );
                }
            }
        }
    }

    // Claim durable ownership BEFORE acknowledging or publishing the live
    // connection. A gateway that cannot prove ownership must not dispatch work
    // or appear available: the executor reconnects to another replica (or
    // retries after the short lease expires).
    let gateway_claim: Option<(Arc<Database>, String, i64)> = match database.as_ref() {
        Some(db) => {
            let node_id = gateway_node_id();
            let store = ah_local_db::ExecutorGatewayStore::new(db.pool());
            // The lease is this organization's own: one executor id holds one
            // lease per organization, so another organization's executor under
            // the same id never fences this connection out, nor this one it.
            // The organization is the one the presented SVID authorizes.
            match store
                .claim_authorized(
                    ah_local_db::DEFAULT_CELL_ID,
                    &executor_id,
                    &authoritative_tenant_id,
                    &node_id,
                    GATEWAY_LEASE_TTL_SECS,
                    &cert_identity.serial_hex,
                )
                .await
            {
                Ok(claim) if claim.claimed => {
                    info!(
                        executor_id = %executor_id,
                        owner_node = %node_id,
                        epoch = claim.epoch,
                        "claimed executor-gateway ownership before HelloAck"
                    );
                    Some((db.clone(), node_id, claim.epoch))
                }
                Ok(claim) => {
                    let nack = refusing_hello_ack(
                        &authoritative_tenant_id,
                        "executor connection is owned by another gateway".to_string(),
                    );
                    refuse_hello(
                        &connection,
                        HelloRefusal::GatewayClaimHeld,
                        Some((&mut send, nack)),
                    )
                    .await;
                    bail!(
                        "executor gateway ownership is held by {:?} at epoch {}",
                        claim.owner_node,
                        claim.epoch
                    );
                }
                Err(err) => {
                    let nack = refusing_hello_ack(
                        &authoritative_tenant_id,
                        "executor gateway ownership is unavailable".to_string(),
                    );
                    refuse_hello(
                        &connection,
                        HelloRefusal::GatewayClaimUnavailable,
                        Some((&mut send, nack)),
                    )
                    .await;
                    return Err(err).context("claim durable executor-gateway ownership");
                }
            }
        }
        None => None,
    };

    // Send HelloAck
    let ack = HelloAck {
        org_id: authoritative_tenant_id.clone(),
        authorized: true,
        message: Some("Welcome to the fleet".to_string()),
        authorized_at: Utc::now(),
    };
    send_control_message(&mut send, &ControlMessage::HelloAck(ack)).await?;

    // Add executor to registry
    registry.add(executor).await;
    // Logged only now: the gateway holds the executor's ownership claim and has
    // answered its Hello, so a connection refused above is never reported as
    // accepted (specs/Fleet-Observability.md § 3.4).
    info!(
        event = "executor_accepted",
        executor_id = %executor_id,
        remote = %remote_addr,
        org_id = %authoritative_tenant_id,
        "the gateway accepted an executor connection"
    );

    // A machine a compute order bought may have enrolled: record it on the
    // approved order it matches (AQ8, FBAL-AREQ9). The facts are what its
    // verified connection reported, and its enrollment instant is the first
    // SVID its organization issued it (the issuance store, never the Hello),
    // so a machine enrolled before an order's approval, or one that merely
    // reconnects, verifies nothing. The check never affects the connection.
    if let Some(db) = database.as_deref() {
        let enrolled_at = executor_enrolled_at(db, &cert_identity.serial_hex).await;
        let facts = ah_rest_server::compute_orders::ExecutorFacts::from_hello(
            &executor_id,
            &hello_data.labels,
            &hello_data.resources,
            &hello_data.features,
            enrolled_at,
        );
        ah_rest_server::compute_orders::report_enrollment(db, &authoritative_tenant_id, &facts)
            .await;
    }

    // And make it placeable. Fleet assignment resolves
    // `fleet.required_hosts` against the REST host registry, so an executor
    // that is enrolled, connected and holding its gateway was still invisible
    // to placement until this call — which is why naming a real machine failed
    // with "host not available in registry" while fictional seeded hosts
    // resolved fine. The OS comes from the `Hello` labels the executor
    // advertises; an executor too old to send one is registered without a
    // usable OS rather than guessed at, so an OS-shaped fleet request will not
    // match it.
    if let Some(hosts) = host_registry.as_ref() {
        // `OperatingSystem` has no string parser, and the label is whatever the
        // executor's `std::env::consts::OS` reported, so the mapping is spelled
        // out. An unrecognized value is NOT guessed at: a wrong OS would place
        // Linux work on a macOS machine, which is worse than refusing to place
        // it at all.
        let os = hello_data.labels.get("os").map(String::as_str).and_then(|label| match label {
            "linux" => Some(ah_domain_types::OperatingSystem::Linux),
            "macos" => Some(ah_domain_types::OperatingSystem::Macos),
            "windows" => Some(ah_domain_types::OperatingSystem::Windows),
            _ => None,
        });
        match os {
            Some(os) => {
                let mut host =
                    ah_rest_server::fleet_assignment::AvailableHost::new(executor_id.clone(), os);
                host.org_id = Some(authoritative_tenant_id.clone());
                hosts.register(host);
                // INFO, not debug: "this machine became placeable" is a fleet
                // membership event an operator needs in a default-level log,
                // and its absence is the symptom when a task cannot be placed.
                info!(
                    executor_id = %executor_id,
                    os = ?os,
                    "registered executor as an assignable fleet host"
                );
            }
            None => {
                warn!(
                    executor_id = %executor_id,
                    advertised = ?hello_data.labels.get("os"),
                    "executor advertised no recognizable OS label; it will not be \
                     placeable by OS-shaped fleet requirements"
                );
            }
        }
    }

    let executor_count = registry.count().await;
    debug!(
        executor_id = %executor_id,
        total_executors = executor_count,
        "Executor added to registry"
    );

    // SC3 / LR4: mirror the connected executor into the REST-side
    // ExecutorPresenceRegistry so the `/vm-sessions/launch` handler's
    // await loop (which polls the presence registry, NOT this fleet
    // ExecutorRegistry) observes the row and returns `status="ready"`.
    // The vm_id is the same as `executor_id` per the LR2 convention:
    // the in-VM daemon derives its Hello.executor_id from the
    // bootstrap.json's `vm_id`, which the REST handler stamps onto
    // the JWT scope and uses as the presence-registry key.
    if let Some(presence_registry) = presence.as_ref() {
        let now = Instant::now();
        // Fleet Connect M3 / §2.4.4: record HOW this executor joined the fleet,
        // resolved from the issuance row behind the SVID it just presented — not
        // from anything it claimed. An `auto` executor's later
        // `Degraded → Lost → Reaped` walk is a closed laptop lid and must not
        // raise the operator alert an `operator` host vanishing raises (§6.7.1).
        let source = ah_rest_server::executor_presence::resolve_enrollment_provenance(
            database.as_deref(),
            &executor_id,
            &cert_identity.serial_hex,
        )
        .await;
        // The row is this organization's own: an attested executor id is
        // not unique across organizations, so another organization's
        // executor connected here under the same id keeps its own row.
        presence_registry
            .register_in_org(
                &executor_id,
                &authoritative_tenant_id,
                &executor_id,
                source,
                now,
            )
            .await;
        debug!(
            executor_id = %executor_id,
            source = ?source,
            "resolved executor enrollment provenance for presence alerting"
        );
        // SC7: stash the live `quinn::Connection` so REST handlers
        // (notably `POST /api/v1/vm-sessions/launch`) can dispatch
        // pull-RPC calls (e.g. `ExecuteAgent`) into the in-VM daemon
        // without having to re-establish a QUIC connection.
        presence_registry
            .set_authorized_connection(&executor_id, &authoritative_tenant_id, connection.clone())
            .await;
        debug!(
            executor_id = %executor_id,
            "Mirrored executor into REST ExecutorPresenceRegistry (with connection)"
        );
    }

    // SC3 / LR4: the in-VM daemon's first Hello already EOF-finished
    // the bidi recv side (per `send_control_message`'s one-shot-stream
    // convention), so trying to read more control frames from the same
    // `recv` would immediately return "empty control message" and tear
    // the connection down before the in-VM client even reads the
    // HelloAck. Instead, drop the now-drained bidi stream halves and
    // run a fan-in over (a) connection close, (b) any subsequent bidi
    // stream the in-VM opens for a control frame (e.g. Goodbye), and
    // (c) uni heartbeat streams. The presence-registry row stays
    // `Available` for the duration so the REST `/vm-sessions/launch`
    // handler's await-loop completes.
    drop(send);
    drop(recv);

    let mut gateway_renewal = tokio::time::interval(GATEWAY_LEASE_RENEW_INTERVAL);
    gateway_renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // M8.e: when this connection last asked its executor to re-announce its
    // features (`None`: no request is outstanding).
    let mut reannounce_requested_at: Option<Instant> = None;
    let mut heartbeat_rejections = HeartbeatRejections::default();
    loop {
        tokio::select! {
            biased;
            _ = connection.closed() => {
                debug!(
                    executor_id = %executor_id,
                    "QUIC connection closed by peer"
                );
                break;
            }
            _ = gateway_renewal.tick() => {
                // Executor-Enrollment §3.1.1: the live connection follows its
                // SVID, on every backend that keeps an issuance store.
                if database.is_some() {
                    if let Err(err) = recheck_live_identity(
                        database.as_deref(),
                        &cert_identity,
                        &authoritative_tenant_id,
                        bound_session.as_ref(),
                    )
                    .await
                    {
                        warn!(
                            target: "ah_audit",
                            event = "executor_connection_closed_svid_inactive",
                            executor_id = %executor_id,
                            org_id = %authoritative_tenant_id,
                            serial = %cert_identity.serial_hex,
                            error = %err,
                            "executor SVID is no longer active; closing connection fail-closed"
                        );
                        close_for_inactive_svid(&connection);
                        break;
                    }
                }
                if let Some((db, node_id, epoch)) = gateway_claim.as_ref() {
                    let store = ah_local_db::ExecutorGatewayStore::new(db.pool());
                    match store
                        .renew(
                            ah_local_db::DEFAULT_CELL_ID,
                            &executor_id,
                            &authoritative_tenant_id,
                            node_id,
                            *epoch,
                            GATEWAY_LEASE_TTL_SECS,
                        )
                        .await
                    {
                        Ok(true) => {
                            debug!(executor_id = %executor_id, epoch, "renewed executor-gateway lease");
                        }
                        Ok(false) => {
                            warn!(executor_id = %executor_id, epoch, "lost executor-gateway lease; closing connection");
                            break;
                        }
                        Err(err) => {
                            warn!(executor_id = %executor_id, error = %err, "executor-gateway lease renewal failed; closing connection fail-closed");
                            break;
                        }
                    }
                }
            }
            uni = connection.accept_uni() => {
                match uni {
                    Ok(mut uni_recv) => {
                        // M10 in-VM heartbeats arrive as a single-byte
                        // marker on a uni stream. Drain to EOF and
                        // feed the presence FSM so the row stays
                        // `Available`.
                        let mut sink = [0u8; 16];
                        loop {
                            match uni_recv.read(&mut sink).await {
                                Ok(Some(0)) | Ok(None) => break,
                                Ok(Some(_)) => continue,
                                Err(err) => {
                                    debug!(
                                        executor_id = %executor_id,
                                        error = %err,
                                        "uni heartbeat stream read error"
                                    );
                                    break;
                                }
                            }
                        }
                        debug!(
                            executor_id = %executor_id,
                            "received uni heartbeat"
                        );
                        if let Some(presence_registry) = presence.as_ref() {
                            let _ = presence_registry
                                .record_heartbeat_for(&presence_binding, Instant::now())
                                .await;
                        }
                    }
                    Err(err) => {
                        debug!(
                            executor_id = %executor_id,
                            error = %err,
                            "accept_uni failed; treating as disconnect"
                        );
                        break;
                    }
                }
            }
            bi = connection.accept_bi() => {
                match bi {
                    Ok((mut bi_send, mut bi_recv)) => {
                        // A subsequent bidi stream may carry Heartbeat,
                        // Goodbye, or FeaturesReannounceResponse frames.
                        // Read until EOF (one-shot per stream) and
                        // dispatch. The access point's only reply on such a
                        // stream is a heartbeat's FeaturesReannounceRequest.
                        let message = read_control_message(&mut bi_recv).await;
                        // Executor-Enrollment §3.1.1: nothing is released on a
                        // connection whose SVID is no longer active. Checked
                        // again here, not only with the lease renewal, so a
                        // revocation takes effect before the next grant or
                        // token rather than up to one renewal later.
                        if let Ok(
                            ControlMessage::RedeemCredentials(_)
                            | ControlMessage::IssueRecordingUploadToken(_)
                            | ControlMessage::IssueSessionImportToken(_)
                            | ControlMessage::IssueChatHistoryImportToken(_),
                        ) = &message
                        {
                            if let Err(err) = recheck_live_identity(
                                database.as_deref(),
                                &cert_identity,
                                &authoritative_tenant_id,
                                bound_session.as_ref(),
                            )
                            .await
                            {
                                warn!(
                                    target: "ah_audit",
                                    event = "executor_connection_closed_svid_inactive",
                                    executor_id = %executor_id,
                                    org_id = %authoritative_tenant_id,
                                    serial = %cert_identity.serial_hex,
                                    error = %err,
                                    "refused a request on a connection whose SVID is no longer \
                                     active; closing connection fail-closed"
                                );
                                let refusal = match &message {
                                    Ok(ControlMessage::RedeemCredentials(_)) => {
                                        ControlMessage::CredentialRedemptionRefused(
                                            ah_connectivity::control_messages::CredentialRedemptionRefused {
                                                code: ah_executor_control_proto::CREDENTIALS_REFUSED_CODE
                                                    .to_string(),
                                                message: None,
                                            },
                                        )
                                    }
                                    _ => ControlMessage::RecordingUploadTokenRefused(
                                        ah_connectivity::control_messages::RecordingUploadTokenRefused {
                                            code: RECORDING_UPLOAD_REFUSED_CODE.to_string(),
                                        },
                                    ),
                                };
                                let _ = send_control_message(&mut bi_send, &refusal).await;
                                close_for_inactive_svid(&connection);
                                break;
                            }
                        }
                        match message {
                            Ok(ControlMessage::Heartbeat(hb)) => {
                                let tenant_check = hb.validate_tenant(&authoritative_tenant_id);
                                heartbeat_rejections.observe(&executor_id, tenant_check.as_ref().err());
                                if tenant_check.is_ok() {
                                    if let Some(exec_lock) = registry
                                        .get_in(&executor_id, &authoritative_tenant_id)
                                        .await
                                    {
                                        let mut exec = exec_lock.write().await;
                                        exec.last_heartbeat = hb.timestamp;
                                        exec.running_tasks = hb.running_tasks;
                                        exec.free_slots = hb.free_slots;
                                    }
                                    if let Some(presence_registry) = presence.as_ref() {
                                        let _ = presence_registry
                                            .record_heartbeat_for(
                                                &presence_binding,
                                                Instant::now(),
                                            )
                                            .await;
                                    }
                                    // M8.e: the heartbeat's health diff and
                                    // feature-set hash, against this
                                    // connection's own organization's
                                    // inventory.
                                    if let Some(db) = database.as_deref() {
                                        let diverged = apply_heartbeat_features(
                                            db,
                                            &executor_id,
                                            &authoritative_tenant_id,
                                            &hb,
                                        )
                                        .await;
                                        let outstanding = reannounce_requested_at
                                            .is_some_and(|at| {
                                                at.elapsed() < FEATURES_REANNOUNCE_RETRY
                                            });
                                        if diverged && !outstanding {
                                            match request_features_reannounce(
                                                &mut bi_send,
                                                &executor_id,
                                            )
                                            .await
                                            {
                                                Ok(()) => {
                                                    reannounce_requested_at = Some(Instant::now());
                                                }
                                                Err(err) => {
                                                    warn!(
                                                        executor_id = %executor_id,
                                                        error = %err,
                                                        "Failed to request a feature re-announce"
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(ControlMessage::FeaturesReannounceResponse(response)) => {
                                if reannounce_requested_at.take().is_none() {
                                    warn!(
                                        executor_id = %executor_id,
                                        "Ignoring a FeaturesReannounceResponse nobody requested"
                                    );
                                } else if let Some(db) = database.as_deref() {
                                    if let Err(err) = persist_features_reannounce(
                                        db,
                                        &executor_id,
                                        &authoritative_tenant_id,
                                        &response,
                                    )
                                    .await
                                    {
                                        warn!(
                                            executor_id = %executor_id,
                                            error = %format!("{err:#}"),
                                            "Failed to persist re-announced features (continuing)"
                                        );
                                    }
                                }
                            }
                            Ok(ControlMessage::Goodbye(goodbye)) => {
                                info!(
                                    executor_id = %executor_id,
                                    reason = %goodbye.reason,
                                    "Executor sent Goodbye"
                                );
                                let _ = bi_send.finish();
                                break;
                            }
                            // Batch S2: the executor redeems its command's
                            // single-use credential reference, bound to this
                            // connection's SVID-proven executor and
                            // organization.
                            Ok(ControlMessage::RedeemCredentials(redeem)) => {
                                // A session-scoped identity redeems only its own
                                // session's credentials (§3.1.1).
                                let in_scope = match bound_session.as_ref() {
                                    None => true,
                                    Some(session) => {
                                        command_is_for_session(
                                            database.as_deref(),
                                            &executor_id,
                                            &authoritative_tenant_id,
                                            &redeem.command_id,
                                            session,
                                        )
                                        .await
                                    }
                                };
                                let answer = if in_scope {
                                    redeem_executor_credentials(
                                        database.as_deref(),
                                        credential_key.as_ref(),
                                        &executor_id,
                                        &authoritative_tenant_id,
                                        &redeem,
                                    )
                                    .await
                                } else {
                                    warn!(
                                        target: "ah_audit",
                                        event = "executor_credential_redemption_refused",
                                        executor_id = %executor_id,
                                        org_id = %authoritative_tenant_id,
                                        command_id = %redeem.command_id,
                                        reason = "the command is not for the session this identity is bound to",
                                        "refused an executor's credential redemption"
                                    );
                                    ControlMessage::CredentialRedemptionRefused(
                                        ah_connectivity::control_messages::CredentialRedemptionRefused {
                                            code: ah_executor_control_proto::CREDENTIALS_REFUSED_CODE
                                                .to_string(),
                                            message: None,
                                        },
                                    )
                                };
                                if let Err(err) = send_control_message(&mut bi_send, &answer).await
                                {
                                    warn!(
                                        executor_id = %executor_id,
                                        command_id = %redeem.command_id,
                                        error = %err,
                                        "Failed to answer a credential redemption"
                                    );
                                }
                            }
                            // Self-Hosted-Fleet M5: the executor asks for the
                            // recording-upload token of a session placed on it,
                            // bound to this connection's SVID-proven executor
                            // and organization.
                            Ok(ControlMessage::IssueRecordingUploadToken(ask)) => {
                                // A session-scoped identity gets only its own
                                // session's recording token (§3.1.1).
                                let answer = if bound_session
                                    .as_ref()
                                    .is_some_and(|session| session.session_id != ask.session_id)
                                {
                                    warn!(
                                        target: "ah_audit",
                                        event = "recording_upload_token_refused",
                                        executor_id = %executor_id,
                                        org_id = %authoritative_tenant_id,
                                        session_id = %ask.session_id,
                                        reason = "another session than the one this identity is bound to",
                                        "refused an executor's recording-upload token"
                                    );
                                    ControlMessage::RecordingUploadTokenRefused(
                                        ah_connectivity::control_messages::RecordingUploadTokenRefused {
                                            code: RECORDING_UPLOAD_REFUSED_CODE.to_string(),
                                        },
                                    )
                                } else {
                                    issue_recording_upload_token(
                                        database.as_deref(),
                                        recording_upload_tokens.as_ref(),
                                        &executor_id,
                                        &authoritative_tenant_id,
                                        &ask,
                                    )
                                    .await
                                };
                                if let Err(err) = send_control_message(&mut bi_send, &answer).await
                                {
                                    warn!(
                                        executor_id = %executor_id,
                                        session_id = %ask.session_id,
                                        error = %err,
                                        "Failed to answer a recording-upload token request"
                                    );
                                }
                            }
                            // Fleet-Session-Archive FSA4: the executor asks
                            // for a token to import its native sessions,
                            // bound to this connection's SVID-proven executor,
                            // organization and owner.
                            Ok(ControlMessage::IssueSessionImportToken(_)) => {
                                // A per-session VM imports nothing: it serves
                                // one placed session (§3.1.1).
                                let answer = if bound_session.is_some() {
                                    warn!(
                                        target: "ah_audit",
                                        event = "session_import_token_refused",
                                        executor_id = %executor_id,
                                        org_id = %authoritative_tenant_id,
                                        reason = "a session-scoped identity imports no sessions",
                                        "refused an executor's session-import token"
                                    );
                                    ControlMessage::RecordingUploadTokenRefused(
                                        ah_connectivity::control_messages::RecordingUploadTokenRefused {
                                            code: RECORDING_UPLOAD_REFUSED_CODE.to_string(),
                                        },
                                    )
                                } else {
                                    issue_session_import_token(
                                        database.as_deref(),
                                        recording_upload_tokens.as_ref(),
                                        &executor_id,
                                        &authoritative_tenant_id,
                                        &cert_identity.serial_hex,
                                    )
                                    .await
                                };
                                if let Err(err) = send_control_message(&mut bi_send, &answer).await
                                {
                                    warn!(
                                        executor_id = %executor_id,
                                        error = %err,
                                        "Failed to answer a session-import token request"
                                    );
                                }
                            }
                            // HSS6: the executor asks for a token to send this
                            // device's chats to the hub's chat-history import,
                            // bound to this connection's SVID-proven executor
                            // and organization.
                            Ok(ControlMessage::IssueChatHistoryImportToken(_)) => {
                                // A per-session VM serves one placed agent
                                // session (§3.1.1), and an agent session must
                                // not write the owner's chat history.
                                let answer = if bound_session.is_some() {
                                    refuse_chat_history_import_token(
                                        &executor_id,
                                        &authoritative_tenant_id,
                                        "a session-scoped identity sends no chats",
                                    )
                                } else {
                                    issue_chat_history_import_token(
                                        database.as_deref(),
                                        recording_upload_tokens.as_ref(),
                                        &executor_id,
                                        &authoritative_tenant_id,
                                    )
                                    .await
                                };
                                if let Err(err) = send_control_message(&mut bi_send, &answer).await
                                {
                                    warn!(
                                        executor_id = %executor_id,
                                        error = %err,
                                        "Failed to answer a chat-history import token request"
                                    );
                                }
                            }
                            // Account Limits AL17: the executor reports the
                            // limit observations of the sessions it runs,
                            // stored under this connection's SVID-proven
                            // executor id and organization.
                            Ok(ControlMessage::ReportAccountLimitObservations(report)) => {
                                let answer =
                                    match ah_rest_server::enrollment::account_limits::report_executor_observations(
                                        database.as_deref(),
                                        &executor_id,
                                        &authoritative_tenant_id,
                                        &report,
                                    )
                                    .await
                                    {
                                        Ok(reported) => {
                                            ControlMessage::AccountLimitObservationsReported(reported)
                                        }
                                        Err(refused) => {
                                            ControlMessage::AccountLimitObservationsRefused(refused)
                                        }
                                    };
                                if let Err(err) = send_control_message(&mut bi_send, &answer).await
                                {
                                    warn!(
                                        executor_id = %executor_id,
                                        error = %err,
                                        "Failed to answer an account-limit report"
                                    );
                                }
                            }
                            // Executor-Enrollment §3.1.1: the executor renewed its
                            // SVID and now answers for the renewed serial.
                            Ok(ControlMessage::SvidRenewed(renewed)) => {
                                let answer = match adopt_renewed_svid(
                                    database.as_deref(),
                                    gateway_claim.as_ref(),
                                    &cert_identity,
                                    &authoritative_tenant_id,
                                    bound_session.as_ref(),
                                    &renewed.serial_hex,
                                )
                                .await
                                {
                                    Ok(adopted) => {
                                        info!(
                                            target: "ah_audit",
                                            event = "executor_svid_renewal_adopted",
                                            executor_id = %executor_id,
                                            org_id = %authoritative_tenant_id,
                                            serial = %cert_identity.serial_hex,
                                            renewed_serial = %adopted.serial_hex,
                                            "the live connection now answers for the renewed SVID"
                                        );
                                        cert_identity = adopted;
                                        ControlMessage::SvidRenewalAccepted(
                                            ah_connectivity::control_messages::SvidRenewalAccepted {},
                                        )
                                    }
                                    Err(err) => {
                                        warn!(
                                            target: "ah_audit",
                                            event = "executor_svid_renewal_refused",
                                            executor_id = %executor_id,
                                            org_id = %authoritative_tenant_id,
                                            serial = %cert_identity.serial_hex,
                                            renewed_serial = %renewed.serial_hex,
                                            error = %format!("{err:#}"),
                                            "refused to adopt a renewed SVID; the connection keeps its \
                                             current one"
                                        );
                                        ControlMessage::SvidRenewalRefused(
                                            ah_connectivity::control_messages::SvidRenewalRefused {
                                                code: ah_connectivity::control_messages::SVID_RENEWED_REFUSED_CODE
                                                    .to_string(),
                                            },
                                        )
                                    }
                                };
                                if let Err(err) = send_control_message(&mut bi_send, &answer).await
                                {
                                    warn!(
                                        executor_id = %executor_id,
                                        error = %err,
                                        "Failed to answer a renewed SVID"
                                    );
                                }
                            }
                            Ok(other) => {
                                warn!(
                                    executor_id = %executor_id,
                                    message_type = ?std::mem::discriminant(&other),
                                    "Unexpected control message on follow-up bidi"
                                );
                            }
                            Err(err) => {
                                debug!(
                                    executor_id = %executor_id,
                                    error = %err,
                                    "follow-up bidi read error"
                                );
                            }
                        }
                        let _ = bi_send.finish();
                    }
                    Err(err) => {
                        debug!(
                            executor_id = %executor_id,
                            error = %err,
                            "accept_bi failed; treating as disconnect"
                        );
                        break;
                    }
                }
            }
        }
    }

    // Durable-Execution-State-and-HA M5 (§4): release gateway ownership on a
    // clean disconnect so a peer can claim immediately (no need to wait for the
    // DB-time lease to expire). Fenced on (owner_node, epoch): if a peer already
    // reclaimed the entry (e.g. we paused past the lease), the release is a
    // no-op and does not steal the peer's ownership. Any commands this gateway
    // had claimed expire and are reclaimed+redelivered by the new owner.
    if let Some((db, node_id, epoch)) = gateway_claim.as_ref() {
        let store = ah_local_db::ExecutorGatewayStore::new(db.pool());
        match store
            .release(
                ah_local_db::DEFAULT_CELL_ID,
                &executor_id,
                &authoritative_tenant_id,
                node_id,
                *epoch,
            )
            .await
        {
            Ok(true) => {
                info!(executor_id = %executor_id, "M5: released executor-gateway ownership on disconnect")
            }
            Ok(false) => {
                debug!(executor_id = %executor_id, "M5: gateway release was a no-op (peer already reclaimed)")
            }
            Err(err) => {
                warn!(executor_id = %executor_id, error = %err, "M5: gateway release failed")
            }
        }
    }

    // Remove this connection's entry from the registry on disconnect; another
    // organization's executor under the same id is a different entry.
    let removed = registry
        .remove_if_connection_matches(&executor_id, &authoritative_tenant_id, &connection)
        .await;

    // A newer connection of the same executor (a hand-over's successor, or a
    // reconnect that beat this connection's timeout) already holds the
    // executor: its registry entry, presence, feature inventory and session
    // routes are the newer connection's, and this close must not undo them.
    // The lease above is fenced by its epoch and the presence below by its
    // connection; the registry entry decides for the rest
    // (`specs/Auto-Daemonization.md` § Automatic fleet enrollment, step 4).
    if removed.is_none() && registry.get_in(&executor_id, &authoritative_tenant_id).await.is_some()
    {
        info!(
            executor_id = %executor_id,
            remote = %remote_addr,
            "Executor connection closed after a newer connection of the same executor took over; its registration stays"
        );
        return Ok(());
    }

    // A disconnected executor is not a placement target. Leaving it registered
    // would let assignment pick a machine whose QUIC connection is gone, which
    // is the failure the seeded mock hosts produced in a different way.
    if let Some(hosts) = host_registry.as_ref() {
        hosts.unregister(&executor_id);
    }

    // SC3 / LR4: drop the row from the REST presence registry too so
    // a stale `Available` entry doesn't survive the QUIC tear-down.
    // The presence FSM has its own `Lost → Reaped` decay, but on a
    // clean disconnect (Goodbye / stream closed) we want the row gone
    // immediately.
    if let Some(presence_registry) = presence.as_ref() {
        // Only the exact connection being torn down may remove the binding and
        // presence row. A newer same-node reconnect may already own a higher
        // durable epoch under the same executor id, and another organization's
        // executor under the same id is a different binding altogether.
        if presence_registry
            .forget_connection_if_matches(&presence_binding, &connection)
            .await
        {
            presence_registry.forget_binding(&presence_binding).await;
        }
    }

    // M8.d wire-up: clear the executor's persisted feature inventory
    // on disconnect so capability-aware placement immediately stops
    // returning this executor. Non-fatal on persistence errors. Only the rows
    // of the organization this connection's SVID authorized are cleared: an
    // executor id is not unique across organizations.
    if let Some(db) = database.as_deref() {
        let store = ExecutorFeaturesStore::new(db.pool());
        if let Err(err) =
            store.clear_for_executor_of_org(&executor_id, &authoritative_tenant_id).await
        {
            warn!(
                executor_id = %executor_id,
                error = %err,
                "Failed to clear executor features on disconnect"
            );
        } else {
            debug!(
                executor_id = %executor_id,
                "Cleared executor features on disconnect"
            );
        }
    }

    // SC22 D1 (closes SC9 D1): drop every static-route entry that
    // targeted this executor. Without this, sessions that were
    // dispatched here keep a dangling `ExecutorPullClient` Arc that
    // wraps a torn-down QUIC connection, and the next REST pull-RPC
    // (`GET /sessions/{id}/diff`, `…/branches`, etc.) fails late
    // instead of falling back to local AgentHarborFS or surfacing
    // `503 executor_unreachable` immediately. Only this organization's
    // routes (and routes bound to no organization) go: another
    // organization's executor under the same id may still be connected.
    if let Some(router) = executor_router.as_ref() {
        let removed =
            router.forget_routes_for_executor(&executor_id, &authoritative_tenant_id).await;
        if removed > 0 {
            debug!(
                executor_id = %executor_id,
                removed,
                "Dropped stale executor routes on disconnect"
            );
        }
    }

    info!(
        executor_id = %executor_id,
        remote = %remote_addr,
        "Executor disconnected and removed from registry"
    );

    Ok(())
}

/// How long a `FeaturesReannounceRequest` stays outstanding (M8.e): a
/// further heartbeat whose hash still diverges sends another only after this.
const FEATURES_REANNOUNCE_RETRY: Duration = Duration::from_secs(30);

/// Apply a follow-up `Heartbeat`'s feature fields to the inventory of
/// `org_id`'s executor `executor_id` (Executor-Enrollment §6.8, M8.e), and
/// report whether the executor must re-announce.
///
/// The health diff is applied first, in place
/// ([`ExecutorFeaturesStore::apply_health_diff_of_org`]); then a non-zero
/// `feature_set_hash` is compared with the hash of the stored inventory
/// ([`ExecutorFeaturesStore::get_feature_set_hash_of_org`]). Returns `true`
/// when they differ, including when the organization has no stored
/// inventory. Both name the connection's own organization: the gateway's
/// inventory policy is organization-agnostic, and one executor id can carry
/// one inventory per organization. Persistence errors are logged and treated
/// as "no drift": the executor is still operational.
async fn apply_heartbeat_features(
    database: &Database,
    executor_id: &str,
    org_id: &str,
    heartbeat: &ah_connectivity::control_messages::Heartbeat,
) -> bool {
    let store = ExecutorFeaturesStore::new(database.pool());
    if let Some(diff) = heartbeat.feature_health_diff.as_ref().filter(|diff| !diff.is_empty()) {
        match store.apply_health_diff_of_org(executor_id, org_id, diff).await {
            Ok(updated) if updated < diff.len() => {
                warn!(
                    executor_id = %executor_id,
                    named = diff.len(),
                    updated,
                    "Heartbeat health diff updated fewer features than it names"
                );
            }
            Ok(updated) => {
                debug!(executor_id = %executor_id, updated, "Applied heartbeat health diff");
            }
            Err(err) => {
                warn!(
                    executor_id = %executor_id,
                    error = %err,
                    "Failed to apply heartbeat health diff (continuing)"
                );
            }
        }
    }
    if heartbeat.feature_set_hash == 0 {
        return false;
    }
    match store.get_feature_set_hash_of_org(executor_id, org_id).await {
        Ok(stored) => {
            let diverged = stored != Some(heartbeat.feature_set_hash);
            if diverged {
                info!(
                    executor_id = %executor_id,
                    reported = heartbeat.feature_set_hash,
                    stored = ?stored,
                    "Heartbeat feature-set hash diverges from the stored inventory"
                );
            }
            diverged
        }
        Err(err) => {
            warn!(
                executor_id = %executor_id,
                error = %err,
                "Failed to read the stored feature-set hash (continuing)"
            );
            false
        }
    }
}

/// Ask the executor to re-announce its features (M8.e) by answering its
/// heartbeat's stream with a `FeaturesReannounceRequest`. The control
/// protocol carries one message per stream, so the executor replies with a
/// `FeaturesReannounceResponse` on a stream of its own, which the connection
/// loop persists ([`persist_features_reannounce`]).
async fn request_features_reannounce(
    send: &mut quinn::SendStream,
    executor_id: &str,
) -> Result<()> {
    let request = FeaturesReannounceRequest::new(executor_id.to_string(), "hash_mismatch");
    send_control_message(send, &ControlMessage::FeaturesReannounceRequest(request)).await?;
    info!(executor_id = %executor_id, "Requested a feature re-announce");
    Ok(())
}

/// Persist a re-announced inventory (M8.e) as `org_id`'s full inventory of
/// `executor_id`, exactly like a `Hello`'s.
///
/// `org_id` is the connection's authoritative tenant (the org of the SVID
/// validated at `Hello`), never anything the response claims.
async fn persist_features_reannounce(
    database: &Database,
    executor_id: &str,
    org_id: &str,
    response: &FeaturesReannounceResponse,
) -> Result<()> {
    // A mismatch here means the executor's canonical-hash implementation has
    // drifted from ours: a protocol bug surfaced, not recovered from.
    let recomputed = ah_domain_types::executor_features::feature_set_hash(&response.features);
    if recomputed != response.feature_set_hash {
        warn!(
            executor_id = %executor_id,
            advertised_hash = response.feature_set_hash,
            recomputed_hash = recomputed,
            "FeaturesReannounceResponse hash does not match recompute; persisting anyway"
        );
    }
    ExecutorFeaturesStore::new(database.pool())
        .replace_features_for_org(executor_id, org_id, &response.features)
        .await
        .context("persist FeaturesReannounceResponse features")?;
    info!(
        executor_id = %executor_id,
        feature_count = response.features.len(),
        "Persisted re-announced feature inventory"
    );
    Ok(())
}

/// Read a control message from a QUIC receive stream.
///
/// Reads JSON-serialized control message data and deserializes it.
async fn read_control_message(recv: &mut quinn::RecvStream) -> Result<ControlMessage> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];

    loop {
        match recv.read(&mut chunk).await {
            Ok(Some(0)) => break,
            Ok(Some(n)) => {
                buf.extend_from_slice(&chunk[..n]);
                // Limit message size to prevent DoS
                if buf.len() > 1024 * 1024 {
                    bail!("control message too large");
                }
            }
            Ok(None) => break,
            Err(err) => {
                bail!("read error: {}", err);
            }
        }
    }

    if buf.is_empty() {
        bail!("empty control message");
    }

    let message: ControlMessage =
        serde_json::from_slice(&buf).context("deserialize control message")?;

    Ok(message)
}

/// Send a control message to a QUIC send stream.
///
/// Serializes the message as JSON and writes it to the stream.
async fn send_control_message(
    send: &mut quinn::SendStream,
    message: &ControlMessage,
) -> Result<()> {
    let json = serde_json::to_vec(message).context("serialize control message")?;

    // quinn::SendStream implements tokio::io::AsyncWrite, which provides write_all
    send.write_all(&json).await.context("write control message")?;
    send.finish().context("finish control stream")?;

    Ok(())
}

fn build_agent_commands(args: &AccessPointArgs) -> Result<Vec<AcpLaunchCommand>> {
    let mut commands: Vec<AcpLaunchCommand> = Vec::new();

    tracing::debug!(
        ?args.acp_standard_agents,
        supplied_cmds = %args.acp_agent_cmd.len(),
        "building ACP agent command list"
    );

    for cmd in &args.acp_agent_cmd {
        commands.push(
            AcpLaunchCommand::from_command_string(cmd)
                .map_err(|e| anyhow::anyhow!("invalid --acp-agent-cmd: {e}"))?,
        );
    }

    if args.acp_standard_agents {
        if let Some(cmd) = standard_agent_command(AgentSoftware::Opencode) {
            commands.push(cmd);
        }
        if let Some(cmd) = standard_agent_command(AgentSoftware::Goose) {
            commands.push(cmd);
        }
    }

    if commands.is_empty() {
        tracing::warn!(
            "no ACP agents configured or discovered; access point cannot serve models/list"
        );
        bail!("no ACP agents configured; supply --acp-agent-cmd or enable standard agents");
    }

    Ok(commands)
}

/// Build a standard-agent launch command when the expected ACP binary is available.
///
/// This keeps discovery aligned with `AgentSoftware` so we pick the ACP-specific
/// binary name (for example `opencode-local`) instead of a non-ACP CLI.
fn standard_agent_command(software: AgentSoftware) -> Option<AcpLaunchCommand> {
    let binary = software.acp_binary_name();
    if which::which(binary).is_ok() {
        tracing::debug!(binary = %binary, "discovered standard agent on PATH");
        Some(AcpLaunchCommand {
            binary: binary.into(),
            args: software.acp_args().iter().map(|arg| (*arg).to_string()).collect(),
        })
    } else {
        None
    }
}

#[derive(Debug, Clone)]
struct AgentDescriptor {
    cmd: AcpLaunchCommand,
    /// Human-friendly identifier (usually the binary stem) used for model prefixing
    prefix: String,
    /// Optional agent-provided identity from initialize.agentInfo.name/title
    agent_name: Option<String>,
    /// Models discovered during startup (without prefix)
    models: Vec<ModelInfo>,
}

trait ModelInfoExt {
    fn prefixed(&self, prefix: &str) -> ModelInfo;
}

impl ModelInfoExt for ModelInfo {
    fn prefixed(&self, prefix: &str) -> Self {
        Self {
            model_id: format!("{prefix}/{}", self.model_id),
            name: format!("{prefix}/{}", self.name),
            description: self.description.clone(),
        }
    }
}

async fn build_agent_descriptors(commands: Vec<AcpLaunchCommand>) -> Result<Vec<AgentDescriptor>> {
    let mut probe_seen = HashMap::<String, usize>::new();
    let mut final_seen = HashMap::<String, usize>::new();
    let mut descriptors = Vec::new();

    for cmd in commands {
        let stem = cmd.binary.file_stem().and_then(|s| s.to_str()).unwrap_or("agent").to_string();
        let probe_prefix = unique_agent_prefix(&mut probe_seen, &stem);

        let mut descriptor = AgentDescriptor {
            cmd: cmd.clone(),
            prefix: probe_prefix,
            // Default identity: basename of executable/command
            agent_name: Some(stem.clone()),
            models: Vec::new(),
        };

        // Not a Cursor CLI command whose program answers as another: no probe
        // (`refuse_another_program_named_cursor_agent`).
        let (models, agent_name) = match refuse_another_program_named_cursor_agent(
            &descriptor.cmd,
            &AgentInitConfig::new(),
        )
        .await
        {
            Ok(checked) => {
                probe_agent_models(&checked, &descriptor.prefix).await.unwrap_or_default()
            }
            Err(error) => {
                tracing::warn!(prefix = %descriptor.prefix, "model probe skipped: {error:#}");
                Default::default()
            }
        };
        descriptor.models = models;
        let final_prefix_base = agent_name.as_deref().unwrap_or(&stem);
        descriptor.prefix = unique_agent_prefix(&mut final_seen, final_prefix_base);
        descriptor.agent_name = Some(agent_name.unwrap_or(stem));
        descriptors.push(descriptor);
    }

    Ok(descriptors)
}

fn unique_agent_prefix(seen: &mut HashMap<String, usize>, base: &str) -> String {
    let count = seen.entry(base.to_string()).or_insert(0);
    let prefix = if *count == 0 {
        base.to_string()
    } else {
        format!("{base}-{}", *count + 1)
    };
    *count += 1;
    prefix
}

/// The default of [`ADAPTER_IDLE_TIMEOUT_ENV`]: how long an adapter with no
/// sessions is kept before it is retired (`specs/ACP.md` § "Adapter Process
/// Lifetime").
const DEFAULT_ADAPTER_IDLE_TIMEOUT: Duration = Duration::from_secs(600);

/// Seconds an adapter with no sessions is kept before it is retired.
const ADAPTER_IDLE_TIMEOUT_ENV: &str = "AH_ACCESS_POINT_ADAPTER_IDLE_TIMEOUT_SECS";

/// The default of [`SESSION_IDLE_TIMEOUT_ENV`]: how long a session with no
/// client activity is kept before it is cleaned up.
const DEFAULT_SESSION_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Test hook: seconds a session with no client activity is kept before it is
/// cleaned up, so a test can make a session leave its adapter in seconds
/// (`specs/ACP.md` § "Adapter Process Lifetime"). Not an operator setting.
const SESSION_IDLE_TIMEOUT_ENV: &str = "AH_ACCESS_POINT_SESSION_IDLE_TIMEOUT_SECS";

/// The timeout `name` gives in whole seconds, or `default` when it is unset
/// or not a number (logged).
fn timeout_from_env(name: &str, default: Duration) -> Duration {
    match std::env::var(name) {
        Ok(value) => match value.trim().parse::<u64>() {
            Ok(secs) => Duration::from_secs(secs),
            Err(_) => {
                warn!(variable = name, %value, default_secs = default.as_secs(), "not a number of seconds; using the default");
                default
            }
        },
        Err(_) => default,
    }
}

/// Retire every adapter of the stopping access point (`specs/ACP.md`
/// § "Adapter Process Lifetime").
async fn retire_adapters_on_stop(pool: &AgentProcessPool) {
    pool.retire_all().await;
}

/// Resolve once the access point is told to stop: `SIGTERM`, `SIGINT` or
/// `SIGHUP` (Ctrl-C on Windows), with the signal's name. A signal this
/// process inherited as ignored (`nohup`'s `SIGHUP`, a background job's
/// `SIGINT`) stays ignored and is not listened for. Never resolves if no
/// listener could be installed (the signals then keep their default action).
async fn termination_requested() -> &'static str {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut listeners = Vec::new();
        for (kind, number, name) in [
            (SignalKind::terminate(), libc::SIGTERM, "SIGTERM"),
            (SignalKind::interrupt(), libc::SIGINT, "SIGINT"),
            (SignalKind::hangup(), libc::SIGHUP, "SIGHUP"),
        ] {
            match ah_agents::agent_process_group::inherited_ignored(number) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => {
                    warn!(signal = name, %error, "cannot read the signal's disposition; listening for it");
                }
            }
            match signal(kind) {
                Ok(listener) => listeners.push((listener, name)),
                Err(error) => warn!(signal = name, %error, "cannot listen for the signal"),
            }
        }
        if listeners.is_empty() {
            return std::future::pending().await;
        }
        std::future::poll_fn(|cx| {
            for (listener, name) in &mut listeners {
                if listener.poll_recv(cx).is_ready() {
                    return std::task::Poll::Ready(*name);
                }
            }
            std::task::Poll::Pending
        })
        .await
    }
    #[cfg(not(unix))]
    {
        match tokio::signal::ctrl_c().await {
            Ok(()) => "Ctrl-C",
            Err(_) => std::future::pending().await,
        }
    }
}

/// Make a hang-up stop the unified runtime the way `SIGTERM` does, by
/// raising `SIGTERM` on this process when `SIGHUP` arrives. The unified
/// runtime's shutdown handles `SIGTERM` and `SIGINT` only; without this a
/// hang-up would end the server by its default action, skipping the
/// retirement of its adapters. An inherited `SIG_IGN` (`nohup`) stays.
#[cfg(unix)]
fn forward_hangup_as_terminate() {
    use tokio::signal::unix::{SignalKind, signal};
    if !matches!(
        ah_agents::agent_process_group::inherited_ignored(libc::SIGHUP),
        Ok(false)
    ) {
        return;
    }
    match signal(SignalKind::hangup()) {
        Ok(mut hangup) => {
            tokio::spawn(async move {
                if hangup.recv().await.is_some() {
                    info!("hang-up received; stopping as for SIGTERM");
                    // SAFETY: signalling this process itself.
                    unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
                }
            });
        }
        Err(error) => warn!(%error, "cannot listen for SIGHUP"),
    }
}

async fn handle_connection(
    stream: BoxedIpcStream,
    agents: Arc<Vec<AgentDescriptor>>,
    idx: Arc<Mutex<usize>>,
    registry: SessionRegistry,
    agent_pool: AgentProcessPool,
    fs_snapshots: FsSnapshotsType,
) -> Result<()> {
    // Derive next agent in round-robin as default for sessions that do not
    // specify a prefixed model.
    let default_agent = {
        let mut guard = idx.lock().await;
        let cmd = agents.get(*guard % agents.len()).cloned().unwrap();
        *guard = guard.saturating_add(1);
        cmd
    };

    run_prefixed_proxy(
        stream,
        agents,
        default_agent,
        registry,
        agent_pool,
        fs_snapshots,
    )
    .await
}

async fn run_prefixed_proxy(
    stream: BoxedIpcStream,
    agents: Arc<Vec<AgentDescriptor>>,
    default_agent: AgentDescriptor,
    registry: SessionRegistry,
    agent_pool: AgentProcessPool,
    fs_snapshots: FsSnapshotsType,
) -> Result<()> {
    let (client_read, client_write) = tokio::io::split(stream);
    let mut client_reader = FramedRead::new(client_read, LinesCodec::new());
    let mut client_writer = FramedWrite::new(client_write, LinesCodec::new());

    // --- Handshake: initialize ---
    let init_msg: Value = loop {
        let Some(line) = client_reader.next().await.transpose()? else {
            return Ok(());
        };
        match serde_json::from_str::<Value>(&line) {
            Ok(val) => {
                if val.get("method").and_then(|m| m.as_str()) == Some("initialize") {
                    break val;
                }
                send_invalid_request(
                    &mut client_writer,
                    val.get("id").cloned(),
                    "expected initialize method",
                )
                .await?;
            }
            Err(err) => {
                send_parse_error(&mut client_writer, None, &err.to_string()).await?;
            }
        }
    };
    let init_id = init_msg.get("id").cloned().unwrap_or(json!(null));
    let init_params = init_msg.get("params").cloned().unwrap_or(json!({}));
    let protocol_version = init_params.get("protocolVersion").and_then(|v| v.as_u64()).unwrap_or(1);

    // Respond immediately so clients can proceed while we choose an upstream agent.
    let init_resp = json!({
        "jsonrpc": "2.0",
        "id": init_id,
        "result": {
            "protocolVersion": protocol_version,
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false},
                "mcpCapabilities": {"http": false, "sse": false}
            },
            "authMethods": []
        }
    });
    client_writer.send(init_resp.to_string()).await?;

    // Await either session/new or session/load
    // --- Handshake: session/new or session/load ---
    let session_msg: Value = loop {
        let Some(line) = client_reader.next().await.transpose()? else {
            return Ok(());
        };
        match serde_json::from_str::<Value>(&line) {
            Ok(val) => {
                let method = val.get("method").and_then(|m| m.as_str());
                if method == Some("session/new") || method == Some("session/load") {
                    break val;
                }
                send_invalid_request(
                    &mut client_writer,
                    val.get("id").cloned(),
                    "expected session/new or session/load method",
                )
                .await?;
            }
            Err(err) => {
                send_parse_error(&mut client_writer, None, &err.to_string()).await?;
            }
        }
    };
    // Route to appropriate handler based on method
    let method = session_msg.get("method").and_then(|m| m.as_str());
    match method {
        Some("session/new") => {
            create_new_session(
                session_msg,
                client_reader,
                client_writer,
                agents,
                default_agent,
                registry,
                agent_pool,
                init_params,
                fs_snapshots,
            )
            .await
        }
        Some("session/load") => {
            join_existing_session(session_msg, client_reader, client_writer, registry).await
        }
        _ => {
            let session_id = session_msg.get("id").cloned();
            send_invalid_request(&mut client_writer, session_id, "invalid method").await?;
            Ok(())
        }
    }
}

async fn cleanup_access_point_workspace(cleanup: Option<WorkspaceCleanupArgs>) -> Result<()> {
    if let Some(cleanup) = cleanup {
        cleanup.run(None).await?;
    }
    Ok(())
}

fn access_point_workspace_cleanup(
    workspace: &ah_fs_snapshots::PreparedWorkspace,
) -> Option<WorkspaceCleanupArgs> {
    (workspace.provider != ah_fs_snapshots::SnapshotProviderKind::Disable
        && !workspace.cleanup_token.is_empty())
    .then(|| WorkspaceCleanupArgs {
        cleanup_token: workspace.cleanup_token.clone(),
        exec_path: workspace.exec_path.clone(),
    })
}

/// The provider an access-point session's working copy of `folder` is made
/// with, or the session's refusal: its agent is a launch's, bound to no
/// interpose branch ([`crate::launch_copy`]).
fn access_point_provider(
    asked: FsSnapshotsType,
    configured: Option<(FsSnapshotsType, &'static str)>,
    folder: &Path,
) -> Result<FsSnapshotsType> {
    use crate::launch_copy::{LaunchCopy, Start, provider_for_launch};
    if crate::launch_copy::is_in_daemon_branch_view(folder) {
        return Err(crate::launch_copy::branch_view_refusal(folder));
    }
    let settled = provider_for_launch(
        &LaunchCopy {
            asked,
            configured,
            working_copy: ah_fs_snapshots::WorkingCopyMode::Isolated,
            start: Start::Folder,
        },
        std::env::consts::OS,
        || crate::agent::workspace::detect_best_cow_provider(folder),
        ah_fs_snapshots::fskit_unavailable_reason,
    )?;
    if let Some(notice) = settled.notice {
        warn!(folder = %folder.display(), "{notice}");
    }
    Ok(settled.provider)
}

fn require_access_point_workspace(
    result: Result<ah_fs_snapshots::PreparedWorkspace>,
    source: &Path,
) -> Result<ah_fs_snapshots::PreparedWorkspace> {
    result.with_context(|| {
        format!(
            "failed to prepare isolated access-point workspace for {}; refusing host-workspace fallback",
            source.display()
        )
    })
}

fn combine_access_point_failure_and_cleanup(
    error: anyhow::Error,
    cleanup: Result<()>,
) -> Result<()> {
    match cleanup {
        Ok(()) => Err(error),
        Err(cleanup_error) => Err(error.context(format!(
            "access-point workspace cleanup remains retryable: {cleanup_error:#}"
        ))),
    }
}

async fn rollback_registered_access_point_session(
    registry: &SessionRegistry,
    session_id: &str,
    expected_entry: &Arc<SessionEntry>,
) -> Result<()> {
    let entry = registry.remove(session_id).await.ok_or_else(|| {
        anyhow::anyhow!("access-point session {session_id} disappeared during rollback")
    })?;
    if !Arc::ptr_eq(&entry, expected_entry) {
        registry.restore_after_failed_cleanup(session_id.to_string(), entry).await?;
        bail!("access-point session {session_id} changed identity during rollback");
    }

    match entry.cleanup_workspace().await {
        Ok(()) => {
            entry.agent_process.remove_session(session_id).await;
            Ok(())
        }
        Err(cleanup_error) => {
            registry
                .restore_after_failed_cleanup(session_id.to_string(), entry)
                .await
                .context("restore access-point session after rollback cleanup failure")?;
            Err(cleanup_error)
        }
    }
}

/// What a client is told when its session starts (`specs/ACP.md`
/// § Sandboxing & the “Illusion”).
const TERMINAL_COMMANDS_NOTICE: &str =
    "Terminal commands of this session run without a sandbox, with your rights.";

/// [`TERMINAL_COMMANDS_NOTICE`] as an agent message of the session `session_id`.
fn terminal_commands_notice(session_id: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": TERMINAL_COMMANDS_NOTICE},
            }
        }
    })
    .to_string()
}

/// Create a new agent session and register it for multi-client access
#[allow(clippy::too_many_arguments)]
async fn create_new_session(
    mut session_msg: Value,
    client_reader: FramedRead<ReadHalf<BoxedIpcStream>, LinesCodec>,
    mut client_writer: FramedWrite<WriteHalf<BoxedIpcStream>, LinesCodec>,
    agents: Arc<Vec<AgentDescriptor>>,
    default_agent: AgentDescriptor,
    registry: SessionRegistry,
    agent_pool: AgentProcessPool,
    init_params: Value,
    fs_snapshots: FsSnapshotsType,
) -> Result<()> {
    let session_id = session_msg.get("id").cloned().unwrap_or(json!(null));
    let session_params_readonly = session_msg.get("params").and_then(|v| v.as_object());

    let chosen_agent = choose_agent(session_params_readonly, &agents, &default_agent);
    let prefix = chosen_agent.prefix.clone();
    debug!(prefix = %prefix, "creating new session with agent");

    // Prepare the isolated workspace before exposing the session to an agent.
    // Falling back to the caller's host workspace after the configured provider
    // chain fails would silently discard the requested isolation boundary.
    let mut workspace_dir: Option<PathBuf> = None;
    let mut workspace_cleanup: Option<WorkspaceCleanupArgs> = None;
    // The directory the client named, whose governed repositories' LLM
    // policy narrows the session's account (`specs/ACP.md` § "Credentials").
    let requested_cwd = session_params_readonly
        .and_then(|p| p.get("cwd"))
        .and_then(|v| v.as_str())
        .map(PathBuf::from);
    if let Some(cwd) = session_params_readonly.and_then(|p| p.get("cwd")).and_then(|v| v.as_str()) {
        let cwd_path = PathBuf::from(cwd);
        let provider = match access_point_provider(
            fs_snapshots,
            crate::launch_copy::configured_provider(),
            &cwd_path,
        ) {
            Ok(provider) => provider,
            Err(error) => {
                if let Err(send_error) = send_session_failure(
                    &mut client_writer,
                    session_msg.get("id").cloned(),
                    &format!("{error:#}"),
                )
                .await
                {
                    warn!(error = %send_error, "could not report a failed session/new to the client");
                }
                return Err(error);
            }
        };
        let prepared = require_access_point_workspace(
            prepare_workspace_with_fallback(&cwd_path, provider, None, None).await,
            &cwd_path,
        )?;
        workspace_dir = Some(prepared.exec_path.clone());
        workspace_cleanup = access_point_workspace_cleanup(&prepared);
        // Point upstream agent at the isolated workspace.
        if let Some(params_obj) = session_msg.get_mut("params").and_then(|v| v.as_object_mut()) {
            params_obj.insert("cwd".to_string(), json!(prepared.exec_path));
        }
    }

    // Strip prefix from modelId before forwarding
    if let Some(params_obj) = session_msg.get_mut("params").and_then(|v| v.as_object_mut()) {
        if let Some(model_val) =
            params_obj.get_mut("modelId").and_then(|v| v.as_str()).map(|s| s.to_string())
        {
            if let Some(stripped) = model_val.strip_prefix(&format!("{}/", prefix)) {
                params_obj.insert("modelId".to_string(), json!(stripped));
            }
        }
    }

    // The client-facing session id: unique across every pooled adapter, which
    // the adapter's own ids need not be (`mock-agent` with a fixed scenario
    // returns the same one every time).
    let generated_session_id = uuid::Uuid::new_v4().to_string();

    // Offer the adapter that id in `_meta.sessionId`. An adapter may adopt it
    // (`mock-agent` does) or choose its own, as ACP lets it
    // (`claude-agent-acp` does); either way the access point maps the
    // adapter's id to this one (`specs/ACP.md` § "Session ids").
    // Note: The schema uses "_meta" as the JSON field name (serde rename from "meta")
    if let Some(params_obj) = session_msg.get_mut("params").and_then(|v| v.as_object_mut()) {
        // Add _meta with sessionId if not present
        let meta = params_obj.entry("_meta").or_insert_with(|| json!({})).as_object_mut();
        if let Some(meta_obj) = meta {
            meta_obj.insert("sessionId".to_string(), json!(generated_session_id));
        }
    }

    // Select the session's account, then get or spawn the adapter of that
    // account from the pool (`specs/ACP.md` § "Credentials").
    let agent_process = match agent_pool
        .get_or_spawn(
            chosen_agent,
            &init_params,
            &registry,
            requested_cwd.as_deref(),
            &generated_session_id,
        )
        .await
        .context("get or spawn agent from pool")
    {
        Ok(agent_process) => agent_process,
        Err(error) => {
            // The client is told why its session was not created; no adapter
            // was started for it.
            if let Err(send_error) = send_session_failure(
                &mut client_writer,
                session_msg.get("id").cloned(),
                &format!("{error:#}"),
            )
            .await
            {
                warn!(error = %send_error, "could not report a failed session/new to the client");
            }
            let cleanup = cleanup_access_point_workspace(workspace_cleanup.take()).await;
            return combine_access_point_failure_and_cleanup(error, cleanup);
        }
    };

    // Use the generated sessionId for this session
    let new_session_id = generated_session_id.clone();

    // IMPORTANT: Register the session entry BEFORE sending session/new to the agent.
    // The agent may send notifications (historical updates) during new_session processing,
    // so the session must be registered before those notifications arrive.
    // The adapter's own session id is not known until it answers; the
    // adapter's map (`AgentProcess::session_ids`), not the entry, holds it.
    let session_entry = SessionEntry::new(
        new_session_id.clone(),
        agent_process.clone(),
        chosen_agent.clone(),
        workspace_dir.clone(),
        workspace_cleanup.take(),
        None, // the adapter's id lives in the adapter's map
    );

    // The session already counts among the adapter's sessions: the pool
    // counted it under its spawn lock (`AgentProcessPool::get_or_spawn`).
    registry.insert(new_session_id.clone(), session_entry).await;

    // Get the entry back from registry
    let session_entry = registry.get(&new_session_id).await.expect("session just inserted");
    info!(session_id = %new_session_id, prefix = %prefix, "registered new session");

    // Subscribe to broadcast channel for future messages (before sending to agent)
    let mut agent_rx = session_entry.agent_broadcast.subscribe();

    // Create oneshot channel to receive the session/new response
    // (routing by request ID, before sessionId is established)
    let (response_tx, response_rx) = tokio::sync::oneshot::channel();

    // Register pending request and get a unique internal request ID
    // This prevents collisions when multiple connections send requests with the same ID
    let internal_request_id =
        agent_process.register_pending_request(session_id.clone(), response_tx).await;
    // The router learns the adapter's own id from this request's answer.
    agent_process.expect_session_new(&internal_request_id, &new_session_id);

    debug!(
        session_id = %new_session_id,
        internal_request_id = %internal_request_id,
        "registered pending request for session/new"
    );

    // Rewrite the request to use the internal ID (will be restored in the response)
    if let Some(obj) = session_msg.as_object_mut() {
        obj.insert("id".to_string(), json!(internal_request_id));
    }

    // Send session/new to the agent
    debug!(
        session_id = %new_session_id,
        internal_request_id = %internal_request_id,
        "sending session/new to agent"
    );
    if let Err(error) = agent_process
        .send_message(session_msg.to_string())
        .await
        .context("send session/new to agent")
    {
        let cleanup =
            rollback_registered_access_point_session(&registry, &new_session_id, &session_entry)
                .await;
        return combine_access_point_failure_and_cleanup(error, cleanup);
    }

    // Wait for response via the pending request channel
    debug!(
        session_id = %new_session_id,
        internal_request_id = %internal_request_id,
        "waiting for session/new response"
    );
    let response_line = match response_rx.await.context("agent did not respond to session/new") {
        Ok(response_line) => response_line,
        Err(error) => {
            let cleanup = rollback_registered_access_point_session(
                &registry,
                &new_session_id,
                &session_entry,
            )
            .await;
            return combine_access_point_failure_and_cleanup(error, cleanup);
        }
    };

    debug!(
        session_id = %new_session_id,
        internal_request_id = %internal_request_id,
        "received session/new response"
    );

    let mut response_val: Value =
        match serde_json::from_str(&response_line).context("parse session/new response") {
            Ok(response) => response,
            Err(error) => {
                let cleanup = rollback_registered_access_point_session(
                    &registry,
                    &new_session_id,
                    &session_entry,
                )
                .await;
                return combine_access_point_failure_and_cleanup(error, cleanup);
            }
        };

    // Apply model prefix rewriting and workspace metadata to the response
    if let Some(result) = response_val.get_mut("result") {
        // The client knows the session by the access point's id, whatever
        // id the adapter chose.
        if let Some(obj) = result.as_object_mut() {
            obj.insert("sessionId".to_string(), json!(new_session_id));
        }

        rewrite_models_with_prefix(result, &prefix, &agents);
        if let Some(ws) = &workspace_dir {
            if let Some(meta) = result.get_mut("_ah") {
                if let Some(obj) = meta.as_object_mut() {
                    obj.insert("workspaceDir".to_string(), json!(ws));
                }
            } else {
                result["_ah"] = json!({"workspaceDir": ws});
            }
        }
    }

    // Send response to client
    if let Err(error) = client_writer
        .send(response_val.to_string())
        .await
        .context("send session/new response to client")
    {
        let cleanup =
            rollback_registered_access_point_session(&registry, &new_session_id, &session_entry)
                .await;
        return combine_access_point_failure_and_cleanup(error, cleanup);
    }

    // To this client through its subscription, and to every later one with
    // the session's history.
    let notice = terminal_commands_notice(&new_session_id);
    session_entry.add_to_backlog(notice.clone()).await;
    let _ = session_entry.agent_broadcast.send(notice);

    // Bridge client messages to agent
    let client_to_agent =
        forward_client_messages(client_reader, session_entry.clone(), new_session_id.clone());

    // Bridge agent messages to client
    let agent_to_client = async {
        let mut writer = client_writer;
        while let Ok(msg) = agent_rx.recv().await {
            writer.send(msg).await?;
        }
        Result::<(), anyhow::Error>::Ok(())
    };

    let _ = try_join(client_to_agent, agent_to_client).await;
    debug!(session_id = %new_session_id, "client disconnected from session");
    Ok(())
}

/// Forward a client's messages on the session `session_id` to its adapter
/// until the client disconnects.
///
/// Each message is rewritten for the shared adapter: a request's id becomes an
/// internal one (registered so its answer routes back to this session), an
/// answer to an adapter's request gets back the id the adapter sent, and a
/// `params.sessionId` names the adapter's own id of the session
/// (`specs/ACP.md` § "Session ids") — on `session/prompt`, `session/cancel`,
/// `session/set_mode`, `session/set_model`, `session/set_config_option` and
/// any other session-scoped method, whichever the client sends.
async fn forward_client_messages(
    mut reader: FramedRead<ReadHalf<BoxedIpcStream>, LinesCodec>,
    session_entry: Arc<SessionEntry>,
    session_id: String,
) -> Result<()> {
    let agent_process = session_entry.agent_process.clone();
    while let Some(line) = reader.next().await {
        let line = line?;
        session_entry.update_activity().await;

        let mut rewritten_line = line.clone();
        if let Ok(mut val) = serde_json::from_str::<Value>(&line) {
            let mut changed = agent_process.session_ids().rewrite_to_adapter(&mut val);

            let rewriter_arc = session_entry.entry.rewriter();
            let mut rewriter = rewriter_arc.lock().await;
            // Check if this is a client request that needs ID rewriting
            if let Some(uuid) = rewriter.rewrite_client_request(&mut val) {
                // Also register in agent process for response routing (responses may not have sessionId)
                agent_process.register_request_session(uuid, session_id.clone()).await;
                changed = true;
            } else if val.get("method").is_none() {
                // This is a RESPONSE from client to agent (e.g., permission response)
                // Restore original request ID that the agent sent
                if let Some(response_id) = val.get("id") {
                    let original_id = rewriter.try_restore_request_id(response_id);
                    if original_id != *response_id {
                        // ID was a UUID that we generated for agent's request, restore it
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("id".to_string(), original_id);
                            changed = true;
                        }
                    }
                }
            }
            if changed {
                rewritten_line = serde_json::to_string(&val).unwrap_or(line);
            }
        }

        agent_process.send_message(rewritten_line).await?;
    }
    Ok(())
}

/// Join an existing session by subscribing to its broadcast channel
async fn join_existing_session(
    session_msg: Value,
    client_reader: FramedRead<ReadHalf<BoxedIpcStream>, LinesCodec>,
    mut client_writer: FramedWrite<WriteHalf<BoxedIpcStream>, LinesCodec>,
    registry: SessionRegistry,
) -> Result<()> {
    let request_id = session_msg.get("id").cloned().unwrap_or(json!(null));
    let params = session_msg.get("params").and_then(|v| v.as_object());

    // Extract session ID from params
    let Some(target_session_id) = params.and_then(|p| p.get("sessionId")).and_then(|v| v.as_str())
    else {
        send_invalid_request(
            &mut client_writer,
            Some(request_id),
            "session/load requires sessionId parameter",
        )
        .await?;
        return Ok(());
    };

    // Look up session in registry
    let Some(session_entry) = registry.get(target_session_id).await else {
        let error_resp = json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "error": {
                "code": -32001,
                "message": format!("session not found: {}", target_session_id),
            }
        });
        client_writer.send(error_resp.to_string()).await?;
        return Ok(());
    };

    let session_state = session_entry.get_state().await;
    debug!(
        session_id = %target_session_id,
        state = ?session_state,
        "client joining existing session"
    );

    // Send success response with session metadata, including state
    let response = json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "result": {
            "sessionId": target_session_id,
            "agent": session_entry.agent.agent_name,
            "state": match session_state {
                SessionState::Created => "created",
                SessionState::Initializing => "initializing",
                SessionState::Active => "active",
                SessionState::WaitingForInput => "waiting_for_input",
                SessionState::Completed => "completed",
                SessionState::Failed => "failed",
            },
            "_ah": {
                "workspaceDir": session_entry.entry.workspace_dir(),
            }
        }
    });
    client_writer.send(response.to_string()).await?;

    // Send backlog to catch up the client
    let backlog = session_entry.get_backlog().await;
    info!(
        session_id = %target_session_id,
        backlog_size = backlog.len(),
        state = ?session_state,
        "sending backlog to joining client"
    );
    for msg in backlog {
        client_writer.send(msg).await?;
    }

    // For completed/failed sessions, we're done - no live updates
    if matches!(
        session_state,
        SessionState::Completed | SessionState::Failed
    ) {
        info!(
            session_id = %target_session_id,
            state = ?session_state,
            "session has ended; client received complete history"
        );
        return Ok(());
    }

    // For active/waiting sessions, subscribe to live updates
    let mut agent_rx = session_entry.agent_broadcast.subscribe();

    // Bridge client messages to agent
    let client_to_agent = forward_client_messages(
        client_reader,
        session_entry.clone(),
        target_session_id.to_string(),
    );

    // Bridge agent messages to client (will terminate when session ends)
    let agent_to_client = async {
        let mut writer = client_writer;
        while let Ok(msg) = agent_rx.recv().await {
            // Check if this is a session_ended message before sending
            let is_session_ended = if let Ok(val) = serde_json::from_str::<Value>(&msg) {
                if let Some(update) = val.get("params").and_then(|p| p.get("update")) {
                    update.get("sessionUpdate").and_then(|s| s.as_str()) == Some("session_ended")
                } else {
                    false
                }
            } else {
                false
            };

            writer.send(msg).await?;

            if is_session_ended {
                debug!(session_id = %target_session_id, "received session_ended notification");
                break;
            }
        }
        Result::<(), anyhow::Error>::Ok(())
    };

    let _ = try_join(client_to_agent, agent_to_client).await;
    debug!(session_id = %target_session_id, "client disconnected from session");
    Ok(())
}

// NOTE: The broadcast_agent_messages function was removed during agent pooling refactoring.
// It has been replaced by spawn_agent_message_router.
//
// TERMINAL/CREATE INTERCEPTION (RE-IMPLEMENTED):
// The terminal/create follower logic has been re-implemented in spawn_agent_message_router.
// When an agent sends a terminal/create request:
// 1. The access-point intercepts the request
// 2. Executes the command via PassthroughRecorder with a session socket
// 3. Rewrites the terminal/create params to use "ah show-sandbox-execution" follower command
// 4. The client executes the follower command to attach to the session socket and view output
// Multiple followers can connect to the same session socket simultaneously.

/// Periodically clean up stale sessions that have been idle for too long
///
/// This task runs in the background and removes sessions from the registry
/// when they have exceeded the idle timeout with no client activity.
async fn cleanup_stale_sessions(registry: SessionRegistry) {
    // Every minute, or as often as the idle timeout when that is shorter.
    let check_interval =
        registry.idle_timeout.clamp(Duration::from_secs(1), Duration::from_secs(60));
    loop {
        tokio::time::sleep(check_interval).await;

        let sessions = registry.sessions.read().await;
        let mut stale_session_ids = Vec::new();

        for (session_id, entry) in sessions.iter() {
            let last_activity = entry.entry.last_activity().await;
            let idle_duration = Instant::now().saturating_duration_since(last_activity);

            if idle_duration > registry.idle_timeout {
                stale_session_ids.push(session_id.clone());
            }
        }
        drop(sessions); // Release read lock before acquiring write lock

        // Remove stale sessions
        for session_id in stale_session_ids {
            if let Err(error) = cleanup_one_stale_session(&registry, &session_id).await {
                error!(
                    session_id = %session_id,
                    error = %error,
                    "stale access-point workspace cleanup remains retryable"
                );
            }
        }
    }
}

async fn cleanup_one_stale_session(registry: &SessionRegistry, session_id: &str) -> Result<bool> {
    let Some(entry) = registry.take_if_stale(session_id).await else {
        return Ok(false);
    };
    info!(session_id, "cleaning up stale session");

    if let Err(cleanup_error) = entry.cleanup_workspace().await {
        registry
            .restore_after_failed_cleanup(session_id.to_string(), entry)
            .await
            .context("restore stale session after failed workspace cleanup")?;
        return Err(cleanup_error);
    }

    // Keep the pooled process ownership until cleanup succeeds. On failure the
    // restored session remains registered in both places and can be retried.
    entry.agent_process.remove_session(session_id).await;
    Ok(true)
}

fn choose_agent<'a>(
    params: Option<&serde_json::Map<String, Value>>,
    agents: &'a [AgentDescriptor],
    default_agent: &'a AgentDescriptor,
) -> &'a AgentDescriptor {
    if let Some(map) = params {
        if let Some(model) =
            map.get("modelId").and_then(|v| v.as_str()).and_then(|s| s.split_once('/'))
        {
            let (prefix, _) = model;
            if let Some(agent) = agents.iter().find(|a| a.prefix == prefix) {
                return agent;
            }
        }
    }
    default_agent
}

fn rewrite_models_with_prefix(result: &mut Value, chosen_prefix: &str, agents: &[AgentDescriptor]) {
    let mut aggregated: Vec<Value> = Vec::new();
    let mut seen = HashSet::new();
    for agent in agents {
        for model in &agent.models {
            let prefixed = model.prefixed(&agent.prefix);
            if seen.insert(prefixed.model_id.clone()) {
                aggregated.push(json!({
                    "modelId": prefixed.model_id,
                    "name": prefixed.name,
                    "description": prefixed.description,
                }));
            }
        }
    }

    if aggregated.is_empty() {
        if let Some(models) = result.get_mut("models") {
            if let Some(arr) = models.get_mut("availableModels").and_then(|v| v.as_array_mut()) {
                for entry in arr.iter_mut() {
                    if let Some(mid) =
                        entry.get_mut("modelId").and_then(|v| v.as_str()).map(|s| s.to_string())
                    {
                        *entry.get_mut("modelId").unwrap() =
                            json!(format!("{}/{}", chosen_prefix, mid));
                    }
                }
            }
            if let Some(current) = models.get_mut("currentModelId") {
                if let Some(cur_str) = current.as_str() {
                    *current = json!(format!("{}/{}", chosen_prefix, cur_str));
                }
            }
        }
        return;
    }

    let current_prefixed = result
        .get("models")
        .and_then(|m| m.get("currentModelId"))
        .and_then(|v| v.as_str())
        .map(|id| format!("{}/{}", chosen_prefix, id))
        .unwrap_or_else(|| {
            aggregated
                .first()
                .and_then(|v| v.get("modelId"))
                .and_then(|v| v.as_str())
                .unwrap_or("default")
                .to_string()
        });

    result["models"] = json!({
        "availableModels": aggregated,
        "currentModelId": current_prefixed,
    });
}

async fn send_parse_error(
    client_writer: &mut FramedWrite<WriteHalf<BoxedIpcStream>, LinesCodec>,
    id: Option<Value>,
    message: &str,
) -> Result<()> {
    let err = json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(json!(null)),
        "error": {
            "code": -32700,
            "message": format!("parse error: {message}"),
        }
    });
    client_writer.send(err.to_string()).await?;
    Ok(())
}

/// Answer a `session/new` that could not be served (its account could not be
/// selected, or its adapter could not be started) with a JSON-RPC internal
/// error naming why (`specs/ACP.md` § "Credentials", "Selection failure").
async fn send_session_failure(
    client_writer: &mut FramedWrite<WriteHalf<BoxedIpcStream>, LinesCodec>,
    id: Option<Value>,
    message: &str,
) -> Result<()> {
    let err = json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(json!(null)),
        "error": {
            "code": -32603,
            "message": message,
        }
    });
    client_writer.send(err.to_string()).await?;
    Ok(())
}

async fn send_invalid_request(
    client_writer: &mut FramedWrite<WriteHalf<BoxedIpcStream>, LinesCodec>,
    id: Option<Value>,
    message: &str,
) -> Result<()> {
    let err = json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(json!(null)),
        "error": {
            "code": -32600,
            "message": message,
        }
    });
    client_writer.send(err.to_string()).await?;
    Ok(())
}

/// The heartbeats of one executor connection that fail validation, logged as
/// `executor_heartbeat_rejected` once per streak (specs/Fleet-Observability.md
/// § 3.1, § 3.4): WARN for the first rejection after an accepted heartbeat (or
/// the connection's start), DEBUG for each repeat, so an executor that keeps
/// sending a bad heartbeat every few seconds does not flood the log.
#[derive(Debug, Default)]
struct HeartbeatRejections {
    streak: u64,
}

impl HeartbeatRejections {
    /// Record one heartbeat's validation outcome: `None` when it was accepted.
    fn observe(
        &mut self,
        executor_id: &str,
        rejection: Option<&ah_connectivity::control_messages::TenantValidationError>,
    ) {
        use ah_connectivity::control_messages::TenantValidationError;
        let Some(rejection) = rejection else {
            self.streak = 0;
            return;
        };
        self.streak = self.streak.saturating_add(1);
        // The claimed organization is not echoed: it is the peer's text, and
        // the reason says what was wrong with it.
        let reason = match rejection {
            TenantValidationError::Mismatch { .. } => "tenant_mismatch",
            TenantValidationError::Missing => "tenant_missing",
        };
        if self.streak == 1 {
            warn!(
                event = "executor_heartbeat_rejected",
                executor_id = %executor_id,
                reason,
                "an executor heartbeat failed validation and was ignored (repeats are DEBUG)"
            );
        } else {
            debug!(
                event = "executor_heartbeat_rejected",
                executor_id = %executor_id,
                reason,
                rejected = self.streak,
                "an executor heartbeat failed validation again"
            );
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use ah_connectivity::control_messages::{AuthzContext, TunnelError, TunnelReady};
    use ah_process_output::ReliableOutput;
    use clap::Parser;
    use std::io::Write;
    use std::path::Path;

    /// Test container for parsing AccessPointArgs via clap
    #[derive(Parser, Debug)]
    struct TestCli {
        #[command(flatten)]
        args: AccessPointArgs,
    }

    /// `ah agent access-point`'s arguments, parsed as clap parses them.
    #[derive(Parser, Debug)]
    struct AgentAccessPointCli {
        #[command(flatten)]
        args: AgentAccessPointArgs,
    }

    /// The access point starts no session on an interpose branch, whether its
    /// flag, the configuration or the client's folder leads to one.
    #[test]
    fn an_access_point_session_on_an_interpose_branch_is_refused() {
        let folder = Path::new("/work/project");
        let interpose = FsSnapshotsType::AgentHarborFsInterpose;
        let setting = "the variable AH_FS_SNAPSHOTS";
        let view = Path::new("/rt/branch-view/branches/7c0a");
        for (asked, configured, folder, reason) in [
            (interpose, None, folder, "was named"),
            (
                FsSnapshotsType::Auto,
                Some((interpose, setting)),
                folder,
                setting,
            ),
            (
                FsSnapshotsType::Git,
                None,
                view,
                "keeps an interpose branch",
            ),
        ] {
            let error =
                access_point_provider(asked, configured, folder).expect_err(reason).to_string();
            assert!(error.contains(reason), "says {reason:?}: {error}");
        }
        for asked in [FsSnapshotsType::Git, FsSnapshotsType::Disable] {
            let settled = access_point_provider(asked, Some((interpose, setting)), folder);
            assert_eq!(settled.expect("goes on"), asked);
        }
    }

    /// The operator's account pin (`specs/ACP.md` § "An operator's account
    /// pin"): `ah agent access-point --account` is taken as given, absent by
    /// default, and refused with `--no-access-point-loop`, which starts no
    /// adapter; the server's own arguments have no `--account`.
    #[test]
    #[serial_test::parallel(env)]
    fn only_the_agent_access_point_takes_an_account_pin() {
        let pinned = AgentAccessPointCli::try_parse_from(["ah", "--account", "claude:pinned"])
            .expect("--account parses");
        assert_eq!(pinned.args.account.as_deref(), Some("claude:pinned"));
        let unpinned = AgentAccessPointCli::try_parse_from(["ah"]).expect("no flags parse");
        assert_eq!(
            unpinned.args.account, None,
            "the default selects per session"
        );
        let error =
            AgentAccessPointCli::try_parse_from(["ah", "--account", "x", "--no-access-point-loop"])
                .expect_err("a pin needs the access-point loop");
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        let error = TestCli::try_parse_from(["ah", "--account", "x"])
            .expect_err("the server's arguments take no pin");
        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
    }

    // Self-Hosted-Fleet M3: a hub listening on 0.0.0.0 must present a fleet
    // certificate valid for the address it advertises in
    // AH_EXECUTOR_GATEWAY_URL, or executors enrolling by IP fail TLS.
    #[test]
    #[serial_test::parallel(env)]
    fn fleet_sans_cover_the_gateway_url_host_on_a_wildcard_listener() {
        let sans = fleet_server_sans(
            "hub-host",
            Some("0.0.0.0:4433"),
            Some("https://192.0.2.10:4433"),
            None,
        );
        assert!(sans.contains(&"192.0.2.10".to_string()), "{sans:?}");
        assert!(!sans.iter().any(|name| name == "0.0.0.0"), "{sans:?}");
        assert!(sans.contains(&"hub-host".to_string()));
        assert!(
            sans.contains(&"127.0.0.1".to_string()),
            "loopback stays covered"
        );

        let v6 = fleet_server_sans(
            "h",
            Some("[::]:4433"),
            Some("https://[2001:db8::7]:4433"),
            None,
        );
        assert!(v6.contains(&"2001:db8::7".to_string()), "{v6:?}");
        assert!(!v6.iter().any(|name| name == "::"), "{v6:?}");

        let dns = fleet_server_sans(
            "h",
            None,
            Some("https://hub.example.test:4433"),
            Some(" a , ,b"),
        );
        assert!(dns.contains(&"hub.example.test".to_string()), "{dns:?}");
        assert!(
            dns.contains(&"a".to_string()) && dns.contains(&"b".to_string()),
            "{dns:?}"
        );
        assert!(!dns.iter().any(|name| name.is_empty()), "{dns:?}");

        // Duplicates collapse; a garbage URL adds nothing and does not fail.
        let dup = fleet_server_sans(
            "h",
            Some("127.0.0.1:1"),
            Some("not a url"),
            Some("127.0.0.1"),
        );
        assert_eq!(dup.iter().filter(|name| *name == "127.0.0.1").count(), 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn fleet_certificate_carries_the_gateway_ip_as_an_ip_san() {
        use x509_parser::prelude::*;
        let issuer = ah_rest_server::enrollment::svid::SvidIssuer::new_self_signed_ca("test ca");
        let sans = fleet_server_sans(
            "h",
            Some("0.0.0.0:4433"),
            Some("https://192.0.2.10:4433"),
            None,
        );
        let leaf = issuer.issue_leaf("spiffe://ah.local/ah/serve/h", &sans, 60).expect("leaf");
        let (_, cert) = X509Certificate::from_der(&leaf.cert_der).expect("parse leaf");
        let san = cert.subject_alternative_name().expect("SAN").expect("SAN present");
        assert!(
            san.value
                .general_names
                .iter()
                .any(|name| matches!(name, GeneralName::IPAddress(ip) if *ip == [192, 0, 2, 10])),
            "the gateway IP must be an IP-address SAN so rustls accepts it as a server name"
        );
    }

    // Self-Hosted-Fleet M3: two endpoints built from the same hub key (a hub
    // and its restarted self) derive identical stateless-reset tokens, so
    // the restarted hub's resets are accepted by executors.
    #[test]
    #[serial_test::parallel(env)]
    fn stateless_reset_key_is_stable_and_verifies() {
        use quinn::crypto::HmacKey as _;
        let before = StatelessResetKey::new(&[3u8; 32]);
        let after_restart = StatelessResetKey::new(&[3u8; 32]);
        let other_hub = StatelessResetKey::new(&[4u8; 32]);
        let cid = b"connection-id-01";
        let mut a = vec![0u8; before.signature_len()];
        let mut b = vec![0u8; after_restart.signature_len()];
        let mut c = vec![0u8; other_hub.signature_len()];
        before.sign(cid, &mut a);
        after_restart.sign(cid, &mut b);
        other_hub.sign(cid, &mut c);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(after_restart.verify(cid, &a).is_ok());
        assert!(other_hub.verify(cid, &a).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn persistent_identity_flags_parse() {
        let cli = TestCli::try_parse_from([
            "test",
            "--server-ca-cert",
            "/var/lib/hub/ca.crt",
            "--server-ca-key",
            "/var/lib/hub/ca.key",
            "--server-token-key",
            "/var/lib/hub/token.key",
        ])
        .expect("parse");
        let identity = &cli.args.fleet_identity;
        assert_eq!(
            identity.mode,
            FleetServerIdentityMode::Dev,
            "honored in the default mode"
        );
        assert_eq!(
            identity.server_token_key.as_deref(),
            Some(Path::new("/var/lib/hub/token.key"))
        );
        assert!(!identity.require_existing_identity);
        assert_eq!(
            identity.generation_policy(),
            ah_rest_server::enrollment::persistent::GenerationPolicy::GenerateIfAbsent
        );
    }

    struct FailureLog(PathBuf);

    impl FailureLog {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ah-cli-{name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::write(&path, format!("test={name}\n")).expect("create test log");
            Self(path)
        }

        fn append(&self, message: impl AsRef<str>) {
            let mut file =
                std::fs::OpenOptions::new().append(true).open(&self.0).expect("open test log");
            writeln!(file, "{}", message.as_ref()).expect("append test log");
        }
    }

    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    async fn test_access_point_session(
        cleanup: WorkspaceCleanupArgs,
        idle_timeout: Duration,
    ) -> (SessionRegistry, Arc<SessionEntry>) {
        let mut child = tokio::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn test agent process");
        let stdin = child.stdin.take().expect("test agent stdin");
        let shared = Arc::new(SharedAgentProcess::new(
            child,
            FramedWrite::new(stdin, LinesCodec::new()),
            "m19-test-agent".to_string(),
        ));
        let agent = AgentDescriptor {
            cmd: AcpLaunchCommand {
                binary: PathBuf::from("cat"),
                args: Vec::new(),
            },
            prefix: "m19-test-agent".to_string(),
            agent_name: Some("M19 test agent".to_string()),
            models: Vec::new(),
        };
        // No pool: the test drives the session registry alone.
        let process = Arc::new(AgentProcess::new(
            agent.clone(),
            shared,
            (
                agent.prefix.clone(),
                crate::agent::launch_credentials::AccountKey {
                    mode: crate::agent::launch_credentials::CredentialMode::AgentLogin,
                    account: None,
                },
            ),
            std::sync::Weak::new(),
        ));
        let session_id = uuid::Uuid::new_v4().to_string();
        process.add_session(session_id.clone()).await;
        let registry = SessionRegistry::new(idle_timeout);
        registry
            .insert(
                session_id.clone(),
                SessionEntry::new(
                    session_id.clone(),
                    process,
                    agent,
                    Some(PathBuf::from("/unused/m19-access-point-workspace")),
                    Some(cleanup),
                    None,
                ),
            )
            .await;
        let entry = registry.get(&session_id).await.expect("test session registered");
        (registry, entry)
    }

    /// An adapter in `pool` whose process is `cat` (it reads its input until
    /// it closes), with no process group of its own: its retirement only
    /// closes its input. The caller stops the `cat`.
    async fn pooled_test_adapter(pool: &AgentProcessPool) -> Arc<AgentProcess> {
        let mut child = tokio::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn test agent process");
        let stdin = child.stdin.take().expect("test agent stdin");
        let shared = Arc::new(SharedAgentProcess::new(
            child,
            FramedWrite::new(stdin, LinesCodec::new()),
            "idle-test-agent".to_string(),
        ));
        let agent = AgentDescriptor {
            cmd: AcpLaunchCommand {
                binary: PathBuf::from("cat"),
                args: Vec::new(),
            },
            prefix: "idle-test-agent".to_string(),
            agent_name: None,
            models: Vec::new(),
        };
        let key: AdapterPoolKey = (
            agent.prefix.clone(),
            crate::agent::launch_credentials::AccountKey {
                mode: crate::agent::launch_credentials::CredentialMode::AgentLogin,
                account: None,
            },
        );
        let adapter = Arc::new(AgentProcess::new(
            agent,
            shared,
            key.clone(),
            Arc::downgrade(&pool.shared),
        ));
        pool.shared.processes.write().await.insert(key, adapter.clone());
        adapter
    }

    /// A session joins as `AgentProcessPool::get_or_spawn` joins it: under
    /// the pool's spawn lock.
    async fn join_test_adapter(pool: &AgentProcessPool, adapter: &AgentProcess, session: &str) {
        let _spawning = pool.shared.spawn_lock.lock().await;
        adapter.add_session(session.to_string()).await;
    }

    async fn is_pooled(pool: &AgentProcessPool, adapter: &Arc<AgentProcess>) -> bool {
        pool.shared
            .processes
            .read()
            .await
            .get(&adapter.key)
            .is_some_and(|pooled| Arc::ptr_eq(pooled, adapter))
    }

    /// An adapter runs without the proxy that masks: a session that asks for one
    /// is refused while secret shielding is on, and no adapter is started.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_session_of_the_access_point_is_refused_while_secret_shielding_is_on() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _profile = crate::test_env::TestUserProfile::enter();
        std::env::remove_var(config_core::shield_refusal::MODE_VARIABLE);
        let checkout = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(checkout.path().join(".git")).expect("checkout");
        std::fs::create_dir_all(checkout.path().join(".agents")).expect("settings");
        let settings = checkout.path().join(".agents/config.toml");
        let agent = AgentDescriptor {
            cmd: AcpLaunchCommand {
                binary: PathBuf::from("/nonexistent/adapter"),
                args: Vec::new(),
            },
            prefix: "adapter".to_string(),
            agent_name: None,
            models: Vec::new(),
        };
        let pool = AgentProcessPool::new(Duration::from_secs(600), None, None);
        let registry = SessionRegistry::new(Duration::from_secs(600));
        for (mode, refused) in [
            ("no file", false),
            ("on", true),
            ("strict", true),
            ("off", false),
        ] {
            if mode != "no file" {
                let text = format!("[secret-shielding]\nmode = \"{mode}\"\n");
                std::fs::write(&settings, text).expect("write");
            }
            let cwd = Some(checkout.path());
            let session = pool.get_or_spawn(&agent, &json!({}), &registry, cwd, "session").await;
            let error = format!("{:#}", session.err().expect("no such adapter"));
            assert_eq!(
                error.contains("refusing to launch"),
                refused,
                "the access point, {mode}: {error}"
            );
            assert!(pool.shared.processes.read().await.is_empty(), "{mode}");
        }
    }

    /// The idle window starts in full when the *last* session leaves
    /// (`specs/ACP.md` § "Adapter Process Lifetime"): a session that joined
    /// and left within an earlier window makes that window's timer stale, so
    /// it must not retire the adapter even though the adapter has no session
    /// when it fires. Only the join/leave generation can tell the two timers
    /// apart; the session count cannot.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stale_idle_timer_does_not_retire_the_adapter() {
        const IDLE: Duration = Duration::from_secs(2);
        let pool = AgentProcessPool::new(IDLE, None, None);
        let adapter = pooled_test_adapter(&pool).await;

        join_test_adapter(&pool, &adapter, "first").await;
        adapter.remove_session("first").await;
        let first_left = std::time::Instant::now();

        // A second session joins and leaves half-way through the window.
        tokio::time::sleep(IDLE / 2).await;
        join_test_adapter(&pool, &adapter, "second").await;
        adapter.remove_session("second").await;
        let second_left = std::time::Instant::now();

        // Past the first window, inside the second: the stale timer has fired
        // and must have kept the adapter.
        tokio::time::sleep(
            (first_left + IDLE + IDLE / 4).saturating_duration_since(std::time::Instant::now()),
        )
        .await;
        assert!(
            second_left.elapsed() < IDLE,
            "the host was too slow to test inside the second window"
        );
        assert!(
            is_pooled(&pool, &adapter).await,
            "the timer of the first idle window retired the adapter after a later session left"
        );
        assert!(
            adapter.shared_process.send_message("{}").await.is_ok(),
            "the kept adapter's input is open"
        );

        // The second window's own timer retires it.
        let deadline = second_left + IDLE + Duration::from_secs(5);
        while is_pooled(&pool, &adapter).await && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !is_pooled(&pool, &adapter).await,
            "the idle adapter was retired"
        );
        assert!(
            second_left.elapsed() >= IDLE,
            "the adapter was retired before its idle window ended"
        );
        // Its retirement closes the input (after it leaves the pool).
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while adapter.shared_process.send_message("{}").await.is_ok()
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            adapter.shared_process.send_message("{}").await.is_err(),
            "the retired adapter's input was closed"
        );
    }

    /// A stop waits for a retirement that began outside it: one whose
    /// adapter had already left the pool when the stop drained it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_waits_for_retirements_in_flight() {
        let pool = AgentProcessPool::new(Duration::from_secs(600), None, None);
        let adapter = pooled_test_adapter(&pool).await;
        // An idle timer's retirement, held in flight after it took the
        // adapter out of the pool.
        let in_flight = pool.shared.retirements.read().await;
        assert!(pool.shared.remove_if_pooled(&adapter).await);

        let stopping = pool.clone();
        let stop = tokio::spawn(async move { stopping.retire_all().await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            !stop.is_finished(),
            "the stop did not wait for the retirement in flight"
        );
        adapter.retire_counted().await;
        drop(in_flight);
        let retired = tokio::time::timeout(Duration::from_secs(5), stop)
            .await
            .expect("the stop finished once the retirement did")
            .expect("join the stop");
        assert_eq!(retired, 0, "the adapter was no longer the stop's to retire");
        assert!(
            pool.shared.stopping.load(std::sync::atomic::Ordering::Acquire),
            "no adapter starts after the stop"
        );
    }

    async fn stop_test_agent(entry: &SessionEntry) {
        let mut child = entry.agent_process.shared_process.child_handle().lock().await;
        if let Some(child) = child.as_mut() {
            if child.try_wait().expect("probe test agent").is_none() {
                child.kill().await.expect("kill test agent");
                child.wait().await.expect("reap test agent");
            }
        }
    }

    fn test_git_cleanup_obligation(
        log: &FailureLog,
        name: &str,
    ) -> (
        tempfile::TempDir,
        ah_fs_snapshots::PreparedWorkspace,
        PathBuf,
    ) {
        let repo = tempfile::tempdir().expect("create source repository");
        for args in [
            vec!["init", "--quiet"],
            vec!["config", "user.email", "m19@example.invalid"],
            vec!["config", "user.name", "M19 verifier"],
        ] {
            let output = std::process::Command::new("git")
                .args(&args)
                .current_dir(repo.path())
                .reliable_output()
                .expect("execute git fixture command");
            log.append(format!(
                "git {args:?}: status={} stdout={:?} stderr={:?}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
            assert!(
                output.status.success(),
                "git fixture command failed; log={}",
                log.0.display()
            );
        }
        std::fs::write(repo.path().join("README.md"), format!("{name}\n"))
            .expect("write source fixture");
        for args in [
            vec!["add", "README.md"],
            vec!["commit", "--quiet", "-m", name],
        ] {
            let output = std::process::Command::new("git")
                .args(&args)
                .current_dir(repo.path())
                .reliable_output()
                .expect("execute git fixture command");
            log.append(format!(
                "git {args:?}: status={} stdout={:?} stderr={:?}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
            assert!(
                output.status.success(),
                "git fixture command failed; log={}",
                log.0.display()
            );
        }

        let workspace = ah_fs_snapshots::FsSnapshotProvider::prepare_writable_workspace(
            &ah_fs_snapshots::GitProvider::new(),
            repo.path(),
            ah_fs_snapshots::WorkingCopyMode::Worktree,
        )
        .expect("prepare real Git workspace cleanup fixture");
        log.append(format!(
            "prepared cleanup_token={} exec_path={}",
            workspace.cleanup_token,
            workspace.exec_path.display()
        ));
        let path = workspace.exec_path.clone();
        (repo, workspace, path)
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn access_point_terminal_states_discharge_workspace_cleanup() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Its daemon database, Git workspace and runtime directory: this test's own.
        let _profile = crate::test_env::TestUserProfile::enter();
        let log = FailureLog::new("access-point-terminal-cleanup");
        for terminal_state in [SessionState::Completed, SessionState::Failed] {
            let (_repo, workspace, workspace_path) =
                test_git_cleanup_obligation(&log, &format!("terminal-{terminal_state:?}"));
            assert!(workspace_path.exists(), "fixture workspace must exist");
            let cleanup = access_point_workspace_cleanup(&workspace)
                .expect("production access-point handoff must retain Git cleanup");
            let (registry, entry) =
                test_access_point_session(cleanup, Duration::from_secs(60)).await;

            entry
                .set_state(terminal_state)
                .await
                .expect("normal terminal transition cleans workspace");
            let pending = entry.workspace_cleanup.lock().await.is_some();
            let actual_state = entry.get_state().await;
            log.append(format!(
                "requested={terminal_state:?} actual={actual_state:?} pending={pending}"
            ));
            assert_eq!(actual_state, terminal_state);
            assert!(
                !pending,
                "successful terminal cleanup must consume its obligation"
            );
            assert!(
                !workspace_path.exists(),
                "terminal transition must execute provider cleanup; log={}",
                log.0.display()
            );
            stop_test_agent(&entry).await;
            drop(registry);
        }
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn access_point_stale_removal_detaches_then_discharges_workspace_cleanup() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Its daemon database, Git workspace and runtime directory: this test's own.
        let _profile = crate::test_env::TestUserProfile::enter();
        let log = FailureLog::new("access-point-stale-cleanup");
        let (_repo, workspace, workspace_path) = test_git_cleanup_obligation(&log, "stale-session");
        let cleanup = access_point_workspace_cleanup(&workspace)
            .expect("production access-point handoff must retain Git cleanup");
        let (registry, entry) = test_access_point_session(cleanup, Duration::ZERO).await;
        let session_id = entry.entry.session_id().to_string();
        tokio::time::sleep(Duration::from_millis(1)).await;

        assert!(
            cleanup_one_stale_session(&registry, &session_id)
                .await
                .expect("stale cleanup must succeed"),
            "stale session must be claimed for cleanup"
        );
        let registry_present = registry.get(&session_id).await.is_some();
        let process_present = entry
            .agent_process
            .shared_process
            .active_sessions
            .read()
            .await
            .contains(&session_id);
        log.append(format!(
            "workspace_exists={} registry_present={registry_present} process_present={process_present}",
            workspace_path.exists()
        ));
        assert!(
            !workspace_path.exists(),
            "stale cleanup must execute provider teardown; log={}",
            log.0.display()
        );
        assert!(
            !registry_present && !process_present,
            "successful stale cleanup must release both ownership registries; log={}",
            log.0.display()
        );
        stop_test_agent(&entry).await;
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn access_point_terminal_and_stale_cleanup_share_one_lifecycle_fence() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Its daemon database, Git workspace and runtime directory: this test's own.
        let _profile = crate::test_env::TestUserProfile::enter();
        let log = FailureLog::new("access-point-cleanup-lifecycle-fence");
        let (_repo, workspace, workspace_path) =
            test_git_cleanup_obligation(&log, "terminal-stale-race");
        let cleanup = access_point_workspace_cleanup(&workspace)
            .expect("production access-point handoff must retain Git cleanup");
        let (registry, entry) = test_access_point_session(cleanup, Duration::ZERO).await;
        let session_id = entry.entry.session_id().to_string();
        tokio::time::sleep(Duration::from_millis(1)).await;

        let transition = entry.lifecycle_transition.lock().await;
        let terminal_entry = Arc::clone(&entry);
        let terminal =
            tokio::spawn(async move { terminal_entry.set_state(SessionState::Completed).await });
        let stale_registry = registry.clone();
        let stale_session_id = session_id.clone();
        let stale = tokio::spawn(async move {
            cleanup_one_stale_session(&stale_registry, &stale_session_id).await
        });
        tokio::task::yield_now().await;

        let state_while_fenced = entry.get_state().await;
        let workspace_present_while_fenced = workspace_path.exists();
        log.append(format!(
            "terminal_finished={} stale_finished={} state_while_fenced={state_while_fenced:?} workspace_present_while_fenced={workspace_present_while_fenced}",
            terminal.is_finished(),
            stale.is_finished()
        ));
        assert!(
            !terminal.is_finished() && !stale.is_finished(),
            "terminal and stale teardown must both wait for the lifecycle fence; log={}",
            log.0.display()
        );
        assert_eq!(
            state_while_fenced,
            SessionState::Active,
            "terminal state was published before fenced cleanup; log={}",
            log.0.display()
        );
        assert!(
            workspace_present_while_fenced,
            "workspace changed before the lifecycle fence was released; log={}",
            log.0.display()
        );

        drop(transition);
        terminal.await.expect("join terminal transition").expect("terminal transition");
        assert!(
            stale.await.expect("join stale cleanup").expect("stale cleanup"),
            "stale session must remain claimable after terminal cleanup"
        );
        let final_state = entry.get_state().await;
        let pending = entry.workspace_cleanup.lock().await.is_some();
        log.append(format!(
            "final_state={final_state:?} pending={pending} workspace_exists={}",
            workspace_path.exists()
        ));
        assert_eq!(final_state, SessionState::Completed);
        assert!(!pending, "successful cleanup must consume the obligation");
        assert!(
            !workspace_path.exists(),
            "fenced cleanup did not remove the real workspace; log={}",
            log.0.display()
        );
        assert!(
            registry.get(&session_id).await.is_none(),
            "successful stale cleanup must release registry ownership; log={}",
            log.0.display()
        );
        stop_test_agent(&entry).await;
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn access_point_cleanup_failure_remains_retryable_across_terminal_and_stale_paths() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Its daemon database, Git workspace and runtime directory: this test's own.
        let _profile = crate::test_env::TestUserProfile::enter();
        let log = FailureLog::new("access-point-cleanup-failure-retryable");
        let branch_id = format!("m19-missing-{}", uuid::Uuid::new_v4());
        let planned_clone = format!("pool/work-ah_branch_{branch_id}");
        let (registry, entry) = test_access_point_session(
            WorkspaceCleanupArgs {
                cleanup_token: format!("zfs:branch:{planned_clone}"),
                exec_path: PathBuf::from(format!("/unused/{planned_clone}")),
            },
            Duration::ZERO,
        )
        .await;
        let session_id = entry.entry.session_id().to_string();
        tokio::time::sleep(Duration::from_millis(1)).await;

        let first = entry
            .set_state(SessionState::Completed)
            .await
            .expect_err("terminal cleanup failure must propagate");
        assert_eq!(entry.get_state().await, SessionState::Failed);
        let retained_after_first = entry.workspace_cleanup.lock().await.is_some();
        let second = entry
            .set_state(SessionState::Failed)
            .await
            .expect_err("same terminal state must retry cleanup");
        let retained_after_second = entry.workspace_cleanup.lock().await.is_some();
        let stale = cleanup_one_stale_session(&registry, &session_id)
            .await
            .expect_err("detached stale cleanup failure must propagate");
        let restored = registry.get(&session_id).await;
        let retained_after_stale = restored
            .as_ref()
            .expect("failed stale cleanup must restore session ownership")
            .workspace_cleanup
            .lock()
            .await
            .is_some();
        let process_retained_after_stale = entry
            .agent_process
            .shared_process
            .active_sessions
            .read()
            .await
            .contains(&session_id);
        log.append(format!(
            "first={first:#}\nsecond={second:#}\nstale={stale:#}\nretained_first={retained_after_first}\nretained_second={retained_after_second}\nretained_stale={retained_after_stale}\nprocess_retained_stale={process_retained_after_stale}"
        ));
        assert!(
            retained_after_first
                && retained_after_second
                && retained_after_stale
                && process_retained_after_stale,
            "failed cleanup must retain exact ownership in both registries; log={}",
            log.0.display()
        );
        assert_eq!(
            first.to_string(),
            second.to_string(),
            "terminal retries must execute the same exact obligation"
        );
        assert_eq!(
            first.root_cause().to_string(),
            stale.root_cause().to_string(),
            "stale removal must retry the same exact obligation"
        );
        stop_test_agent(&entry).await;
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn access_point_launch_rollback_restores_ownership_when_cleanup_fails() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Its daemon database, Git workspace and runtime directory: this test's own.
        let _profile = crate::test_env::TestUserProfile::enter();
        let log = FailureLog::new("access-point-launch-rollback-ownership");
        let branch_id = format!("m19-rollback-missing-{}", uuid::Uuid::new_v4());
        let planned_clone = format!("pool/work-ah_branch_{branch_id}");
        let (registry, entry) = test_access_point_session(
            WorkspaceCleanupArgs {
                cleanup_token: format!("zfs:branch:{planned_clone}"),
                exec_path: PathBuf::from(format!("/unused/{planned_clone}")),
            },
            Duration::from_secs(60),
        )
        .await;
        let session_id = entry.entry.session_id().to_string();

        let cleanup_error =
            rollback_registered_access_point_session(&registry, &session_id, &entry)
                .await
                .expect_err("failed launch cleanup must remain owned for retry");
        let restored = registry
            .get(&session_id)
            .await
            .expect("failed rollback cleanup must restore registry ownership");
        let process_retained = entry
            .agent_process
            .shared_process
            .active_sessions
            .read()
            .await
            .contains(&session_id);
        let exact_token = restored
            .workspace_cleanup
            .lock()
            .await
            .as_ref()
            .map(|cleanup| cleanup.cleanup_token.clone());
        log.append(format!(
            "error={cleanup_error:#}\nregistry_restored={} process_retained={process_retained} exact_token={exact_token:?}",
            Arc::ptr_eq(&restored, &entry)
        ));
        assert!(
            Arc::ptr_eq(&restored, &entry) && process_retained,
            "failed cleanup must restore the exact detached owner in both registries; log={}",
            log.0.display()
        );
        assert_eq!(
            exact_token.as_deref(),
            Some(format!("zfs:branch:{planned_clone}").as_str()),
            "rollback must retain the exact cleanup obligation; log={}",
            log.0.display()
        );
        stop_test_agent(&entry).await;
    }

    #[test]
    #[serial_test::parallel(env)]
    fn access_point_launch_failure_reports_cleanup_failure() {
        let log = FailureLog::new("access-point-launch-and-cleanup-failure");
        let error = combine_access_point_failure_and_cleanup(
            anyhow::anyhow!("injected access-point launch failure"),
            Err(anyhow::anyhow!("injected durable cleanup failure")),
        )
        .expect_err("both failures must be returned");
        let rendered = format!("{error:#}");
        log.append(&rendered);
        assert!(rendered.contains("injected access-point launch failure"));
        assert!(rendered.contains("injected durable cleanup failure"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn access_point_isolation_failure_never_falls_back_to_host_workspace() {
        let log = FailureLog::new("access-point-isolation-fails-closed");
        let source = Path::new("/sensitive/host/workspace");
        let error = require_access_point_workspace(
            Err(anyhow::anyhow!("injected provider-chain exhaustion")),
            source,
        )
        .expect_err("failed isolation must reject access-point session creation");
        let rendered = format!("{error:#}");
        log.append(&rendered);
        assert!(
            rendered.contains("refusing host-workspace fallback")
                && rendered.contains("/sensitive/host/workspace")
                && rendered.contains("injected provider-chain exhaustion"),
            "unexpected fail-closed error: {rendered}; log={}",
            log.0.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn fleet_endpoint_from_socket_addr_advertises_loopback_for_unspecified_binds() {
        let log = create_test_log(
            "fleet_endpoint_from_socket_addr_advertises_loopback_for_unspecified_binds",
        );

        let v4 = AccessPointArgs::fleet_endpoint_from_socket_addr("0.0.0.0:4433".parse().unwrap());
        let v6 = AccessPointArgs::fleet_endpoint_from_socket_addr("[::]:4434".parse().unwrap());

        assert_eq!(v4.host, "127.0.0.1");
        assert_eq!(v4.port, 4433);
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.port, 4434);
        write_test_log(&log, "unspecified fleet binds advertised as loopback");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn publish_fleet_endpoint_to_pid_file_updates_current_process_pid_file() {
        let log =
            create_test_log("publish_fleet_endpoint_to_pid_file_updates_current_process_pid_file");
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("server.pid");
        let contents = crate::daemon::DaemonPidFile {
            pid: std::process::id(),
            version: "test".to_string(),
            started_at: "2026-06-22T00:00:00Z".to_string(),
            control_sock: dir.path().join("daemon.sock"),
            ..Default::default()
        };
        crate::daemon::write_pid_file_atomic(&pid_file, &contents).unwrap();
        let endpoint = crate::daemon::RestEndpoint {
            host: "127.0.0.1".to_string(),
            port: 33749,
        };

        AccessPointArgs::publish_fleet_endpoint_to_pid_file(&pid_file, &endpoint).unwrap();

        let parsed = crate::daemon::read_pid_file(&pid_file).unwrap();
        assert_eq!(parsed.fleet.as_ref(), Some(&endpoint));
        write_test_log(&log, "fleet endpoint published to current-process PID file");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn publish_fleet_endpoint_to_pid_file_refuses_foreign_pid_file() {
        let log = create_test_log("publish_fleet_endpoint_to_pid_file_refuses_foreign_pid_file");
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("server.pid");
        let mut foreign_pid = std::process::id().wrapping_add(1);
        if foreign_pid == 0 {
            foreign_pid = 1;
        }
        let contents = crate::daemon::DaemonPidFile {
            pid: foreign_pid,
            version: "test".to_string(),
            started_at: "2026-06-22T00:00:00Z".to_string(),
            control_sock: dir.path().join("daemon.sock"),
            ..Default::default()
        };
        crate::daemon::write_pid_file_atomic(&pid_file, &contents).unwrap();
        let endpoint = crate::daemon::RestEndpoint {
            host: "127.0.0.1".to_string(),
            port: 33749,
        };

        let err =
            AccessPointArgs::publish_fleet_endpoint_to_pid_file(&pid_file, &endpoint).unwrap_err();

        assert!(
            format!("{err:#}").contains("refusing to publish fleet endpoint"),
            "unexpected error: {err:#}"
        );
        let parsed = crate::daemon::read_pid_file(&pid_file).unwrap();
        assert!(parsed.fleet.is_none());
        write_test_log(&log, "foreign PID file left unchanged");
    }

    fn own_pid_file_contents(dir: &Path) -> crate::daemon::DaemonPidFile {
        crate::daemon::DaemonPidFile {
            pid: std::process::id(),
            version: "test".to_string(),
            started_at: "2026-06-22T00:00:00Z".to_string(),
            control_sock: dir.join("daemon.sock"),
            rest: None,
            ..Default::default()
        }
    }

    /// Regression: `ah server start` recorded under a CodeTracer recorder
    /// died with "failed to publish fleet QUIC endpoint ... within 120s: PID
    /// file is not ready". The fleet listener and the unified server run in
    /// the same process; the unified server writes the PID file at the end
    /// of its startup, which a recorder slows past any fixed budget (a hub
    /// recorded under MCR took 1,175 s to listen). The publisher must wait
    /// for that in-process event however long startup takes, then publish.
    ///
    /// Virtual time: the startup "takes" an hour without the test waiting it.
    #[tokio::test(start_paused = true)]
    #[serial_test::parallel(env)]
    async fn fleet_endpoint_publisher_waits_for_a_pid_file_written_after_a_slow_startup() {
        let log = create_test_log(
            "fleet_endpoint_publisher_waits_for_a_pid_file_written_after_a_slow_startup",
        );
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("server.pid");
        let (pid_file_written_tx, pid_file_written_rx) = tokio::sync::watch::channel(false);

        let publisher = tokio::spawn({
            let pid_file = pid_file.clone();
            async move {
                AccessPointArgs::publish_fleet_endpoint_once_pid_file_written(
                    &pid_file,
                    "0.0.0.0:39543".parse().unwrap(),
                    pid_file_written_rx,
                )
                .await
            }
        });

        // A startup far slower than the cross-process discovery budget.
        let slow_startup = ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT * 30;
        tokio::time::sleep(slow_startup).await;
        if publisher.is_finished() {
            let outcome = publisher.await.unwrap();
            write_test_log(&log, &format!("publisher finished early: {outcome:?}"));
            panic!(
                "the publisher stopped waiting for its own PID file after {slow_startup:?}: \
                 {outcome:?} (log: {})",
                log.display()
            );
        }

        // The unified server writes the PID file, then announces it.
        crate::daemon::write_pid_file_atomic(&pid_file, &own_pid_file_contents(dir.path()))
            .unwrap();
        pid_file_written_tx.send_replace(true);

        tokio::time::timeout(Duration::from_secs(5), publisher)
            .await
            .expect("the publisher should publish once the PID file is written")
            .unwrap()
            .expect("publishing the fleet endpoint should succeed");
        let parsed = crate::daemon::read_pid_file(&pid_file).unwrap();
        assert_eq!(
            parsed.fleet,
            Some(crate::daemon::RestEndpoint {
                host: "127.0.0.1".to_string(),
                port: 39543,
            })
        );
        write_test_log(&log, "fleet endpoint published after a one-hour startup");
    }

    /// A unified server that ends before it writes the PID file (a startup
    /// error, or a stop request during startup) drops the notice. The
    /// publisher then reports nothing of its own: the unified server's result
    /// is what ends the hub, and a second, misleading "fleet service
    /// terminated" error must not race it.
    #[tokio::test(start_paused = true)]
    #[serial_test::parallel(env)]
    async fn fleet_endpoint_publisher_stays_quiet_when_the_server_ends_before_its_pid_file() {
        let log = create_test_log(
            "fleet_endpoint_publisher_stays_quiet_when_the_server_ends_before_its_pid_file",
        );
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("server.pid");
        let (pid_file_written_tx, pid_file_written_rx) = tokio::sync::watch::channel(false);
        drop(pid_file_written_tx);

        let outcome = tokio::time::timeout(
            ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT * 2,
            AccessPointArgs::publish_fleet_endpoint_once_pid_file_written(
                &pid_file,
                "127.0.0.1:39543".parse().unwrap(),
                pid_file_written_rx,
            ),
        )
        .await;

        assert!(
            outcome.is_err(),
            "the publisher should keep waiting, got {outcome:?}"
        );
        assert!(!pid_file.exists());
        write_test_log(&log, "publisher kept waiting after the notice was dropped");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_acp_only_mode() {
        // ACP-only mode (backward compatible, no fleet flags)
        let cli =
            TestCli::parse_from(["test", "--acp-agent-cmd", "mock-agent --scenario foo.yaml"]);

        assert!(cli.args.fleet_listen.is_none());
        assert!(cli.args.fleet_name.is_none());
        assert!(cli.args.fleet_config.is_none());
        assert_eq!(cli.args.acp_agent_cmd.len(), 1);
        assert!(cli.args.acp_standard_agents);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_acp_plus_fleet_mode() {
        // ACP + fleet mode with all fleet flags
        let cli = TestCli::parse_from([
            "test",
            "--acp-agent-cmd",
            "mock-agent",
            "--fleet-listen",
            "0.0.0.0:4433",
            "--fleet-name",
            "my-fleet",
            "--fleet-config",
            "/path/to/config.yaml",
        ]);

        assert_eq!(cli.args.fleet_listen, Some("0.0.0.0:4433".to_string()));
        assert_eq!(cli.args.fleet_name, Some("my-fleet".to_string()));
        assert_eq!(
            cli.args.fleet_config,
            Some(PathBuf::from("/path/to/config.yaml"))
        );
        assert_eq!(cli.args.acp_agent_cmd.len(), 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_fleet_listen_only() {
        // Fleet mode with only listen address (name and config optional)
        let cli = TestCli::parse_from([
            "test",
            "--acp-agent-cmd",
            "agent",
            "--fleet-listen",
            "[::]:4433",
        ]);

        assert_eq!(cli.args.fleet_listen, Some("[::]:4433".to_string()));
        assert!(cli.args.fleet_name.is_none());
        assert!(cli.args.fleet_config.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_multiple_acp_agent_cmds() {
        // Multiple agent commands with fleet services
        let cli = TestCli::parse_from([
            "test",
            "--acp-agent-cmd",
            "opencode-local",
            "--acp-agent-cmd",
            "goose",
            "--fleet-listen",
            "127.0.0.1:4433",
        ]);

        assert_eq!(cli.args.acp_agent_cmd.len(), 2);
        assert_eq!(cli.args.acp_agent_cmd[0], "opencode-local");
        assert_eq!(cli.args.acp_agent_cmd[1], "goose");
        assert!(cli.args.fleet_listen.is_some());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn duplicate_agent_info_names_get_stable_unique_prefixes() {
        let mut seen = HashMap::new();

        assert_eq!(unique_agent_prefix(&mut seen, "OpenCode"), "OpenCode");
        assert_eq!(unique_agent_prefix(&mut seen, "OpenCode"), "OpenCode-2");
        assert_eq!(unique_agent_prefix(&mut seen, "OpenCode"), "OpenCode-3");
        assert_eq!(unique_agent_prefix(&mut seen, "Goose"), "Goose");
    }

    /// AL10: of the invocations that share daemon mode
    /// (`--no-access-point-loop`), only the auto-daemonization spawn targets
    /// run the account limits refresh scheduler; the fleet hub and the
    /// executor gateway are servers. The argument lists mirror the spawners
    /// (`rest_cli.rs`, the VM-session launcher in `agent/start.rs`,
    /// `daemon/upgrade.rs`) and `nix/nixos-modules/ah-fleet-hub.nix`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_only_the_device_daemon_runs_the_account_limits_scheduler() {
        let parse = |args: &[&str]| {
            let mut argv = vec!["test", "--no-access-point-loop"];
            argv.extend_from_slice(args);
            TestCli::parse_from(argv).args
        };
        let device_daemons: [&[&str]; 4] = [
            &[],
            &["--acp-uds", "/tmp/acp.sock"],
            &[
                "--fleet-listen",
                "127.0.0.1:0",
                "--rest-port",
                "0",
                "--acp-uds",
                "/tmp/acp.sock",
            ],
            &[
                "--daemon-child",
                "--upgrade-from",
                "/tmp/server.pid",
                "--pid-file",
                "/tmp/server.pid",
                "--control-sock",
                "/tmp/control.sock",
            ],
        ];
        for args in device_daemons {
            assert!(parse(args).is_device_daemon(), "a device daemon: {args:?}");
        }
        let fleet_hub = [
            "--rest-host",
            "0.0.0.0",
            "--fleet-listen",
            "0.0.0.0:4433",
            "--db-path",
            "/var/lib/ah-fleet-hub/daemon.sqlite",
            "--server-ca-cert",
            "/var/lib/ah-fleet-hub/ca.pem",
            "--server-ca-key",
            "/var/lib/ah-fleet-hub/ca.key",
            "--server-token-key",
            "/var/lib/ah-fleet-hub/token.key",
        ];
        assert!(!parse(&fleet_hub).is_device_daemon(), "the fleet hub");
        // Each server marker alone is enough.
        let servers: [&[&str]; 6] = [
            &["--db-path", "/srv/fleet.sqlite"],
            &["--db-url", "postgres://gateway@db.example.invalid/fleet"],
            &["--no-rest"],
            &["--server-identity", "files"],
            &["--server-ca-cert", "/srv/ca.pem"],
            &["--server-token-key", "/srv/token.key"],
        ];
        for args in servers {
            assert!(!parse(args).is_device_daemon(), "a server: {args:?}");
        }
    }

    /// The full server never idles out, whatever `--idle-timeout` says; the
    /// per-user daemon (`--no-access-point-loop`, with or without a fleet
    /// listener) takes the flag as its override, and without it reads
    /// `daemon.idle-timeout-secs`.
    #[test]
    #[serial_test::parallel(env)]
    fn only_the_per_user_daemon_idles_out() {
        use crate::daemon::idle::IdleShutdownPolicy;
        let policy = |args: &[&str]| {
            let mut argv = vec!["test"];
            argv.extend_from_slice(args);
            TestCli::parse_from(argv).args.idle_shutdown_policy()
        };
        assert_eq!(policy(&[]), IdleShutdownPolicy::Never);
        assert_eq!(policy(&["--idle-timeout", "5"]), IdleShutdownPolicy::Never);
        assert_eq!(
            policy(&["--no-access-point-loop"]),
            IdleShutdownPolicy::PerUserDaemon {
                timeout_override_secs: None
            }
        );
        assert_eq!(
            policy(&["--no-access-point-loop", "--idle-timeout", "5"]),
            IdleShutdownPolicy::PerUserDaemon {
                timeout_override_secs: Some(5)
            }
        );
        // The VM-session path starts the per-user daemon with a fleet
        // listener; it is still the per-user daemon and still idles out (its
        // tracked executors hold it instead).
        assert_eq!(
            policy(&[
                "--no-access-point-loop",
                "--fleet-listen",
                "127.0.0.1:0",
                "--idle-timeout",
                "5"
            ]),
            IdleShutdownPolicy::PerUserDaemon {
                timeout_override_secs: Some(5)
            }
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_acp_uds_with_fleet() {
        // Custom UDS path with fleet services
        let cli = TestCli::parse_from([
            "test",
            "--acp-uds",
            "/tmp/custom.sock",
            "--acp-agent-cmd",
            "agent",
            "--fleet-listen",
            "0.0.0.0:5000",
        ]);

        assert_eq!(cli.args.acp_uds, Some(PathBuf::from("/tmp/custom.sock")));
        assert_eq!(cli.args.fleet_listen, Some("0.0.0.0:5000".to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_standard_agents_disabled() {
        // Disable standard agent auto-discovery
        let cli = TestCli::parse_from([
            "test",
            "--acp-standard-agents",
            "false",
            "--acp-agent-cmd",
            "custom-agent",
        ]);

        assert!(!cli.args.acp_standard_agents);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_load_fleet_config_empty() {
        // Test that load_fleet_config returns empty vec when no config provided
        let args = AccessPointArgs {
            acp_uds: None,
            acp_agent_cmd: vec![],
            acp_standard_agents: true,
            account: None,
            fleet_listen: None,
            metrics_listen: None,
            fleet_name: None,
            fleet_config: None,
            db_path: None,
            db_url: None,
            fleet_connect_listen: None,
            fleet_connect_token: None,
            fleet_connect_token_file: None,
            fleet_identity: FleetServerIdentityArgs {
                mode: FleetServerIdentityMode::Dev,
                server_cert: None,
                server_key: None,
                server_ca: None,
                server_ca_cert: None,
                server_ca_key: None,
                server_token_key: None,
                require_existing_identity: false,
                spiffe_socket: None,
                spiffe_server_id: None,
            },
            executor_policy: ExecutorPolicyArgs::default(),
            fs_snapshots: FsSnapshotsType::Auto,
            default_llm_provider_url: None,
            dump_openapi: false,
            rest_host: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            rest_port: None,
            no_rest: true,
            rest_tls_dir: None,
            rest_allow_plain_http: false,
            no_access_point_loop: false,
            idle_timeout: None,
            remote_server: None,
            daemon_child: false,
            at_startup: false,
            pid_file: None,
            control_sock: None,
            webui_pid_file: None,
            no_acp: false,
            task_manager_sock: None,
            no_recording: false,
            recordings_dir: None,
            upgrade_from: None,
            target_tokens_per_sec: None,
            manager_forks: Default::default(),
            recording_upload_signer: RecordingUploadSignerCell::default(),
            server_llm_proxy: None,
        };

        let result = args.load_fleet_config();
        assert!(result.is_ok());
        assert!(result.unwrap().is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_load_fleet_config_missing_file() {
        // Test that load_fleet_config returns error for missing file
        let args = AccessPointArgs {
            acp_uds: None,
            acp_agent_cmd: vec![],
            acp_standard_agents: true,
            account: None,
            fleet_listen: None,
            metrics_listen: None,
            fleet_name: None,
            fleet_config: Some(PathBuf::from("/nonexistent/config.yaml")),
            db_path: None,
            db_url: None,
            fleet_connect_listen: None,
            fleet_connect_token: None,
            fleet_connect_token_file: None,
            fleet_identity: FleetServerIdentityArgs {
                mode: FleetServerIdentityMode::Dev,
                server_cert: None,
                server_key: None,
                server_ca: None,
                server_ca_cert: None,
                server_ca_key: None,
                server_token_key: None,
                require_existing_identity: false,
                spiffe_socket: None,
                spiffe_server_id: None,
            },
            executor_policy: ExecutorPolicyArgs::default(),
            fs_snapshots: FsSnapshotsType::Auto,
            default_llm_provider_url: None,
            dump_openapi: false,
            rest_host: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            rest_port: None,
            no_rest: true,
            rest_tls_dir: None,
            rest_allow_plain_http: false,
            no_access_point_loop: false,
            idle_timeout: None,
            remote_server: None,
            daemon_child: false,
            at_startup: false,
            pid_file: None,
            control_sock: None,
            webui_pid_file: None,
            no_acp: false,
            task_manager_sock: None,
            no_recording: false,
            recordings_dir: None,
            upgrade_from: None,
            target_tokens_per_sec: None,
            manager_forks: Default::default(),
            recording_upload_signer: RecordingUploadSignerCell::default(),
            server_llm_proxy: None,
        };

        let result = args.load_fleet_config();
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("read fleet config"));
    }

    // =============================================================================
    // Fleet QUIC Listener Tests (M11.1)
    // =============================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_gen_fleet_server_config() {
        // Verify that gen_fleet_server_config produces valid configuration
        let (server_config, cert_der) = gen_fleet_server_config();

        // Certificate should not be empty
        assert!(
            !cert_der.as_ref().is_empty(),
            "certificate should not be empty"
        );

        // Server config should be usable (we can't inspect internals, but we can
        // verify it was created without panicking)
        let _ = server_config;
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_executor_registry_add_and_get() {
        let registry = ExecutorRegistry::new();

        // Create a mock Hello message (prefixed with _ since we can't use it without a real QUIC connection)
        let _authz = AuthzContext::new("tenant-123");
        let _hello = Hello::new("executor-1", _authz)
            .with_resource("cpu", "4")
            .with_label("os", "linux");

        // We need a real QUIC connection for EnrolledExecutor, but for unit tests
        // we'll test the registry operations directly with a mock connection.
        // Since we can't easily create a quinn::Connection in tests, we'll test
        // the registry methods that don't depend on connection state.

        // Test that registry starts empty
        assert_eq!(registry.count().await, 0);
        assert!(registry.list_ids().await.is_empty());

        // Test get on non-existent executor
        assert!(registry.get_in("executor-1", "tenant-123").await.is_none());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_executor_registry_list_ids() {
        let registry = ExecutorRegistry::new();

        // Empty registry should return empty list
        let ids = registry.list_ids().await;
        assert!(ids.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_enrolled_executor_from_hello() {
        // Test that EnrolledExecutor correctly extracts data from Hello
        // This test verifies the data extraction logic without needing a real connection

        let authz = AuthzContext::new("tenant-abc").with_project("project-xyz").with_role("worker");

        let hello = Hello::new("my-executor", authz)
            .with_resource("cpu", "8")
            .with_resource("memory", "32G")
            .with_label("region", "us-west-2")
            .with_label("os", "linux");

        // Verify Hello message is correctly structured
        assert_eq!(hello.executor_id, "my-executor");
        assert_eq!(hello.authz_context.org_id, "tenant-abc");
        assert_eq!(
            hello.authz_context.project_id,
            Some("project-xyz".to_string())
        );
        assert_eq!(hello.resources.get("cpu"), Some(&"8".to_string()));
        assert_eq!(hello.resources.get("memory"), Some(&"32G".to_string()));
        assert_eq!(hello.labels.get("region"), Some(&"us-west-2".to_string()));
        assert_eq!(hello.labels.get("os"), Some(&"linux".to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_executor_spiffe_id_production_format() {
        // The enrollment service issues SVIDs of the form
        // `spiffe://<trust-domain>/ah/executor/<vm_id>`.
        let (td, vm) =
            parse_executor_spiffe_id("spiffe://ah.local/ah/executor/vm-42").expect("parse");
        assert_eq!(td, "ah.local");
        assert_eq!(vm, "vm-42");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_executor_spiffe_id_trailing_segment_is_vm_id() {
        // The vm_id is always the trailing path segment regardless of the
        // intermediate workload path (e.g. test harnesses use /ah/agent/).
        let (td, vm) =
            parse_executor_spiffe_id("spiffe://example.org/ah/agent/executor-1").expect("parse");
        assert_eq!(td, "example.org");
        assert_eq!(vm, "executor-1");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_executor_spiffe_id_rejects_malformed() {
        // Missing scheme.
        assert!(parse_executor_spiffe_id("https://ah.local/ah/executor/vm-1").is_err());
        // Missing path component.
        assert!(parse_executor_spiffe_id("spiffe://ah.local").is_err());
        // Empty trust domain.
        assert!(parse_executor_spiffe_id("spiffe:///ah/executor/vm-1").is_err());
        // Empty trailing segment.
        assert!(parse_executor_spiffe_id("spiffe://ah.local/ah/executor/").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_hello_tenant_validation() {
        // Test tenant validation in Hello messages
        let authz = AuthzContext::new("tenant-123");
        let hello = Hello::new("executor-1", authz);

        // Valid tenant should pass
        assert!(hello.validate_tenant("tenant-123").is_ok());

        // Invalid tenant should fail
        let err = hello.validate_tenant("tenant-456").unwrap_err();
        assert!(err.to_string().contains("tenant mismatch"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_control_message_serialization_roundtrip() {
        // Test that control messages can be serialized and deserialized
        let authz = AuthzContext::new("tenant-test");
        let hello = Hello::new("test-executor", authz.clone()).with_label("env", "test");

        let msg = ControlMessage::Hello(hello);

        // Serialize to JSON
        let json = serde_json::to_string(&msg).expect("serialize should succeed");
        assert!(json.contains("test-executor"));
        assert!(json.contains("tenant-test"));

        // Deserialize back
        let parsed: ControlMessage =
            serde_json::from_str(&json).expect("deserialize should succeed");

        // Verify the roundtrip
        match parsed {
            ControlMessage::Hello(h) => {
                assert_eq!(h.executor_id, "test-executor");
                assert_eq!(h.authz_context.org_id, "tenant-test");
                assert_eq!(h.labels.get("env"), Some(&"test".to_string()));
            }
            _ => panic!("expected Hello message"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_hello_ack_serialization() {
        // Test HelloAck message serialization
        let ack = HelloAck {
            org_id: "tenant-xyz".to_string(),
            authorized: true,
            message: Some("Welcome".to_string()),
            authorized_at: Utc::now(),
        };

        let msg = ControlMessage::HelloAck(ack);
        let json = serde_json::to_string(&msg).expect("serialize should succeed");

        assert!(json.contains("tenant-xyz"));
        assert!(json.contains("authorized"));
        assert!(json.contains("Welcome"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_heartbeat_serialization() {
        // Test Heartbeat message serialization
        use ah_connectivity::control_messages::Heartbeat;

        let authz = AuthzContext::new("tenant-hb");
        let heartbeat = Heartbeat::new(authz, 3, 7).with_load(0.75);

        let msg = ControlMessage::Heartbeat(heartbeat);
        let json = serde_json::to_string(&msg).expect("serialize should succeed");

        assert!(json.contains("tenant-hb"));
        assert!(json.contains("3")); // running_tasks
        assert!(json.contains("7")); // free_slots
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_goodbye_serialization() {
        // Test Goodbye message serialization
        use ah_connectivity::control_messages::Goodbye;

        let authz = AuthzContext::new("tenant-bye");
        let goodbye = Goodbye::new(authz, "shutdown requested");

        let msg = ControlMessage::Goodbye(goodbye);
        let json = serde_json::to_string(&msg).expect("serialize should succeed");

        assert!(json.contains("tenant-bye"));
        assert!(json.contains("shutdown requested"));
    }

    // =============================================================================
    // HTTP CONNECT Proxy Tests
    // =============================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_authority_host_port() {
        let (host, port) = parse_authority("example.com:22").unwrap();
        assert_eq!(host, "example.com");
        assert_eq!(port, 22);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_authority_host_only() {
        let (host, port) = parse_authority("example.com").unwrap();
        assert_eq!(host, "example.com");
        assert_eq!(port, 22); // Default SSH port
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_authority_ipv4() {
        let (host, port) = parse_authority("192.168.1.100:2222").unwrap();
        assert_eq!(host, "192.168.1.100");
        assert_eq!(port, 2222);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_authority_ipv6() {
        let (host, port) = parse_authority("[::1]:22").unwrap();
        assert_eq!(host, "::1");
        assert_eq!(port, 22);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_authority_ipv6_no_port() {
        let (host, port) = parse_authority("[2001:db8::1]").unwrap();
        assert_eq!(host, "2001:db8::1");
        assert_eq!(port, 22); // Default SSH port
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_connect_request_parse_basic() {
        let request_line = "CONNECT executor-1:22 HTTP/1.1";
        let headers = vec![("Host".to_string(), "executor-1:22".to_string())];

        let req = ConnectRequest::parse(request_line, &headers).unwrap();
        assert_eq!(req.host, "executor-1");
        assert_eq!(req.port, 22);
        assert!(req.auth_token.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_connect_request_parse_with_auth() {
        let request_line = "CONNECT executor-2:22 HTTP/1.1";
        let headers = vec![
            ("Host".to_string(), "executor-2:22".to_string()),
            (
                "Proxy-Authorization".to_string(),
                "Bearer my-secret-token".to_string(),
            ),
        ];

        let req = ConnectRequest::parse(request_line, &headers).unwrap();
        assert_eq!(req.host, "executor-2");
        assert_eq!(req.port, 22);
        assert_eq!(req.auth_token, Some("my-secret-token".to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_connect_request_parse_case_insensitive_headers() {
        let request_line = "CONNECT test-host:8080 HTTP/1.1";
        let headers = vec![
            ("host".to_string(), "test-host:8080".to_string()),
            (
                "proxy-authorization".to_string(),
                "Bearer TOKEN123".to_string(),
            ),
        ];

        let req = ConnectRequest::parse(request_line, &headers).unwrap();
        assert_eq!(req.host, "test-host");
        assert_eq!(req.port, 8080);
        assert_eq!(req.auth_token, Some("TOKEN123".to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_connect_request_parse_non_bearer_auth() {
        let request_line = "CONNECT host:22 HTTP/1.1";
        let headers = vec![(
            "Proxy-Authorization".to_string(),
            "Basic dXNlcjpwYXNz".to_string(),
        )];

        let req = ConnectRequest::parse(request_line, &headers).unwrap();
        assert!(req.auth_token.is_none());
    }

    fn create_test_log(test_name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("ah-cli-{test_name}-{}.log", uuid::Uuid::new_v4()));
        std::fs::write(&path, format!("starting {test_name}\n"))
            .expect("test log should be written");
        path
    }

    fn write_test_log(path: &Path, response: &str) {
        std::fs::write(
            path,
            format!("captured_response_bytes={}\n\n{}", response.len(), response),
        )
        .expect("test log should capture response");
    }

    async fn http_connect_response(raw_request: &str, required_token: &str) -> String {
        http_connect_response_in(ExecutorRegistry::new(), raw_request, required_token).await
    }

    async fn http_connect_response_in(
        registry: ExecutorRegistry,
        raw_request: &str,
        required_token: &str,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("test listener should bind");
        let addr = listener.local_addr().expect("test listener should have addr");
        let required_token = Arc::<str>::from(required_token.to_string());

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("test client should connect");
            let _ = handle_http_connect(stream, registry, required_token).await;
        });

        let mut client =
            tokio::net::TcpStream::connect(addr).await.expect("test client should connect");
        client
            .write_all(raw_request.as_bytes())
            .await
            .expect("test request should be written");

        let mut response = Vec::new();
        client
            .read_to_end(&mut response)
            .await
            .expect("test response should be readable");
        server.await.expect("test server task should not panic");

        String::from_utf8(response).expect("HTTP response should be utf8")
    }

    /// A loopback QUIC connection as the access point accepts it (its side
    /// first), with both endpoints kept alive by the caller.
    async fn loopback_executor_connection() -> (quinn::Connection, quinn::Connection, [Endpoint; 2])
    {
        let (server_config, cert) = gen_fleet_server_config();
        let server = Endpoint::server(
            server_config,
            "127.0.0.1:0".parse().expect("loopback address"),
        )
        .expect("bind the loopback access point");
        let addr = server.local_addr().expect("access point address");
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert).expect("trust the access point certificate");
        let mut crypto = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        crypto.alpn_protocols = vec![b"hq-29".to_vec()];
        let mut client = Endpoint::client("127.0.0.1:0".parse().expect("loopback address"))
            .expect("bind the loopback executor");
        client.set_default_client_config(quinn::ClientConfig::new(Arc::new(
            quinn::crypto::rustls::QuicClientConfig::try_from(crypto).expect("QUIC client config"),
        )));
        let connecting = client.connect(addr, "ap.fleet").expect("start the handshake");
        let (client_side, server_side) = tokio::join!(connecting, async {
            server.accept().await.expect("an incoming connection").await
        });
        (
            server_side.expect("the access point's side"),
            client_side.expect("the executor's side"),
            [server, client],
        )
    }

    fn enrolled_executor(
        executor_id: &str,
        org_id: &str,
        connection: quinn::Connection,
    ) -> EnrolledExecutor {
        EnrolledExecutor::from_hello(
            &Hello::new(executor_id, AuthzContext::new(org_id)),
            org_id,
            connection,
        )
    }

    /// Hosted-Tenant-Isolation Batch 11d: the fleet registry keys each live
    /// connection by `(executor_id, org_id)`. Two organizations' executors
    /// under one id are two entries: a heartbeat lands on its own
    /// organization's counters, one organization's connection never removes
    /// the other's entry, and a lookup that names no organization refuses
    /// the id while two organizations share it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn executor_registry_keeps_two_orgs_executors_under_one_id_apart() {
        let (connection_a, _executor_a, _endpoints_a) = loopback_executor_connection().await;
        let (connection_b, _executor_b, _endpoints_b) = loopback_executor_connection().await;
        let registry = ExecutorRegistry::new();
        registry.add(enrolled_executor("i-shared", "org-a", connection_a.clone())).await;
        registry.add(enrolled_executor("i-shared", "org-b", connection_b.clone())).await;
        let pairs = |bindings: Vec<(String, String)>| {
            bindings
                .into_iter()
                .map(|(executor, org)| format!("{executor}@{org}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            pairs(registry.list_bindings().await),
            vec!["i-shared@org-a", "i-shared@org-b"],
            "both organizations' executors stay registered under the shared id"
        );
        assert_eq!(registry.list_ids().await, vec!["i-shared".to_string()]);
        assert_eq!(registry.count().await, 2);

        // Org B's heartbeat updates org B's counters only.
        if let Some(entry) = registry.get_in("i-shared", "org-b").await {
            let mut executor = entry.write().await;
            executor.running_tasks = 4;
            executor.free_slots = 6;
        }
        assert_eq!(registry.load_of("i-shared", "org-a").await, Some((0, 10)));
        assert_eq!(registry.load_of("i-shared", "org-b").await, Some((4, 6)));
        assert!(matches!(
            registry.lookup_unique("i-shared").await,
            ExecutorLookup::Ambiguous
        ));

        // Org B's disconnect removes org B's entry only.
        assert!(
            registry
                .remove_if_connection_matches("i-shared", "org-a", &connection_b)
                .await
                .is_none(),
            "org B's connection never matches org A's entry"
        );
        assert!(
            registry
                .remove_if_connection_matches("i-shared", "org-b", &connection_b)
                .await
                .is_some()
        );
        assert_eq!(
            pairs(registry.list_bindings().await),
            vec!["i-shared@org-a"]
        );
        assert!(matches!(
            registry.lookup_unique("i-shared").await,
            ExecutorLookup::Unique(_)
        ));
    }

    /// The HTTP CONNECT relay's bearer token is the deployment's, not an
    /// organization's: an executor id that two organizations' connected
    /// executors share is refused with `409 Conflict`, and the response names
    /// neither organization.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn http_connect_refuses_an_executor_id_two_orgs_share() {
        let log = create_test_log("http-connect-ambiguous-executor");
        let (connection_a, _executor_a, _endpoints_a) = loopback_executor_connection().await;
        let (connection_b, _executor_b, _endpoints_b) = loopback_executor_connection().await;
        let registry = ExecutorRegistry::new();
        registry.add(enrolled_executor("i-shared", "org-a-secret", connection_a)).await;
        registry.add(enrolled_executor("i-shared", "org-b-secret", connection_b)).await;
        let response = http_connect_response_in(
            registry,
            "CONNECT i-shared:22 HTTP/1.1\r\nHost: i-shared:22\r\n\
             Proxy-Authorization: Bearer correct-token\r\n\r\n",
            "correct-token",
        )
        .await;
        write_test_log(&log, &response);
        assert!(
            response.starts_with("HTTP/1.1 409 Conflict"),
            "a shared executor id must be refused; see {}",
            log.display()
        );
        assert!(
            !response.contains("org-a-secret") && !response.contains("org-b-secret"),
            "the refusal must not name an organization; see {}",
            log.display()
        );
    }

    #[derive(Clone, Default)]
    struct TunnelLog(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for TunnelLog {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("log lock").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for TunnelLog {
        type Writer = TunnelLog;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// specs/Fleet-Observability.md § 3.4: a tunnel the CONNECT relay opens to
    /// an executor logs `session_tunnel_opened` once the executor has connected
    /// it, and `session_tunnel_closed` when the client ends it, each naming the
    /// executor, the client and the tunnel's reason. The executor's end is
    /// played over a real loopback QUIC connection: it answers `TunnelReady`
    /// and echoes, which is all the relay sees of an executor's sshd.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_relayed_tunnel_logs_its_open_and_its_close() {
        let log = TunnelLog::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(log.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let (access_point_side, executor_side, _endpoints) = loopback_executor_connection().await;
        let registry = ExecutorRegistry::new();
        registry.add(enrolled_executor("i-tunnel", "org-t", access_point_side)).await;
        let executor = tokio::spawn(async move {
            let (mut send, mut recv) = executor_side.accept_bi().await.expect("the relay's stream");
            let mut request = vec![0u8; 4096];
            let n = recv.read(&mut request).await.expect("read").expect("an OpenTunnel");
            let open: ControlMessage =
                serde_json::from_slice(&request[..n]).expect("an OpenTunnel message");
            assert!(matches!(open, ControlMessage::OpenTunnel(_)), "{open:?}");
            let ready = ControlMessage::TunnelReady(TunnelReady::new("127.0.0.1:22"));
            send.write_all(&serde_json::to_vec(&ready).expect("ready"))
                .await
                .expect("ready");
            // Echo until the client half-closes, then close our half.
            let mut buf = [0u8; 64];
            while let Ok(Some(n)) = recv.read(&mut buf).await {
                send.write_all(&buf[..n]).await.expect("echo");
            }
            let _ = send.finish();
            // Keep the connection up until the relay has seen the close.
            tokio::time::sleep(Duration::from_millis(200)).await;
        });

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let addr = listener.local_addr().expect("addr");
        let relay = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("client");
            handle_http_connect(stream, registry, Arc::from("tunnel-token")).await
        });
        let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");
        client
            .write_all(
                b"CONNECT i-tunnel:22 HTTP/1.1\r\nHost: i-tunnel:22\r\n\
                  Proxy-Authorization: Bearer tunnel-token\r\n\r\n",
            )
            .await
            .expect("request");
        let mut head = vec![0u8; 39];
        client.read_exact(&mut head).await.expect("the 200 response");
        assert_eq!(&head, b"HTTP/1.1 200 Connection Established\r\n\r\n");
        client.write_all(b"ping").await.expect("ping");
        let mut echoed = [0u8; 4];
        client.read_exact(&mut echoed).await.expect("echo");
        assert_eq!(&echoed, b"ping");
        client.shutdown().await.expect("half-close");
        let mut rest = Vec::new();
        let _ = client.read_to_end(&mut rest).await;
        tokio::time::timeout(Duration::from_secs(10), relay)
            .await
            .expect("the relay ends with the tunnel")
            .expect("the relay task")
            .expect("the tunnel ends cleanly");
        executor.await.expect("the executor task");

        let text = String::from_utf8_lossy(&log.0.lock().expect("log lock")).into_owned();
        let line = |event: &str| {
            let needle = format!("event=\"{event}\"");
            let lines: Vec<String> =
                text.lines().filter(|line| line.contains(&needle)).map(str::to_string).collect();
            assert_eq!(lines.len(), 1, "{event} is logged once:\n{text}");
            lines.into_iter().next().expect("one line")
        };
        for line in [line("session_tunnel_opened"), line("session_tunnel_closed")] {
            assert!(line.contains(" INFO "), "{line}");
            assert!(line.contains("executor_id=i-tunnel"), "{line}");
            assert!(line.contains("peer=127.0.0.1:"), "{line}");
            assert!(line.contains("reason=ssh"), "{line}");
            assert!(!line.contains("tunnel-token"), "{line}");
        }
        assert!(
            line("session_tunnel_closed").contains("outcome=\"ended\""),
            "a tunnel the client ended is not a failure"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn http_connect_rejects_missing_auth_before_executor_lookup() {
        let log = create_test_log("http-connect-missing-auth");
        let response = http_connect_response(
            "CONNECT victim-executor:22 HTTP/1.1\r\nHost: victim-executor:22\r\n\r\n",
            "correct-token",
        )
        .await;
        write_test_log(&log, &response);

        assert!(
            response.starts_with("HTTP/1.1 407 Proxy Authentication Required"),
            "missing auth must be rejected before CONNECT routing; see {}",
            log.display()
        );
        assert!(
            response.contains("Proxy-Authenticate: Bearer"),
            "response must advertise bearer proxy auth; see {}",
            log.display()
        );
        assert!(
            !response.contains("victim-executor"),
            "unauthenticated response must not leak requested executor ids; see {}",
            log.display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn http_connect_rejects_wrong_auth_before_executor_lookup() {
        let log = create_test_log("http-connect-wrong-auth");
        let response = http_connect_response(
            "CONNECT victim-executor:22 HTTP/1.1\r\nHost: victim-executor:22\r\nProxy-Authorization: Bearer wrong-token\r\n\r\n",
            "correct-token",
        )
        .await;
        write_test_log(&log, &response);

        assert!(
            response.starts_with("HTTP/1.1 407 Proxy Authentication Required"),
            "wrong auth must be rejected before CONNECT routing; see {}",
            log.display()
        );
        assert!(
            !response.contains("victim-executor"),
            "bad-token response must not leak requested executor ids; see {}",
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_connect_request_parse_invalid_method() {
        let request_line = "GET /path HTTP/1.1";
        let headers = vec![];

        let result = ConnectRequest::parse(request_line, &headers);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("CONNECT"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_connect_request_parse_malformed() {
        let request_line = "CONNECT";
        let headers = vec![];

        let result = ConnectRequest::parse(request_line, &headers);
        assert!(result.is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_fleet_connect_listen_flag() {
        let cli = TestCli::parse_from([
            "test",
            "--acp-agent-cmd",
            "agent",
            "--fleet-listen",
            "0.0.0.0:4433",
            "--fleet-connect-listen",
            "0.0.0.0:8443",
        ]);

        assert_eq!(cli.args.fleet_listen, Some("0.0.0.0:4433".to_string()));
        assert_eq!(
            cli.args.fleet_connect_listen,
            Some("0.0.0.0:8443".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_fleet_without_connect() {
        let cli = TestCli::parse_from([
            "test",
            "--acp-agent-cmd",
            "agent",
            "--fleet-listen",
            "0.0.0.0:4433",
        ]);

        assert_eq!(cli.args.fleet_listen, Some("0.0.0.0:4433".to_string()));
        assert!(cli.args.fleet_connect_listen.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_tunnel_message_roundtrip() {
        // Test that OpenTunnel can be serialized and deserialized correctly
        let open = OpenTunnel::new("127.0.0.1", 22).with_reason("ssh");
        let msg = ControlMessage::OpenTunnel(open.clone());

        let json = serde_json::to_string(&msg).expect("serialize should succeed");
        let parsed: ControlMessage =
            serde_json::from_str(&json).expect("deserialize should succeed");

        match parsed {
            ControlMessage::OpenTunnel(t) => {
                assert_eq!(t.target_host, "127.0.0.1");
                assert_eq!(t.target_port, 22);
                assert_eq!(t.reason, Some("ssh".to_string()));
            }
            _ => panic!("expected OpenTunnel message"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_tunnel_ready_roundtrip() {
        let ready = TunnelReady::new("127.0.0.1:22");
        let msg = ControlMessage::TunnelReady(ready);

        let json = serde_json::to_string(&msg).expect("serialize should succeed");
        let parsed: ControlMessage =
            serde_json::from_str(&json).expect("deserialize should succeed");

        match parsed {
            ControlMessage::TunnelReady(r) => {
                assert_eq!(r.connected_to, "127.0.0.1:22");
            }
            _ => panic!("expected TunnelReady message"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_tunnel_error_roundtrip() {
        let error = TunnelError::connection_refused("localhost:22");
        let msg = ControlMessage::TunnelError(error);

        let json = serde_json::to_string(&msg).expect("serialize should succeed");
        let parsed: ControlMessage =
            serde_json::from_str(&json).expect("deserialize should succeed");

        match parsed {
            ControlMessage::TunnelError(e) => {
                assert!(e.reason.contains("connection refused"));
                assert_eq!(e.code, Some("ECONNREFUSED".to_string()));
            }
            _ => panic!("expected TunnelError message"),
        }
    }

    /// Batch S2: the gateway answers an executor's credential redemption from
    /// the grant bound to the connection's own executor and organization. It
    /// releases the credentials once; every refusal (another executor, another
    /// organization, a replay, no key) is the same answer, carrying nothing.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_gateway_redeems_a_grant_only_for_its_own_connection_and_only_once() {
        let log = FailureLog::new("gateway-credential-redemption");
        let database = Database::open_in_memory().await.expect("open the gateway database");
        let key = ah_local_db::ExecutorCredentialKey::from_bytes(&[0x24; 32]).expect("key");
        let bundle = ah_executor_control_proto::CredentialBundle {
            credential_env: vec![ah_executor_control_proto::AgentCredentialEnv {
                name: "AH_SDK_TOKEN".to_string(),
                value: "gateway-test-token".to_string(),
            }],
            credential_files: Vec::new(),
        };
        let org = "33333333-3333-4333-8333-333333333333";
        let binding = ah_local_db::GrantBinding {
            org_id: org,
            executor_id: "exec-own",
            command_id: "command-1",
        };
        let sealed = ah_local_db::seal_credential_grant(
            &key,
            &binding,
            &serde_json::to_vec(&bundle).expect("encode the bundle"),
        )
        .expect("seal");
        let store = ah_local_db::CommandStore::new(database.pool());
        store
            .enqueue_with_credential_grant(
                &ah_local_db::EnqueueCommand {
                    command_id: "command-1".to_string(),
                    executor_id: "exec-own".to_string(),
                    cell_id: "cell".to_string(),
                    shard_id: "shard".to_string(),
                    org_id: org.to_string(),
                    shard_epoch: 1,
                    verb: "execute_agent".to_string(),
                    payload: Some("{}".to_string()),
                    idempotent: false,
                    priority: 0,
                    expires_in_secs: Some(600),
                },
                &ah_local_db::NewCredentialGrant {
                    secret_sha256: &sealed.secret_sha256,
                    sealed_bundle: &sealed.sealed_bundle,
                },
            )
            .await
            .expect("enqueue the credentialed command");
        store
            .claim_next_for(
                "gateway",
                &[ah_local_db::OwnedExecutor::in_org("exec-own", org)],
                60,
            )
            .await
            .expect("claim")
            .expect("the command is due");
        let request = ah_connectivity::control_messages::RedeemCredentials {
            command_id: "command-1".to_string(),
            reference: sealed.reference.clone(),
        };

        let refusal = ControlMessage::CredentialRedemptionRefused(
            ah_connectivity::control_messages::CredentialRedemptionRefused {
                code: ah_executor_control_proto::CREDENTIALS_REFUSED_CODE.to_string(),
                message: None,
            },
        );
        let no_key =
            redeem_executor_credentials(Some(&database), None, "exec-own", org, &request).await;
        let other_executor =
            redeem_executor_credentials(Some(&database), Some(&key), "exec-other", org, &request)
                .await;
        let other_org = redeem_executor_credentials(
            Some(&database),
            Some(&key),
            "exec-own",
            "44444444-4444-4444-8444-444444444444",
            &request,
        )
        .await;
        let granted =
            redeem_executor_credentials(Some(&database), Some(&key), "exec-own", org, &request)
                .await;
        let replay =
            redeem_executor_credentials(Some(&database), Some(&key), "exec-own", org, &request)
                .await;
        log.append(format!(
            "no_key={no_key:?}\nother_executor={other_executor:?}\nother_org={other_org:?}\n\
             granted={granted:?}\nreplay={replay:?}\n"
        ));
        for (what, answer) in [
            ("no key", &no_key),
            ("another executor", &other_executor),
            ("another organization", &other_org),
            ("a replay", &replay),
        ] {
            assert_eq!(
                answer, &refusal,
                "{what}: refusals must be indistinguishable"
            );
        }
        assert_eq!(
            granted,
            ControlMessage::CredentialsRedeemed(
                ah_connectivity::control_messages::CredentialsRedeemed { bundle }
            )
        );
        for answer in [&no_key, &other_executor, &other_org, &replay] {
            assert!(!format!("{answer:?}").contains("gateway-test-token"));
        }
    }
}

#[cfg(test)]
mod heartbeat_rejection_tests {
    use super::HeartbeatRejections;
    use ah_connectivity::control_messages::TenantValidationError;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("captured").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A streak of rejected heartbeats is one WARN `executor_heartbeat_rejected`
    /// with its reason, then DEBUG repeats; an accepted heartbeat ends the
    /// streak, so the next rejection warns again (Fleet-Observability.md § 3.1).
    #[test]
    fn rejected_heartbeats_warn_once_per_streak() {
        let captured = Captured::default();
        let sink = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || sink.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let mismatch = TenantValidationError::Mismatch {
            expected: "org-a".to_string(),
            actual: "org-b".to_string(),
        };
        tracing::subscriber::with_default(subscriber, || {
            let mut rejections = HeartbeatRejections::default();
            rejections.observe("exec-1", Some(&mismatch));
            rejections.observe("exec-1", Some(&mismatch));
            rejections.observe("exec-1", Some(&mismatch));
            rejections.observe("exec-1", None);
            rejections.observe("exec-1", Some(&TenantValidationError::Missing));
        });

        let text = String::from_utf8_lossy(&captured.0.lock().expect("captured")).into_owned();
        let lines = |level: &str| -> Vec<String> {
            text.lines()
                .filter(|line| {
                    line.contains(&format!(" {level} "))
                        && line.contains("event=\"executor_heartbeat_rejected\"")
                })
                .map(str::to_string)
                .collect()
        };
        let warned = lines("WARN");
        assert_eq!(warned.len(), 2, "{text}");
        assert!(warned[0].contains("executor_id=exec-1"), "{}", warned[0]);
        assert!(
            warned[0].contains("reason=\"tenant_mismatch\""),
            "{}",
            warned[0]
        );
        assert!(
            warned[1].contains("reason=\"tenant_missing\""),
            "{}",
            warned[1]
        );
        assert_eq!(lines("DEBUG").len(), 2, "the repeats are DEBUG: {text}");
        assert!(
            !text.contains("org-b"),
            "the claimed organization is not echoed: {text}"
        );
    }
}
