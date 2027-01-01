// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Main server implementation

use crate::auth::AuthConfig;
#[cfg(test)]
use crate::config::AcpConfig;
use crate::dependencies::DefaultServerDependencies;
use crate::error::ServerResult;
use crate::handlers;
use crate::middleware::session_import_rate_limit::{
    SessionImportRateLimiter, SessionImportRoute, SessionImportRouteLimit,
    session_import_rate_limit,
};
use crate::middleware::{
    RateLimitState, TenantMiddlewareConfig, create_tenant_layer, rate_limit_middleware,
    tenant_middleware,
};
use crate::state::AppState;
use crate::{acp::AcpGateway, config::ServerConfig, error::ServerError};
use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware::from_fn,
    routing::{delete, get, patch, post, put},
};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tower_http::{
    compression::CompressionLayer,
    cors::{Any, CorsLayer},
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    trace::TraceLayer,
};
use tracing::{info, warn};

/// Abort handles for background tasks created by dependency construction.
/// Dropping this guard is the lifecycle boundary: a never-bound `Server`, a
/// dropped `BoundServer`, and a cancelled/completed serving future all cancel
/// the executor/recording/BYO tasks they own.
///
/// Each handle carries the name of the task it aborts (see [`task_names`]),
/// so the tests that check which tasks a server owns name the tasks they
/// expect instead of only counting them: a task added to the server without
/// a test update fails with its name in the message.
#[derive(Default)]
struct DependencyTaskGuard {
    handles: Vec<(&'static str, tokio::task::AbortHandle)>,
}

impl DependencyTaskGuard {
    fn new(handles: Vec<tokio::task::AbortHandle>) -> Self {
        Self {
            handles: handles
                .into_iter()
                .map(|handle| (task_names::DEPENDENCY_CONSTRUCTION, handle))
                .collect(),
        }
    }

    fn push(&mut self, name: &'static str, handle: tokio::task::AbortHandle) {
        self.handles.push((name, handle));
    }

    /// The names of the owned tasks, sorted, for the ownership tests.
    #[cfg(test)]
    fn names(&self) -> Vec<&'static str> {
        let mut names: Vec<_> = self.handles.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        names
    }

    /// The owned abort handles, for the tests that watch them finish.
    #[cfg(test)]
    fn abort_handles(&self) -> Vec<tokio::task::AbortHandle> {
        self.handles.iter().map(|(_, handle)| handle.clone()).collect()
    }
}

impl Drop for DependencyTaskGuard {
    fn drop(&mut self) {
        for (_, handle) in &self.handles {
            handle.abort();
        }
    }
}

/// The names [`DependencyTaskGuard`] records for the tasks a server owns.
mod task_names {
    /// the tasks dependency construction spawned (`DefaultServerDependencies::into_state_with_abort_handles`), which reach the server unnamed
    pub(super) const DEPENDENCY_CONSTRUCTION: &str = "dependency construction";
    pub(super) const GITHUB_PAUSE_SWEEPER: &str = "GitHub pause sweeper";
    pub(super) const WHATSAPP_RATE_LIMIT_SWEEPER: &str = "WhatsApp rate-limit sweeper";
    pub(super) const OPERATION_ORPHAN_SWEEPER: &str = "operation orphan sweeper";
    pub(super) const WORKSPACE_FEED_COMMIT_SWEEP: &str = "workspace feed commit sweep";
    pub(super) const REPOSITORY_FETCHER: &str = "repository state fetcher";
    pub(super) const PLUGIN_REPOSITORY_INTERESTS: &str = "plugin repository interest renewal";
    pub(super) const PLUGIN_REPOSITORY_NOTICES: &str = "plugin repository change notices";
    pub(super) const BADGE_PERIODIC_MERGE_DETECTOR: &str = "badge periodic merge detector";
    pub(super) const VCS_ACTIVITY_CONSUMER: &str = "VCS activity metrics consumer";
    pub(super) const OPERATION_PROGRESS_DRIVER: &str = "operation progress driver";
    pub(super) const SUGGESTION_AUTO_APPROVAL_REAPER: &str = "suggestion auto-approval reaper";
    pub(super) const LOGIN_SURFACE_IDLE_REAPER: &str = "login-surface idle reaper";
    pub(super) const LOGIN_REQUEST_EXPIRY_SWEEPER: &str = "login-request expiry sweeper";
    pub(super) const INBOUND_EMAIL_DISPATCHER: &str = "inbound email dispatcher";
    pub(super) const IMAP_INBOUND_SOURCE: &str = "IMAP inbound source";
    pub(super) const SCHEDULED_TASKS_RUNNER: &str = "scheduled tasks runner";
    pub(super) const PRACTICE_RESOURCES_RECONCILER: &str = "practice-owned resource reconciler";
    pub(super) const RATE_LIMIT_WAKE_WORKER: &str = "rate-limit wake worker";
    pub(super) const CREDENTIAL_FACTS_DERIVER: &str = "account limits credential facts deriver";
    pub(super) const HISTORY_RETENTION: &str = "account limits history retention";
    pub(super) const BRANCH_MAINTENANCE: &str = "branch maintenance worker";
    pub(super) const NAMED_STARTING_POINT_MAINTENANCE: &str =
        "named starting-point maintenance worker";
    pub(super) const FEEDBACK_DELIVERY_RECOVERY: &str = "feedback delivery recovery";
    pub(super) const INBOX_CACHE_EXPIRY_NOTIFIER: &str = "inbox cache-expiry notifier";
    pub(super) const CALL_RECORDER: &str = "call recorder";
    pub(super) const FLEET_BALANCE_AGGREGATOR: &str = "fleet balance aggregator";
    pub(super) const AREQ_LEDGER_REFRESHER: &str = "AREQ ledger refresher";
    pub(super) const CONVERSATION_SUMMARY_SWEEPER: &str = "conversation summary sweeper";
    pub(super) const BUDGET_PAUSE_COORDINATOR: &str = "budget-pause coordinator";
    pub(super) const LOGIN_ROTATION: &str = "login rotation";
    pub(super) const PAUSED_PROCESS_RETIRER: &str = "paused-process retirer";
    pub(super) const TRIP_ESCALATOR: &str = "workspace breaker trip escalator";
    pub(super) const MANAGER_EVALUATION_SCHEDULER: &str = "manager evaluation scheduler";
    pub(super) const USAGE_BINDING_WRITER: &str = "remote-proxy usage binding writer";
    pub(super) const USAGE_RETENTION_SWEEP: &str = "remote-proxy usage retention sweep";
}

/// Start the budget-pause workers (`crate::budget_pause`, Spend
/// Circuit-Breakers M5): the coordinator, which moves a session whose recorder
/// reports a tripped budget to `paused_by_budget` and pages its approver, and
/// the paused-process retirer (round G1), which retires the idle agent process
/// of such a session once its grace period runs out, and the workspace breaker
/// trip escalator (M7, round H1), which pages the next person of the
/// `spend.approve` chain when nobody acknowledges a trip page in time.
///
/// A separate, never-inlined function: `Server::with_state` is a very large
/// async fn whose poll frame is laid out on the caller's stack, which in a
/// debug build is a test thread's 2 MiB stack; each statement added to its
/// body grows that frame (round G1 tipped `evaluation_scheduler_rest` tests
/// over the limit with two).
#[inline(never)]
fn start_budget_pause_workers(state: &AppState, dependency_tasks: &mut DependencyTaskGuard) {
    let coordinator = crate::budget_pause::start_budget_pause_coordinator(state);
    dependency_tasks.push(
        task_names::BUDGET_PAUSE_COORDINATOR,
        coordinator.abort_handle(),
    );
    let retirer = crate::budget_pause::start_paused_process_retirer(state);
    dependency_tasks.push(task_names::PAUSED_PROCESS_RETIRER, retirer.abort_handle());
    let escalator = crate::workspace_breaker_escalation::start_trip_escalator(state);
    dependency_tasks.push(task_names::TRIP_ESCALATOR, escalator.abort_handle());
    // Credential rotation of expired logins (NI-AREQ3) rides with the
    // budget workers: like them it acts on what the inbox shows waiting.
    let rotation = crate::login_rotation::start_login_rotation(state);
    dependency_tasks.push(task_names::LOGIN_ROTATION, rotation.abort_handle());
}

/// Prefix used when announcing the server's listening port.
/// Format: `[ah-rest-server] Server listening on port {PORT}`
///
/// This follows the same pattern as `llm-api-proxy` to enable dynamic port discovery
/// when the server is spawned as a subprocess with `--bind-addr 127.0.0.1:0`.
pub const PORT_ANNOUNCEMENT_PREFIX: &str = "[ah-rest-server] Server listening on port ";

/// The largest body of a session's snapshot-intent request: a plan or an
/// identity, a few hundred bytes (`crate::session_snapshot_intents`).
const SESSION_INTENT_BODY_LIMIT: usize = 4 * 1024;

/// REST API server
pub struct Server {
    config: ServerConfig,
    app: Router,
    acp_gateway: Option<AcpGateway>,
    /// Pending message handler override.  Populated by
    /// [`Server::with_chat_handler`] and applied at [`Self::bind`] time
    /// before the supervisor spawns any worker.  Threaded through the
    /// [`crate::bot_supervisor::DispatcherBotFactory`] as a
    /// [`crate::bot_supervisor::StaticHandlerFactory`].
    pending_handler: Option<std::sync::Arc<dyn crate::channel_inbound::MessageHandler>>,
    /// Application state preserved between [`Self::with_state`] and the
    /// later supervisor start.  We construct the supervisor lazily at
    /// [`Self::bind`] time so [`Self::with_chat_handler`] can still
    /// install a custom message handler before any per-bot worker spawns.
    pending_state: AppState,
    /// Plugin-Framework X8a: the supervised plugin-host subprocess, spawned only
    /// when `experimental.plugins` is on. `None` on the default (flag-off)
    /// product, so no host is spawned and the plugin routes stay `404`. Parked on
    /// [`BoundServer`] at [`Self::bind`] time; dropped on `serve()` exit, which
    /// terminates the child (no orphan). Held as an `Arc` so the X8d install /
    /// disable endpoints can reach the running host via a `Weak` registration
    /// without keeping the child alive past teardown.
    plugin_host_supervisor:
        Option<std::sync::Arc<crate::plugin_host_supervisor::PluginHostSupervisor>>,
    dependency_tasks: DependencyTaskGuard,
    /// The real-hosted serving cell owns both restricted pools and all three
    /// platform sweepers. Retain it independently from the cloned router so
    /// every production exit can invoke its structured shutdown contract.
    hosted_cell: Option<ah_platform_api::hosted_cell::HostedCell>,
}

/// Keeps the chat-bot supervisor alive for as long as the server serves.
/// Dropping it (when `serve` ends) aborts the supervisor's workers.
enum BotSupervisorGuard {
    /// Started before `serve` (a real-hosted deployment), or not at all.
    Started {
        _handle: Option<ah_bot_manager::BotSupervisorHandle>,
    },
    /// Starting, or started, in a task beside `serve`, which holds the handle.
    Starting {
        _task: crate::channel_inbound::AbortOnDrop,
    },
}

/// A server that has been bound to a socket but not yet started serving.
///
/// This intermediate state allows callers to discover the actual bound address
/// (important when binding to port 0 for dynamic allocation) before starting
/// the server loop.
///
/// # Example
///
/// ```rust,ignore
/// let config = ServerConfig {
///     bind_addr: "127.0.0.1:0".parse().unwrap(), // Dynamic port
///     ..Default::default()
/// };
/// let server = Server::new(config).await?;
/// let bound = server.bind().await?;
///
/// // Get the actual port assigned by the OS
/// let actual_addr = bound.local_addr();
/// println!("Server bound to {}", actual_addr);
///
/// // Now start serving
/// bound.serve().await?;
/// ```
pub struct BoundServer {
    listener: TcpListener,
    /// SDS5: the token-only session listener: the server's own, bound with
    /// its dependencies ([`crate::data_auth::SessionListenerSlot`]), or the
    /// one the embedding daemon attached
    /// ([`BoundServer::with_session_listener`]).
    session_listener: Option<TcpListener>,
    /// The address the executor tells launched sessions; an attached
    /// listener replaces it.
    session_listener_slot: crate::data_auth::SessionListenerSlot,
    /// HTTPS for the main listener (`--rest-tls-dir`); `None` serves plain HTTP.
    tls: Option<std::sync::Arc<crate::tls_serve::TlsDirSource>>,
    /// The deployment's token issuer, with which the session listener's gate
    /// verifies every token it admits.
    session_tokens: std::sync::Arc<crate::sdk_auth::SdkTokenIssuer>,
    app: Router,
    acp_gateway: Option<AcpGateway>,
    /// The chat-bot supervisor ([`BotSupervisorGuard`]), started once the
    /// listener is bound so its per-bot workers reach a live REST server.
    bot_supervisor: BotSupervisorGuard,
    /// Phase S.4 follow-on: handle on the AppState slot holding the
    /// Scheduled-Tasks Runner's `shutdown_tx`.  Cloned from the
    /// upstream [`Server::pending_state`] at bind time so the
    /// BoundServer (or a serve-time signal handler) can fire the
    /// runner shutdown without holding a reference to the full state.
    scheduled_tasks_shutdown_tx:
        std::sync::Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    /// Handle for the tracked-ref branch-maintenance worker shutdown channel.
    branch_maintenance_shutdown_tx:
        std::sync::Arc<std::sync::Mutex<Option<tokio::sync::watch::Sender<bool>>>>,
    /// Plugin-Framework X8a: the supervised plugin-host subprocess (X8a). Parked
    /// here so its lifetime matches the serving future; dropped on `serve()` exit,
    /// which cleanly terminates the child so no orphan survives the server.
    plugin_host_supervisor:
        Option<std::sync::Arc<crate::plugin_host_supervisor::PluginHostSupervisor>>,
    dependency_tasks: DependencyTaskGuard,
    hosted_cell: Option<ah_platform_api::hosted_cell::HostedCell>,
    product_pools: ProductPools,
    /// Where to serve `GET /metrics` ([`ServerConfig::metrics_listen`]).
    metrics_listen: Option<SocketAddr>,
}

/// A [`Server`] construction or bind step, on the heap.
///
/// Building a server is deep in an unoptimized build: the boot `async fn`,
/// `build_app` and the axum/tower layering under it take close to a megabyte
/// of stack (measured October 2026). On top of that, every caller's poll
/// frame keeps stack slots for each future it awaits, a few hundred kilobytes
/// per test helper or test body that awaits these steps inline. Tests that
/// start servers from their body on a 2 MiB test thread overflowed it. These
/// steps therefore hand their callers a pointer instead of a state machine to
/// embed, like [`DefaultServerDependencies::new`].
pub type ServerFuture<T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = ServerResult<T>> + Send>>;

/// Build the Scheduled Tasks Runner on `state` and spawn it; its abort handle
/// and its wakeup and shutdown channels. Its first poll waits for
/// `startup_swept` (the practice-owned resource reconciler's startup sweep),
/// or for that sender to be dropped.
///
/// A plain function, not inlined into the server's boot future: none of the
/// values built here lives across an await, but inlined, the Runner, its
/// dispatcher (which holds an [`AppState`]) and the spawned future would
/// each take a slot of that future's poll frame, which runs on the caller's
/// stack with little to spare (see [`ServerFuture`]).
#[inline(never)]
fn spawn_scheduled_tasks_runner(
    state: &AppState,
    startup_swept: tokio::sync::oneshot::Receiver<()>,
) -> (
    tokio::task::AbortHandle,
    tokio::sync::mpsc::UnboundedSender<()>,
    tokio::sync::oneshot::Sender<()>,
) {
    let pool = state.background_db.pool().clone();
    // Phase F.13: attach the system-task handler so the
    // dispatcher routes audit-log-reap sentinel payloads to the
    // in-process reaper.
    let system_task_handler: std::sync::Arc<
        dyn ah_scheduled_tasks_runtime::fire_dispatcher::SystemTaskHandler,
    > = std::sync::Arc::new(
        crate::scheduled_task_system_handlers::ChainedSystemTaskHandler::new(vec![
            std::sync::Arc::new(
                crate::scheduled_task_system_handlers::AuditLogReapHandler::new(pool.clone()),
            ),
            // A tracked email thread's follow-up prepares its reminder
            // in process (EML-AREQ3).
            std::sync::Arc::new(
                crate::scheduled_task_system_handlers::EmailFollowUpHandler::new(state.clone()),
            ),
        ]),
    );
    // WA5: every target is dispatched in process — a `Task` target
    // through admission (the occurrence as its caller and
    // idempotency key, `timeout_secs` as its `max-runtime`), a
    // delegated-agent inbound through the inbound route's body, a
    // cancel through the task-cancel route's body. The runner is
    // spawned before the server binds, so it has no port to call.
    let dispatcher = crate::scheduled_launch::AdmittingFireDispatcher::new(state.clone())
        .with_system_task_handler(system_task_handler);
    // The handlers' clock: `next_fire_at` they write and the
    // Runner's due query read one "now".
    let clock = std::sync::Arc::clone(&state.scheduled_tasks_clock);
    let cfg = ah_scheduled_tasks_runtime::RunnerConfig {
        poll_interval: std::time::Duration::from_secs(5),
        log_tag: Some("scheduled-tasks-runner".to_string()),
        misfire_lateness_threshold_secs: Some(300),
        ..ah_scheduled_tasks_runtime::RunnerConfig::default()
    };
    let (runner, handle) = ah_scheduled_tasks_runtime::Runner::new(pool, clock, dispatcher, cfg);
    let runner_task = tokio::spawn(async move {
        // Released by the sweep, or by its worker stopping first.
        let _ = startup_swept.await;
        if let Err(e) = runner.run().await {
            tracing::error!(error = %e, "Scheduled Tasks Runner exited with error");
        }
    });
    (
        runner_task.abort_handle(),
        handle.wakeup_tx,
        handle.shutdown_tx,
    )
}

impl Server {
    /// Create a new server instance
    pub fn new(config: ServerConfig) -> ServerFuture<Self> {
        Box::pin(Self::new_unboxed(config))
    }

    async fn new_unboxed(config: ServerConfig) -> ServerResult<Self> {
        // Real-hosted credential/config rejection must happen before dependency
        // construction opens the product database. `with_state` repeats the
        // check for callers that inject their own state.
        validate_security_config(&config)?;
        let dependencies = DefaultServerDependencies::new(config.clone()).await?;
        let (state, abort_handles) = dependencies.into_state_with_abort_handles();
        Self::with_state_and_dependency_tasks(config, state, abort_handles).await
    }

    /// Construct a server from an already-built app state (used for custom dependencies)
    pub fn with_state(config: ServerConfig, state: AppState) -> ServerFuture<Self> {
        Box::pin(Self::with_state_and_dependency_tasks(
            config,
            state,
            Vec::new(),
        ))
    }

    async fn with_state_and_dependency_tasks(
        config: ServerConfig,
        mut state: AppState,
        dependency_abort_handles: Vec<tokio::task::AbortHandle>,
    ) -> ServerResult<Self> {
        // Establish ownership before any later fallible boot step. If hosted
        // cell/router construction refuses startup, the guard still aborts the
        // dependency tasks rather than detaching them on the error path.
        let mut dependency_tasks = DependencyTaskGuard::new(dependency_abort_handles);
        validate_security_config(&config)?;
        validate_share_origin_at_boot(&config)?;
        // Open the session index store, and with it migrate the legacy chat
        // history into `history.sqlite` (SDS3), in the background and once:
        // no request waits for it, and none has to start it.
        crate::session_index::start_background_open(&state);
        // The session view's table of running recorders reads the recorders
        // the daemon attested for this server's recordings
        // (`handlers::recorder_liveness`).
        if let Some(recordings_dir) = state.config.recordings_dir.as_deref() {
            crate::handlers::recorder_liveness::watch_recordings(recordings_dir);
        }
        // A sudo or egress gate a person must decide is an inbox item: its
        // park and its decision wake the inbox's readers.
        state.sudo_approvals.wake_on_change(state.inbox.change_signal());
        state.domain_approvals.wake_on_change(state.inbox.change_signal());
        // So does an AREQ that comes to await approval, or stops awaiting it.
        state.config.areq_ledger.wake_on_change(state.inbox.change_signal());
        // RSF-M1 stage 4: a multi-tenant server refuses to start with
        // `[repository-fetcher] mirror-location = "reprobuild-clones"`, however
        // the configuration reached it (its TOML file refuses it on load).
        crate::repository_fetcher::check_repository_fetcher_deployment(
            &config.repository_fetcher,
            config.deployment_mode,
        )
        .map_err(ServerError::Internal)?;
        // VAM-M1: a multi-tenant server refuses to start with
        // `[vcs-activity-metrics] enabled = true`, however the configuration
        // reached it.
        crate::vcs_activity_consumer::check_vcs_activity_deployment(
            config.vcs_activity_metrics.as_ref(),
            config.deployment_mode,
        )
        .map_err(ServerError::Internal)?;
        // Execution profiles whose launches are refused until they are published
        // again. A hosted deployment's revisions belong to its tenants.
        if crate::hosted_placement::local_execution_allowed(&config) {
            crate::sudo_authority::name_unproven_revisions(&state.db).await;
        }
        // Department SaaS Connectors M3: the connector proposal directory and
        // its approver credential exist before this server serves its first
        // request (idempotent; the dependency builder and the daemon do it too).
        crate::handlers::proposals::initialize_configured_approver_credential(&config);
        // EX11: register the database so the LIVE per-tenant plugin enable/disable
        // handlers persist enablement to the durable `extensions` config fragment and
        // regenerate the host-file projection FROM configuration (survives restart),
        // rather than only mutating the ephemeral in-memory enablement registry.
        crate::plugin_tenancy::register_plugin_db(&state.db);
        // Protocol 1.3 `sessions.read` (PMON-M3): the supervised plugin host's
        // `sessions/query` lines are answered from this server's session store,
        // per tenant, with the wait state the session list shows. Registered
        // weakly (see `StoreSessionsSource`); only a plugin granted the
        // capability is ever answered, and only behind `experimental.plugins`
        // (no host runs otherwise).
        crate::plugin_sessions::register_plugin_sessions_source(std::sync::Arc::new(
            crate::plugin_sessions::StoreSessionsSource::new(
                &state.session_store,
                crate::wait_state::rows_kept(&state).then_some(&state.db),
                crate::handlers::sessions::allow_unscoped_sessions(&state),
            ),
        ));
        // Protocol 1.6 core providers (PMON-M4, the operator's decision (2) of
        // 2026-11-22): the server's own `forge.provider@1.1` for GitHub,
        // `core:github`, reading GitHub with the server's own token when one is
        // configured, so a plugin never holds it. Registered before the plugin
        // host is spawned below, which is told the provider's id (never its
        // token). Only behind `experimental.plugins`.
        crate::plugin_core_services::register_configured_core_providers();
        // The REAL-HOSTED platform surface (the production hosted plane): when the
        // deployment is multi-tenant + platform-enabled + NOT on the readiness
        // fixtures path + backed by PostgreSQL, boot the SHARED forced-RLS hosted
        // serving cell and serve the DB-backed `ah_platform_api::platform_router`
        // over request-role and dedicated maintenance/JIT pools. The prepared
        // serving parameter type cannot carry a migration URL and performs no
        // schema writes; the separate ah-migrate unit must have prepared the
        // catalog first. Any
        // boot error maps to `ServerError` so the server fails closed and never
        // binds. The cell's router + front-door config are threaded into
        // `build_app` below; the in-memory readiness harness is preserved on the
        // `local_identity_fixtures_enabled` path (see `build_app`).
        let hosted_cell = if is_real_hosted(&config) {
            Some(boot_real_hosted_cell(&config).await?)
        } else {
            // M0d — the OTHER hosted path (the SQLite readiness fixtures, and any
            // non-PG multi-tenant test wiring): apply the M0b RLS foundation +
            // boot assertion against the server's own pool, failing closed on an
            // unsafe PostgreSQL but skipping cleanly on SQLite (RLS is a
            // PostgreSQL-only mechanism). Single-user / OSS deployments are no-ops.
            ensure_hosted_db_foundation(&config, &state).await?;
            None
        };
        // LRC-AREQ1, "A binding outlasts a hub restart": the remote proxy's
        // usage bindings this hub stored, bound again before it serves its
        // first request, then the writer that keeps the rows in line with the
        // bus. The usage route is the open server's alone, so a real-hosted
        // server (whose serving role holds no privilege on the table) reloads
        // and stores none. A failed reload does not stop the server: each
        // session is then bound again by its next item, as before bindings
        // were stored.
        if !is_real_hosted(&config) {
            match crate::proxy_usage::reload_stored_bindings(&state.proxy_usage, state.db.pool())
                .await
            {
                Ok(reloaded) => tracing::info!(
                    event = "llm_usage_bindings_reloaded",
                    bound = reloaded.bound,
                    skipped = reloaded.skipped,
                    deleted = reloaded.deleted,
                    "reloaded the remote proxy's stored usage bindings"
                ),
                Err(error) => tracing::warn!(
                    event = "llm_usage_bindings_not_reloaded",
                    error = %error,
                    "could not reload the remote proxy's stored usage bindings; \
                     each session is bound again by its next usage item"
                ),
            }
            let writer = tokio::spawn(crate::proxy_usage::run_binding_writer(
                std::sync::Arc::clone(&state.proxy_usage),
                state.db.pool().clone(),
            ));
            dependency_tasks.push(task_names::USAGE_BINDING_WRITER, writer.abort_handle());
            // LRC-AREQ7, "A retention bound": a hub that stores the proxy's
            // usage records deletes each one its retention after it was
            // written.
            if config.llm_proxy_persist_usage {
                let sweep = tokio::spawn(crate::proxy_usage::run_usage_retention_sweep(
                    state.db.pool().clone(),
                    config.llm_proxy_usage_retention_days,
                ));
                dependency_tasks.push(task_names::USAGE_RETENTION_SWEEP, sweep.abort_handle());
            }
        }
        // M2: if a platform-bot Telegram client is wired but the
        // ChannelRouter doesn't carry a corresponding TelegramChannel,
        // inject one now so outbound replies on the platform bot path
        // actually go out.  The legacy router (built from DB rows in
        // M1) does not know about platform-only configurations because
        // those have no channel_secrets row.
        if let Some(api) = state.platform_telegram_client.clone() {
            state.channel_router = std::sync::Arc::new(rebuild_router_with_platform_bot(
                state.channel_router.clone(),
                api,
            ));
        }
        // M3: when a platform-bot client is wired and no `purpose =
        // "platform"` row exists in the DB, seed a synthetic one so the
        // supervisor has something to spawn a worker for.  The row's
        // tenant scope is the default tenant — platform rows carry no
        // tenant scope of their own.
        if state.platform_telegram_client.is_some() {
            ensure_synthetic_platform_row(&state).await;
        }
        // M7 Slice 2: build the group-chat attention classifier from
        // the platform bot's identity (`getMe`).  This stays a best-
        // effort step — if the call fails, the dispatcher falls back
        // to "always invoke" so the M0/M1 / Slice-1 paths still work.
        if state.chat_attention_classifier.is_none() {
            if let Some(api) = state.platform_telegram_client.as_ref() {
                if let Ok(identity) = api.get_me().await {
                    let classifier = crate::group_attention::AttentionClassifier::new(
                        identity.id.to_string(),
                        identity.username,
                        crate::group_attention::AttentionClassifier::default_slash_commands(),
                    );
                    state.chat_attention_classifier = Some(std::sync::Arc::new(classifier));
                }
            }
        }
        // GitHub-Channel M3: spawn the pause-state sweeper task.  This
        // ticks every ~5 s; for any installation whose pause window has
        // expired, it drains the queue of deliveries that were 200-OKed
        // during the pause and re-dispatches them through the regular
        // dispatcher path.  The task lives for the duration of the
        // process — Drop on the spawned future is a no-op since
        // `tokio::spawn` detaches the task.  Production keeps it alive
        // for the lifetime of the server; tests that need deterministic
        // sweeping can call `sweep_pause_state_once` directly. Real-hosted
        // keeps this unported global supervisor disabled until its complete
        // catalog, worker policy, and PostgreSQL store contract lands.
        let start_unported_global_supervisors = should_start_unported_global_supervisors(&config);

        // Email Channel (AQ1, EML-AREQ1): a server that wires no email
        // dispatcher of its own gets the production one, whose inner
        // dispatcher sends messages through the conversation dispatch path
        // chat uses, and which routes replies to threads an agent started to
        // their owner. The mailbox-agent tables are single-user for now, so
        // a real-hosted server keeps none.
        if start_unported_global_supervisors && state.email_dispatcher.is_none() {
            state.email_dispatcher =
                Some(crate::email_inbound::production_email_dispatcher(&state));
        }

        // Email Channel relay webhooks validate their install's relay secret
        // on every request and refuse a weak one; say so at start-up, so an
        // operator finds such an install before its mail waits at the
        // provider. A log only: it never blocks start-up.
        {
            let installs = Arc::clone(&state.chat_org_installs);
            tokio::spawn(async move {
                crate::handlers::email_relay::log_unusable_relay_installs(&installs).await;
            });
        }

        if start_unported_global_supervisors {
            let sweeper = crate::github_inbound::spawn_pause_sweeper(state.clone());
            dependency_tasks.push(task_names::GITHUB_PAUSE_SWEEPER, sweeper.abort_handle());
        }

        // WhatsApp-Channel M3: spawn the rate-limit sweeper task.  Same
        // 5 s cadence as GitHub's; drains queued deliveries for any
        // install whose pause window has elapsed and re-dispatches each
        // through the regular dispatcher path.  Tests drive a single
        // tick deterministically via
        // [`crate::whatsapp_inbound::sweep_rate_limit_once`].
        if start_unported_global_supervisors {
            let sweeper = crate::whatsapp_inbound::spawn_rate_limit_sweeper(state.clone());
            dependency_tasks.push(
                task_names::WHATSAPP_RATE_LIMIT_SWEEPER,
                sweeper.abort_handle(),
            );
        }

        // Graph-Workflows GW1: the operation orphan sweep. Every replica runs
        // it — a startup pass, then one per
        // `operation_orphan_sweep_interval` — so a session that lost the race
        // to execute its operation is stopped even when the replica that
        // created it stopped too and nobody reads the operation again. It is a
        // PORTED global supervisor: on real-hosted it runs entirely on the
        // background login, whose `task_operations` read is the named
        // settled-operations policy ah-migrate converges and the real-hosted
        // boot verifies (`validate_real_hosted_task_operations_posture`).
        let sweeper = crate::handlers::operations::spawn_orphan_sweeper(state.clone());
        dependency_tasks.push(task_names::OPERATION_ORPHAN_SWEEPER, sweeper.abort_handle());

        // Inbox Prioritization M4: `SessionCacheExpiring` before a boosted
        // cache deadline. Started only when `inbox.notify-before` is set and
        // a notification store is wired.
        if let Some(notifier) = crate::inbox::start_cache_expiry_notifier(&state) {
            dependency_tasks.push(
                task_names::INBOX_CACHE_EXPIRY_NOTIFIER,
                notifier.abort_handle(),
            );
        }

        // The call records (Voice-Channel.md § Records): every call request's
        // and urgent call's record, written to the store on each change so the
        // call history outlives a restart.
        let recorder = crate::call_records::spawn_recorder(
            std::sync::Arc::clone(&state.db),
            std::sync::Arc::clone(&state.voice_rings),
        );
        dependency_tasks.push(task_names::CALL_RECORDER, recorder.abort_handle());

        // FBAL-M2: the fleet balance, sampled on its interval and on relevant
        // changes, when a computed source is installed (the daemon and the
        // hub install one; a scripted or absent source starts nothing).
        if let Some(aggregator) = crate::fleet_balance::start_fleet_balance_aggregator(&state) {
            dependency_tasks.push(
                task_names::FLEET_BALANCE_AGGREGATOR,
                aggregator.abort_handle(),
            );
        }

        // FM-REQ43: a branch a live session works on is an active branch;
        // the ledger reads the live sessions' branches at each recomputation.
        {
            let db = state.db.clone();
            state.config.areq_ledger.set_session_branch_source(std::sync::Arc::new(move || {
                let db = db.clone();
                Box::pin(async move {
                    ah_local_db::task_operations::live_session_branches(&db)
                        .await
                        .unwrap_or_else(|error| {
                            tracing::warn!(%error, "could not read the live sessions' branches for the AREQ ledger");
                            Vec::new()
                        })
                })
            }));
        }
        // FM-REQ40: the AREQ ledger converges without events, recomputed
        // every `areq-ledger.refresh-interval`.
        let refresher = state.config.areq_ledger.start_refresher();
        dependency_tasks.push(task_names::AREQ_LEDGER_REFRESHER, refresher.abort_handle());

        // FM-REQ48: with `manager.conversation-summarize-on-expiry` on, a
        // settled conversation is summarized before it is hidden.
        if let Some(sweeper) = crate::manager_conversation_summary::start_summary_sweeper(&state) {
            dependency_tasks.push(
                task_names::CONVERSATION_SUMMARY_SWEEPER,
                sweeper.abort_handle(),
            );
        }

        // Spend Circuit-Breakers M5: the budget-pause workers
        // (`start_budget_pause_workers`).
        start_budget_pause_workers(&state, &mut dependency_tasks);

        // Inbox Prioritization M6: the Manager's evaluation scheduler
        // (`specs/Manager-Agent.md` § The evaluation scheduler). Started only
        // when the server was given a Manager LLM.
        // Its Manager makes a fresh session per evaluation when the server is
        // told where they are made from (`crate::manager_fresh_spawn`).
        if let Err(error) = crate::manager_fresh_spawn::install(&state).await {
            state.config.manager_evaluation.refuse(format!("{error:#}"));
        }
        if let Some(scheduler) = crate::evaluation_scheduler::start_evaluation_scheduler(&state) {
            dependency_tasks.push(
                task_names::MANAGER_EVALUATION_SCHEDULER,
                scheduler.abort_handle(),
            );
        }

        // RSF-M1/M2: the repository state fetcher's scheduler
        // (`specs/Repository-State-Fetcher.md`). On a server with a state
        // directory it fetches the remotes of the workspaces this server
        // knows into mirrors of its own, never the user's checkouts; on a
        // single-tenant server session finalization nudges it, and a
        // multi-tenant server runs it in its `NetworkOnly` mode with
        // per-tenant credentials (`crate::repository_fetcher`). Its rounds
        // are not daemon activity.
        // NSP3: named starting-point maintenance runs a pass after every
        // pass of the workspace feed's producer, reading the heads it
        // recorded; started below, beside the tracked-branch maintenance
        // worker, when it is configured.
        let feed_swept = std::sync::Arc::new(tokio::sync::Notify::new());
        if let Some((fetcher, service)) =
            crate::repository_fetcher::start_repository_fetcher(&state)
        {
            dependency_tasks.push(task_names::REPOSITORY_FETCHER, fetcher.abort_handle());
            // RSF-M3: the plugin host's `repositories/query` lines (protocol
            // 1.7, `repositories.read`) are answered from this fetcher's
            // model, per tenant, and its `repositories/register` lines hold
            // interests in it for the repositories a plugin's options name,
            // renewed while they name them (`crate::plugin_repositories`).
            // Registered weakly; without it every granted request answers
            // `unavailable`.
            crate::plugin_repositories::register_plugin_repositories_service(&service);
            let renewal = crate::plugin_repositories::spawn_interest_renewal();
            dependency_tasks.push(
                task_names::PLUGIN_REPOSITORY_INTERESTS,
                renewal.abort_handle(),
            );
            // RSF-M4: each change of the model reaches the plugins holding
            // interest in that repository for that tenant, as a
            // `repositories/changed` notice (protocol 1.8), through the
            // running plugin host.
            let notices = crate::plugin_repositories::spawn_change_notices(service.fetcher());
            dependency_tasks.push(
                task_names::PLUGIN_REPOSITORY_NOTICES,
                notices.abort_handle(),
            );
            // Enabled-Practices EP17, RSF-M2: the workspace feed's commit
            // producer, a consumer of the fetcher. A startup pass, then one
            // whenever the fetcher reports a change to an enrolled
            // workspace's repository and one per `repository-fetcher.interval`:
            // the tracked branches of every enrolled workspace's
            // repositories, from the catalog and each workspace's
            // membership, are compared with the fetcher's model and their
            // updates recorded in the workspace log. It runs no Git network
            // command of its own. It runs on the background login, whose
            // hosted authority on the catalog and the feed tables ah-migrate
            // converges and the real-hosted boot verifies
            // (`validate_real_hosted_workspace_feed_sweep_posture`). A server
            // without a project materializer directory has nothing it could
            // plan and does not start it; it removes the producer's retired
            // `workspace-feed/` cache when it does.
            if let Some(sweep) = crate::workspace_feed_sweep::start_commit_sweep_notifying(
                &state,
                &service,
                Some(std::sync::Arc::clone(&feed_swept)),
            ) {
                dependency_tasks.push(
                    task_names::WORKSPACE_FEED_COMMIT_SWEEP,
                    sweep.abort_handle(),
                );
            }
            // Badge milestone M6: the periodic merge detector, a consumer of
            // the fetcher (`specs/Public-Telemetry-Badges.md` §1 item 5,
            // "Periodic detection"; `crate::badge_periodic_merge`).
            if let Some(detector) =
                crate::badge_periodic_merge::start_periodic_merge_detector(&state, &service)
            {
                dependency_tasks.push(
                    task_names::BADGE_PERIODIC_MERGE_DETECTOR,
                    detector.abort_handle(),
                );
            }
            // VAM-M1: the VCS activity metrics consumer, beside the detector
            // (`specs/VCS-Activity-Metrics.md` § "Computation and cost";
            // `crate::vcs_activity_consumer`). Off unless counting is on.
            if let Some(consumer) =
                crate::vcs_activity_consumer::start_vcs_activity_consumer(&state, &service)
            {
                dependency_tasks.push(task_names::VCS_ACTIVITY_CONSUMER, consumer.abort_handle());
            }
        }

        // Graph-Workflows GW2: the operation progress driver. Every replica
        // runs it — a startup pass, then one per `operation_progress_interval`
        // — so deadlines and timeouts fire, buffered events reach the wait
        // registered first, abandoned dispatches are taken over and
        // interrupted executions and ambiguous effects are recovered with no
        // client reading the operation. Its writes are the requests' own
        // compare-and-swaps and leased claims, so passes on several replicas
        // never act twice. A PORTED global supervisor: on real-hosted its
        // cross-organization scan is a read on the background login, through
        // the named SELECT-only progress policy ah-migrate converges on
        // `task_operations` and the real-hosted boot verifies; every write it
        // then makes runs on the request login, signed for the operation's
        // own organization, exactly as that organization's request would.
        let driver = crate::handlers::operations::spawn_progress_driver(state.clone());
        dependency_tasks.push(task_names::OPERATION_PROGRESS_DRIVER, driver.abort_handle());

        // Session-Sharing M9 (item A11): spawn the auto-approval-after-delay
        // reaper.  It ticks every ~10 s and auto-approves any pending
        // `auto_after_delay` proposal whose delay window has elapsed, through the
        // same approve/deliver path a human approve uses.  Lives for the process
        // lifetime; tests drive a single deterministic tick via
        // `handlers::suggestions::run_auto_approval_sweep_at`.
        if start_unported_global_supervisors {
            let reaper = crate::handlers::suggestions::spawn_auto_approval_reaper(state.clone());
            dependency_tasks.push(
                task_names::SUGGESTION_AUTO_APPROVAL_REAPER,
                reaper.abort_handle(),
            );
        }

        // Login-Surface-Lifecycle: spawn the idle-surface reaper. It ticks every
        // ~15s and reaps any interactive login surface whose viewer heartbeat has
        // gone stale past the grace window (default 90s), so abandoned surfaces
        // (closed tab, dropped viewer) don't leak a real Chromium/Sway. The
        // surface respawns on the next heartbeat. Lives for the process lifetime;
        // tests drive a single tick via `handlers::login::run_login_surface_reap_sweep`.
        if start_unported_global_supervisors {
            let surface_reaper = crate::handlers::login::spawn_login_surface_reaper();
            dependency_tasks.push(
                task_names::LOGIN_SURFACE_IDLE_REAPER,
                surface_reaper.abort_handle(),
            );
        }

        // Credential-Automation M24: spawn the login-request expiry sweeper. It
        // ticks every ~30s and transitions overdue `pending` login requests to
        // `expired` (past their `expires_at`), reaping each one's surface — so a
        // stale pending request is never silently auto-resumed. Tests drive a
        // single tick via `handlers::login::run_login_request_expiry_sweep_at`.
        if start_unported_global_supervisors {
            let expiry_sweeper =
                crate::handlers::login::spawn_login_request_expiry_sweeper(state.clone());
            dependency_tasks.push(
                task_names::LOGIN_REQUEST_EXPIRY_SWEEPER,
                expiry_sweeper.abort_handle(),
            );
        }

        // Inbound Email M3: purpose dispatch consumes the inbound message
        // API's queue for the lifetime of the server. Without it the queue
        // fills and every later delivery is answered 503. A state built with
        // its own sink (tests that hold the receiver) has nothing to take.
        if let Some(receiver) = state.inbound_email.take_receiver() {
            let dispatcher = std::sync::Arc::new(
                crate::inbound_email::handlers::production_dispatcher(&state),
            );
            dependency_tasks.push(
                task_names::INBOUND_EMAIL_DISPATCHER,
                dispatcher.spawn(receiver).abort_handle(),
            );
        }

        // Inbound Email M8: a self-hosted deployment's IMAP catch-all
        // mailbox, polled into the same ingestion and purpose dispatch. A
        // misconfigured `[inbound-email.imap]` table refuses startup.
        if let Some(task) = start_imap_inbound_source(&config, &state)? {
            dependency_tasks.push(task_names::IMAP_INBOUND_SOURCE, task);
        }

        // Email-Channel M3: when an email dispatcher + per-row
        // resolver are wired, spawn the multi-tenant
        // `MailboxPollSupervisor`.  One worker per active install row
        // whose `install_metadata.transport` is `"imap"` (or unset).
        // Relay-mode installs (sendgrid/mailgun/postmark) are skipped
        // — those are served by the relay webhook handler.  A global
        // semaphore caps concurrent IMAP connections.
        let mut maybe_state = state.clone();
        if let (Some(dispatcher), Some(resolver)) = (
            state.email_dispatcher.clone(),
            state.email_api_per_row.clone(),
        ) {
            let deliveries = state.chat_webhook_deliveries.clone();
            let install_store = state.chat_org_installs.clone();
            let supervisor = crate::email_inbound::MailboxPollSupervisor::new(
                resolver,
                dispatcher,
                deliveries,
                install_store,
                crate::email_inbound::DEFAULT_EMAIL_MAX_CONCURRENT_POLLS,
                std::time::Duration::from_millis(250),
            );
            if let Err(err) = supervisor.start_all().await {
                tracing::warn!(error = %err, "email supervisor: start_all failed");
            }
            maybe_state.email_supervisor = Some(supervisor);
        }

        // Zulip-Channel M3: when a Zulip dispatcher + per-row resolver
        // are wired, spawn the multi-realm `ZulipEventQueueSupervisor`.
        // One worker per active install row whose
        // `install_metadata.transport == "event_queue"`.  Webhook-mode
        // installs (the default) are skipped — those are served by the
        // generic webhook handler.  A global semaphore caps in-flight
        // long-polls (see `ServerConfig::zulip_max_concurrent_polls`).
        if let (Some(dispatcher), Some(resolver)) = (
            state.zulip_dispatcher.clone(),
            state.zulip_api_per_row.clone(),
        ) {
            let install_store = state.chat_org_installs.clone();
            let supervisor = crate::zulip_inbound::ZulipEventQueueSupervisor::new(
                resolver,
                dispatcher,
                install_store,
                config.zulip_max_concurrent_polls,
            );
            if let Err(err) = supervisor.start_all().await {
                tracing::warn!(error = %err, "zulip supervisor: start_all failed");
            }
            maybe_state.zulip_supervisor = Some(supervisor);
        }

        // Matrix-Channel M1: when a Matrix dispatcher + per-row
        // resolver are wired, spawn the `MatrixSyncSupervisor`.  One
        // worker per active install row whose `channel_type =
        // "matrix"`.  The worker long-polls /sync, auto-joins
        // invitations, and dispatches mention-bearing m.room.message
        // events.
        if let (Some(dispatcher), Some(resolver)) = (
            state.matrix_dispatcher.clone(),
            state.matrix_api_per_row.clone(),
        ) {
            let install_store = state.chat_org_installs.clone();
            let supervisor = crate::matrix_inbound::MatrixSyncSupervisor::with_caps(
                resolver,
                dispatcher,
                install_store,
                crate::matrix_inbound::DEFAULT_MATRIX_SYNC_TIMEOUT_MS,
                config.matrix_max_concurrent_syncs,
            );
            if let Err(err) = supervisor.start_all().await {
                tracing::warn!(error = %err, "matrix supervisor: start_all failed");
            }
            maybe_state.matrix_sync_worker = Some(supervisor);
        }

        // IRC-Channel M1+M3: when an IRC dispatcher is wired, spawn
        // the `IrcGatewaySupervisor`.  M3 carries the
        // concurrent-connection cap from `ServerConfig` + a
        // per-target flood limiter shared across every worker.
        if let Some(dispatcher) = state.irc_dispatcher.clone() {
            let install_store = state.chat_org_installs.clone();
            let client: std::sync::Arc<dyn ah_bot_manager::IrcApiClient> = state
                .irc_api_client
                .clone()
                .unwrap_or_else(|| std::sync::Arc::new(ah_bot_manager::RealIrcApiClient::new()));
            let limiter = state.irc_flood_limiter.clone().unwrap_or_else(|| {
                ah_bot_manager::IrcFloodLimiter::new(config.irc_flood_rate, config.irc_flood_burst)
            });
            let supervisor = crate::irc_inbound::IrcGatewaySupervisor::with_caps(
                client,
                dispatcher,
                install_store,
                config.irc_max_concurrent_connections,
                limiter,
            );
            if let Err(err) = supervisor.start_all().await {
                tracing::warn!(error = %err, "irc supervisor: start_all failed");
            }
            maybe_state.irc_supervisor = Some(supervisor);
        }

        // Scheduled Tasks subsystem (Phase S.4): spawn one background
        // `Runner` per host so scheduled-task rows get fired through
        // the regular task-creation pipeline.  The Runner is tenant-
        // agnostic at the store level (it polls
        // `ScheduledTasksStore::due_now` across all tenants in a single
        // SQL query), so one global Runner suffices for the current
        // single-process deployment model; multi-process / multi-host
        // deployments rely on the UNIQUE `(scheduled_task_id, fire_at)`
        // constraint on `scheduled_task_runs` to dedup claims (see
        // [`crate::handlers::scheduled_tasks`] for the REST surface
        // and `ah_scheduled_tasks_runtime` for the runtime impl).
        //
        // The Runner handle's `wakeup_tx` is stashed on `AppState` so
        // the PATCH handler can signal "the schedule changed; re-poll
        // immediately" without waiting out the natural poll interval.
        // The shutdown sender is stashed on `AppState` so the server's
        // [`Server::shutdown`] method can signal the Runner to exit
        // gracefully on SIGTERM (per the S.4 follow-on -- previously
        // this sender was dropped at boot, relying on the tokio
        // runtime tear-down to abort the spawned Runner).
        // Phase F.13 follow-on (Wave D): seed the canonical audit-log
        // reaper scheduled task before constructing the Runner so the
        // dispatcher's SystemTaskHandler short-circuit kicks in on the
        // first daily fire.  Idempotent on restart.
        // Boxed: this boot future is built on the caller's stack before it
        // is boxed, and every byte an inline sub-future adds to it counts
        // against a test thread's stack.
        if let Err(err) = Box::pin(
            crate::scheduled_task_system_handlers::ensure_audit_log_reap_seeded(
                state.background_db.pool(),
                crate::scheduled_task_system_handlers::DEFAULT_RETENTION_DAYS,
            ),
        )
        .await
        {
            if is_real_hosted(&config) {
                return Err(ServerError::Internal(format!(
                    "real-hosted audit-log reaper worker preflight failed: {err}"
                )));
            }
            tracing::warn!(error = %err, "audit-log reaper seeding failed; daily sweep will not run until resolved");
        }

        // Enabled-Practices EP5: the Runner's first poll waits for the
        // reconciler worker's startup sweep of practice-owned resources
        // (started below), so a schedule whose practice was disabled while
        // the server was down is retired before it can fire (the Runner's
        // fire-time check backs this up for anything changed later). The
        // sweep runs on the worker, not awaited here: this boot future runs
        // on the caller's stack (see [`ServerFuture`]).
        let (practice_startup_swept_tx, practice_startup_swept_rx) =
            tokio::sync::oneshot::channel::<()>();

        let (runner_task, scheduled_tasks_wakeup_tx, scheduled_tasks_shutdown_tx) =
            spawn_scheduled_tasks_runner(&state, practice_startup_swept_rx);
        dependency_tasks.push(task_names::SCHEDULED_TASKS_RUNNER, runner_task);
        // RAR5: sessions the LLM API proxy parked `Dormant` until their
        // account's rate/usage limit resets are resumed on the same account
        // when the reset arrives.
        {
            let worker = crate::rate_limit_wake::RateLimitWakeWorker::new(
                state.background_db.clone(),
                state.session_store.clone(),
                state.task_controller.clone(),
            );
            dependency_tasks.push(
                task_names::RATE_LIMIT_WAKE_WORKER,
                tokio::spawn(worker.run()).abort_handle(),
            );
        }
        // Account limits (AL6): keep this device's credential expiry facts
        // current from the registry's local metadata. Only the open server
        // serves the account limits tables (see `account_limits_routes`).
        if !is_real_hosted(&config) {
            if let (Some(registry), Some(device_id)) = (
                config.credential_registry.clone(),
                config.account_limits_device_id.clone(),
            ) {
                let deriver = crate::account_limits_facts::spawn_credential_facts_deriver(
                    std::sync::Arc::clone(&state.db),
                    registry,
                    device_id,
                    ah_local_db::DEFAULT_TENANT_ID.to_string(),
                );
                dependency_tasks.push(task_names::CREDENTIAL_FACTS_DERIVER, deriver.abort_handle());
            }
            // Account limits (AL18): prune the history to the retention
            // tiers, on a daemon and on a server alike, holding back this
            // device's observations no sync server has acknowledged yet.
            let retention = crate::account_limits::retention::spawn_history_retention(
                std::sync::Arc::clone(&state.db),
                config.account_limits_device_id.clone(),
                config.account_limits_sync.clone(),
            );
            dependency_tasks.push(task_names::HISTORY_RETENTION, retention.abort_handle());
        }
        let mut state = state;
        state.scheduled_tasks_wakeup_tx = Some(scheduled_tasks_wakeup_tx);
        *state.scheduled_tasks_shutdown_tx.lock().unwrap() = Some(scheduled_tasks_shutdown_tx);
        // Enabled-Practices EP5: the practice-owned resource reconciler's
        // worker: the startup sweep (which releases the Runner above), then
        // requests, workspace deletions and the periodic sweep. Started on the
        // state that carries the Runner's wakeup channel, so a schedule it
        // writes is picked up at once.
        dependency_tasks.push(
            task_names::PRACTICE_RESOURCES_RECONCILER,
            crate::practice_resources::spawn_worker(&state, practice_startup_swept_tx),
        );
        if let Some(handle) = start_branch_maintenance_worker_from_state(&mut state) {
            dependency_tasks.push(task_names::BRANCH_MAINTENANCE, handle);
        }
        // NSP3 (NSP-AREQ2): keep the named starting points of enrolled
        // workspaces prepared and current when a member's tracked ref moves
        // (`specs/Named-Starting-Points.md` § "Preparation"). Off unless
        // `[named-starting-points]` is configured, as the branch maintenance
        // above is off until tracked refs are.
        if let Some(worker) = crate::named_starting_point_maintenance::start(
            &state,
            std::sync::Arc::clone(&feed_swept),
        ) {
            dependency_tasks.push(
                task_names::NAMED_STARTING_POINT_MAINTENANCE,
                worker.abort_handle(),
            );
        }
        // Session-Sharing M11 (WS15): on the real-hosted boot path the cell carries
        // the commercial share backends (concurrency metering + enforced-SSO gate)
        // built over the forced-RLS serving pool. Install them into the OSS metering
        // / grantee-SSO seams via the trait adapters in `hosted_share_backends`. The
        // OSS / non-hosted path has no `HostedCell`, so both seams stay `None` (the
        // inert OSS default).
        if let Some(cell) = hosted_cell.as_ref() {
            crate::hosted_share_backends::install_share_backends(&mut state, &cell.share_backends);
        }
        let state = state;

        // The `any` path of a plugin intent reaches a session's origin daemon
        // through this state (`plugin_intents::answer_session`).
        crate::plugin_intents::register_intent_state(state.clone());

        let acp_gateway = match AcpGateway::bind(config.acp.clone(), state.clone()).await {
            // A real-hosted deployment re-verifies ACP callers' live org
            // membership on the same request pool the REST middleware uses.
            Ok(gateway) => gateway
                .with_hosted_request_pool(hosted_cell.as_ref().map(|cell| cell.state.pool.clone())),
            Err(error) => {
                drop(dependency_tasks);
                return Err(shutdown_hosted_cell_after_failure(
                    hosted_cell,
                    Some(ProductPools::of(&state)),
                    "ACP gateway bind",
                    error.into(),
                )
                .await);
            }
        };
        let app = Self::build_app(state.clone(), &config, hosted_cell.as_ref());
        // Touch the supervisor so the unused-result warning doesn't fire
        // when no email installs are present.
        let _ = state.email_supervisor.as_ref();
        let _ = state.irc_supervisor.as_ref();
        let _ = state.zulip_supervisor.as_ref();
        let _ = state.matrix_sync_worker.as_ref();
        // Plugin-Framework X8a: behind `experimental.plugins`, spawn + supervise
        // ONE plugin-host subprocess that streams live frames into the shared
        // `PluginFrameHub` the plugin SSE routes serve from. `from_env()` yields
        // `None` when no plugins directory is configured, and `spawn_if_enabled`
        // yields `None` when the gate is off — so the default product spawns
        // nothing and the routes stay `404`.
        let plugin_host_supervisor = crate::plugin_host_supervisor::PluginHostConfig::from_env()
            .and_then(crate::plugin_host_supervisor::PluginHostSupervisor::spawn_if_enabled)
            .map(std::sync::Arc::new);
        // Register the running host so installing an Extension can stage its
        // UI plugins into THIS supervised host and reload it, and the
        // per-tenant enablement routes can reload it. Registered via a `Weak`,
        // so it never keeps the child alive past `serve()` teardown.
        if let Some(supervisor) = &plugin_host_supervisor {
            crate::plugin_host_supervisor::register_host_supervisor(supervisor);
        }

        Ok(Self {
            config: config.clone(),
            app,
            acp_gateway: config.acp.enabled.then_some(acp_gateway),
            pending_handler: None,
            pending_state: state,
            plugin_host_supervisor,
            dependency_tasks,
            hosted_cell,
        })
    }

    /// Replace the per-bot worker [`MessageHandler`] with a custom one
    /// (production deployments use [`crate::channel_inbound::AckHandler`] or
    /// conversation dispatch, `crate::conversation_dispatch`; integration
    /// tests inject a scripted handler).
    ///
    /// The handler is stored on the server and applied to every per-bot
    /// worker spawned by [`ah_bot_manager::BotSupervisor`] when
    /// [`Self::bind`] runs.
    pub fn with_chat_handler(
        mut self,
        handler: std::sync::Arc<dyn crate::channel_inbound::MessageHandler>,
    ) -> Self {
        self.pending_handler = Some(handler);
        self
    }

    /// Serve `state`'s application on `listener` as a **session listener**
    /// alone, behind the same token-only gate
    /// ([`crate::data_auth::session_listener_gate`]) and with the same plain
    /// loopback transport as [`BoundServer::with_session_listener`], for a
    /// process that runs sessions but serves no REST port of its own: `ah acp
    /// server`'s inline access point, which serves ACP over stdio. A session
    /// its executor launches in the Linux or macOS local sandbox reaches the
    /// daemon only through this listener (`AH_DAEMON_SESSION_URL`), so `state`
    /// must have been built from a configuration whose `session_listener_addr`
    /// is `listener`'s address. Serves until the returned task is aborted.
    pub fn spawn_session_listener(
        state: AppState,
        config: &ServerConfig,
        listener: TcpListener,
    ) -> tokio::task::JoinHandle<()> {
        let session_tokens = std::sync::Arc::clone(&state.sdk_tokens);
        let gated = Self::build_app(state, config, None)
            .layer(axum::middleware::from_fn(
                crate::tls_serve::strip_tls_marker,
            ))
            .layer(axum::middleware::from_fn_with_state(
                session_tokens,
                crate::data_auth::session_listener_gate,
            ));
        if let Ok(addr) = listener.local_addr() {
            info!("Serving the token-only session listener on {addr}");
        }
        tokio::spawn(async move {
            if let Err(error) = axum::serve(
                listener,
                gated.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .tcp_nodelay(true)
            .await
            {
                warn!(%error, "the session listener stopped");
            }
        })
    }

    /// Build the Axum application with routes and middleware.
    ///
    /// `hosted_cell` is `Some` only on the REAL-HOSTED branch (see
    /// [`is_real_hosted`]): its `router` is the DB-backed
    /// `ah_platform_api::platform_router` (composed over the forced-RLS request
    /// pool) and is merged in AFTER the agent-execution routes, then the WHOLE app
    /// is wrapped with the M15-G1 front-door layer. On every other path it is
    /// `None`, and the in-memory `hosted_platform` readiness harness is mounted
    /// instead when `platform.enabled && local_identity_fixtures_enabled`.
    fn build_app(
        state: AppState,
        config: &ServerConfig,
        hosted_cell: Option<&ah_platform_api::hosted_cell::HostedCell>,
    ) -> Router {
        let hosted_request_pool = hosted_cell.as_ref().map(|cell| cell.state.pool.clone());
        // Build auth config for tenant middleware
        let auth_config = AuthConfig::from_server_config(config);
        // SC20 §2.1: emit a startup log line documenting whether
        // authentication is enabled or whether the server will
        // silently accept unauthenticated requests.
        auth_config.log_startup_summary();

        // Build tenant middleware config
        // Self-Hosted-Fleet M5: the signer the embedding process shares with
        // its fleet gateway, else the one derived from the session secret.
        let recording_upload_tokens =
            crate::recording_upload_auth::RecordingUploadTokens::for_server(
                config.recording_upload_tokens.as_ref(),
                auth_config.jwt_secret.as_deref(),
            );
        let tenant_config = TenantMiddlewareConfig {
            deployment_mode: config.deployment_mode,
            auth_config,
            hosted_platform: Some(state.hosted_platform.clone()),
            hosted_request_pool: hosted_request_pool.clone(),
            sdk_tokens: Some(state.sdk_tokens.clone()),
            recording_upload_tokens,
            ui_auth: Some(state.ui_auth.clone()),
        };
        let novnc_tenant_config = tenant_config.clone();
        let novnc_auth_config = tenant_config.auth_config.clone();

        // The middleware, outermost first.
        // NOTE: Tenant middleware must run before rate limiting so authenticated
        // multi-tenant requests are bucketed by TenantContext instead of by a
        // shared proxy/client IP. CORS remains before tenant resolution so
        // browser preflights are handled before auth requirements.
        // The order is: request ID -> metrics -> tracing -> compression -> CORS
        // -> data-endpoint auth -> tenant -> rate limiting -> SDK auth -> session
        // team scope. Each is applied to the router by its own `Router::layer`
        // below, not as one `ServiceBuilder`; see there for why.
        let set_request_id = SetRequestIdLayer::x_request_id(MakeRequestUuid);
        let propagate_request_id = PropagateRequestIdLayer::x_request_id();
        // HHP-M1: per-route timing, in-flight and counts, the slow-request
        // log, and the request's context for pool waits and blocked-worker
        // reports (`crate::perf`). Inside the request-id layers, so a slow
        // request's line carries its id.
        let request_metrics = axum::middleware::from_fn(crate::perf::request_metrics_middleware);
        // The request span records the method and the path only, never
        // the query: a query can carry a single-use secret (the WebUI's
        // login code, SDS5) and must not reach the log.
        let trace = TraceLayer::new_for_http().make_span_with(
            |request: &axum::http::Request<axum::body::Body>| {
                tracing::debug_span!(
                    "request",
                    method = %request.method(),
                    path = %request.uri().path(),
                    version = ?request.version(),
                )
            },
        );
        let compression = compression_layer();
        // CORS answers only the origins the Origin check accepts from another
        // origin (crate::host_guard::origin_policy: the configured origins,
        // and any loopback one with `enable_cors`), so no preflight from a
        // foreign page succeeds.
        let cors_origins = std::sync::Arc::new(crate::host_guard::origin_policy(config));
        let allowed_origin = tower_http::cors::AllowOrigin::predicate(move |origin, _parts| {
            origin.to_str().is_ok_and(|origin| cors_origins.accepts_listed(origin))
        });
        let cors = {
            if config.enable_cors {
                CorsLayer::new()
                    .allow_origin(allowed_origin)
                    .allow_methods(Any)
                    .allow_headers(Any)
            } else {
                CorsLayer::new()
                    .allow_origin(allowed_origin)
                    .allow_methods([
                        axum::http::Method::GET,
                        axum::http::Method::POST,
                        axum::http::Method::PUT,
                        axum::http::Method::DELETE,
                    ])
                    .allow_headers([
                        axum::http::header::AUTHORIZATION,
                        axum::http::header::CONTENT_TYPE,
                        axum::http::HeaderName::from_static("x-csrf-token"),
                    ])
            }
        };
        // The three middlewares that read the server's state share one
        // `Arc<AppState>` instead of each holding a copy of `AppState`.
        // `from_fn_with_state` clones its state into every request's
        // middleware future, and in an unoptimized build each nested
        // `Layer::layer` frame and each such future holds it by value, so
        // copies of an `AppState` of well over a hundred fields cost the
        // caller's stack several times over, at layering and on every
        // request: with three copies, layering the routes took about 1 MiB of
        // a 2 MiB test thread
        // (issues/2026-11-21-rest-task-harness-tests-overflow-their-stack-in-the-servers-router-layering.org,
        // issues/2026-11-24-ten-account-limits-api-e2e-tests-overflow-their-test-thread-stack.org).
        let middleware_state = std::sync::Arc::new(state.clone());
        // SDS5: data endpoints (`/api/v1/chat-history/*`) never take the
        // tenant middleware's unauthenticated tenant-zero path. This layer
        // authenticates their callers (session capability token, UI
        // credential) and injects the tenant context itself, or leaves a
        // REST credential to the tenant middleware to validate; it also
        // refuses a session capability token on every other route. See
        // `crate::data_auth`.
        let data_endpoint_auth = axum::middleware::from_fn_with_state(
            std::sync::Arc::clone(&middleware_state),
            crate::data_auth::data_endpoint_auth_middleware,
        );
        // Tenant middleware resolves TenantContext/TeamContext for every
        // downstream authorization layer. Keep this before session scope:
        // the real hosted PostgreSQL regression asserts an owning-team
        // request succeeds while the same resource is hidden from a
        // foreign selected team.
        let tenant = axum::middleware::from_fn_with_state(
            create_tenant_layer(tenant_config),
            tenant_middleware,
        );
        let rate_limit = from_fn({
            // Inbound Email: signed mail-adapter requests are limited per
            // adapter key (inbound-email.adapter-requests-per-minute), not
            // per client IP.
            let rate_limit_state = std::sync::Arc::new(
                RateLimitState::new(config.rate_limit.clone())
                    .with_inbound_email(std::sync::Arc::clone(&state.inbound_email)),
            );
            move |req, next| {
                let state = std::sync::Arc::clone(&rate_limit_state);
                rate_limit_middleware(state, req, next)
            }
        });
        // SDK auth middleware: when an AhSdkToken is present, validate its
        // task scope and reject any endpoint outside the SDK allowlist.
        let sdk_auth = axum::middleware::from_fn_with_state(
            std::sync::Arc::clone(&middleware_state),
            crate::sdk_auth::sdk_auth_middleware,
        );
        // Every genuine by-id session resource is team-owned. Run this
        // after tenant/team resolution and SDK task-scope authorization,
        // and before handlers (including SSE and WebSocket upgrades), so
        // selected-team ownership is a transport-independent invariant.
        let session_team_scope = axum::middleware::from_fn_with_state(
            std::sync::Arc::clone(&middleware_state),
            handlers::sessions::session_team_scope_middleware,
        );

        // The routes are assembled out of line: the builder temporaries of
        // their hundreds of routes make a frame of several hundred KiB in a
        // debug build, which must not stay on the stack while the router is
        // layered below, as deep as a test thread's 2 MiB allows (issues
        // `2026-11-21-rest-task-harness-tests-overflow-their-stack-in-the-servers-router-layering.org`).
        let (app, webui_state, novnc_state) = Self::build_routes(state, config, hosted_cell);
        // Applied one layer per `Router::layer`, innermost first, which is the
        // order a single `ServiceBuilder` of the same layers would give. A
        // `ServiceBuilder` layers each route through nested `Stack::layer`
        // frames that each hold the whole layered service by value; in a debug
        // build their sum overflowed a 2 MiB test thread
        // (issues/2026-11-21-rest-task-harness-tests-overflow-their-stack-in-the-servers-router-layering.org).
        // `Router::layer` boxes each route back into a `Route` after every
        // call, so each frame holds one layer over a boxed service.
        let mut app = app
            .layer(session_team_scope)
            .layer(sdk_auth)
            .layer(rate_limit)
            .layer(tenant)
            .layer(data_endpoint_auth)
            .layer(cors)
            .layer(compression)
            .layer(trace)
            .layer(request_metrics)
            .layer(propagate_request_id)
            .layer(set_request_id);

        // Request-scoped, same-origin noVNC reverse proxy. Sits at the bare
        // `/novnc/{request_id}/...` path (NOT under `/api/v1`) so the WebUI login
        // card iframe and its VNC WebSocket are same-origin and pass the WebUI
        // CSP. It resolves the live upstream noVNC bind from the request's own
        // surface-registry entry at request time (enforcing the request
        // `owner`, and for an approval request's surface the person credential
        // of APR-AREQ6, which is why it carries the state), so it is merged here —
        // after `with_state(state)` and crucially BEFORE the WebUI SPA fallback
        // so `/novnc/*` is handled by the proxy rather than swallowed by the
        // SPA's catch-all. Since M6 there is no global remote-view fallthrough.
        // See `crate::handlers::novnc_proxy`.
        let novnc = crate::handlers::novnc_proxy::router(novnc_state)
            .layer(axum::middleware::from_fn_with_state(
                create_tenant_layer(novnc_tenant_config),
                tenant_middleware,
            ))
            // Outside the tenant layer, so it holds whatever authentication
            // the deployment configured. A route layer: the answer of the
            // merged application for an unknown path stays as it is.
            .route_layer(axum::middleware::from_fn_with_state(
                novnc_auth_config,
                crate::data_auth::refuse_agent_credential,
            ));
        app = app.merge(novnc);

        // When webui serving is enabled, merge the static asset router as a
        // fallback so the API routes (/api/v1/...) always take precedence.
        // The webui router is stateless (Router<()>), so we merge it after
        // converting the main router to Router<()> via `with_state`.
        if config.enable_webui {
            let webui = crate::webui_assets::webui_router();
            if hosted_cell.is_some() {
                // The real hosted app is wrapped by `front_door_layer` below.
                // Do not also apply the OSS readiness harness middleware here:
                // that middleware validates a different, in-memory
                // `__Host-ah_hosted_session` cookie and would reject every real
                // PostgreSQL-backed `__Host-ah_session` user before the CSR
                // bundle could load.
                app = app.merge(webui);
            } else {
                app = app.merge(webui.layer(axum::middleware::from_fn_with_state(
                    webui_state.clone(),
                    handlers::hosted_platform::hosted_webui_access_middleware,
                )));
            }
        }

        // Session-Handles.md SH-AREQ7: every `/api/v1/sessions/{id}/…` route
        // takes a handle or an id prefix where it takes a session id. The
        // reference is resolved before routing, so the layer wraps the whole
        // application as its fallback service: a route's `{id}` capture is
        // fixed once the router has matched it. Single-user servers only (see
        // `resolve_session_path_reference`).
        if !matches!(config.deployment_mode, crate::DeploymentMode::MultiTenant) {
            let resolver = axum::middleware::from_fn_with_state(
                webui_state.clone(),
                crate::session_handles::resolve_session_path_reference,
            );
            app = Router::new().fallback_service(tower::Layer::layer(&resolver, app));
        }

        // The JSON-body routes that read a raw body refuse any other media
        // type (crate::json_body_guard), whatever the request's origin.
        app = app.layer(axum::middleware::from_fn(
            crate::json_body_guard::json_body_guard,
        ));

        // REAL-HOSTED surface: merge the DB-backed `platform_router` (from the
        // forced-RLS hosted serving cell) onto the assembled app, then wrap the
        // WHOLE app with the M15-G1 front-door layer. The platform router's
        // request handlers run over the request-role serving pool the cell opened
        // (NOT the server's own pool), so forced-RLS genuinely binds; its routes
        // (auth/orgs/team/executors/usage/billing/sso/vault) do NOT collide with
        // the agent-execution / enrollment / vm-session routes already mounted (see
        // the route-collision audit in this file's module docs / the integration
        // test). A public `/healthz` is added BEFORE the merge so the front-door
        // layer (which treats it as public) never bounces an ingress liveness probe.
        if let Some(cell) = hosted_cell {
            app = app.route("/healthz", get(real_hosted_healthz));
            // A token that carries the Manager claim is refused on the
            // platform routes explicitly (FM23): they sit outside the tenant
            // middleware and its Manager allowlist.
            // So are the requests of a role that only reads, but for its reads
            // and the billing (`read_only_roles`), for the same reason.
            let platform_router = cell
                .router
                .clone()
                .layer(axum::middleware::from_fn_with_state(
                    crate::read_only_roles::PlatformRoleGate {
                        pool: cell.state.pool.clone(),
                        jwt_config: cell.state.jwt_config.clone(),
                    },
                    crate::read_only_roles::refuse_read_only_role_on_platform_router,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    AuthConfig::from_server_config(config),
                    crate::manager_consent::refuse_manager_token_on_platform_router,
                ));
            app = app.merge(platform_router);

            // The front-door layer enforces the normative Worker-Contract behaviors
            // on the DEPLOYABLE origin (audit finding M15-G1): alias hosts
            // `308`-redirect to the canonical origin, an unauthenticated `/api/*`
            // request gets JSON `401`, and a logged-out app-route browser
            // navigation is redirected to the marketing site with a SIGNED
            // return-target. The return-target signing key is DERIVED from the JWT
            // secret (validated non-empty above) via the front-door KDF, so no
            // separate secret needs provisioning.
            // The Origin check (crate::host_guard; a multi-tenant deployment
            // has no Host check): a WebUI cookie is an ambient credential.
            // Inside the front door, which redirects alias hosts first.
            app = crate::host_guard::guard(app, config);
            let front_door = hosted_front_door_config(config);
            app = ah_platform_api::front_door::front_door_layer(front_door, app);
        } else {
            // Every listener serving this application (REST, TLS, the
            // token-only session listener) of a single-user server refuses a
            // host it does not answer to, and a browser request from another
            // origin, before any route or other middleware
            // (crate::host_guard; a multi-tenant deployment's front door owns
            // its host policy).
            app = crate::host_guard::guard(app, config);
        }

        app
    }

    /// The application's routes, with the state applied and before the
    /// middleware stack ([`Self::build_app`]), and the two handles of the
    /// state the routes merged after the stack take (the WebUI's and the
    /// noVNC proxy's). Out of line, so its frame is gone before the router
    /// is layered.
    #[inline(never)]
    fn build_routes(
        state: AppState,
        config: &ServerConfig,
        hosted_cell: Option<&ah_platform_api::hosted_cell::HostedCell>,
    ) -> (Router, AppState, AppState) {
        // The per-credential limits of the two session-import routes, shared
        // by their route layers.
        let import_limiter = Arc::new(SessionImportRateLimiter::new(
            config.session_import_rate_limit.clone(),
        ));
        // API routes
        let api_routes = Router::new()
            // Health and status endpoints
            .route("/healthz", get(handlers::health::health_check))
            .route("/readyz", get(handlers::health::readiness_check))
            .route("/version", get(handlers::health::version))
            // Authenticated deployment facts (not a probe: no auth exemption).
            .route("/server/status", get(handlers::health::server_status))
            .route("/openapi.json", get(handlers::openapi::openapi_spec))
            // Voice transcription for editor integrations
            .route(
                "/voice/transcriptions",
                post(handlers::voice::transcribe_wav)
                    .layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
            )
            .route(
                "/voice/transcriptions/json",
                post(handlers::voice::transcribe_json)
                    .layer(DefaultBodyLimit::max(24 * 1024 * 1024)),
            )
            .route(
                "/voice/tts/backends",
                get(handlers::voice::get_tts_backends),
            )
            .route(
                "/voice/tts/preview",
                post(handlers::voice::preview_tts).layer(DefaultBodyLimit::max(16 * 1024)),
            )
            .route("/voice/always-on", post(handlers::voice::start_always_on))
            .route(
                "/voice/always-on/:stream_id/chunks",
                post(handlers::voice::push_always_on_chunk)
                    .layer(DefaultBodyLimit::max(24 * 1024 * 1024)),
            )
            .route(
                "/voice/always-on/:stream_id",
                delete(handlers::voice::finalize_always_on),
            )
            // Rough-note drafts (specs/Communication-Channels.md § Rough Notes).
            .route(
                "/voice/notes",
                post(handlers::voice_notes::upload_note)
                    .get(handlers::voice_notes::list_notes)
                    .layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
            )
            .route(
                "/voice/notes/:note_id/audio",
                get(handlers::voice_notes::get_note_audio),
            )
            .route(
                "/voice/notes/:note_id",
                delete(handlers::voice_notes::delete_note),
            )
            .route("/voice/calls", post(handlers::voice::start_voice_call))
            .route(
                "/voice/calls/:call_id/context",
                get(handlers::voice::get_voice_call_context),
            )
            .route(
                "/voice/calls/:call_id/reconnect",
                post(handlers::voice::reconnect_voice_call),
            )
            .route(
                "/voice/calls/:call_id/chunks",
                post(handlers::voice::push_voice_call_chunk)
                    .layer(DefaultBodyLimit::max(24 * 1024 * 1024)),
            )
            .route(
                "/voice/calls/:call_id",
                delete(handlers::voice::finalize_voice_call),
            )
            // Rings: call requests and urgent calls, and the first response
            // that ends each everywhere (VCP-M1a; `crate::voice_rings`).
            .route(
                "/manager/call-requests",
                post(handlers::voice_rings::create_call_request),
            )
            .route(
                "/manager/call-requests/:request_id/accept",
                post(handlers::voice_rings::accept_call_request),
            )
            .route(
                "/manager/call-requests/:request_id/decline",
                post(handlers::voice_rings::decline_call_request),
            )
            .route(
                "/manager/urgent-calls",
                post(handlers::voice_rings::create_urgent_call)
                    .get(handlers::voice_rings::list_urgent_calls),
            )
            .route(
                "/manager/urgent-calls/:call_id/mark",
                post(handlers::voice_rings::mark_urgent_call),
            )
            .route(
                "/manager/urgent-calls/:call_id/respond",
                post(handlers::voice_rings::respond_urgent_call),
            )
            // The inbox voice mode (VCP-M1f; `crate::voice_inbox_mode`).
            .route(
                "/voice/inbox-mode",
                post(handlers::voice_inbox_mode::start_inbox_mode)
                    .delete(handlers::voice_inbox_mode::stop_inbox_mode),
            )
            .route(
                "/manager/inbox-items/:item_id/brief",
                get(handlers::voice_inbox_mode::get_inbox_item_brief),
            )
            .route("/voice/rings", get(handlers::voice_rings::list_rings))
            .route(
                "/voice/call-records",
                get(handlers::voice_rings::list_call_records),
            )
            .route(
                "/voice/rings/events",
                get(handlers::voice_rings::stream_ring_events),
            )
            // The user's surfaces and their capabilities (VCP-M1i).
            .route("/voice/surfaces", get(handlers::voice_rings::list_surfaces))
            .route(
                "/voice/surfaces/:surface_id",
                put(handlers::voice_rings::declare_surface),
            )
            // Voice endpoint pairing and the registry (VA-I1; Voice-Apps.md §
            // "Pairing and signed requests"). The endpoint's own two routes
            // bypass tenant resolution (`is_endpoint_request`).
            .route(
                handlers::voice_endpoints::PAIRINGS_ROUTE,
                post(handlers::voice_endpoints::start_pairing)
                    .get(handlers::voice_endpoints::list_pairings),
            )
            .route(
                handlers::voice_endpoints::PAIRING_ROUTE,
                get(handlers::voice_endpoints::pairing_status)
                    .delete(handlers::voice_endpoints::cancel_pairing),
            )
            .route(
                handlers::voice_endpoints::CONFIRM_ROUTE,
                post(handlers::voice_endpoints::confirm_pairing),
            )
            .route(
                handlers::voice_endpoints::ENDPOINTS_ROUTE,
                get(handlers::voice_endpoints::list_endpoints),
            )
            .route(
                handlers::voice_endpoints::ENDPOINT_ROUTE,
                patch(handlers::voice_endpoints::update_endpoint)
                    .delete(handlers::voice_endpoints::unpair_endpoint),
            )
            // A paired endpoint's own routes, signed with its key and exempt
            // from tenant resolution like the pairing status request
            // (Voice-Apps.md § Health, § "Endpoints too slow for a spotter",
            // § Endpoint configuration).
            .route(
                handlers::voice_endpoints::HEARTBEAT_ROUTE,
                post(handlers::voice_endpoints::endpoint_heartbeat),
            )
            .route(
                handlers::voice_endpoints::SEGMENTS_ROUTE,
                post(handlers::voice_endpoints::endpoint_segment),
            )
            .route(
                handlers::voice_endpoints::CONFIG_ROUTE,
                get(handlers::voice_endpoints::endpoint_config),
            )
            // An answered call, on the call engine (VCP-M1b; `crate::voice_engine`).
            .route(
                "/voice/calls/:call_id/events",
                get(handlers::voice_engine_calls::stream_call_events),
            )
            .route(
                "/voice/calls/:call_id/media",
                get(handlers::voice_engine_calls::call_media),
            )
            .route(
                "/voice/calls/:call_id/hangup",
                post(handlers::voice_engine_calls::hang_up_call),
            )
            .route(
                "/voice/calls/:call_id/verdicts",
                get(handlers::voice_engine_calls::list_verdicts),
            )
            // Show on… (WCALL-AREQ9).
            .route(
                "/voice/calls/:call_id/display",
                post(handlers::voice_engine_calls::show_call_on),
            )
            .route(
                "/voice/calls/:call_id/verdicts/:n",
                post(handlers::voice_engine_calls::answer_verdict),
            )
            .route(
                "/manager/context-snapshot",
                get(handlers::voice::get_manager_context_snapshot),
            )
            .route(
                "/manager/voice-descriptors",
                get(handlers::manager_thinking::get_voice_descriptors),
            )
            .route(
                "/manager/thinking-assistants",
                post(handlers::manager_thinking::spawn_thinking_assistant),
            )
            .route(
                "/manager/thinking-assistants/:assistant_id",
                get(handlers::manager_thinking::get_thinking_assistant),
            )
            .route(
                "/manager/thinking-assistants/:assistant_id/reports",
                post(handlers::manager_thinking::post_thinking_report),
            )
            .route(
                "/manager/thinking-assistants/:assistant_id/interventions",
                post(handlers::manager_thinking::post_thinking_intervention),
            )
            // Manager-facing TaskOrchestrationSDK discovery
            .route("/sdk", get(handlers::sdk::discover_sdk))
            // The `ah ask` provider fan-out. Unscoped by design: an ask belongs
            // to no task's workspace, so it sits here beside `/sdk` rather than
            // under `/tasks/:id`. See `handlers::sdk::ask`.
            .route("/ask", post(handlers::sdk::ask))
            // Task management
            // The Extensions: `GET /extensions` lists the offered Extensions
            // and their enablement, or with `?category=` one category's
            // catalog (the Workspace Templates, the Department Connectors);
            // `POST /extensions` adds one from a local directory.
            .route(
                "/extensions",
                get(handlers::workspace_templates::list_extensions)
                    .post(handlers::extensions::add_extra),
            )
            // Department SaaS Connectors M6, operator decision R: each declared
            // credential's state in the device vault, never a secret.
            .route(
                "/extensions/:name/credential-status",
                get(handlers::connector_credentials::extension_credential_status),
            )
            // Installing an Extension: the one install path (verified, into
            // the organization's owner grants record, its UI plugins staged
            // into the plugin host). See extension_install.rs.
            .route(
                "/extensions/install/plan",
                post(handlers::extension_install::plan_install),
            )
            .route(
                "/extensions/install",
                post(handlers::extension_install::install),
            )
            .route(
                "/extensions/uninstall",
                post(handlers::extension_install::uninstall),
            )
            .route(
                "/extensions/update",
                post(handlers::extension_install::update),
            )
            .route(
                "/extensions/:name/grants",
                get(handlers::extension_install::get_grants)
                    .put(handlers::extension_install::set_approvals),
            )
            .route(
                "/extensions/:name/grants/revoke",
                post(handlers::extension_install::revoke_grant),
            )
            // An Extension's setup plan (VA-I4; Extensions.md § "The setup
            // plan and its operations").
            .route(
                handlers::extension_setup::PLANS_ROUTE,
                post(handlers::extension_setup::submit_plan),
            )
            .route(
                handlers::extension_setup::APPLY_ROUTE,
                post(handlers::extension_setup::apply_operation),
            )
            .route(
                handlers::extension_setup::SETUP_ROUTE,
                get(handlers::extension_setup::get_setup),
            )
            // Extension management (EX5): info, remove, publish.
            .route(
                "/extensions/:name",
                get(handlers::extensions::get_extra).delete(handlers::extensions::remove_extra),
            )
            .route(
                "/extensions/publish",
                post(handlers::extensions::publish_extra),
            )
            // Per-scope Extension-default editors (EX17): read/write a scope's
            // enabled Extension set + option overrides in the EX11 `extensions`
            // config fragment. Backs the WebUI defaults editors + the launch
            // dialog's offered-extensions fetch. GET is read-open; PUT is
            // admin-gated.
            .route(
                "/extensions/defaults",
                get(handlers::extensions_defaults::get_extra_defaults)
                    .put(handlers::extensions_defaults::set_extra_defaults),
            )
            // Plugin Framework (EXPERIMENTAL): the signature-verified inbound
            // webhook route for the `webhook` capability. Inert unless
            // `experimental.plugins` is enabled; delegates HMAC verification to
            // the fast ah-plugin-protocol crate (see plugin_webhook.rs).
            .route(
                "/extensions/:plugin/webhook",
                post(crate::plugin_webhook::handle_plugin_webhook),
            )
            // Plugin Framework (EXPERIMENTAL): the browser-facing panel frame
            // transport — `GET /plugin/frames` (the multiplexed panel/web/frame
            // SSE stream the mini-LiveView runtime subscribes to, mounting the
            // frozen plugin_frame_relay seam) and `POST /plugin/events` (the
            // contribution/event round-trip). Both 404 unless
            // `experimental.plugins` is enabled. See plugin_frames.rs.
            .merge(crate::plugin_frames::routes())
            // Plugin Framework (EXPERIMENTAL) X9b-2: per-tenant enablement control
            // plane — `POST /plugin/{enable,disable}` scope a plugin to a tenant on
            // the running host (rewrite the enablement file + reload), so a plugin
            // enabled for tenant A streams for A only. Both 404 unless
            // `experimental.plugins` is enabled. See plugin_tenancy.rs.
            .merge(crate::plugin_tenancy::routes())
            // Marketplace catalog browse (D10): enumerate a registry's
            // published Extensions + their declared-capability audit surface.
            .route(
                "/marketplace/extensions",
                get(handlers::extensions::browse_marketplace),
            )
            // The old name of the browse route, kept only for the deployed
            // agent-harbor.com website, which calls it until it is redeployed
            // (REST-Service/API.md § Extensions; issues/2026-11-28-drop-the-
            // marketplace-extras-alias-once-the-website-calls-the-extensions-route.org).
            .route(
                "/marketplace/extras",
                get(handlers::extensions::browse_marketplace),
            )
            // Local credentials REST API (Credential-Automation M12) — the
            // vault-holding daemon surfaces per-executor credential
            // health/expiry/urgency (NEVER plaintext) and drives Refresh-now
            // (re-run the M2 login flow via the M5 orchestrator) / Verify /
            // 2FA / browser-session / reset. All endpoints reuse the tenant
            // middleware and are scoped to the caller's (tenant, user) owner.
            // Account onboarding (specs/Account-Onboarding.md OB5): a pasted
            // coding-plan key, checked with its provider, then stored. Same
            // tenant middleware and owner scoping as the credentials routes.
            .route("/accounts", post(handlers::credentials::create_account))
            .route("/credentials", get(handlers::credentials::list_credentials))
            .route(
                "/credentials/:id",
                get(handlers::credentials::get_credential)
                    .delete(handlers::credentials::delete_credential),
            )
            .route(
                "/credentials/:id/verify",
                post(handlers::credentials::verify_credential),
            )
            .route(
                "/credentials/:id/refresh",
                post(handlers::credentials::refresh_credential),
            )
            .route(
                "/credentials/:id/2fa",
                get(handlers::credentials::list_factors).post(handlers::credentials::add_factor),
            )
            .route(
                "/credentials/:id/2fa/:factor_id",
                axum::routing::delete(handlers::credentials::delete_factor),
            )
            .route(
                "/credentials/:id/browser-session",
                get(handlers::credentials::get_browser_session)
                    .post(handlers::credentials::set_browser_session),
            )
            .route(
                "/credentials/:id/reset",
                post(handlers::credentials::reset_credential),
            )
            // Production login-mailbox entry point (Inbound Email M3B, the
            // CM5 broker wiring): owner-scoped login mailboxes — set up,
            // rotate, revoke, open/take/close a pending login. Every route
            // answers 404 inbound-mailboxes-not-configured on a server
            // without [inbound-email]. See handlers/login_mailboxes.rs.
            .merge(handlers::login_mailboxes::routes())
            // General admin-gated config reload (EX15) — reload server
            // configuration without a restart, reporting per-subsystem effects.
            // The `marketplace` subsystem re-scans the signed registry + offered
            // set and returns the catalog diff (added/removed), driving each
            // removal into the EX16 disabled transition.
            .route(
                "/config/reload",
                post(handlers::config_reload::config_reload),
            )
            // Hierarchical spend policy: the effective ceilings and the layer
            // that pins each one (GET), and an admin-only validation of an org or
            // team policy (PUT, not persisted until M2). See `budget.rs`.
            .route(
                "/spend/policies",
                get(crate::budget::get_spend_policies).put(crate::budget::put_spend_policies),
            )
            // POST /tasks - create a simple task (single session) or long-horizon task (with loop_type)
            .route("/tasks", post(handlers::tasks::create_task))
            // GET /tasks - list tasks with optional filtering
            .route("/tasks", get(handlers::tasks::list_tasks))
            // GET /tasks/{id} - get task details
            .route("/tasks/:id", get(handlers::tasks::get_task))
            // GET /tasks/{id}/sessions - list sessions for a task
            .route(
                "/tasks/:id/sessions",
                get(handlers::tasks::get_task_sessions),
            )
            // GET /tasks/{id}/events - merged SSE stream for all task sessions
            .route(
                "/tasks/:id/events",
                get(handlers::tasks::stream_task_events),
            )
            // Mint a task-scoped SDK token. Guarded by NORMAL REST auth and
            // deliberately absent from the SDK allowlist in `sdk_auth.rs`: a
            // token scoped to task A must never mint one for task B, and a
            // minted credential outlives the request that produced it. See
            // `handlers::sdk::mint_task_sdk_token`.
            .route(
                "/tasks/:id/sdk-token",
                post(handlers::sdk::mint_task_sdk_token),
            )
            // Manager-facing TaskOrchestrationSDK task subset
            .route(
                "/tasks/:id/sub-sessions",
                post(handlers::sdk::spawn_sub_session),
            )
            // A session declares what it produced, validated synchronously
            // against the `outputSchema` it was spawned with. See
            // `handlers::sdk::submit_result`.
            .route("/sessions/:id/result", post(handlers::sdk::submit_result))
            .route("/tasks/:id/loop-state", get(handlers::sdk::read_loop_state))
            .route(
                "/tasks/:id/loop-state",
                put(handlers::sdk::write_loop_state),
            )
            // The plan as a durable document the server schedules, rather than
            // a call stack in a Manager process a restart loses.
            // `Task-Orchestration-SDK.md` §"Task graphs" (M16).
            .route("/tasks/:id/graph", get(handlers::sdk::read_graph))
            .route("/tasks/:id/graph", put(handlers::sdk::put_graph))
            // The spend ceiling a loop can see before it hits it.
            // `Task-Orchestration-SDK.md` §"Spend budget" (M17).
            //
            // GET only, and there is no writing counterpart anywhere in the
            // tree: the ceiling is set at task creation, and a Manager that
            // wants more asks the user via `feedback.ask`. See
            // `handlers::sdk::read_budget`.
            .route("/tasks/:id/budget", get(handlers::sdk::read_budget))
            // Durable operations keyed by stable caller keys, shared by program
            // and graph execution (`Graph-Workflows.md` §"Shared operation
            // API", GW1). SDK routes: see `handlers::operations` for the role
            // gate and `sdk_auth::authorize_operation_tail` for the allowlist.
            .route(
                "/tasks/:id/operations",
                get(handlers::operations::list_operations)
                    .post(handlers::operations::create_operation),
            )
            .route(
                "/tasks/:id/operations/:operation_id",
                get(handlers::operations::read_operation),
            )
            .route(
                "/tasks/:id/operations/:operation_id/wait",
                get(handlers::operations::wait_operation),
            )
            .route(
                "/tasks/:id/operations/:operation_id/events",
                get(handlers::operations::operation_events),
            )
            .route(
                "/tasks/:id/operations/:operation_id/cancel",
                post(handlers::operations::cancel_operation),
            )
            .route(
                "/tasks/:id/operations/:operation_id/resume",
                post(handlers::operations::resume_operation),
            )
            // GW2: resolving an operation blocked on an ambiguous external
            // effect, and the wait-event buffer `wait` operations consume.
            .route(
                "/tasks/:id/operations/:operation_id/reconcile",
                post(handlers::operations::reconcile_operation),
            )
            .route(
                "/tasks/:id/wait-events",
                get(handlers::operations::list_wait_events)
                    .post(handlers::operations::deliver_wait_event),
            )
            // GW4: durable workflow-graph runs — a pinned definition lowered
            // into rounds of node instances, each operation node an operation
            // of the task. SDK routes: see `handlers::workflow_runs` for the
            // role gate and `sdk_auth::authorize_workflow_run_tail` for the
            // allowlist.
            .route(
                "/tasks/:id/workflow-runs",
                get(handlers::workflow_runs::list_workflow_runs)
                    .post(handlers::workflow_runs::start_workflow_run),
            )
            .route(
                "/tasks/:id/workflow-runs/:run_id",
                get(handlers::workflow_runs::read_workflow_run),
            )
            .route(
                "/tasks/:id/workflow-runs/:run_id/wait",
                get(handlers::workflow_runs::wait_workflow_run),
            )
            .route(
                "/tasks/:id/workflow-runs/:run_id/cancel",
                post(handlers::workflow_runs::cancel_workflow_run),
            )
            // Where this task's work actually ran (M19). Guarded by NORMAL
            // REST auth and deliberately ABSENT from the SDK allowlist in
            // `sdk_auth.rs`: `requires` and `tier` are write-only inputs to
            // placement, and this is the read side the Manager may not have.
            // See `handlers::tasks::get_task_placements`.
            .route(
                "/tasks/:id/placements",
                get(handlers::tasks::get_task_placements),
            )
            // POST /tasks/{id}/pause - pause a task
            .route("/tasks/:id/pause", post(handlers::tasks::pause_task))
            // POST /tasks/{id}/resume - resume a paused task
            .route("/tasks/:id/resume", post(handlers::tasks::resume_task))
            // POST /tasks/{id}/stop - gracefully stop a task
            .route("/tasks/:id/stop", post(handlers::tasks::stop_task))
            // DELETE /tasks/{id} - cancel a task
            .route("/tasks/:id", delete(handlers::tasks::cancel_task))
            // POST /tasks/{id}/close - record the terminal status a task
            // reached. Unlike stop/cancel (which fan out over sessions and
            // never write `tasks.status`), this ends the task row itself — the
            // only way a task with no sessions, such as one `ah exec` opens for
            // a workflow run, can ever become terminal. Ending it is what
            // revokes the task-scoped SDK token; see `handlers::tasks::close_task`.
            .route("/tasks/:id/close", post(handlers::tasks::close_task))
            // Feedback management (M11: Human Feedback Database & API)
            // POST /tasks/{id}/feedback - create feedback request
            .route(
                "/tasks/:id/feedback",
                post(crate::manager_consent::guarded::create_feedback_for_task),
            )
            // GET /tasks/{id}/feedback - list feedback requests
            .route(
                "/tasks/:id/feedback",
                get(handlers::feedback::list_feedback_for_task),
            )
            // GET /tasks/{id}/feedback/{fid} - get feedback request details
            .route(
                "/tasks/:id/feedback/:fid",
                get(handlers::feedback::get_feedback),
            )
            // POST /tasks/{id}/feedback/{fid}/respond - submit response
            .route(
                "/tasks/:id/feedback/:fid/respond",
                post(crate::manager_consent::guarded::respond_to_feedback),
            )
            // DELETE /tasks/{id}/feedback/{fid} - withdraw request
            .route(
                "/tasks/:id/feedback/:fid",
                delete(handlers::feedback::withdraw_feedback),
            )
            // PATCH /tasks/{id}/feedback/{fid}/tags - change the request's
            // tags at any time (specs/Agent-Feedback.md § Tags, AFB-REQ8)
            .route(
                "/tasks/:id/feedback/:fid/tags",
                patch(handlers::feedback::patch_feedback_tags),
            )
            // PUT /tasks/{id}/feedback/{fid}/exploration - record the
            // speculative exploration of the request's candidate answers
            .route(
                "/tasks/:id/feedback/:fid/exploration",
                put(handlers::feedback::put_feedback_exploration),
            )
            // GET /tasks/{id}/feedback/{fid}/content - list feedback content
            .route(
                "/tasks/:id/feedback/:fid/content",
                get(handlers::feedback::list_feedback_content),
            )
            // GET /tasks/{id}/feedback/{fid}/content/ - serve custom form index
            .route(
                "/tasks/:id/feedback/:fid/content/",
                get(handlers::feedback::serve_feedback_content_index),
            )
            // GET /tasks/{id}/feedback/{fid}/content/* - serve feedback content
            .route(
                "/tasks/:id/feedback/:fid/content/*path",
                get(handlers::feedback::serve_feedback_content),
            )
            // PUT /tasks/{id}/feedback/{fid}/content/* - upload feedback content
            .route(
                "/tasks/:id/feedback/:fid/content/*path",
                put(handlers::feedback::put_feedback_content)
                    .layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
            )
            // DELETE /tasks/{id}/feedback/{fid}/content/* - delete feedback content
            .route(
                "/tasks/:id/feedback/:fid/content/*path",
                delete(handlers::feedback::delete_feedback_content),
            )
            // GET /feedback-client.js - custom-form iframe helper
            .route(
                "/feedback-client.js",
                get(handlers::feedback::serve_feedback_client_js),
            )
            // GET /feedback-kit.css, /feedback-kit.md - the feedback kit's
            // stylesheet and its reference (Agent-Feedback.md § The feedback kit)
            .route(
                "/feedback-kit.css",
                get(handlers::feedback::serve_feedback_kit_css),
            )
            .route(
                "/feedback-kit.md",
                get(handlers::feedback::serve_feedback_kit_md),
            )
            // GET /feedback-deliveries?channel= - the feedback feed of one of
            // Agent Harbor's own surfaces (launcher, tray, WebUI, CLI)
            .route(
                "/feedback-deliveries",
                get(handlers::feedback::list_feedback_deliveries),
            )
            // Interactive login requests (Interactive-Login-Requests M0):
            // a top-level durable resource mirroring the feedback resource.
            // POST /login-requests - create a top-level login request
            .route(
                "/login-requests",
                post(handlers::login::create_login_request),
            )
            // GET /login-requests - list login requests
            .route("/login-requests", get(handlers::login::list_login_requests))
            // GET /login-requests/{id} - get login request details
            .route(
                "/login-requests/:id",
                get(handlers::login::get_login_request),
            )
            // GET /login-requests/{id}/enrollment - hard-credential enrollment step
            // status (metadata only; the ceremonies run on the profile's host).
            .route(
                "/login-requests/:id/enrollment",
                get(handlers::login::get_login_enrollment),
            )
            // GET /login-requests/{id}/surface - viewer-centric surface selection
            .route(
                "/login-requests/:id/surface",
                get(handlers::login::get_login_surface),
            )
            // GET /login-capabilities - every provider an account can be added
            // for (Account-Onboarding OB6), so the picker is data.
            .route(
                "/login-capabilities",
                get(handlers::login::get_login_providers),
            )
            // GET /login-capabilities/{provider} - per-provider Add-account consent
            // descriptor (benefit headline + hard-credential grant options).
            .route(
                "/login-capabilities/:provider",
                get(handlers::login::get_login_capabilities),
            )
            // POST /login-requests/{id}/surface/heartbeat - viewer liveness ping
            // that keeps the surface warm and respawns it on view (idle reaper).
            .route(
                "/login-requests/:id/surface/heartbeat",
                post(handlers::login::post_login_surface_heartbeat),
            )
            // POST /login-requests/{id}/transition - complete/withdraw/expire
            .route(
                "/login-requests/:id/transition",
                post(handlers::login::transition_login_request),
            )
            // A session's browser, run by the daemon outside the session's
            // sandbox, and the measurements of its handoffs (BRW-AREQ2).
            // Session capability token only (`crate::data_auth`); a session
            // cannot raise a handoff (`crate::browser_handoffs`).
            .route("/browser-handoffs", get(crate::browser_handoffs::list))
            // A sandboxed session's own rows of the daemon database, which its
            // sandbox never opens (SDS3 items 8 and 9): its notification queue
            // (`crate::session_queue`) and its retained snapshots' resource
            // intents (`crate::session_snapshot_intents`). Session capability
            // token only (`crate::data_auth::is_session_ledger_route`).
            .route(
                "/session-queue/:reader",
                post(crate::session_queue::answer).layer(DefaultBodyLimit::max(
                    crate::session_queue::MAX_REQUEST_BYTES,
                )),
            )
            .route(
                "/session-snapshot-intents",
                post(crate::session_snapshot_intents::commit)
                    .layer(DefaultBodyLimit::max(SESSION_INTENT_BODY_LIMIT)),
            )
            .route(
                "/session-snapshot-intents/:token",
                get(crate::session_snapshot_intents::get),
            )
            .route(
                "/session-snapshot-intents/:token/:transition",
                post(crate::session_snapshot_intents::transition)
                    .layer(DefaultBodyLimit::max(SESSION_INTENT_BODY_LIMIT)),
            )
            .route(
                "/browser-runs",
                post(crate::browser_hosts::run).layer(DefaultBodyLimit::max(
                    crate::browser_hosts::MAX_RUN_REQUEST_BYTES,
                )),
            )
            .route(
                "/browser-instances",
                post(crate::browser_hosts::create_instance)
                    .get(crate::browser_hosts::list_instances),
            )
            .route(
                "/browser-instances/:profile",
                delete(crate::browser_hosts::kill_instance),
            )
            // A launch narrows its session's browser network below the
            // stored request (`crate::browser_network`); never widens it.
            .route("/browser-network", post(crate::browser_network::narrow))
            // The person opens a handoff's live page through the daemon,
            // behind their UI credential, from wherever they reach it
            // (`crate::handoff_view_proxy`).
            .route(
                "/notifications/:id/remote-view",
                get(crate::handoff_view_proxy::page),
            )
            .route(
                "/notifications/:id/remote-view/ws",
                get(crate::handoff_view_proxy::socket),
            )
            // A person's terminal command (`ah browser real-sites sign-in`)
            // registers so its handoffs' views can be served the same way
            // (`crate::handoff_hosts`, "A person's terminal command").
            .merge(terminal_handoff_host_routes())
            // The captcha ledger (Browser-Command.md § "Solving a captcha",
            // step 5): the daemon's browser helpers reserve and settle here,
            // attested by their registration's key; an administrator
            // re-enables a suspended solver.
            .merge(captcha_ledger_routes())
            // Approval requests (APR-AREQ1, APR-AREQ2): an irreversible outward
            // step an agent prepared waits on a person holding the grant.
            .route(
                "/approval-requests",
                post(handlers::approvals::create_approval_request)
                    .get(handlers::approvals::list_approval_requests),
            )
            .route(
                "/approval-requests/:id",
                get(handlers::approvals::get_approval_request),
            )
            .route(
                "/approval-requests/:id/decision",
                post(handlers::approvals::decide_approval_request),
            )
            .route(
                "/approval-requests/:id/withdraw",
                post(handlers::approvals::withdraw_approval_request),
            )
            // An operator-trusted front-end decides requests itself
            // (APR-AREQ12): enrolled once, it signs a decision challenge.
            .route(
                "/approval-requests/:id/decision-challenge",
                post(handlers::approval_front_ends::decision_challenge),
            )
            .route(
                "/approval-front-ends",
                post(handlers::approval_front_ends::enrol_front_end)
                    .get(handlers::approval_front_ends::list_front_ends),
            )
            .route(
                "/approval-front-ends/:name",
                delete(handlers::approval_front_ends::revoke_front_end),
            )
            // The hosted person credential (APR-AREQ6): a passkey assertion
            // with user verification confirms the person on a multi-tenant
            // deployment (`crate::person_passkey`).
            .route(
                "/person-passkeys/registration/options",
                post(crate::person_passkey::registration_options),
            )
            .route(
                "/person-passkeys/registration",
                post(crate::person_passkey::registration),
            )
            .route(
                "/person-passkeys/assertion/options",
                post(crate::person_passkey::assertion_options),
            )
            .route(
                "/person-passkeys/assertion",
                post(crate::person_passkey::assertion),
            )
            // A prepared compute order (FBAL-AREQ9): an acquisition review's
            // recommendation as an approval request needing spend.approve.
            .route(
                "/compute-orders",
                post(handlers::compute_orders::create_compute_order),
            )
            .route(
                "/compute-orders/:id",
                get(handlers::compute_orders::get_compute_order),
            )
            // The first message an agent sends from an agent mailbox to a new
            // address (EML-AREQ2): waits on an approval request, sent once it
            // is approved; and the addresses a bounce or complaint suppressed.
            .route(
                "/email/outbound",
                post(handlers::email_outbound::send_first_email),
            )
            .route(
                "/email/outbound/:id",
                get(handlers::email_outbound::get_first_email),
            )
            .route(
                "/email/outbound/:id/deliver",
                post(handlers::email_outbound::deliver_first_email),
            )
            // The record of each thread an agent conducts: whose turn, the
            // replies (new until recorded) and the follow-up (EML-AREQ3).
            .route(
                "/email/threads",
                get(handlers::email_threads::list_email_threads),
            )
            .route(
                "/email/threads/:id",
                get(handlers::email_threads::get_email_thread)
                    .patch(handlers::email_threads::update_email_thread),
            )
            .route(
                "/email/threads/:id/follow-up",
                put(handlers::email_threads::put_email_thread_follow_up)
                    .delete(handlers::email_threads::delete_email_thread_follow_up),
            )
            .route(
                "/email/threads/:id/replies/:message_id/record",
                post(handlers::email_threads::record_email_thread_reply),
            )
            .route(
                "/email/threads/:id/close",
                post(handlers::email_threads::close_email_thread),
            )
            .route(
                "/email/suppressions",
                get(handlers::email_outbound::list_email_suppressions),
            )
            .route(
                "/email/suppressions/:address",
                delete(handlers::email_outbound::lift_email_suppression),
            )
            // The prepared surface of an approval request (APR-AREQ3,
            // APR-AREQ5): a person's handle and heartbeat, the agent's guarded
            // actions, and verified completion.
            .route(
                "/approval-requests/:id/surface",
                get(handlers::approval_surfaces::get_approval_surface),
            )
            .route(
                "/approval-requests/:id/surface/heartbeat",
                post(handlers::approval_surfaces::post_approval_surface_heartbeat),
            )
            .route(
                "/approval-requests/:id/surface/actions",
                post(handlers::approval_surfaces::post_surface_action),
            )
            .route(
                "/approval-requests/:id/surface/verify",
                post(handlers::approval_surfaces::verify_surface_completion),
            )
            // Session capabilities (APR-AREQ4) and the capability policy
            // (APR-AREQ7 to APR-AREQ11), built in their own function.
            .merge(capability_policy_routes())
            .route(
                "/capability-grants",
                post(handlers::session_capabilities::create_capability_grants)
                    .get(handlers::session_capabilities::list_capability_grants),
            )
            .route(
                "/capability-grants/:id/revoke",
                post(handlers::session_capabilities::revoke_capability_grant),
            )
            // POST /tasks/{id}/login-requests - create a task-linked login request
            .route(
                "/tasks/:id/login-requests",
                post(handlers::login::create_login_request_for_task),
            )
            // Research threads (sessions as research threads)
            .route(
                "/tasks/:id/research-threads",
                get(handlers::tasks::get_research_threads),
            )
            // Feature map
            .route("/tasks/:id/features", get(handlers::tasks::get_features))
            // Task diff (accumulated workspace changes)
            .route("/tasks/:id/diff", get(handlers::tasks::get_task_diff))
            // AgentHarborFS task-management snapshots
            .route("/snapshots", get(handlers::snapshots::list_snapshots))
            .route("/snapshots", post(handlers::snapshots::create_snapshot))
            .route(
                "/snapshots/:id/diff",
                get(handlers::snapshots::diff_snapshots),
            )
            .route("/snapshots/:id", get(handlers::snapshots::get_snapshot))
            .route(
                "/snapshots/:id",
                delete(handlers::snapshots::delete_snapshot),
            )
            .route(
                "/snapshots/:id/files/*path",
                put(handlers::snapshots::reject_snapshot_mutation)
                    .delete(handlers::snapshots::reject_snapshot_mutation),
            )
            .route(
                "/snapshots/:id/directories/*path",
                post(handlers::snapshots::reject_snapshot_mutation),
            )
            // AgentHarborFS task-management branches
            .route("/branches", get(handlers::branches::list_branches))
            .route("/branches", post(handlers::branches::create_branch))
            .route("/branches/:id/diff", get(handlers::branches::diff_branch))
            // Changes sidebar scopes (RS-AREQ10, RS-AREQ12, RS-AREQ14)
            .route("/manager/changes", get(handlers::changes::manager_changes))
            .route(
                "/sessions/:id/changes",
                get(handlers::changes::session_changes),
            )
            .route("/changes/needs-you", get(handlers::changes::needs_you))
            .route(
                "/branches/:id/files/*path",
                get(handlers::branches::read_branch_file)
                    .put(handlers::branches::write_branch_file)
                    .delete(handlers::branches::delete_branch_path)
                    .layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
            )
            .route(
                "/branches/:id/directories/*path",
                post(handlers::branches::create_branch_directory),
            )
            .route(
                "/branches/:id/moves",
                post(handlers::branches::move_branch_path),
            )
            .route("/branches/:id", get(handlers::branches::get_branch))
            .route("/branches/:id", delete(handlers::branches::delete_branch))
            // AgentHarborFS cross-machine sync: manifests and CAS blobs
            .route(
                "/agentharborfs/blobs/:algorithm/:hash",
                get(handlers::agentharborfs::read_blob),
            )
            .route(
                "/agentharborfs/branches/:id/manifest",
                get(handlers::agentharborfs::branch_manifest),
            )
            .route(
                "/agentharborfs/branches/:id/ahr",
                get(handlers::agentharborfs::branch_ahr),
            )
            .route(
                "/agentharborfs/snapshots/:id/manifest",
                get(handlers::agentharborfs::snapshot_manifest),
            )
            .route(
                "/agentharborfs/snapshots/:id/ahr",
                get(handlers::agentharborfs::snapshot_ahr),
            )
            .route(
                "/agentharborfs/branches/:id/status",
                get(handlers::agentharborfs::branch_status),
            )
            .route(
                "/agentharborfs/imports",
                post(handlers::agentharborfs::create_import),
            )
            .route(
                "/agentharborfs/imports/ahr",
                post(handlers::agentharborfs::create_ahr_import)
                    .layer(DefaultBodyLimit::max(128 * 1024 * 1024)),
            )
            .route(
                "/agentharborfs/imports/:id",
                delete(handlers::agentharborfs::delete_import),
            )
            .route(
                "/agentharborfs/branches/:id/prefetch",
                post(handlers::agentharborfs::prefetch_branch),
            )
            .route(
                "/agentharborfs/share",
                post(handlers::agentharborfs::create_share),
            )
            .route(
                "/agentharborfs/share/:id",
                delete(handlers::agentharborfs::delete_share),
            )
            // Editor window focus broker
            .route(
                "/editor/windows",
                get(handlers::editor_support::list_editor_windows),
            )
            .route(
                "/editor/windows/:id",
                put(handlers::editor_support::register_editor_window),
            )
            .route(
                "/editor/windows/:id/events",
                get(handlers::editor_support::stream_editor_window_events),
            )
            .route(
                "/editor/windows/:id/focus",
                post(handlers::editor_support::focus_editor_window),
            )
            // Milestone progress (M13)
            .route(
                "/tasks/:id/milestones",
                get(handlers::milestones::get_task_milestones),
            )
            .route(
                "/tasks/:id/milestones/append",
                post(handlers::sdk::append_milestone_entry),
            )
            .route(
                "/tasks/:id/memory/search",
                post(handlers::sdk::search_memory),
            )
            .route(
                "/tasks/:id/memory/:filename",
                get(handlers::sdk::read_memory),
            )
            .route(
                "/tasks/:id/memory/:filename",
                put(handlers::sdk::write_memory),
            )
            .route(
                "/tasks/:id/memory/:filename/append",
                post(handlers::sdk::append_memory),
            )
            // Task-associated context files (loop-driver-managed workspace files)
            .route(
                "/tasks/:id/context-files",
                get(handlers::context_files::list_context_files),
            )
            .route(
                "/tasks/:id/context-files/:name",
                get(handlers::context_files::get_context_file),
            )
            .route(
                "/tasks/:id/context-files/:name",
                put(handlers::context_files::put_context_file),
            )
            .route(
                "/tasks/:id/context-files/:name/append",
                post(handlers::context_files::append_context_file),
            )
            // Session management
            // POST /sessions - create a new session within a task
            .route("/sessions", post(handlers::sessions::create_session))
            // GET /sessions - list sessions
            .route("/sessions", get(handlers::sessions::list_sessions_route))
            // GET /inbox - the waiting items in the next-item selector's order
            // (specs/Inbox-Prioritization.md § "Next-Item Selector")
            .route("/inbox", get(handlers::inbox::get_inbox))
            // GET /inbox/events - the inbox's change stream (HHP-M3;
            // specs/REST-Service/API.md § Inbox, "The inbox stream"): the
            // same router, so the same credentials, as GET /inbox.
            .route(
                "/inbox/events",
                get(handlers::inbox_events::stream_inbox_events),
            )
            // The AREQ ledger and the operator's decisions on proposals
            // (specs/REST-Service/API.md § AREQ Ledger; Manager-Agent.md
            // FM-REQ39..44).
            .route("/areqs", get(handlers::areqs::list_areqs))
            .route(
                "/areqs/:key",
                get(handlers::areqs::get_areq).patch(handlers::areqs::reword_areq),
            )
            .route("/areqs/:key/approve", post(handlers::areqs::approve_areq))
            .route("/areqs/:key/reject", post(handlers::areqs::reject_areq))
            // Active branches with per-campaign progress, from the
            // workspace's milestones files (API.md § Active branches);
            // `/initiatives` is its deprecated alias until the WebUI moves.
            .route(
                "/active-branches",
                get(handlers::areqs::list_active_branches),
            )
            .route("/initiatives", get(handlers::areqs::list_active_branches))
            // Manager conversations (specs/REST-Service/API.md § Manager
            // Conversations; Manager-Agent.md FM-REQ45..48).
            .route(
                "/manager/conversations",
                get(handlers::manager_conversations::list_conversations)
                    .post(handlers::manager_conversations::create_conversation),
            )
            .route(
                "/manager/conversations/:id",
                get(handlers::manager_conversations::get_conversation)
                    .patch(handlers::manager_conversations::rename_conversation),
            )
            .route(
                "/manager/conversations/:id/turns",
                get(handlers::manager_conversations::list_turns)
                    .post(handlers::manager_conversations::post_turn),
            )
            // The conversation's fused stream (Manager-Agent.md § Manager
            // Conversations, "A conversation is a session").
            .route(
                "/manager/conversations/:id/events",
                get(handlers::manager_conversations::stream_conversation_events),
            )
            .route(
                "/manager/conversations/:id/settle",
                post(handlers::manager_conversations::settle_conversation),
            )
            .route(
                "/manager/conversations/:id/reopen",
                post(handlers::manager_conversations::reopen_conversation),
            )
            .route(
                "/manager/conversations/:id/read",
                post(handlers::manager_conversations::mark_read),
            )
            // FB-8: the conversation's questions (its forks' feedback requests).
            .route(
                "/manager/conversations/:id/feedback",
                get(handlers::manager_conversations::list_conversation_feedback),
            )
            // Department SaaS Connectors M3: write-gated tool proposals — the
            // Connector Tool Gateway's hold endpoint, the proposal reads, and the
            // approve/reject decisions that run the held call once.
            .route(
                "/proposals",
                post(handlers::proposals::create_proposal).get(handlers::proposals::list_proposals),
            )
            .route("/proposals/:id", get(handlers::proposals::get_proposal))
            // M8 E2b: a session's launcher registers the session's connector
            // record, authenticated by the single-use registration token in
            // its body alone (tenant-exempt; 404 on a multi-tenant server).
            .route(
                handlers::session_connector_records::ROUTE,
                post(handlers::session_connector_records::register_session_connector_record),
            )
            .route(
                "/proposals/:id/approve",
                post(handlers::proposals::approve_proposal),
            )
            .route(
                "/proposals/:id/reject",
                post(handlers::proposals::reject_proposal),
            )
            // POST /inbox/cursors/:name/next|prev - the caller's walk through
            // the inbox, shared by every front-end (FES-M13;
            // specs/REST-Service/API.md § Inbox cursors).
            .route(
                "/inbox/cursors/:name/next",
                post(handlers::inbox::post_inbox_cursor_next),
            )
            .route(
                "/inbox/cursors/:name/prev",
                post(handlers::inbox::post_inbox_cursor_prev),
            )
            // POST/DELETE /inbox/items/:itemId/claim - a Manager's claim on
            // a waiting item (specs/REST-Service/API.md § Claim an inbox item)
            .route(
                "/inbox/items/:item_id/claim",
                post(handlers::inbox::claim_inbox_item)
                    .delete(handlers::inbox::release_inbox_item_claim),
            )
            // POST /inbox/items/:itemId/stop-manager - the user stops the
            // Manager's activity on a waiting item (specs/REST-Service/API.md
            // § Stop the Manager's activity on an item; FM25 S7, B35)
            .route(
                "/inbox/items/:item_id/stop-manager",
                post(handlers::inbox::stop_inbox_item_manager),
            )
            // Federated-Remote-Daemon M2: the coarse lifecycle feed a local
            // daemon follows for its index of this server's sessions.
            .route(
                "/session-lifecycle/events",
                get(handlers::session_lifecycle::stream_session_lifecycle),
            )
            .route(
                "/sessions/:id/files",
                get(handlers::sessions::list_session_files),
            )
            // POST /sessions/:id/resolve-path - M4 on-demand path resolution
            .route(
                "/sessions/:id/resolve-path",
                post(handlers::sessions::resolve_session_path),
            )
            .route(
                "/sessions/:id/files/content/*path",
                get(handlers::sessions::read_session_file_content),
            )
            .route(
                "/sessions/:id/files/*path",
                get(handlers::sessions::get_session_file_metadata),
            )
            .route(
                "/sessions/:id/diff/*path",
                get(handlers::sessions::get_session_file_diff),
            )
            .route(
                "/sessions/:id/diff",
                get(handlers::sessions::get_session_diff),
            )
            .route(
                "/sessions/:id/sandbox-retarget",
                post(handlers::editor_support::sandbox_retarget),
            )
            .route(
                "/sessions/:id/sandbox-diff",
                post(handlers::editor_support::sandbox_diff),
            )
            .route(
                "/sessions/:id/stash",
                get(handlers::editor_support::get_stash_buffer),
            )
            .route(
                "/sessions/:id/stash",
                post(handlers::editor_support::stash_buffer)
                    .layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
            )
            .route(
                "/sessions/:id/timeline",
                get(handlers::sessions::get_session_timeline),
            )
            .route(
                "/sessions/:id/resource-metrics",
                get(handlers::home_capacity::get_session_resource_metrics),
            )
            .route(
                "/sessions/:id/fs-snapshots",
                get(handlers::sessions::list_session_fs_snapshots),
            )
            .route(
                "/sessions/:id/fs-snapshots",
                post(handlers::sessions::create_session_fs_snapshot),
            )
            .route(
                "/sessions/:id/fs-snapshots/reclaim",
                post(handlers::sessions::reclaim_session_fs_snapshots),
            )
            // Session-Analytics M5 — Analytics screen rollups
            .route("/analytics", get(handlers::analytics::get_analytics))
            // Session-Analytics M7 — the prevented-halt leaf names for a
            // surface that cannot link Rust (specs/Prevented-Halts-Metric.md
            // § "Leaf counters and their names").
            .route(
                "/analytics/prevented-halt-leaves",
                get(handlers::analytics::get_prevented_halt_leaves),
            )
            // OpenTelemetry export health (OpenTelemetry-Observability-Export
            // M5): the host's exporter status and the canary self-test, both
            // host-administrator only. See handlers/telemetry_otel.rs.
            .route(
                "/telemetry/otel/status",
                get(handlers::telemetry_otel::get_otel_status),
            )
            .route(
                "/telemetry/otel/test-export",
                post(handlers::telemetry_otel::post_otel_test_export),
            )
            // The session telemetry ingest: OTLP/HTTP a sandboxed session's
            // processes export through the session listener, forwarded to
            // the session's collector. Session capability token only
            // (`data_auth::is_session_telemetry_route`). See
            // handlers/telemetry_ingest.rs.
            .route(
                "/telemetry/otel/ingest/v1/traces",
                post(handlers::telemetry_ingest::post_traces).layer(DefaultBodyLimit::max(
                    handlers::telemetry_ingest::MAX_INGEST_BYTES,
                )),
            )
            .route(
                "/telemetry/otel/ingest/v1/metrics",
                post(handlers::telemetry_ingest::post_metrics).layer(DefaultBodyLimit::max(
                    handlers::telemetry_ingest::MAX_INGEST_BYTES,
                )),
            )
            .route(
                "/sessions/:id/moments",
                post(handlers::sessions::create_session_moment),
            )
            .route(
                "/sessions/:id/checkpoint",
                post(handlers::sessions::create_session_checkpoint),
            )
            .route("/sessions/:id/seek", post(handlers::sessions::seek_session))
            .route(
                "/sessions/:id/branch",
                post(handlers::sessions::branch_session),
            )
            .route(
                "/sessions/:id/session-branch",
                post(handlers::sessions::branch_session_from_moment),
            )
            .route(
                "/sessions/:id/branches",
                get(handlers::sessions::list_session_branches),
            )
            .route(
                "/sessions/:id/summarize",
                post(handlers::sessions::summarize_session),
            )
            .route(
                "/sessions/:id/recording",
                get(handlers::sessions::download_session_recording),
            )
            // Session-Handles.md SH-AREQ7: a handle, id or id prefix read
            // into one session, or every candidate.
            .route(
                "/sessions/resolve",
                get(handlers::sessions::resolve_session_reference),
            )
            .route("/sessions/:id", get(handlers::sessions::get_session))
            .route(
                "/sessions/:id/configuration",
                get(handlers::workspaces::get_session_configuration),
            )
            // `PATCH` is the contract (`specs/REST-Service/API.md`); `PUT` stays an
            // alias of the same partial update for clients that sent it before.
            .route(
                "/sessions/:id",
                patch(handlers::sessions::update_session).put(handlers::sessions::update_session),
            )
            .route("/sessions/:id", delete(handlers::sessions::delete_session))
            // Configurable Sudo Broker (M6): list a session's pending sudo
            // approvals and resolve one with a Decision (+ optional transient
            // credential) via the broker's PendingRegistry seam.
            .route(
                "/sessions/:id/sudo-approvals",
                get(handlers::sudo_approvals::list_sudo_approvals),
            )
            .route(
                "/sessions/:id/sudo-approvals/:rid/decision",
                post(crate::manager_consent::guarded::resolve_sudo_approval),
            )
            // Configurable Egress (Domain) Broker (EG1): list a session's pending
            // domain approvals and resolve one with a DomainDecision (no
            // credential) via the broker's PendingRegistry seam.
            .route(
                "/sessions/:id/domain-approvals",
                get(handlers::domain_approvals::list_domain_approvals),
            )
            .route(
                "/sessions/:id/domain-approvals/:rid/decision",
                post(crate::manager_consent::guarded::resolve_domain_approval),
            )
            // Session control
            .route("/sessions/:id/stop", post(handlers::sessions::stop_session))
            // The operator is looking at the session: hold its waiting item.
            .route(
                "/sessions/:id/viewing",
                put(handlers::inbox::put_session_viewing),
            )
            // A Manager decision made on another server
            // (specs/REST-Service/API.md § Deliver a Manager decision).
            .merge(manager_decision_routes())
            .route(
                "/sessions/:id/pause",
                post(handlers::sessions::pause_session),
            )
            .route(
                "/sessions/:id/resume",
                post(handlers::sessions::resume_session),
            )
            // Spend Circuit-Breakers M5: raise a tripped ceiling and resume
            // the sessions it paused. See `budget_approval.rs`.
            .merge(budget_approval_routes())
            .route(
                "/sessions/:id/prompt",
                post(crate::manager_consent::guarded::prompt_session),
            )
            // An operator's tool appends a pointer to the session's channel,
            // without a turn (ANC-AREQ8).
            .route(
                "/sessions/:id/notifications",
                post(handlers::session_notifications::notify_session),
            )
            .route(
                "/sessions/:id/delivery-operations/:operation_id",
                get(handlers::sessions::get_session_delivery),
            )
            .route(
                "/sessions/:id/delivery-operations/:operation_id/reconcile",
                post(handlers::sessions::reconcile_session_delivery),
            )
            // Session-leadership migration (`ah agent command switch-os`)
            .route(
                "/sessions/:id/switch-os",
                post(handlers::switch_os::switch_os_session),
            )
            .route(
                "/sessions/:id/participants",
                get(handlers::sessions::session_participants),
            )
            // Session-Sharing M7 — Manage panel roster control: remove a
            // participant (DELETE) or downgrade their authority (PATCH).
            .route(
                "/sessions/:id/participants/:participant_id",
                delete(handlers::sessions::remove_session_participant)
                    .patch(handlers::sessions::downgrade_session_participant),
            )
            // SC32 RunningAgent — typed input, model selection, permission responses
            .route(
                "/sessions/:id/input",
                post(crate::manager_consent::guarded::post_input),
            )
            .route(
                "/sessions/:id/model",
                post(handlers::running_agent::post_set_model),
            )
            .route(
                "/sessions/:id/permissions/:req_id",
                post(crate::manager_consent::guarded::post_respond_permission),
            )
            // A turn's interrupt ("Esc to interrupt"): specs/REST-Service/API.md
            // § Interrupt the Current Turn.
            .route(
                "/sessions/:id/interrupt",
                post(crate::manager_consent::guarded::post_interrupt),
            )
            // AQA-AREQ1: a person's answer to a question the session is held
            // on, a feedback request or a question its recorder parked.
            .route(
                "/sessions/:id/feedback/:request/respond",
                post(crate::manager_consent::guarded::respond_to_session_question),
            )
            // AFB-REQ8: change the tags of a feedback request the session
            // raised, by the inbox item's session and requestId.
            .route(
                "/sessions/:id/feedback/:request/tags",
                patch(handlers::feedback::patch_session_feedback_tags),
            )
            // Logs and events
            .route(
                "/sessions/:id/logs",
                get(handlers::sessions::get_session_logs),
            )
            .route(
                "/sessions/:id/events",
                get(handlers::sessions::stream_session_events),
            )
            // The session's usage summary and its own stream, never part of
            // the event stream (`usage_summary_routes`).
            .merge(usage_summary_routes())
            .route(
                "/sessions/:id/events/history",
                get(handlers::sessions::get_session_events_history),
            )
            // LRC-AREQ4: the context breakdown of the session's last main
            // request, computed on demand where its plaintext is.
            .route(
                "/sessions/:id/context-breakdown",
                get(handlers::context_breakdown::get_context_breakdown),
            )
            // M7: the operator's account switch (`account_switch_routes`).
            .merge(account_switch_routes())
            // Session-Sharing M6 — capability-grant mint/list/revoke + resolve.
            .route(
                "/sessions/:id/shares",
                post(handlers::sharing::mint_share).get(handlers::sharing::list_shares),
            )
            .route(
                "/sessions/:id/shares/:grant_id",
                delete(handlers::sharing::revoke_share),
            )
            .route(
                "/shared/:session_id",
                get(handlers::sharing::resolve_shared),
            )
            // Session-Sharing M8 — Collaborative Driving: a drive-link grantee
            // joins the roster (`/join`) and steers the agent (`/drive`) through
            // the M0 attributed-delivery path.
            .route(
                "/shared/:session_id/join",
                post(handlers::sharing::join_shared_drive),
            )
            .route(
                "/shared/:session_id/drive",
                post(handlers::sharing::drive_shared),
            )
            // Session-Sharing M9 — Moderated Driving (Suggest-and-Approve): the
            // proposal queue (submit / list / approve / edit-and-approve /
            // dismiss + batch) and the M3 cross-agent inbound advisor seam.
            .route(
                "/sessions/:id/suggestions",
                post(handlers::suggestions::submit_suggestion)
                    .get(handlers::suggestions::list_suggestions),
            )
            .route(
                "/sessions/:id/suggestions/approve-batch",
                post(handlers::suggestions::approve_suggestions_batch),
            )
            .route(
                "/sessions/:id/suggestions/dismiss-batch",
                post(handlers::suggestions::dismiss_suggestions_batch),
            )
            .route(
                "/sessions/:id/suggestions/:sid/approve",
                post(handlers::suggestions::approve_suggestion),
            )
            .route(
                "/sessions/:id/suggestions/:sid/dismiss",
                post(handlers::suggestions::dismiss_suggestion),
            )
            .route(
                "/sessions/:id/messages",
                post(handlers::suggestions::post_session_message),
            )
            .route(
                "/sessions/:id/pty",
                get(handlers::sessions::stream_session_pty),
            )
            // ICH1 D6: an `interactive_command` inbox item's actions on the
            // command it names, and its PTY stream (specs/REST-Service/API.md
            // § Commands Handed to a Person).
            .route(
                "/sessions/:id/commands/:command_id/keys",
                post(handlers::session_commands::post_keys),
            )
            .route(
                "/sessions/:id/commands/:command_id/kill",
                post(handlers::session_commands::post_kill),
            )
            .route(
                "/sessions/:id/commands/:command_id/hand-back",
                post(handlers::session_commands::post_hand_back),
            )
            .route(
                "/sessions/:id/commands/:command_id/pty",
                get(handlers::session_commands::stream_pty),
            )
            // Anti-Halting Interactive Subprocess Terminal UI: list backgrounded
            // subprocesses and attach a bidirectional WebSocket terminal
            // (reusing the exact JSON/binary protocol of `/sessions/:id/terminal`).
            .route(
                "/sessions/:id/subprocesses",
                get(handlers::session_commands::list_subprocesses),
            )
            .route(
                "/sessions/:id/subprocesses/:command_id/terminal",
                get(handlers::session_commands::stream_subprocess_terminal),
            )
            // M8 — WebUI live terminal (xterm.js): bidirectional WS that streams
            // PtyData/PtyResize outbound and forwards keystrokes/resize inbound.
            .route(
                "/sessions/:id/terminal",
                get(handlers::sessions::stream_session_terminal),
            )
            .route(
                "/sessions/:id/info",
                get(handlers::sessions::get_session_info),
            )
            .route(
                "/sessions/:id/conversation",
                get(handlers::sessions::export_conversation),
            )
            // The LLM traffic visualizer (specs/LLM-Traffic-Visualizer.md).
            .route(
                "/sessions/:id/llm-traffic",
                get(handlers::session_llm_traffic::get_llm_traffic),
            )
            .route(
                "/sessions/:id/llm-traffic/exchanges/:exchange_id",
                get(handlers::session_llm_traffic::get_llm_traffic_exchange),
            )
            .route(
                "/sessions/:id/llm-traffic/stream",
                get(handlers::session_llm_traffic::stream_llm_traffic),
            )
            .route(
                "/sessions/:id/llm-traffic/export",
                get(handlers::session_llm_traffic::export_llm_traffic),
            )
            // What every traffic source held (specs/LLM-Traffic-Sources.md).
            .route(
                "/sessions/:id/llm-traffic/availability",
                get(handlers::session_llm_traffic::get_llm_traffic_availability),
            )
            // Fleet-Session-Archive FSA5 — search the session index of the
            // caller's tenant, and excerpt one session around a match.
            .route(
                "/search/sessions",
                get(handlers::session_search::search_sessions),
            )
            .route(
                "/sessions/:id/excerpt",
                get(handlers::session_search::session_excerpt),
            )
            // Fleet-Session-Archive FSA4 — register an imported session; its
            // recording uploads through the two routes below.
            // Both import routes are limited per credential (§3 "Request
            // limits of the import routes").
            .route(
                "/sessions/import",
                post(handlers::session_import::import_session).layer(
                    axum::middleware::from_fn_with_state(
                        SessionImportRouteLimit {
                            limiter: Arc::clone(&import_limiter),
                            route: SessionImportRoute::Register,
                            deployment_mode: config.deployment_mode,
                        },
                        session_import_rate_limit,
                    ),
                ),
            )
            // Fleet-Session-Archive §3 "Which of a host's sessions the server
            // holds" (HSS1) — read-only, bounded per request.
            .route(
                "/sessions/import/held",
                post(handlers::session_import::held_sessions).layer(
                    axum::middleware::from_fn_with_state(
                        SessionImportRouteLimit {
                            limiter: Arc::clone(&import_limiter),
                            route: SessionImportRoute::Held,
                            deployment_mode: config.deployment_mode,
                        },
                        session_import_rate_limit,
                    ),
                ),
            )
            // Fleet-Session-Archive FSA7 — register the continuation of a
            // session resumed from its archived recording; the recording
            // uploads through the two routes below.
            .route(
                "/sessions/:id/continuations",
                post(handlers::session_continuation::register_continuation),
            )
            // Fleet-Session-Archive FSA7 — resume a session's archived recording
            // on one of the caller's enrolled executors.
            .route(
                "/sessions/:id/continuations/launch",
                post(handlers::session_continuation::launch_continuation),
            )
            // Fleet-Session-Archive FSA7b — resume a native session in place on
            // the enrolled executor whose store holds it.
            .route(
                "/native-sessions/resume",
                post(handlers::session_continuation::resume_native_session),
            )
            // Self-Hosted-Fleet M20 — a local daemon registers a session that
            // runs on its machine, and serves attach and diff of such sessions
            // over its reverse stream (Auto-Daemonization.md § Daemon as local
            // proxy, items 5 and 6).
            .route(
                "/sessions/:id/direct",
                put(handlers::direct_sessions::register_direct_session),
            )
            .route(
                "/daemon-channel",
                get(handlers::direct_sessions::daemon_channel_stream),
            )
            .route(
                "/daemon-channel/:request_id",
                post(handlers::direct_sessions::daemon_channel_answer),
            )
            .route(
                "/daemon-channel/prompt-status",
                post(handlers::direct_sessions::daemon_channel_prompt_status),
            )
            // M10 — AHR upstream streaming
            // The default 2 MiB body limit would refuse a single large frame
            // (an imported tool output of several MiB); the route's own bound
            // is `RECORDING_APPEND_MAX_BODY_BYTES` (Fleet-Session-Archive.md
            // §3 "Upload format").
            .route(
                "/sessions/:id/recording/append",
                post(handlers::recording::append_recording).layer(DefaultBodyLimit::max(
                    ah_rest_api_contract::RECORDING_APPEND_MAX_BODY_BYTES,
                )),
            )
            .route(
                "/sessions/:id/recording/finalize",
                post(handlers::recording::finalize_recording),
            )
            // Session-Sharing M13 — follower recording RPCs (moment index,
            // seek-at-moment, history range) answered from the locally-held
            // `recording.ahr`. Executor delegation for not-locally-held
            // recordings is M15.
            .route(
                "/sessions/:id/recording/moments",
                get(handlers::recording_rpc::recording_moments),
            )
            .route(
                "/sessions/:id/recording/seek",
                post(handlers::recording_rpc::recording_seek),
            )
            .route(
                "/sessions/:id/recording/history",
                get(handlers::recording_rpc::recording_history),
            )
            // TDP-AREQ7: the terminal at a moment, from the nearest keyframe.
            .route(
                "/sessions/:id/recording/keyframes",
                get(handlers::recording_rpc::recording_keyframes),
            )
            // ICSR M5: Infinite-Canvas Multi-Session Replay bundle build,
            // manifest, status, and HTTP Range chunk endpoints (ICSR-AREQ10).
            .route(
                "/replay/canvas/build",
                post(handlers::canvas_replay::build_canvas_replay_bundle),
            )
            .route(
                "/replay/canvas/:bundle_id/status",
                get(handlers::canvas_replay::get_canvas_replay_status),
            )
            .route(
                "/replay/canvas/:bundle_id/manifest",
                get(handlers::canvas_replay::get_canvas_replay_manifest),
            )
            .route(
                "/replay/canvas/:bundle_id/chunks/*path",
                get(handlers::canvas_replay::get_canvas_replay_chunk),
            )
            // Capability discovery
            .route("/agents", get(handlers::capabilities::list_agents))
            .route("/runtimes", get(handlers::capabilities::list_runtimes))
            .route("/executors", get(handlers::capabilities::list_executors))
            // Fleet availability (M12.3)
            .route(
                "/executors/fleet-availability",
                get(handlers::executors::get_fleet_availability),
            )
            .route(
                "/executors/fleet-availability/check",
                post(handlers::executors::check_fleet_availability),
            )
            // Executor summary (M12: Dashboard Badge API)
            .route(
                "/executors/summary",
                get(handlers::executors::get_executor_summary),
            )
            // Self-Hosted-Fleet M14: the daemon's connected servers and their
            // executors, for launching on the fleet from the local WebUI.
            .route(
                "/fleet/servers",
                get(handlers::fleet_servers::list_fleet_servers),
            )
            .route(
                "/fleet/servers/:name/executors",
                get(handlers::fleet_servers::list_fleet_server_executors),
            )
            // New Conversation Capacity Dashboard (HOME-50): aggregated inference
            // concurrency by provider type + local/cloud-fit execution targets.
            .route(
                "/fleet/home-capacity",
                get(handlers::home_capacity::get_home_capacity),
            )
            // Cloud-VM enrollment (M13).  Token-or-IID → SVID and the
            // second-stage bootstrap-payload pickup.  See
            // `handlers::executor_enrollment` and `crate::enrollment`.
            .route(
                "/executors/bootstrap-token",
                post(handlers::executor_enrollment::mint_bootstrap_token),
            )
            // Fleet Connect M1 — the caller's OWN machine.  Same capability
            // shape as the operator mint above, but gated on
            // `executor.self_enroll` rather than `ManageExecutors`, keyed by
            // `(tenant, device_id)`, and owner-scoped.  See
            // `specs/Public/Executor-Enrollment.md §2.4` and API.md
            // §Executor Fleet.
            .route(
                "/executors/self-enroll",
                post(handlers::executor_enrollment::self_enroll),
            )
            // Fleet Connect M1 — widen an owner-scoped enrollment to a team
            // the caller is a live member of (`ah login share --team <id>`).
            .route(
                "/executors/:id/share",
                post(handlers::executor_enrollment::share_executor),
            )
            .route(
                "/executors/:id/revoke",
                post(handlers::executor_enrollment::revoke_executor),
            )
            .route(
                "/executors/enroll",
                post(handlers::executor_enrollment::enroll),
            )
            .route(
                "/executors/bootstrap-pickup/:vm_id",
                post(handlers::executor_enrollment::bootstrap_pickup),
            )
            // Executor-Enrollment M15 — heartbeat ingest. The body of
            // this request is intentionally small (just `vm_id?`); the
            // executor's identity is bound by the bearer token / SVID at
            // the auth layer, not by the body.
            .route(
                "/executors/:id/heartbeat",
                post(handlers::executor_enrollment::heartbeat),
            )
            // LR3: co-located VM-session launch endpoint. Mints the
            // bootstrap JWT, calls into the pluggable VmSessionLauncher
            // to stage the share and boot the VM, then awaits the in-
            // VM daemon's enrollment via the live presence registry.
            // See `milestones/Legacy-Retirement-Integration.plan.org
            // §LR3`.
            .route("/vm-sessions/launch", post(handlers::vm_sessions::launch))
            // AH2: direct (no-agent) sandbox jobs. See
            // `specs/REST-Service/Direct-Sandbox-Launch.md`.
            .route(
                "/sandbox/capabilities",
                get(handlers::sandbox_jobs::capabilities),
            )
            .route(
                "/sandbox-jobs",
                post(handlers::sandbox_jobs::create).get(handlers::sandbox_jobs::list),
            )
            .route(
                "/sandbox-jobs/cleanup",
                post(handlers::sandbox_jobs::cleanup),
            )
            .route(
                "/sandbox-jobs/:job",
                get(handlers::sandbox_jobs::get).delete(handlers::sandbox_jobs::destroy),
            )
            .route("/sandbox-jobs/:job/logs", get(handlers::sandbox_jobs::logs))
            // Capability-aware placement dry-run (M8.f).  Runs the
            // ExecutorPlacementMatcher against the current
            // `executor_features` table without launching a session.
            .route(
                "/executor-features/placement-dryrun",
                post(handlers::executor_features::placement_dryrun),
            )
            // AMPA v1.1 E.2: per-install placement-info.  Resolves
            // the bound adapter manifest's required_executor_features
            // and answers "can this install actually be placed?".
            .route(
                "/chat-installs/:install_id/placement-info",
                get(handlers::chat_install_placement::get_install_placement_info),
            )
            // Capability inventory endpoints (M8.g).  Each reads in the
            // caller's signed org transaction; see the
            // `handlers::executor_features` module docs for the tenant
            // scoping and the reannounce dispatch gap.
            //
            // Note: `GET /executors` (with optional `?features=`)
            // is served by `capabilities::list_executors` above,
            // which delegates to `executor_features::list_executors_by_features`
            // when the `features` query param is present.
            .route(
                "/executors/:id",
                get(handlers::executor_features::get_executor_detail),
            )
            .route(
                "/executors/:id/features",
                get(handlers::executor_features::get_executor_features),
            )
            .route(
                "/executors/:id/features/reannounce",
                post(handlers::executor_features::trigger_features_reannounce),
            )
            .route(
                "/executor-features/catalog",
                get(handlers::executor_features::get_catalog),
            )
            .route(
                "/executor-features/by-name/:name",
                get(handlers::executor_features::list_executors_by_feature_name),
            )
            // Projects and repositories
            .route("/projects", get(handlers::projects::list_projects))
            .route("/repos", get(handlers::projects::list_repositories))
            .route(
                "/repositories/:id/branches",
                get(handlers::repositories::get_repository_branches),
            )
            .route(
                "/repositories/:id/files",
                get(handlers::repositories::get_repository_files),
            )
            .route(
                "/repositories/:id/autocomplete",
                get(handlers::repositories::autocomplete),
            )
            // Session-Handles.md SH-AREQ9/SH-AREQ10: responsibility bindings.
            .route(
                "/responsibilities",
                get(handlers::responsibilities::list_responsibilities),
            )
            .route(
                "/responsibilities/:label",
                put(handlers::responsibilities::bind_responsibility)
                    .delete(handlers::responsibilities::unbind_responsibility),
            )
            // The composers' completion and prompt history (API.md § Composer
            // Autocomplete, § Prompt History).
            .route(
                "/autocomplete",
                get(handlers::composer::composer_autocomplete),
            )
            .route("/prompt-history", get(handlers::composer::prompt_history))
            // Workspaces
            .route(
                "/workspaces",
                get(handlers::workspaces::list_workspaces)
                    .post(handlers::workspaces::create_workspace),
            )
            .route(
                "/workspaces/prepare",
                post(handlers::workspaces::prepare_workspace),
            )
            .route(
                "/workspaces/cleanup",
                post(handlers::workspaces::cleanup_workspace),
            )
            .route(
                "/workspaces/:id",
                get(handlers::workspaces::get_workspace)
                    .delete(handlers::workspaces::delete_workspace),
            )
            .route(
                "/workspaces/:id/configuration",
                get(handlers::workspaces::get_workspace_configuration),
            )
            // Named starting-point definitions (NSP1): team-scoped reads
            .merge(named_starting_point_routes())
            .route(
                "/workspaces/:id/org-chart",
                get(handlers::workspaces::get_workspace_org_chart),
            )
            .route(
                "/workspaces/:id/template",
                post(handlers::workspaces::apply_workspace_template),
            )
            // The daemon's in-memory index of the hosted checkout's issues and AREQs
            .route(
                "/workspaces/:id/index",
                get(handlers::workspace_index::get_workspace_index),
            )
            .route(
                "/workspaces/:id/issues",
                get(handlers::workspace_index::list_workspace_issues),
            )
            .route(
                "/workspaces/:id/issues/:name",
                get(handlers::workspace_index::get_workspace_issue),
            )
            .route(
                "/workspaces/:id/areqs",
                get(handlers::workspace_index::list_workspace_areqs),
            )
            .route(
                "/workspaces/:id/areqs/:areq_id",
                get(handlers::workspace_index::get_workspace_areq),
            )
            .route(
                "/workspaces/:id/enrollment",
                put(handlers::workspaces::enroll_workspace)
                    .delete(handlers::workspaces::unenroll_workspace),
            )
            // Execution profiles (WA4): pure preview, publication, revisions
            .route(
                "/execution-profiles/preview",
                post(handlers::execution_profiles::preview_execution_profile),
            )
            .route(
                "/execution-profiles/:name/publish",
                post(handlers::execution_profiles::publish_execution_profile),
            )
            .route(
                "/execution-profile-revisions/:revision",
                get(handlers::execution_profiles::get_execution_profile_revision),
            )
            // Admission (WA5): the execution contract a task or session was
            // admitted and launches under
            .route(
                "/tasks/:id/execution-contract",
                get(handlers::execution_profiles::get_task_execution_contract),
            )
            .route(
                "/sessions/:id/execution-contract",
                get(handlers::execution_profiles::get_session_execution_contract),
            )
            // Binding budgets and conversation dispatch (WA5)
            .route(
                "/binding-budgets/:binding",
                get(handlers::bindings::get_binding_budget)
                    .put(handlers::bindings::put_binding_budget)
                    .delete(handlers::bindings::delete_binding_budget),
            )
            .route(
                "/conversation-dispatches",
                get(handlers::bindings::list_conversation_dispatches),
            )
            .route(
                "/conversation-dispatches/:id/approve",
                post(handlers::bindings::approve_conversation_dispatch),
            )
            .route(
                "/conversation-dispatches/:id/reject",
                post(handlers::bindings::reject_conversation_dispatch),
            )
            // Drafts
            .route("/drafts", get(handlers::drafts::list_drafts))
            .route("/drafts", post(handlers::drafts::create_draft))
            .route("/drafts/:id", get(handlers::drafts::get_draft))
            .route("/drafts/:id", put(handlers::drafts::update_draft))
            .route("/drafts/:id", delete(handlers::drafts::delete_draft))
            // Delegated Agent Layer (Phase F.2): workspace-templates
            // sub-resource must be registered BEFORE the
            // /delegated-agents/:id catch-all so axum's matcher picks
            // the literal prefix when the URL has the
            // /workspace-templates suffix.
            .route(
                "/delegated-agents/workspace-templates",
                post(handlers::delegated_agents::create_workspace_template),
            )
            .route(
                "/delegated-agents/workspace-templates",
                get(handlers::delegated_agents::list_workspace_templates),
            )
            .route(
                "/delegated-agents/workspace-templates/:id",
                get(handlers::delegated_agents::get_workspace_template),
            )
            .route(
                "/delegated-agents/workspace-templates/:id",
                axum::routing::patch(handlers::delegated_agents::update_workspace_template),
            )
            .route(
                "/delegated-agents/workspace-templates/:id",
                delete(handlers::delegated_agents::delete_workspace_template),
            )
            // Delegated agents themselves.
            .route(
                "/delegated-agents",
                post(handlers::delegated_agents::create_delegated_agent),
            )
            .route(
                "/delegated-agents",
                get(handlers::delegated_agents::list_delegated_agents),
            )
            // Phase F.4 sessions + audit log sub-resources.  These
            // must be registered BEFORE the `/delegated-agents/:id`
            // CRUD verbs so axum's matcher picks the longer literal
            // suffix when the URL has `/sessions` or `/audit-log`.
            .route(
                "/delegated-agents/:agent_id/sessions",
                get(handlers::delegated_agent_sessions::list_sessions),
            )
            .route(
                "/delegated-agents/:agent_id/sessions/:session_id",
                get(handlers::delegated_agent_sessions::get_session),
            )
            .route(
                "/delegated-agents/:agent_id/sessions/:session_id/terminate",
                post(handlers::delegated_agent_sessions::terminate_session),
            )
            .route(
                "/delegated-agents/:agent_id/sessions/:session_id/audit-log",
                get(handlers::delegated_agent_sessions::list_session_audit_log),
            )
            .route(
                "/delegated-agents/:agent_id/audit-log",
                get(handlers::delegated_agent_sessions::list_agent_audit_log),
            )
            // Phase F.9 pending-draft approval workflow.  These must
            // be registered BEFORE the `/delegated-agents/:id` CRUD
            // verbs so axum's matcher picks the longer literal
            // suffix when the URL has `/drafts`.
            .route(
                "/delegated-agents/:agent_id/drafts",
                get(handlers::delegated_agent_drafts::list_drafts),
            )
            .route(
                "/delegated-agents/:agent_id/drafts/:draft_id",
                get(handlers::delegated_agent_drafts::get_draft),
            )
            .route(
                "/delegated-agents/:agent_id/drafts/:draft_id/approve",
                post(handlers::delegated_agent_drafts::approve_draft),
            )
            .route(
                "/delegated-agents/:agent_id/drafts/:draft_id/reject",
                post(handlers::delegated_agent_drafts::reject_draft),
            )
            .route(
                "/delegated-agents/:agent_id/drafts/:draft_id/edit-then-send",
                post(handlers::delegated_agent_drafts::edit_then_send_draft),
            )
            // Phase S.4 follow-on: synthetic inbound endpoint.  The
            // scheduled-tasks Runner targets this when
            // `ScheduledTaskSpec::DelegatedAgentInbound` fires.  Must
            // be registered BEFORE `/delegated-agents/:id` so axum's
            // matcher picks the longer literal suffix.
            .route(
                "/delegated-agents/:agent_id/inbound",
                post(handlers::delegated_agent_inbound::synthesize_inbound),
            )
            // Phase F.13 rate-quota + cost-budget sub-resources.
            // Registered BEFORE the `/delegated-agents/:id` CRUD
            // verbs so axum's matcher picks the longer literal suffix.
            .route(
                "/delegated-agents/:id/rate-quotas",
                axum::routing::put(handlers::delegated_agent_quotas::update_rate_quotas),
            )
            .route(
                "/delegated-agents/:id/cost-budget",
                axum::routing::put(handlers::delegated_agent_quotas::update_cost_budget),
            )
            .route(
                "/delegated-agents/:id/quota-status",
                get(handlers::delegated_agent_quotas::quota_status),
            )
            .route(
                "/delegated-agents/:id/cost-status",
                get(handlers::delegated_agent_quotas::cost_status),
            )
            .route(
                "/delegated-agents/:id/health",
                get(handlers::delegated_agent_quotas::health),
            )
            .route(
                "/delegated-agents/:id",
                get(handlers::delegated_agents::get_delegated_agent),
            )
            .route(
                "/delegated-agents/:id",
                axum::routing::patch(handlers::delegated_agents::update_delegated_agent),
            )
            .route(
                "/delegated-agents/:id",
                delete(handlers::delegated_agents::delete_delegated_agent),
            )
            // Phase S.2: Scheduled Tasks CRUD.
            // Phase S.3: Schedule parser endpoints (validate-schedule
            // and next-fires).  The /validate-schedule literal must
            // be registered before /:id so axum's matcher routes the
            // longer literal correctly.
            //
            // Lifecycle controls (`pause` / `resume` / `trigger`),
            // and runs sub-resource land in later milestones (S.5 /
            // S.6).
            .route(
                "/scheduled-tasks/validate-schedule",
                post(handlers::scheduled_tasks::validate_schedule),
            )
            .route(
                "/scheduled-tasks/:id/next-fires",
                get(handlers::scheduled_tasks::next_fires),
            )
            // S.5: read-only run-history endpoints.  Register before
            // /:id so axum's matcher routes the longer literal first.
            .route(
                "/scheduled-tasks/:id/runs",
                get(handlers::scheduled_tasks::list_scheduled_task_runs),
            )
            .route(
                "/scheduled-tasks/:id/runs/:run_id",
                get(handlers::scheduled_tasks::get_scheduled_task_run),
            )
            // S.6: lifecycle controls (pause / resume / trigger) +
            // run cancel.  Register the longer literals BEFORE
            // `/scheduled-tasks/:id` so axum's matcher routes them
            // correctly.
            .route(
                "/scheduled-tasks/:id/pause",
                post(handlers::scheduled_tasks::pause_scheduled_task),
            )
            .route(
                "/scheduled-tasks/:id/resume",
                post(handlers::scheduled_tasks::resume_scheduled_task),
            )
            .route(
                "/scheduled-tasks/:id/trigger",
                post(handlers::scheduled_tasks::trigger_scheduled_task),
            )
            .route(
                "/scheduled-tasks/:id/runs/:run_id/cancel",
                post(handlers::scheduled_tasks::cancel_scheduled_task_run),
            )
            .route(
                "/scheduled-tasks",
                post(handlers::scheduled_tasks::create_scheduled_task),
            )
            .route(
                "/scheduled-tasks",
                get(handlers::scheduled_tasks::list_scheduled_tasks),
            )
            .route(
                "/scheduled-tasks/:id",
                get(handlers::scheduled_tasks::get_scheduled_task),
            )
            .route(
                "/scheduled-tasks/:id",
                axum::routing::patch(handlers::scheduled_tasks::patch_scheduled_task),
            )
            .route(
                "/scheduled-tasks/:id",
                delete(handlers::scheduled_tasks::delete_scheduled_task),
            )
            // Semantic search (workspace-local documentation index)
            .route("/semantic-search", post(handlers::semantic_search::search))
            .route(
                "/semantic-search/status",
                get(handlers::semantic_search::status),
            )
            // Unified encrypted session & chat history index
            .route(
                "/chat-history/status",
                get(handlers::chat_history::get_status),
            )
            .route(
                "/chat-history/sessions",
                get(handlers::chat_history::list_or_search_sessions),
            )
            .route(
                "/chat-history/sessions/:id",
                get(handlers::chat_history::get_session_detail),
            )
            .route(
                "/chat-history/facets",
                get(handlers::chat_history::get_facets),
            )
            // HSS6: the hub's chat-history ingestion route. Its deployment
            // and credential checks are `data_auth`'s; it is limited per
            // credential like the session-import routes, in buckets of its
            // own; the handler reads the body itself, up to its own 80 MiB
            // limit (`handlers::chat_history_import`).
            .route(
                "/chat-history/import",
                post(handlers::chat_history_import::import_chat_history)
                    .layer(DefaultBodyLimit::disable())
                    .layer(axum::middleware::from_fn_with_state(
                        SessionImportRouteLimit {
                            limiter: Arc::clone(&import_limiter),
                            route: SessionImportRoute::ChatImport,
                            deployment_mode: config.deployment_mode,
                        },
                        session_import_rate_limit,
                    )),
            )
            // SDS8: the history conversation model, per source
            // (`ah history`, `ah mcp history`).
            .route("/history/sources", get(handlers::history::get_sources))
            // SDS9: run the history adapters of the configured accounts
            // (human UIs only; `ah history sync`).
            .route("/history/sync", post(handlers::history::post_sync))
            .route(
                "/history/conversations",
                get(handlers::history::list_conversations),
            )
            .route("/history/search", get(handlers::history::search))
            // SDS17: the screen-activity archive search (entries, not
            // conversations; `ah history search --source screen-activity`).
            .route(
                "/history/screen-activity/search",
                get(handlers::screen_activity::search),
            )
            .route(
                "/history/conversations/:id",
                get(handlers::history::get_conversation),
            )
            .route(
                "/history/conversations/:id/thread",
                get(handlers::history::get_thread),
            )
            // Starting points (M52: session starting point management)
            .route(
                "/starting-points",
                post(handlers::starting_points::create_starting_point),
            )
            .route(
                "/starting-points",
                get(handlers::starting_points::list_starting_points),
            )
            .route(
                "/starting-points/gc/status",
                get(handlers::starting_points::image_gc_status),
            )
            .route(
                "/starting-points/branch-maintenance/status",
                get(handlers::starting_points::branch_maintenance_status),
            )
            .route(
                "/starting-points/branch-maintenance/refresh",
                post(handlers::starting_points::trigger_branch_maintenance_refresh),
            )
            .route(
                "/starting-points/branch-maintenance/webhook",
                post(handlers::starting_points::trigger_branch_maintenance_webhook),
            )
            .route(
                "/starting-points/:id",
                get(handlers::starting_points::get_starting_point),
            )
            .route(
                "/starting-points/:id",
                delete(handlers::starting_points::delete_starting_point),
            )
            // Platform capabilities (always available — returns local mode when disabled)
            .route(
                "/platform/capabilities",
                get(handlers::platform::get_capabilities),
            )
            // Manager Agent communication channels
            .route(
                "/manager/status",
                get(handlers::manager_channels::get_status),
            )
            .route(
                "/manager/baseline",
                post(handlers::manager_baseline::register_baseline),
            )
            .route(
                "/manager/channels",
                get(handlers::manager_channels::list_channels),
            )
            .route(
                "/manager/channels",
                post(handlers::manager_channels::create_channel),
            )
            .route(
                "/manager/channels/:id",
                get(handlers::manager_channels::get_channel),
            )
            .route(
                "/manager/channels/:id",
                patch(handlers::manager_channels::update_channel),
            )
            .route(
                "/manager/channels/:id",
                delete(handlers::manager_channels::delete_channel),
            )
            .route(
                "/manager/channels/:id/test",
                post(handlers::manager_channels::test_channel),
            )
            // Chat webhook transport (M6 unified, was M4): per-network
            // + per-bot URL with an unguessable secret.  Returns 404
            // for any secret that is not currently assigned to a
            // channel (see the handler's module docs for why the
            // response shape is uniform).  The `{network}` segment
            // validates that the secret belongs to a row of the
            // matching channel_type.
            .route(
                "/chat/:network/webhook/:secret",
                post(handlers::chat_webhook::handle_webhook)
                    // WhatsApp-Channel M1: Meta's webhook-verification
                    // handshake delivers a GET with
                    // `hub.mode=subscribe&hub.challenge=<token>&hub.verify_token=<configured>`
                    // and expects the bare challenge string in the
                    // response body.  All other networks 405 on GET.
                    .get(handlers::chat_webhook::handle_webhook_verification)
                    // The body cap every network's delivery is read under
                    // (axum's default, stated so it is reviewed here): the
                    // forge merge confirmation of the telemetry badges reads
                    // GitHub and GitLab deliveries through this route.
                    .layer(DefaultBodyLimit::max(
                        handlers::chat_webhook::CHAT_WEBHOOK_BODY_LIMIT_BYTES,
                    )),
            )
            // The per-install hook URL the server registers for a GitLab
            // install (`{install_id}` and its routing secret); every other
            // network 404s here. Same body cap as the one-segment route.
            .route(
                "/chat/:network/webhook/:install_id/:secret",
                post(handlers::chat_webhook::handle_install_webhook).layer(DefaultBodyLimit::max(
                    handlers::chat_webhook::CHAT_WEBHOOK_BODY_LIMIT_BYTES,
                )),
            )
            // M5: branded-bot admin endpoints — profile / commands /
            // privacy.  Each wraps a Bot API admin call against the
            // row's RealTelegramApiClient.  Tenant-scoped: the row
            // must belong to the caller's tenant and have a non-
            // platform purpose.
            //
            // M6 left these Telegram-specific routes unchanged —
            // they wrap Bot API methods (`setMyName` / `setMyCommands`
            // / `setMyDefaultAdministratorRights`) that have no
            // cross-network analogue.
            .route(
                "/channels/:id/profile",
                put(handlers::telegram_branded::put_channel_profile),
            )
            .route(
                "/channels/:id/commands",
                put(handlers::telegram_branded::put_channel_commands),
            )
            .route(
                "/channels/:id/privacy",
                put(handlers::telegram_branded::put_channel_privacy),
            )
            // Slack-Chat M2: OAuth install + Sign-in-with-Slack OIDC
            // user-binding endpoints, plus the DM-button alternative
            // onboarding entry point.  The `block_actions` callback
            // that completes the DM-button flow is handled by the
            // generic `/chat/slack/webhook/:secret` route above.
            .route(
                "/chat/slack/install",
                get(handlers::slack_oauth::install_redirect),
            )
            .route(
                "/chat/slack/oauth-callback",
                get(handlers::slack_oauth::install_callback),
            )
            .route(
                "/chat/slack/user-oauth-callback",
                get(handlers::slack_oauth::user_oauth_callback),
            )
            .route(
                "/chat/slack/invite-dm",
                post(handlers::slack_oauth::invite_dm),
            )
            // GitHub-Channel M2: App install flow + Sign-in-with-GitHub
            // OAuth user-binding endpoints.  Install-callback inserts a
            // `chat_org_installs` row; user-oauth-callback inserts a
            // `chat_user_bindings` row.
            .route(
                "/chat/github/install",
                get(handlers::github_oauth::install_redirect),
            )
            .route(
                "/chat/github/install-callback",
                get(handlers::github_oauth::install_callback),
            )
            .route(
                "/chat/github/user-oauth-callback",
                get(handlers::github_oauth::user_oauth_callback),
            )
            // GitLab-Channel M2: OAuth install + GAT registration +
            // Sign-in-with-GitLab user-binding endpoints.  Install
            // captures per-tenant (client_id, client_secret, base_url)
            // up-front via a POST body so the client secret never
            // appears in URL logs; the callback exchanges the code,
            // fetches the admin's user record, and inserts a
            // `chat_org_installs` row.  The GAT POST validates the token
            // against `/api/v4/user` and stores it.
            .route(
                "/chat/gitlab/install",
                get(handlers::gitlab_oauth::install_redirect_get)
                    .post(handlers::gitlab_oauth::install_redirect),
            )
            .route(
                "/chat/gitlab/oauth-callback",
                get(handlers::gitlab_oauth::install_callback),
            )
            .route(
                "/chat/gitlab/install/gat",
                post(handlers::gitlab_oauth::install_gat),
            )
            .route(
                "/chat/gitlab/user-oauth-callback",
                get(handlers::gitlab_oauth::user_oauth_callback),
            )
            // GitLab-Channel M3: operator-only webhook-rescue
            // endpoint.  When GitLab permanently disabled the group
            // webhook after 40 consecutive failures, the operator hits
            // this to delete-then-recreate the hook with a rotated
            // signing secret.
            .route(
                "/chat/gitlab/webhook-rescue/:install_id",
                post(handlers::gitlab_oauth::webhook_rescue),
            )
            // Linear-Channel M2: OAuth install + Sign-in-with-Linear
            // user-binding endpoints.  Install-callback inserts a
            // `chat_org_installs` row carrying the OAuth tokens + per-
            // install webhook secret + signing secret, then subscribes
            // to AppUserNotification webhooks.  user-oauth-callback
            // inserts a `chat_user_bindings` row.  Both endpoints
            // CRITICALLY validate that `actor=app` is in the OAuth
            // scope — Linear does not allow retro-applying this scope.
            .route(
                "/chat/linear/install",
                get(handlers::linear_oauth::install_redirect),
            )
            .route(
                "/chat/linear/oauth-callback",
                get(handlers::linear_oauth::install_callback),
            )
            .route(
                "/chat/linear/user-oauth-callback",
                get(handlers::linear_oauth::user_oauth_callback),
            )
            // Slack-Chat M3: slash-command webhook endpoint.  Slack
            // POSTs form-encoded payloads here when a user runs one
            // of the app manifest's registered commands
            // (`/agent-harbor`, `/ask`, `/work`, `/status`,
            // `/connect`).  Signature-verified against the install
            // matched by `team_id`.
            .route(
                "/chat/slack/slash-commands",
                post(handlers::chat_webhook::handle_slack_slash_command),
            )
            // Email-Channel M2: per-tenant mailbox install + revoke.
            // The install handler validates IMAP LOGIN + SMTP NOOP
            // before inserting the `chat_org_installs` row with
            // envelope-encrypted credentials.  The revoke handler is
            // a thin wrapper over `chat_org_installs.revoke`; the
            // running `MailboxPollLoop` is M3-supervisor scope.
            .route("/chat/email/install", post(handlers::email_oauth::install))
            .route(
                "/chat/email/install/:id",
                delete(handlers::email_oauth::revoke),
            )
            // IRC-Channel M2: per-server install (validates SASL via
            // a real TCP handshake) + revoke.
            .route("/chat/irc/install", post(handlers::irc_oauth::install))
            .route("/chat/irc/install/:id", delete(handlers::irc_oauth::revoke))
            // Matrix-Channel M2: per-homeserver install.  Admin POSTs
            // the homeserver URL + bot localpart + password; AH calls
            // `/login` to obtain the access token, envelope-encrypts
            // it under the tenant's DEK, and persists the
            // `chat_org_installs` row.  Revoke calls `/logout` to
            // invalidate the access token + signals any running
            // /sync worker to stop.
            .route(
                "/chat/matrix/install",
                post(handlers::matrix_oauth::install),
            )
            .route(
                "/chat/matrix/install/:id",
                delete(handlers::matrix_oauth::revoke),
            )
            // Matrix-Channel M3 — appservice scaffolding.  Two
            // endpoints: a tenant-facing install endpoint that
            // persists the appservice token + namespace, and the
            // homeserver-facing transactions endpoint that receives
            // events sent by the homeserver as the appservice user.
            // The latter is registered at the bare
            // `/_matrix/app/v1/transactions/:txn_id` path so it lines
            // up with the homeserver's outbound URL.
            .route(
                "/chat/matrix/install/appservice",
                post(handlers::matrix_oauth::install_appservice),
            )
            // Zulip-Channel M2: per-realm install.  Admin POSTs the
            // realm base URL + bot email + bot API key; the handler
            // validates by calling the realm's `GET /api/v1/users/me`
            // with HTTP Basic auth, envelope-encrypts the API key
            // under the tenant's DEK, and persists the
            // `chat_org_installs` row.
            .route("/chat/zulip/install", post(handlers::zulip_oauth::install))
            .route(
                "/chat/zulip/install/:id",
                delete(handlers::zulip_oauth::revoke),
            )
            // WhatsApp-Channel M2: per-tenant phone-number install.
            // Admin POSTs the Cloud API credentials (phone_number_id,
            // business_account_id, access_token, app_secret,
            // verify_token); the handler validates the access token
            // against the Cloud API's GET /<phone_number_id> edge,
            // envelope-encrypts the secrets under the tenant's DEK,
            // and persists the `chat_org_installs` row.
            .route(
                "/chat/whatsapp/install",
                post(handlers::whatsapp_oauth::install),
            )
            // WhatsApp-Channel M3: per-install observability counters
            // (session messages, template messages, rate-limit hits).
            .route(
                "/chat/whatsapp/metrics",
                get(handlers::whatsapp_oauth::metrics),
            )
            // Email-Channel M3: relay-mode inbound webhook (SendGrid /
            // Mailgun / Postmark).
            .route(
                "/chat/email/relay-webhook/:secret",
                post(handlers::email_relay::relay_webhook),
            )
            // Inbound Email: the inbound message API and the relay webhooks
            // ([`inbound_email_routes`]).
            .merge(inbound_email_routes())
            // Email-Channel M3: admin listing of quarantined messages.
            .route(
                "/chat/email/quarantine",
                get(handlers::email_relay::list_quarantine),
            )
            // Network-agnostic chat deep-link onboarding (M6, renamed
            // from M2's `/telegram/*` routes).
            .route(
                "/chat/start-tokens",
                post(handlers::chat_onboarding::create_start_token),
            )
            .route(
                "/chat/bindings",
                get(handlers::chat_onboarding::list_bindings),
            )
            .route(
                "/chat/bindings/:id",
                get(handlers::chat_onboarding::get_binding),
            )
            .route(
                "/chat/bindings/:id",
                delete(handlers::chat_onboarding::delete_binding),
            )
            // M7 (Telegram-Chat initiative) Slice 1: group-room
            // binding (Flow A) + listing / revocation REST surface.
            .route(
                "/chat/room-tokens",
                post(handlers::chat_rooms::create_room_token),
            )
            // GitHub-Channel M2: per-workspace project (repo) binding
            // Flow A.  Returns a JWT the WebUI hands to a workspace
            // admin who runs `/connect <token>` on any issue in the
            // target repo.
            .route(
                "/chat/project-tokens",
                post(handlers::chat_projects::create_project_token),
            )
            .route("/chat/rooms", get(handlers::chat_rooms::list_rooms))
            .route("/chat/rooms/:id", get(handlers::chat_rooms::get_room))
            .route("/chat/rooms/:id", delete(handlers::chat_rooms::delete_room))
            // M7 (Telegram-Chat initiative) Slice 3: RBAC role-mapping
            // table.  Reads and writes are tenant-scoped via
            // TenantContext; the policy object reads from the same
            // store on every dispatcher call so mutations take effect
            // on the next inbound (no bot restart required).
            .route(
                "/chat/rbac/mappings",
                get(handlers::chat_rbac::list_mappings),
            )
            .route(
                "/chat/rbac/mappings",
                post(handlers::chat_rbac::create_mapping),
            )
            .route(
                "/chat/rbac/mappings/:id",
                delete(handlers::chat_rbac::delete_mapping),
            )
            // M7 (Telegram-Chat initiative) Slice 2: agent-facing
            // tools the manager agent invokes when handling a group
            // inbound (message search, user lookup, room-member
            // listing, recent-history paging).
            .route(
                "/chat/tools/search-messages",
                post(handlers::chat_tools::search_messages),
            )
            .route("/chat/tools/get-user", post(handlers::chat_tools::get_user))
            .route(
                "/chat/tools/list-room-members",
                post(handlers::chat_tools::list_room_members),
            )
            .route(
                "/chat/tools/recent-history",
                post(handlers::chat_tools::recent_history),
            )
            // Channel message history (chat dispatcher backing)
            .route("/messages", get(handlers::messages::list_messages))
            .route(
                "/manager/notifications",
                post(handlers::sdk::send_notification),
            )
            // User preferences
            .route("/user/preferences", get(handlers::user::get_preferences))
            .route("/user/preferences", put(handlers::user::update_preferences))
            // Public Telemetry Badges M4: the JSON badge (public) and the
            // settings endpoints (`telemetry_badge_routes`).
            .merge(telemetry_badge_routes())
            // Tray-icon metrics SSE feed (M8)
            .route("/metrics/tokens", get(handlers::metrics::tokens_stream))
            // Fleet Balance (Balance-Model.md, Interfaces): the caller's
            // organization's snapshot and its `balance` events, served from
            // the source in `AppState::fleet_balance` (FBAL-M2's aggregator,
            // or a scripted source). Paths are
            // `ah_rest_api_contract::fleet_balance::FLEET_*_PATH`.
            .route("/fleet/balance", get(handlers::fleet_balance::get_balance))
            .route(
                "/fleet/balance/history",
                get(handlers::fleet_balance::get_balance_history),
            )
            .route("/fleet/events", get(handlers::fleet_balance::fleet_events))
            // Fleet Balance remedies (Remedies.md § REST; FBAL-M4): the
            // list, one record and its dismissal. Accept is FBAL-M5's.
            .route(
                "/fleet/remedies",
                get(handlers::fleet_remedies::list_remedies),
            )
            .route(
                "/fleet/remedies/:id",
                get(handlers::fleet_remedies::get_remedy),
            )
            .route(
                "/fleet/remedies/:id/dismiss",
                post(handlers::fleet_remedies::dismiss_remedy),
            );

        // Blind vault-object relay (Credential-Automation M21): the open
        // server is the target of `ah credentials sync`. Opaque ciphertext
        // in/out, scoped to the caller's tenant; the server never decrypts.
        //
        // Open server only. On the real-hosted branch the merged
        // `ah_platform_api::platform_router` already serves
        // `/api/v1/vault/objects` through `ah-vault-sync`, over the signed
        // tenant transactions of the split vault storage; mounting the product
        // relay there as well makes axum refuse the overlapping route and
        // every hosted boot panic.
        let api_routes = if hosted_cell.is_none() {
            api_routes
                .route("/vault/objects", get(handlers::vault_objects::list_objects))
                .route(
                    "/vault/objects/:id",
                    put(handlers::vault_objects::put_object)
                        .get(handlers::vault_objects::get_object),
                )
                // Blind device-enrollment relay (Self-Hosted-Fleet M7, G2): the
                // joiner's request and the approver's grant, both opaque.
                .route(
                    "/vault/enrollments",
                    post(handlers::vault_enrollments::post_request)
                        .get(handlers::vault_enrollments::list_requests),
                )
                .route(
                    "/vault/enrollments/:id",
                    get(handlers::vault_enrollments::get_request)
                        .delete(handlers::vault_enrollments::delete_request),
                )
                .route(
                    "/vault/enrollments/:id/grant",
                    put(handlers::vault_enrollments::put_grant),
                )
                // Remote LLM proxy: open server only (`llm_proxy_routes`).
                .merge(llm_proxy_routes())
                // Account limits dashboard: open server only, like the proxy's
                // tables (`account_limits_routes`).
                .merge(account_limits_routes())
                // Breakage Ingestion BI5b: the device daemon's outbox (local
                // routes; `breakage_reports_routes`).
                .merge(breakage_reports_routes())
                // The cloud-session registry (CLD-AREQ1): open server only,
                // like the account standings (`cloud_session_routes`).
                .merge(cloud_session_routes())
        } else {
            api_routes
        };

        // Delta application (M46: cross-environment delta transfer). It writes
        // a host path the caller names, so only a server that hosts its
        // owner's checkouts serves it: never a multi-tenant or hosted one
        // (`specs/REST-Service/API.md` § Workspace Delta Application). The
        // data-auth layer requires the owner's REST credential
        // (`data_auth::is_delta_apply_route`) and the handler confines the
        // path and refuses a multi-tenant server again if it is ever mounted.
        let api_routes = if hosted_cell.is_none()
            && matches!(config.deployment_mode, crate::DeploymentMode::SingleUser)
        {
            api_routes.route(
                crate::handlers::delta::DELTA_APPLY_ROUTE,
                post(handlers::delta::apply_delta_handler),
            )
        } else {
            api_routes
        };

        // OSS single-user API-key login (Self-Hosted-Fleet.md §3.1): the
        // `ApiKey` → HS256 session exchange and the `refresh_token` grant for
        // those sessions. Both authenticate their own caller and are
        // tenant-exempt (see `is_tenant_exempt_path`).
        //
        // Single-user open server only. On the real-hosted branch the merged
        // platform router owns `/api/v1/auth/token` (the hosted OAuth token
        // endpoint), so mounting it here too would make axum refuse the
        // overlapping route; a multi-tenant server has no single deployment
        // owner to issue a session for.
        let api_routes = if hosted_cell.is_none()
            && matches!(config.deployment_mode, crate::DeploymentMode::SingleUser)
        {
            api_routes
                .route(
                    "/auth/api-key/session",
                    post(handlers::api_key_session::api_key_session),
                )
                .route("/auth/token", post(handlers::api_key_session::token_grant))
                // One-Click-Cloud-Launchers.md: the first-boot owner claim. It
                // authenticates by the single-use bootstrap token in its body
                // (tenant-exempt) and answers 404 when the hub has no
                // bootstrap state configured.
                .route(
                    "/auth/bootstrap-token/redeem",
                    post(handlers::bootstrap_token::redeem),
                )
                // SDS5: the WebUI's one-time login exchange. Only redeems a
                // code minted over the control socket (`ah webui --open`);
                // nothing on HTTP mints one.
                .route("/auth/ui-login", get(crate::data_auth::ui_login))
                // Self-Hosted-Fleet §3.9 (step 2a): the WebUI password sign-in.
                // It authenticates its own caller, so it is tenant-exempt.
                .route(
                    "/auth/password/session",
                    post(crate::webui_password::password_session),
                )
                // SETPW-AREQ2: the owner sets the WebUI password over the admin
                // API (`ah server set-password --server`). Not tenant-exempt.
                .route(
                    "/auth/webui-password",
                    axum::routing::put(crate::webui_password::set_password),
                )
                // Self-Hosted-Fleet §3.9 (step 2b): the passkey sign-in. The sign-in
                // routes authenticate their own caller; enrolment needs a WebUI session.
                .route(
                    "/auth/webui/sign-in",
                    get(crate::webui_passkey::sign_in_methods),
                )
                // WSIGN-AREQ3 and WSIGN-AREQ6: the browser's own session, its
                // sign-out, and the sign-in counters. Not tenant-exempt: on a hub
                // with REST authentication they need the session or a credential.
                .route("/auth/webui/session", get(crate::webui_session::session))
                .route("/auth/webui/sign-out", post(crate::webui_session::sign_out))
                .route(
                    "/auth/webui/sign-in/stats",
                    get(crate::webui_session::sign_in_stats),
                )
                .route(
                    "/auth/passkey/sign-in/options",
                    post(crate::webui_passkey::sign_in_options),
                )
                .route(
                    "/auth/passkey/sign-in/session",
                    post(crate::webui_passkey::sign_in),
                )
                .route(
                    "/auth/passkey/registration/options",
                    post(crate::webui_passkey::registration_options),
                )
                .route(
                    "/auth/passkey/registration",
                    post(crate::webui_passkey::registration),
                )
                // SDS6: step-up and the data-source audit view. Human-UI-only
                // (`crate::data_auth::is_human_ui_route`): the data-auth layer
                // admits a GUI token or the WebUI cookie and nothing else.
                .route(
                    "/auth/step-up",
                    get(crate::data_access::handlers::step_up_status)
                        .post(crate::data_access::handlers::step_up)
                        .delete(crate::data_access::handlers::end_step_up),
                )
                .route(
                    "/auth/step-up/passphrase",
                    put(crate::data_access::handlers::set_passphrase)
                        .delete(crate::data_access::handlers::clear_passphrase),
                )
                .route(
                    "/auth/step-up/passkey/challenge",
                    post(crate::data_access::handlers::passkey_challenge),
                )
                .route(
                    "/auth/step-up/passkey",
                    post(crate::data_access::handlers::register_passkey),
                )
                // SDS27: audit a revealed value copied to the clipboard and arm
                // a clear-after-timeout. Human-UI-only and under the step-up
                // path, so it needs a live grant and is reachable only by a
                // signed-in UI.
                .route(
                    "/auth/step-up/clipboard-copy",
                    post(crate::data_access::handlers::clipboard_copy),
                )
                .route(
                    "/audit/data-sources",
                    get(crate::data_access::handlers::list_audit),
                )
                // SDS10: answering an endpoint's dynamic operations. Human-UI-only
                // (`crate::data_auth::is_human_ui_route`), so a session cannot
                // approve its own request.
                .route(
                    "/sessions/:id/endpoint-approvals",
                    get(handlers::endpoint_approvals::list_endpoint_approvals),
                )
                .route(
                    "/sessions/:id/endpoint-approvals/:rid/decision",
                    post(handlers::endpoint_approvals::resolve_endpoint_approval),
                )
        } else {
            api_routes
        };

        // Dev-only mock-push endpoint.  Mounted only when the
        // `test-mocks` Cargo feature is enabled.  The runtime guard
        // inside the handler returns 404 if the active platform-bot
        // client is not a MockTelegramApiClient.  M6: route renamed
        // from `__test/telegram/push` to `__test/chat/push`.
        #[cfg(feature = "test-mocks")]
        let api_routes =
            api_routes.route("/__test/chat/push", post(handlers::chat_test::push_update));

        // Onboarding routes (separate from /api/v1 namespace)
        let onboard_routes = Router::new()
            .route("/onboard/status", get(handlers::onboard::get_status))
            // Fleet-Connect M6: the two onboarding decisions, for the GUI.
            .route("/onboard/sign-in", post(handlers::onboard::sign_in))
            .route(
                "/onboard/sign-in/status",
                get(handlers::onboard::sign_in_status),
            )
            .route("/onboard/modes", post(handlers::onboard::set_mode))
            .route(
                "/onboard/system-setup",
                post(handlers::onboard::system_setup),
            )
            .route(
                "/onboard/select-tools",
                post(handlers::onboard::select_tools),
            )
            .route(
                "/onboard/import-credentials",
                post(handlers::onboard::import_credentials),
            )
            .route(
                "/onboard/reauth-provider",
                post(handlers::onboard::reauth_provider),
            )
            .route(
                "/onboard/browser-profiles",
                get(handlers::onboard::get_browser_profiles),
            )
            .route(
                "/onboard/migrate-cookies",
                post(handlers::onboard::migrate_cookies),
            )
            .route("/onboard/complete", post(handlers::onboard::complete))
            .route(
                "/onboard/enable-fskit",
                post(handlers::onboard::enable_fskit),
            );

        // OpenAPI routes
        let openapi_routes = Router::new()
            .route("/openapi.json", get(handlers::openapi::openapi_spec))
            .route("/docs/", get(handlers::openapi::swagger_ui));

        // Matrix-Channel M3 — appservice transactions endpoint.  Sits
        // at the bare `/_matrix/app/v1/transactions/:txn_id` path so
        // it matches the URL the homeserver POSTs to.  Bare path; not
        // nested under `/api/v1`.
        let matrix_appservice_routes = Router::new()
            .route(
                "/_matrix/app/v1/transactions/:txn_id",
                axum::routing::put(handlers::matrix_oauth::appservice_transaction),
            )
            .with_state(state.clone());

        // Session-Sharing M6 — the stable permalink route `/s/<session_id>`.
        // Lives outside `/api/v1` (and its tenant middleware): the `st` capability
        // token is the authorization, and the owning tenant is resolved from the
        // grant, so an anonymous grantee can open it. It reuses the M4 viewer SSE
        // path (live while running, recording replay after end).
        let permalink_routes: Router<AppState> = Router::new()
            .route("/s/:session_id", get(handlers::sharing::stream_permalink))
            .with_state(state.clone());

        // Combine all routes
        let mut router = Router::new()
            // Public Telemetry Badges M4: the SVG badge sits outside `/api`
            // (`handlers::badges`; tenant-exempt, it needs no credential).
            .route(
                "/badges/users/:handle/telemetry.svg",
                get(handlers::badges::get_badge_svg),
            )
            .nest("/api/v1", api_routes)
            .nest("/api", onboard_routes)
            .merge(matrix_appservice_routes)
            .merge(permalink_routes)
            .nest("/", openapi_routes);

        // `GET /metrics`: this server's `ah_build_info` series, on a server
        // that names its component (the per-user daemon;
        // `ServerConfig::build_info_component`). A hub serves its metrics on
        // the separate `--metrics-listen` listener instead.
        if let Some(component) = config.build_info_component {
            router = router.route(
                "/metrics",
                get(move || async move { handlers::health::build_info_metrics(component) }),
            );
        }

        // Notification-Routing A.1: prepare the sub-router; it is merged
        // into the main router after `with_state(state)` below (it is
        // fully-stated, `Router<()>`, and axum's `nest` requires identical
        // state types) and before the middleware stack is applied, so its
        // routes take the same data-auth, tenant, rate-limit and SDK layers
        // as every other route. See `crate::notification_routes`.
        let nr_router_opt = crate::notification_routes::build_nested_router(&state);

        // Add mock control routes if available (E2E testing)
        if let Some(mock_state) = &state.mock_control_state {
            let mock_router = crate::mock_control::mock_control_router();
            router = router.merge(mock_router.with_state(mock_state.clone()));
            // The account limits seeding and WebUI sign-in routes need the
            // application state (the real store and UI auth), so they stay
            // `Router<AppState>` and take it below (AL5).
            router = router.merge(crate::mock_account_limits::mock_account_limits_router());
            // The spend ledger seeding route (Spend-Circuit-Breakers M5)
            // writes the mock's real ledger, so it takes the state too.
            router = router.merge(crate::mock_spend_ledger::mock_spend_ledger_router());
            router = router.layer(axum::middleware::from_fn_with_state(
                mock_state.clone(),
                crate::mock_control::mock_expectation_middleware,
            ));
        }

        // Add the IN-MEMORY platform readiness harness ONLY on the OSS / readiness
        // fixtures path (`platform.enabled && local_identity_fixtures_enabled`).
        // The REAL-HOSTED surface does NOT mount these in-memory handlers — it
        // serves the DB-backed `platform_router` from `hosted_cell` (merged after
        // `with_state` below). Keeping the two surfaces split on the existing
        // runtime flag means no Cargo feature is needed and the
        // `hosted_readiness.rs` fixtures suite (SQLite) stays green.
        if config.platform.enabled && config.platform.local_identity_fixtures_enabled {
            let platform_router: Router<AppState> = Router::new()
                .route(
                    "/",
                    get(handlers::hosted_platform::browser_entrypoint_redirect),
                )
                .route(
                    "/api/v1/auth/signup",
                    post(handlers::hosted_platform::signup),
                )
                .route(
                    "/api/v1/auth/signin",
                    post(handlers::hosted_platform::signin),
                )
                .route(
                    "/api/v1/auth/logout",
                    post(handlers::hosted_platform::logout),
                )
                .route(
                    "/api/v1/user/me",
                    get(handlers::hosted_platform::current_user),
                )
                .route(
                    "/api/v1/auth/oauth/github",
                    post(handlers::hosted_platform::github_oauth_start),
                )
                .route(
                    "/api/v1/auth/oauth/github/callback",
                    get(handlers::hosted_platform::github_oauth_callback),
                )
                .route(
                    "/api/v1/auth/sso/:provider/oidc/start",
                    post(handlers::hosted_platform::enterprise_oidc_start),
                )
                .route(
                    "/api/v1/auth/sso/:provider/oidc/callback",
                    get(handlers::hosted_platform::enterprise_oidc_callback),
                )
                .route(
                    "/api/v1/auth/sso/:provider/saml/start",
                    post(handlers::hosted_platform::enterprise_saml_start),
                )
                .route(
                    "/api/v1/auth/sso/:provider/saml/acs",
                    post(handlers::hosted_platform::enterprise_saml_acs),
                )
                .route(
                    "/api/v1/auth/passkeys/registration/options",
                    post(handlers::hosted_platform::passkey_registration_options),
                )
                .route(
                    "/api/v1/auth/passkeys/registration/verify",
                    post(handlers::hosted_platform::passkey_registration_verify),
                )
                .route(
                    "/api/v1/auth/passkeys/authentication/options",
                    post(handlers::hosted_platform::passkey_authentication_options),
                )
                .route(
                    "/api/v1/auth/passkeys/authentication/verify",
                    post(handlers::hosted_platform::passkey_authentication_verify),
                )
                .route(
                    "/api/v1/auth/2fa/challenge",
                    post(handlers::hosted_platform::two_factor_challenge),
                )
                .route(
                    "/api/v1/auth/2fa/verify",
                    post(handlers::hosted_platform::two_factor_verify),
                )
                .route(
                    "/api/v1/auth/2fa/totp/enroll",
                    post(handlers::hosted_platform::totp_enroll),
                )
                .route(
                    "/api/v1/auth/2fa/totp/verify",
                    post(handlers::hosted_platform::totp_verify),
                )
                // M15: generic social providers (GitHub, Google, Apple, Microsoft,
                // GitLab) with account-linking.
                .route(
                    "/api/v1/auth/social/:provider/start",
                    post(handlers::hosted_platform::social_oauth_start),
                )
                .route(
                    "/api/v1/auth/social/:provider/callback",
                    post(handlers::hosted_platform::social_oauth_callback),
                )
                // M15: real WebAuthn (ES256) registration + authentication +
                // passkey-as-second-factor.
                .route(
                    "/api/v1/auth/webauthn/registration/options",
                    post(handlers::hosted_platform::webauthn_registration_options),
                )
                .route(
                    "/api/v1/auth/webauthn/registration/verify",
                    post(handlers::hosted_platform::webauthn_registration_verify),
                )
                .route(
                    "/api/v1/auth/webauthn/authentication/options",
                    post(handlers::hosted_platform::webauthn_authentication_options),
                )
                .route(
                    "/api/v1/auth/webauthn/authentication/verify",
                    post(handlers::hosted_platform::webauthn_authentication_verify),
                )
                .route(
                    "/api/v1/auth/webauthn/2fa/options",
                    post(handlers::hosted_platform::webauthn_second_factor_options),
                )
                .route(
                    "/api/v1/auth/webauthn/2fa/verify",
                    post(handlers::hosted_platform::webauthn_second_factor_verify),
                )
                // M15: real RFC 6238 authenticator-app TOTP + single-use recovery.
                .route(
                    "/api/v1/auth/2fa/totp-app/enroll",
                    post(handlers::hosted_platform::totp_app_enroll),
                )
                .route(
                    "/api/v1/auth/2fa/totp-app/verify",
                    post(handlers::hosted_platform::totp_app_verify),
                )
                .route(
                    "/api/v1/auth/2fa/totp-app/disable",
                    post(handlers::hosted_platform::totp_app_disable),
                )
                .route(
                    "/api/v1/auth/2fa/recovery/consume",
                    post(handlers::hosted_platform::totp_recovery_consume),
                )
                .route(
                    "/api/v1/auth/2fa/recovery/rotate",
                    post(handlers::hosted_platform::totp_recovery_rotate),
                )
                // M15: signed return-target resolution + refresh families +
                // privilege-change session rotation.
                .route(
                    "/api/v1/auth/return-target/resolve",
                    post(handlers::hosted_platform::resolve_return_target),
                )
                .route(
                    "/api/v1/auth/refresh/issue",
                    post(handlers::hosted_platform::refresh_issue),
                )
                .route(
                    "/api/v1/auth/refresh/rotate",
                    post(handlers::hosted_platform::refresh_rotate),
                )
                .route(
                    "/api/v1/auth/session/rotate",
                    post(handlers::hosted_platform::session_rotate),
                )
                .route(
                    "/api/v1/auth/2fa/requirement",
                    post(handlers::hosted_platform::two_factor_requirement),
                )
                .route("/api/v1/orgs", post(handlers::hosted_platform::create_org))
                .route(
                    "/api/v1/orgs/:org_id",
                    get(handlers::hosted_platform::get_org),
                );
            router = router.merge(platform_router);
        }

        let webui_state = state.clone();
        let novnc_state = state.clone();
        let mut app = router.with_state(state);

        // Notification-Routing A.1: merge the fully-stated sub-router onto
        // the collapsed app, BEFORE the middleware stack: merged after it,
        // its routes took none of the outer layers (no data-auth refusal of
        // a session token, no SDK route allowlist on the session listener,
        // no rate limit), only a tenant layer of their own.
        if let Some(nr_router) = nr_router_opt {
            app = app.merge(nr_router);
        }
        (app, webui_state, novnc_state)
    }

    /// Report every REST request to `observer`, from its arrival until its
    /// response body has been sent or dropped.
    ///
    /// The per-user daemon's idle timer uses this: REST traffic never touches
    /// its IPC sockets, so without it a daemon serving only REST clients would
    /// look idle (Auto-Daemonization.md §_Activity and idle shutdown_). The
    /// layer wraps the whole application, the WebUI assets included.
    pub fn with_request_activity(
        mut self,
        observer: std::sync::Arc<dyn crate::request_activity::RequestActivityObserver>,
    ) -> Self {
        self.app = self.app.layer(axum::middleware::from_fn_with_state(
            observer,
            crate::request_activity::observe_request,
        ));
        self
    }

    /// Bind the server to its configured address without starting to serve requests.
    ///
    /// This allows callers to discover the actual bound address before the server
    /// starts accepting connections. This is particularly useful when binding to
    /// port 0 for dynamic port allocation.
    ///
    /// SDS5: a server whose executor launches sessions also serves its
    /// token-only session listener ([`crate::data_auth::SessionListenerSlot`]),
    /// the loopback port it bound with its dependencies and told those
    /// sessions.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let config = ServerConfig {
    ///     bind_addr: "127.0.0.1:0".parse().unwrap(),
    ///     ..Default::default()
    /// };
    /// let server = Server::new(config).await?;
    /// let bound = server.bind().await?;
    ///
    /// let actual_addr = bound.local_addr();
    /// println!("Server will listen on {}", actual_addr);
    ///
    /// bound.serve().await?;
    /// ```
    pub fn bind(self) -> ServerFuture<BoundServer> {
        Box::pin(self.bind_unboxed())
    }

    async fn bind_unboxed(mut self) -> ServerResult<BoundServer> {
        let addr = self.config.bind_addr;
        info!("Binding server to {}", addr);

        let listener = match TcpListener::bind(addr).await {
            Ok(listener) => listener,
            Err(error) => {
                let hosted_cell = self.hosted_cell.take();
                let product_pools = self.stop_product_tasks_and_pools();
                return Err(shutdown_hosted_cell_after_failure(
                    hosted_cell,
                    Some(product_pools),
                    "REST listener bind",
                    error.into(),
                )
                .await);
            }
        };
        let actual_addr = match listener.local_addr() {
            Ok(actual_addr) => actual_addr,
            Err(error) => {
                let hosted_cell = self.hosted_cell.take();
                let product_pools = self.stop_product_tasks_and_pools();
                return Err(shutdown_hosted_cell_after_failure(
                    hosted_cell,
                    Some(product_pools),
                    "REST listener address inspection",
                    error.into(),
                )
                .await);
            }
        };

        if addr.port() == 0 {
            info!(
                "Server bound to dynamically assigned address: {}",
                actual_addr
            );
        }

        self.finish_bind(listener).await
    }

    /// Attach a listener that the caller has already bound.
    ///
    /// This preserves atomic dynamic-port allocation when a lifecycle owner
    /// must discover the concrete address before constructing the server. The
    /// configured address must exactly match the listener so security and URL
    /// derivation never describe a different interface than the one served.
    pub fn bind_with_listener(self, listener: TcpListener) -> ServerFuture<BoundServer> {
        Box::pin(self.bind_with_listener_unboxed(listener))
    }

    async fn bind_with_listener_unboxed(
        mut self,
        listener: TcpListener,
    ) -> ServerResult<BoundServer> {
        let configured_addr = self.config.bind_addr;
        let actual_addr = match listener.local_addr() {
            Ok(actual_addr) => actual_addr,
            Err(error) => {
                let hosted_cell = self.hosted_cell.take();
                let product_pools = self.stop_product_tasks_and_pools();
                return Err(shutdown_hosted_cell_after_failure(
                    hosted_cell,
                    Some(product_pools),
                    "pre-bound listener address inspection",
                    error.into(),
                )
                .await);
            }
        };
        if actual_addr != configured_addr {
            let primary = ServerError::Internal(format!(
                "pre-bound listener address {actual_addr} does not match configured server address {configured_addr}"
            ));
            let hosted_cell = self.hosted_cell.take();
            let product_pools = self.stop_product_tasks_and_pools();
            return Err(shutdown_hosted_cell_after_failure(
                hosted_cell,
                Some(product_pools),
                "pre-bound listener validation",
                primary,
            )
            .await);
        }

        info!("Using pre-bound server listener on {actual_addr}");
        self.finish_bind(listener).await
    }

    async fn finish_bind(mut self, listener: TcpListener) -> ServerResult<BoundServer> {
        // The rule of `auth::bind_policy` on the address the listener really
        // has, whoever bound it, before anything is served on it. The binaries
        // apply it to the address they are asked for too, before they bind.
        let allowed = listener.local_addr().map_err(ServerError::from).and_then(|bound| {
            crate::auth::bind_policy::refuse_unauthenticated_non_loopback(
                "REST server",
                bound.ip(),
                crate::auth::listener_auth::rest_requests_must_authenticate(&self.config),
                "configure a credential (none counts with [platform] \
                 local_identity_fixtures_enabled), or bind REST to 127.0.0.1/::1",
            )
            .map_err(|refusal| ServerError::Internal(refusal.to_string()))
        });
        if let Err(primary) = allowed {
            let hosted_cell = self.hosted_cell.take();
            let product_pools = self.stop_product_tasks_and_pools();
            return Err(shutdown_hosted_cell_after_failure(
                hosted_cell,
                Some(product_pools),
                "REST listener address check",
                primary,
            )
            .await);
        }

        // SDS5: the session listener the server bound with its dependencies,
        // whose address its executor already tells the sessions it launches,
        // is served from here on with the main listener. An embedder that
        // serves its own (`ah daemon`) named it in the configuration, so the
        // server bound none and there is nothing to take.
        let session_listener_slot = self.pending_state.session_listener.clone();
        let session_listener = match session_listener_slot.take_own() {
            Some(own) => match TcpListener::from_std(own) {
                Ok(own) => Some(own),
                Err(error) => {
                    let hosted_cell = self.hosted_cell.take();
                    let product_pools = self.stop_product_tasks_and_pools();
                    return Err(shutdown_hosted_cell_after_failure(
                        hosted_cell,
                        Some(product_pools),
                        "session listener registration",
                        error.into(),
                    )
                    .await);
                }
            },
            None => None,
        };

        // Start the M3 supervisor after binding so per-bot workers come
        // up with a live REST server (any future webhook reverse-path
        // can dial back into the just-bound socket).
        //
        // Its start scans the channels table. Everywhere but a real-hosted
        // deployment it runs beside `serve` instead of before it: the
        // daemon publishes its PID file without waiting for `serve`, and
        // while that query waited on a busy database (a daemon recorded
        // under a tracer) the REST port accepted connections and answered
        // none, not even `GET /api/v1/healthz`, which reads no database. A
        // start failure there only disables the chat dispatcher, as it did.
        // A real-hosted deployment refuses to start without its workers, so
        // it still awaits the scan here.
        if !is_real_hosted(&self.config) {
            let config = self.config.clone();
            let state = self.pending_state.clone();
            let handler = self.pending_handler.clone();
            let starting = tokio::spawn(async move {
                // Never `Err` off real-hosted: a failure is logged, `None`.
                let supervisor =
                    start_bot_supervisor_from_state(&config, &state, handler).await.ok().flatten();
                // Held until `serve` ends and aborts this task, which drops
                // the handle and with it every per-bot worker.
                let _supervisor = supervisor;
                std::future::pending::<()>().await;
            });
            return self.finish_bind_with_supervisor(
                listener,
                session_listener,
                session_listener_slot,
                BotSupervisorGuard::Starting {
                    _task: crate::channel_inbound::AbortOnDrop(starting),
                },
            );
        }
        let bot_supervisor = match start_bot_supervisor_from_state(
            &self.config,
            &self.pending_state,
            self.pending_handler.clone(),
        )
        .await
        {
            Ok(supervisor) => BotSupervisorGuard::Started {
                _handle: supervisor,
            },
            Err(primary) => {
                let hosted_cell = self.hosted_cell.take();
                let product_pools = self.stop_product_tasks_and_pools();
                return Err(shutdown_hosted_cell_after_failure(
                    hosted_cell,
                    Some(product_pools),
                    "bot supervisor startup",
                    primary,
                )
                .await);
            }
        };
        self.finish_bind_with_supervisor(
            listener,
            session_listener,
            session_listener_slot,
            bot_supervisor,
        )
    }

    /// The rest of [`Self::finish_bind`], once the bot supervisor is started
    /// or starting.
    fn finish_bind_with_supervisor(
        mut self,
        listener: TcpListener,
        session_listener: Option<TcpListener>,
        session_listener_slot: crate::data_auth::SessionListenerSlot,
        bot_supervisor: BotSupervisorGuard,
    ) -> ServerResult<BoundServer> {
        // Feedback delivery recovery: deliver the feedback requests a stopped
        // server committed but never delivered on their origin channel, and
        // settle the deliveries it was interrupted making
        // (`specs/Communication-Channels.md` § "Delivery survives a
        // restart"). Started after binding so links are minted against the
        // bound port when no public base URL is configured.
        //
        // It runs on every deployment, real-hosted included. It enumerates
        // requests across tenants on the background-worker pool and acts on
        // each through a store scoped to the request's organization
        // (`FeedbackDeliveryContext::feedback_store`). On a
        // real-hosted deployment that pool logs in as the session delivery
        // worker, whose authority on `feedback_requests` is the SELECT+UPDATE
        // `ah_session_delivery_worker` policy `ah-migrate` converges for
        // post-acknowledgement finalization (and that dependency construction
        // asserts exactly, `validate_real_hosted_session_delivery_posture`);
        // it builds the tenant's channel router through the
        // channel relations it inherits from the platform worker, as the
        // hand-off feedback relay on the same pool does. The sweep needs
        // nothing beyond that: listing is a SELECT, and the claim and the
        // outcome are UPDATEs of rows it never creates or deletes.
        {
            let bound_port = listener.local_addr().ok().map(|addr| addr.port());
            let recovery = crate::feedback_channels::spawn_delivery_recovery(
                crate::feedback_channels::FeedbackDeliveryContext::new(
                    std::sync::Arc::clone(&self.pending_state.background_db),
                    std::sync::Arc::clone(&self.pending_state.background_channel_store),
                    &self.config,
                    bound_port,
                ),
                self.pending_state.background_db.pool().clone(),
            );
            self.dependency_tasks.push(
                task_names::FEEDBACK_DELIVERY_RECOVERY,
                recovery.abort_handle(),
            );
        }

        let scheduled_tasks_shutdown_tx = self.pending_state.scheduled_tasks_shutdown_tx.clone();
        let branch_maintenance_shutdown_tx =
            self.pending_state.branch_maintenance_shutdown_tx.clone();
        let product_pools = ProductPools::of(&self.pending_state);
        // HHP-M1: the pools' occupancy, sampled at each scrape.
        crate::perf::register_database_pools(
            &self.pending_state.db,
            &self.pending_state.background_db,
        );
        Ok(BoundServer {
            listener,
            session_listener,
            session_listener_slot,
            tls: None,
            session_tokens: std::sync::Arc::clone(&self.pending_state.sdk_tokens),
            app: self.app,
            acp_gateway: self.acp_gateway,
            bot_supervisor,
            scheduled_tasks_shutdown_tx,
            branch_maintenance_shutdown_tx,
            plugin_host_supervisor: self.plugin_host_supervisor,
            dependency_tasks: self.dependency_tasks,
            hosted_cell: self.hosted_cell,
            product_pools,
            metrics_listen: self.config.metrics_listen,
        })
    }

    fn stop_product_tasks_and_pools(&mut self) -> ProductPools {
        shutdown_scheduled_tasks_runner_from_state(&self.pending_state);
        shutdown_branch_maintenance_worker_from_state(&self.pending_state);
        drop(std::mem::take(&mut self.dependency_tasks));
        ProductPools::of(&self.pending_state)
    }

    /// Run the server (convenience method that calls `bind()` then `serve()`).
    ///
    /// For more control over the startup sequence (e.g., to discover the actual
    /// bound port before serving), use [`bind()`](Self::bind) followed by
    /// [`BoundServer::serve()`].
    pub async fn run(self) -> ServerResult<()> {
        self.bind().await?.serve().await
    }

    /// Address of the ACP gateway when it is enabled and bound.
    pub fn acp_bind_addr(&self) -> Option<std::net::SocketAddr> {
        self.acp_gateway.as_ref().and_then(|gateway| gateway.handle().map(|h| h.addr()))
    }

    /// Get the bind address
    pub fn addr(&self) -> SocketAddr {
        self.config.bind_addr
    }

    /// Signal the background Scheduled-Tasks
    /// [`ah_scheduled_tasks_runtime::Runner`] to shut down gracefully.
    /// Idempotent: a second call after the sender was already taken
    /// is a no-op so SIGTERM + ctrl-C paths can both invoke this.
    ///
    /// This is the S.4 follow-on wire-in: previously
    /// [`Self::with_state`] dropped the Runner's `shutdown_tx`
    /// immediately, leaving the Runner alive until tokio aborted it
    /// on runtime tear-down.  Now production deployments that need a
    /// clean SIGTERM-driven shutdown call this method from their
    /// signal handler and the Runner's `run()` future resolves
    /// `Ok(())` shortly after.
    pub fn shutdown_scheduled_tasks_runner(&self) {
        shutdown_scheduled_tasks_runner_from_state(&self.pending_state);
    }

    /// Signal the tracked-ref branch-maintenance worker to shut down.
    pub fn shutdown_branch_maintenance_worker(&self) {
        shutdown_branch_maintenance_worker_from_state(&self.pending_state);
    }

    /// The server's workspace catalog events (WA1). An in-process consumer of
    /// workspace deletions — the retirement of state keyed by a workspace —
    /// subscribes here; see [`crate::workspace_events`].
    pub fn workspace_events(&self) -> std::sync::Arc<crate::workspace_events::WorkspaceEvents> {
        self.pending_state.workspace_events.clone()
    }

    /// The instance's side-effect counters (task creation, clones, process
    /// starts, credential release, subscriptions); see
    /// [`crate::side_effects`].
    pub fn side_effects(&self) -> std::sync::Arc<crate::side_effects::SideEffectCounters> {
        self.pending_state.side_effects.clone()
    }

    /// The pool the instance's badge stores run on
    /// ([`crate::state::AppState::badge_store_pool`]): on the real-hosted
    /// plane, the badge service's own pool.
    pub fn badge_store_pool(&self) -> sqlx::AnyPool {
        self.pending_state.badge_store_pool().clone()
    }

    /// Write the badge ledger for `session_id`'s attribution `events`
    /// received in `org_id`'s tenant context, as the recording routes do at
    /// ingest ([`crate::telemetry_badges::record_session_attribution`]): the
    /// owner is read through the instance's request database and the ledger
    /// written on [`Self::badge_store_pool`].
    pub async fn record_session_badge_attribution(
        &self,
        org_id: &str,
        session_id: &str,
        events: &[ah_rest_api_contract::SessionEvent],
    ) -> anyhow::Result<crate::telemetry_badges::BadgeIngestOutcome> {
        crate::telemetry_badges::record_session_attribution(
            crate::telemetry_badges::BadgeIngest::of(&self.pending_state),
            org_id,
            session_id,
            events,
        )
        .await
    }

    /// A reader of the included-organizations list of the badge settings
    /// on this instance ([`BadgeOrgInclusionsReader`]), which keeps working
    /// after the server is bound and serving.
    pub fn badge_org_inclusions_reader(&self) -> BadgeOrgInclusionsReader {
        BadgeOrgInclusionsReader {
            state: self.pending_state.clone(),
        }
    }
}

/// Reads the included-organizations list of a user's badge settings exactly
/// as `GET /api/v1/user/telemetry-badge-config` answers it
/// ([`crate::telemetry_badges::badge_org_inclusions_on`]), without a signed-in
/// request: on the real-hosted plane the owner's badge projection and ledger
/// organizations, a former membership marked as such. It holds a clone of the
/// server's state, so it outlives [`Server::bind`].
#[derive(Clone)]
pub struct BadgeOrgInclusionsReader {
    state: AppState,
}

impl BadgeOrgInclusionsReader {
    /// The list of `user_id`'s badge settings.
    pub async fn read(
        &self,
        user_id: &str,
    ) -> anyhow::Result<Vec<ah_domain_types::telemetry_badge::BadgeOrgInclusion>> {
        let owner = crate::telemetry_badges::BadgeOwner::for_user(
            self.state.config.deployment_mode,
            user_id,
        );
        crate::telemetry_badges::badge_org_inclusions_on(
            crate::telemetry_badges::BadgeService::of(&self.state),
            &owner,
        )
        .await
    }
}

/// Build the front-door policy used by the real unified hosted server.
///
/// Keeping this as a pure function makes the production wiring directly
/// regression-testable, including the distinct edge-to-origin host allowlist.
fn hosted_front_door_config(config: &ServerConfig) -> ah_platform_api::front_door::FrontDoorConfig {
    let jwt_secret = config.jwt_secret.clone().unwrap_or_default();
    let signing_key = ah_platform_api::front_door::derive_signing_key(jwt_secret.as_bytes());
    let canonical_origin = config
        .platform
        .canonical_origin
        .clone()
        .unwrap_or_else(|| ah_platform_api::front_door::DEFAULT_CANONICAL_ORIGIN.to_string());
    let mut front_door =
        ah_platform_api::front_door::FrontDoorConfig::production(canonical_origin, signing_key)
            .with_origin_ingress_hosts(config.platform.front_door_origin_hosts.iter().cloned());
    if let Some(root) = &config.platform.marketing_root {
        front_door = front_door.with_marketing_root(root.clone());
    }
    front_door
}

/// Helper used by both [`Server::shutdown_scheduled_tasks_runner`]
/// and [`BoundServer::shutdown_scheduled_tasks_runner`] to send `()`
/// on the stored shutdown channel, idempotently.  Pulled out so the
/// two surfaces share the same `take + send` semantics.
fn shutdown_scheduled_tasks_runner_from_state(state: &AppState) {
    let sender = state.scheduled_tasks_shutdown_tx.lock().unwrap().take();
    if let Some(tx) = sender {
        // The receiver may have already been dropped (the Runner exited
        // for another reason — error path, etc.) in which case `send`
        // returns Err; that's a successful no-op for our purposes.
        let _ = tx.send(());
    }
}

fn configured_branch_maintenance_refs(
    state: &AppState,
) -> Vec<ah_config_types::starting_point::TrackedRefConfig> {
    state
        .config
        .starting_point
        .as_ref()
        .and_then(|starting_point| starting_point.tracked_refs.clone())
        .unwrap_or_default()
}

fn start_branch_maintenance_worker_from_state(
    state: &mut AppState,
) -> Option<tokio::task::AbortHandle> {
    let tracked_refs = configured_branch_maintenance_refs(state);
    state.branch_maintenance_tracked_refs = std::sync::Arc::new(tracked_refs.clone());
    if tracked_refs.is_empty() {
        return None;
    }

    let Some(service) = state.branch_maintenance_service.as_ref() else {
        warn!(
            configured_refs = tracked_refs.len(),
            "branch maintenance configured but no BranchMaintenanceService is available"
        );
        return None;
    };

    let worker = ah_starting_point::branch_maintenance::BranchMaintenanceWorker::new(
        (**service).clone(),
        tracked_refs,
    );
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    *state.branch_maintenance_shutdown_tx.lock().unwrap() = Some(shutdown_tx);
    let task = tokio::spawn(async move {
        worker.run_until_shutdown(shutdown_rx).await;
    });
    Some(task.abort_handle())
}

fn shutdown_branch_maintenance_worker_from_state(state: &AppState) {
    let sender = state.branch_maintenance_shutdown_tx.lock().unwrap().take();
    if let Some(tx) = sender {
        let _ = tx.send(true);
    }
}

/// The database pools a server opens for its product: the request pool, the
/// background worker pool and, on the real-hosted plane, the badge service's
/// own pool (`AppState::badge_service_pool`). Shutdown closes every one, so no
/// backend of a restricted login outlives the server, whoever still holds a
/// clone of the state.
struct ProductPools {
    request: sqlx::AnyPool,
    worker: sqlx::AnyPool,
    badge_service: Option<sqlx::AnyPool>,
}

impl ProductPools {
    fn of(state: &AppState) -> Self {
        Self {
            request: state.db.pool().clone(),
            worker: state.background_db.pool().clone(),
            badge_service: state.badge_service_pool.clone(),
        }
    }

    async fn close(self) {
        let close_badge_service = async {
            if let Some(badge_service) = &self.badge_service {
                badge_service.close().await;
            }
        };
        tokio::join!(
            self.request.close(),
            self.worker.close(),
            close_badge_service
        );
    }
}

/// Preserve the primary startup error while deterministically releasing a cell
/// that was already composed before a later server step failed.
async fn shutdown_hosted_cell_after_failure(
    hosted_cell: Option<ah_platform_api::hosted_cell::HostedCell>,
    product_pools: Option<ProductPools>,
    operation: &'static str,
    primary: ServerError,
) -> ServerError {
    let close_product_pools = async {
        if let Some(product_pools) = product_pools {
            product_pools.close().await;
        }
    };
    let close_hosted_cell = async {
        match hosted_cell {
            Some(hosted_cell) => hosted_cell.shutdown().await,
            None => Ok(()),
        }
    };
    let (_, shutdown) = tokio::join!(close_product_pools, close_hosted_cell);
    match shutdown {
        Ok(()) => primary,
        Err(shutdown) => ServerError::Internal(format!(
            "{operation} failed: {primary}; additionally, hosted cell shutdown failed: {shutdown}"
        )),
    }
}

/// Resolve when the process receives SIGINT or, on Unix, SIGTERM.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "failed to install SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("shutdown signal received");
}

/// Liveness endpoint for the REAL-HOSTED surface. Returns `200 OK` once the
/// process is up and serving (which, by construction, means the forced-RLS hosted
/// serving cell's boot assertion passed). Dependency-free (it does not touch the
/// DB) so a transient DB blip never fails an L4 ingress liveness check, and the
/// front-door layer treats `/healthz` as public so the probe is never bounced.
async fn real_hosted_healthz() -> &'static str {
    "{\"status\":\"ok\"}"
}

/// Boot the SHARED forced-RLS hosted serving cell for the REAL-HOSTED surface and
/// return it for merging into the assembled app.
///
/// This delegates the ENTIRE prepared forced-RLS boot sequence — the read-only
/// fail-closed catalog assertion, the non-superuser request-role serving pool, the
/// audited maintenance pool, the KEK-backed enterprise-SSO runtime, and the three
/// durable-workflow sweepers — to the single shared path
/// [`ah_platform_api::hosted_boot::boot_prepared_hosted_serving_cell`], the SAME
/// sequence `ah-platform-access-point` runs. The server therefore serves the genuine
/// DB-backed `platform_router` over a request-role pool (so forced-RLS bites),
/// NOT its in-memory readiness harness.
///
/// Every boot error maps to [`ServerError`] so the server FAILS CLOSED — it never
/// finishes constructing (and therefore never binds / serves) on an unsafe or
/// misconfigured database.
///
/// # What is already guaranteed here, and where the DSN comes from
///
/// The provenance is the counter-intuitive part, and the shorter version of this
/// comment cost a plan: it said only "`validate_security_config` already
/// guaranteed a PostgreSQL `database_path`", which sent TPWI M29's bring-up
/// looking for a `postgres://` `database_path` in a TOML file — where it is a
/// REFUSAL. Both halves of that are true of different values, so the
/// distinction is spelled out rather than compressed:
///
/// * The three DSNs arrive ONLY through the serving-only `EnvironmentFile`, as
///   `AH_SERVING_DATABASE_URL`, `AH_WORKER_DATABASE_URL` and
///   `AH_MAINTENANCE_DATABASE_URL`. `crate::config::resolve_real_hosted_database_urls`
///   refuses a PostgreSQL `database_path` **in the configuration file**, refuses
///   any of the three **in TOML**, and has no migration-credential fallback
///   (`config.rs`'s `real_hosted_database_environment_rejects_owner_visibility_before_resolution`
///   and `real_hosted_database_environment_requires_both_restricted_urls` cover
///   every arm).
/// * All three are PostgreSQL — forced-RLS tenant isolation is a PostgreSQL
///   mechanism — and `config.database_path` **equals** `AH_SERVING_DATABASE_URL`.
///   So the RESOLVED `database_path` reaching this function is a PostgreSQL URL,
///   while a CONFIGURED one is a refusal: the serving process may not retain a
///   separate owner/migration DSN.
/// * Exactly-32-byte `AH_ORG_CONTEXT_HMAC_KEY`, SDK-token HMAC key
///   (`crate::sdk_auth::SDK_TOKEN_HMAC_KEY_ENV`) and executor credential key
///   (`ah_local_db::EXECUTOR_CREDENTIAL_KEY_ENV`).
/// * A non-empty JWT secret, at least one issuer and at least one audience.
/// * A 32-byte enterprise-SSO KEK (`SSO_SECRETS_KEK`).
///
/// That is eight guarantees; the superseded sentence named three and left the
/// one that matters most ambiguous. `real_hosted_config_is_accepted` is the
/// positive control for the set.
async fn boot_real_hosted_cell(
    config: &ServerConfig,
) -> ServerResult<ah_platform_api::hosted_cell::HostedCell> {
    use ah_platform_api::hosted_boot::{
        EXECUTOR_ACCRUAL_SWEEP_INTERVAL, EXECUTOR_DRAIN_SWEEP_INTERVAL,
        PreparedHostedServingParams, boot_prepared_hosted_serving_cell,
    };
    use ah_platform_api::third_party::contract::conformance::ApiContractAttestationSource;
    use ah_platform_api::third_party::flags::ThirdPartyFeatureFlagRequest;
    use ah_platform_api::third_party::relay::topology::RelayStoreTopology;

    // The KEK + JWT trust were validated up front; surface a precise error if a
    // caller somehow reached here without them rather than panicking.
    let sso_kek = config.platform.sso_secrets_kek.clone().ok_or_else(|| {
        ServerError::Internal(
            "real-hosted boot reached without a configured SSO KEK (validation invariant violated)"
                .to_string(),
        )
    })?;

    let jwt_config = ah_auth::JwtConfig {
        secret: config.jwt_secret.clone().unwrap_or_default(),
        access_token_ttl_secs: 900,
        refresh_token_ttl_secs: 604_800,
        // The platform auth handlers mint/verify tokens against the FIRST
        // configured trusted issuer/audience (validation guaranteed at least one
        // of each is present and non-empty).
        issuer: config.jwt_issuers.as_ref().and_then(|v| v.first().cloned()),
        audience: config.jwt_audiences.as_ref().and_then(|v| v.first().cloned()),
    };

    let serving_url = config.platform.serving_database_url.clone().ok_or_else(|| {
        ServerError::Internal(
            "real-hosted boot reached without AH_SERVING_DATABASE_URL (validation invariant violated)"
                .to_string(),
        )
    })?;
    let maintenance_url = config
        .platform
        .maintenance_database_url
        .clone()
        .ok_or_else(|| {
            ServerError::Internal(
                "real-hosted boot reached without AH_MAINTENANCE_DATABASE_URL (validation invariant violated)"
                    .to_string(),
            )
        })?;

    // The background-worker login (`ah_session_delivery_worker`, a member of
    // the platform worker role with SET): the platform's organization-deletion
    // sweeper finds open deletion jobs across organizations on it.
    let worker_url = config.platform.worker_database_url.clone().ok_or_else(|| {
        ServerError::Internal(
            "real-hosted boot reached without AH_WORKER_DATABASE_URL (validation invariant violated)"
                .to_string(),
        )
    })?;

    let params = PreparedHostedServingParams {
        serving_url,
        maintenance_url,
        worker_url,
        org_context_hmac_key: config
            .platform
            .org_context_signer
            .as_ref()
            .ok_or_else(|| {
                ServerError::Internal(
                    "real-hosted boot reached without AH_ORG_CONTEXT_HMAC_KEY (validation invariant violated)"
                        .to_string(),
                )
            })?
            .key_bytes()
            .to_vec(),
        jwt_config,
        sso_kek,
        // Production uses `PgNames::production`; the integration test injects a
        // per-run-unique set via the `hosted_pg_names` seam.
        names: config.hosted_pg_names.clone(),
        accrual_interval: EXECUTOR_ACCRUAL_SWEEP_INTERVAL,
        drain_interval: EXECUTOR_DRAIN_SWEEP_INTERVAL,
        billing_client_override: None,
        // TPWI M0 deliverable 4 / M20a deliverable 4: this hosted boot requests
        // NO third-party (BYOS) feature flag. Default-closed is the posture, not
        // an omission -- `boot_prepared_hosted_serving_cell` arms the runtime
        // interlock from this value, so the launch gate runs on this path too.
        // Spelled out rather than defaulted via `..Default::default()` so a field
        // added to the params type cannot silently default this one.
        third_party_flags: ThirdPartyFeatureFlagRequest::none(),
        third_party_harness_dir: None,
        // TPWI M29 unit B5: the M1 gate's other half -- the generated
        // third-party API contract plus a green conformance run. The source is
        // a payload-free selector, so this line declares that the deployment
        // stands behind the contract it was built from and the evidence is
        // produced by running that contract's conformance suite in-process;
        // there is no field here a configuration could use to present a run
        // that never happened. While `third_party_flags` asks for nothing the
        // interlock short-circuits before resolving it, so it costs this boot
        // nothing. Spelled out rather than defaulted, like the fields above.
        third_party_api_contract: ApiContractAttestationSource::MeasuredInProcess,
        // M26, closing M12 residual 3: the deployment topology the relay's three
        // per-process stores are sound under. Spelled out rather than defaulted,
        // because `RelayStoreTopology` has no `Default` — a deployment has to
        // answer, and this access point serves one process.
        relay_store_topology: RelayStoreTopology::SingleReplica,
    };

    boot_prepared_hosted_serving_cell(params).await.map_err(|err| {
        ServerError::Internal(format!(
            "hosted boot: the forced-RLS hosted serving cell refused to boot \
             (tenant isolation is not enforced or configuration is unsafe); \
             refusing to start: {err}"
        ))
    })
}

/// Apply the M0b platform schema + forced-RLS foundation and run the hosted
/// boot assertion on the real hosted-server startup path.
///
/// This is the production wiring for milestone M0d's "Wire the M0b foundation
/// into the REAL hosted-server startup" deliverable.  Called from
/// [`Server::with_state`] (and therefore from [`Server::new`]) on every server
/// boot.  It is a no-op unless the deployment is BOTH multi-tenant (hosted) AND
/// backed by PostgreSQL:
///
///   * Single-user / SQLite (the OSS local-node path) returns `Ok(())`
///     immediately — Row-Level Security is a PostgreSQL-only mechanism and the
///     local node serves a single tenant, so the hosted boot assertion does not
///     apply.
///
/// On a hosted PostgreSQL deployment it:
///
///   1. runs [`ah_platform_api::schema::run_migrations`] against the server's
///      live pool, which on PostgreSQL applies the authoritative platform table
///      set AND the forced-RLS / four-role / org-context layer; then
///   2. runs [`ah_platform_api::security::ensure_hosted_db_safe`], which
///      inspects the live catalog and returns
///      [`ah_platform_api::security::HostedBootError::Unsafe`] if any tenant
///      table lacks ENABLE+FORCE RLS / a policy, if the request/worker role owns
///      a tenant table or holds superuser/BYPASSRLS, etc.
///
/// Step 2's failure is propagated as a [`ServerError`], so the server REFUSES to
/// finish constructing (and therefore never binds/serves) when tenant isolation
/// is not genuinely enforced — the hosted server fails closed.
async fn ensure_hosted_db_foundation(config: &ServerConfig, state: &AppState) -> ServerResult<()> {
    // Only the hosted multi-tenant plane requires the RLS foundation.  The
    // local single-user node serves tenant zero and runs on SQLite, where RLS
    // does not exist.
    if config.deployment_mode != crate::config::DeploymentMode::MultiTenant {
        return Ok(());
    }

    let pool = state.db.pool();

    // RLS is PostgreSQL-only.  A multi-tenant deployment can still be wired
    // against SQLite in tests / dev fixtures (e.g. the hosted-readiness mock
    // server); for those we skip the migration + assertion rather than failing,
    // because there is no RLS mechanism to assert against.  Production hosted
    // cells run on PostgreSQL, where the assertion below actually fires.
    let is_postgres = ah_platform_api::schema::pool_is_postgres(pool).await.map_err(|err| {
        ServerError::Internal(format!(
            "hosted boot: failed to probe database backend for the RLS foundation: {err}"
        ))
    })?;
    if !is_postgres {
        return Ok(());
    }

    info!(
        "hosted boot: applying authoritative platform schema + forced-RLS foundation \
         and running the hosted DB safety assertion"
    );

    // 1. Apply the single authoritative platform schema (tables + RLS layer).
    let org_context_signer = config.platform.org_context_signer.as_ref().ok_or_else(|| {
        ServerError::Internal(
            "hosted PostgreSQL schema preparation requires AH_ORG_CONTEXT_HMAC_KEY".to_string(),
        )
    })?;
    ah_platform_api::schema::run_migrations(pool, org_context_signer.key_bytes())
        .await
        .map_err(|err| {
            ServerError::Internal(format!(
                "hosted boot: applying the authoritative platform schema failed: {err}"
            ))
        })?;

    // 2. Refuse to serve unless forced RLS / the four-role model / org-context
    //    are actually in place.  Fail closed otherwise.
    ah_platform_api::security::ensure_hosted_db_safe(pool).await.map_err(|err| {
        ServerError::Internal(format!(
            "hosted boot: the database is UNSAFE to serve a multi-tenant deployment \
             (tenant isolation is not enforced); refusing to start: {err}"
        ))
    })?;

    info!("hosted boot: forced-RLS foundation verified — the database is safe to serve");
    Ok(())
}

/// Fail-closed validation for the REAL-HOSTED surface (the DB-backed
/// `platform_router` served over a forced-RLS PostgreSQL). This fires for the
/// `MultiTenant && platform.enabled && !local_identity_fixtures_enabled`
/// combination — the production hosted plane, NOT the OSS readiness fixtures path.
///
/// It mirrors the access-point's `AccessPointConfig::validate` invariants so the
/// two production binaries fail closed identically:
///
///   * separate request, worker, and maintenance PostgreSQL URLs MUST be present; there
///     is no migration/owner fallback.
///   * the JWT signing `secret` + trusted `issuer`(s) + `audience`(s) MUST be
///     present and non-empty (the M15 invariant; unchanged).
///   * the enterprise-SSO `sso_secrets_kek` MUST decode to exactly 32 bytes (the
///     M15-G2 fail-closed analogue: the dev/test KEK must never serve production).
fn validate_security_config(config: &ServerConfig) -> ServerResult<()> {
    // Every session a server starts, schedules, forks or resumes would run
    // under the grant this process holds; this release starts none
    // (`ah_config_types::third_party_launch`).
    ah_config_types::third_party_launch::admit_grant_from_env()
        .map_err(|refused| ServerError::Forbidden(refused.to_string()))?;
    // `[operations.integration-actions]` are the operator's actions, sent with
    // credentials from the server's environment. A multi-tenant server would
    // let every organization invoke them with those credentials, so it
    // neither offers the `integration` kind nor accepts a registry of them
    // (`handlers::operations::executable_kinds`; specs/Graph-Workflows.md
    // §"Shared operation API").
    if config.deployment_mode == crate::config::DeploymentMode::MultiTenant
        && !config.operations.integration_actions.is_empty()
    {
        return Err(ServerError::Internal(format!(
            "multi-tenant deployments do not perform integration operations: the configured \
             [operations.integration-actions] ({}) are operator-global, and per-organization \
             actions need organization-scoped credentials the credential system does not \
             release yet; remove them from this deployment's configuration",
            config
                .operations
                .integration_actions
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    // `[operations.workflow-commands]` names programs on THIS server. A
    // deployment that places sessions on the organizations' executors runs
    // no tenant work here, and its registry would be the operator's, not an
    // organization's: an organization registers workflow commands on its own
    // executors, which advertise them (`handlers::operations::pin_execution`;
    // specs/Graph-Workflows.md §"Operation executions on an organization's
    // executor").
    if crate::hosted_placement::session_execution(config)
        != crate::hosted_placement::SessionExecution::Local
        && !config.operations.workflow_commands.is_empty()
    {
        return Err(ServerError::Internal(format!(
            "this deployment runs sessions on the organizations' own executors, so the \
             configured [operations.workflow-commands] ({}) would name programs on the server, \
             which runs no tenant work; an organization registers workflow commands in its \
             executors' operations-config instead. Remove them from this deployment's \
             configuration",
            config
                .operations
                .workflow_commands
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    if config.deployment_mode == crate::config::DeploymentMode::MultiTenant
        && config.platform.enabled
        && !config.platform.local_identity_fixtures_enabled
    {
        let serving_url = config.platform.serving_database_url.as_deref().ok_or_else(|| {
            ServerError::Internal(
                "hosted multi-tenant deployments require AH_SERVING_DATABASE_URL; there is no migration credential fallback"
                    .to_string(),
            )
        })?;
        let worker_url = config.platform.worker_database_url.as_deref().ok_or_else(|| {
            ServerError::Internal(
                "hosted multi-tenant deployments require AH_WORKER_DATABASE_URL for tenant-global background work"
                    .to_string(),
            )
        })?;
        let maintenance_url =
            config.platform.maintenance_database_url.as_deref().ok_or_else(|| {
                ServerError::Internal(
                    "hosted multi-tenant deployments require AH_MAINTENANCE_DATABASE_URL"
                        .to_string(),
                )
            })?;
        if !crate::config::is_postgres(serving_url) {
            return Err(ServerError::Internal(
                "AH_SERVING_DATABASE_URL must be PostgreSQL; forced-RLS tenant isolation is a PostgreSQL mechanism"
                    .to_string(),
            ));
        }
        if !crate::config::is_postgres(maintenance_url) {
            return Err(ServerError::Internal(
                "AH_MAINTENANCE_DATABASE_URL must be PostgreSQL".to_string(),
            ));
        }
        if !crate::config::is_postgres(worker_url) {
            return Err(ServerError::Internal(
                "AH_WORKER_DATABASE_URL must be PostgreSQL".to_string(),
            ));
        }
        if config.database_path != serving_url {
            return Err(ServerError::Internal(
                "real-hosted product database_path must equal AH_SERVING_DATABASE_URL; the serving process cannot retain a separate owner/migration DSN"
                    .to_string(),
            ));
        }
        if config.platform.org_context_signer.is_none() {
            return Err(ServerError::Internal(
                "hosted multi-tenant deployments require an exactly 32-byte AH_ORG_CONTEXT_HMAC_KEY"
                    .to_string(),
            ));
        }
        // Every replica verifies the SDK tokens every other replica mints, and
        // a token outlives a restart, so the key is the deployment's, never a
        // process's own (`crate::sdk_auth::SdkTokenKey`).
        if config.platform.sdk_token_key.is_none() {
            return Err(ServerError::Internal(format!(
                "hosted multi-tenant deployments require an exactly 32-byte {}",
                crate::sdk_auth::SDK_TOKEN_HMAC_KEY_ENV
            )));
        }
        // A durable command never carries a credential value: the server
        // seals it in a grant the executor redeems through its gateway, which
        // holds the same key (Durable-Execution-State-and-HA.md §4).
        if config.platform.executor_credential_key.is_none() {
            return Err(ServerError::Internal(format!(
                "hosted multi-tenant deployments require an exactly 32-byte {}",
                ah_local_db::EXECUTOR_CREDENTIAL_KEY_ENV
            )));
        }
        if config.jwt_secret.as_deref().is_none_or(str::is_empty) {
            return Err(ServerError::Internal(
                "hosted multi-tenant deployments require AH_JWT_SECRET".to_string(),
            ));
        }
        if config.jwt_issuers.as_ref().is_none_or(|issuers| issuers.is_empty()) {
            return Err(ServerError::Internal(
                "hosted multi-tenant deployments require trusted JWT issuer configuration"
                    .to_string(),
            ));
        }
        if config.jwt_audiences.as_ref().is_none_or(|audiences| audiences.is_empty()) {
            return Err(ServerError::Internal(
                "hosted multi-tenant deployments require JWT audience configuration".to_string(),
            ));
        }
        // M15-G2 fail-closed: the hosted SSO-capable plane MUST carry a real 32-byte
        // KEK to envelope-encrypt per-org SSO secrets. Refuse to boot without it.
        match &config.platform.sso_secrets_kek {
            Some((bytes, _)) if bytes.len() == 32 => {}
            _ => {
                return Err(ServerError::Internal(
                    "hosted multi-tenant deployments require a 32-byte enterprise-SSO KEK \
                     (set SSO_SECRETS_KEK to a hex/base64 32-byte key); refusing to start"
                        .to_string(),
                ));
            }
        }
        if config.platform.byo_executor_enabled {
            if config.platform.executor_svid_ca_cert_path.is_none()
                || config.platform.executor_svid_ca_key_path.is_none()
                || config.platform.executor_trust_domain.as_deref().is_none_or(str::is_empty)
            {
                return Err(ServerError::Internal(
                    "hosted BYO execution requires AH_EXECUTOR_SVID_CA_CERT_FILE, \
                     AH_EXECUTOR_SVID_CA_KEY_FILE, and AH_EXECUTOR_TRUST_DOMAIN"
                        .to_string(),
                ));
            }
            let gateway_url = config.platform.executor_gateway_url.as_deref().ok_or_else(|| {
                ServerError::Internal(
                    "hosted BYO execution requires AH_EXECUTOR_GATEWAY_URL".to_string(),
                )
            })?;
            let parsed = url::Url::parse(gateway_url).map_err(|error| {
                ServerError::Internal(format!("AH_EXECUTOR_GATEWAY_URL is invalid: {error}"))
            })?;
            if parsed.scheme() != "https" || parsed.host_str().is_none() {
                return Err(ServerError::Internal(
                    "AH_EXECUTOR_GATEWAY_URL must be an https:// host URL".to_string(),
                ));
            }
            let canonical_origin = config
                .platform
                .canonical_origin
                .as_deref()
                .unwrap_or(ah_platform_api::front_door::DEFAULT_CANONICAL_ORIGIN);
            let canonical = url::Url::parse(canonical_origin).map_err(|error| {
                ServerError::Internal(format!("AH_CANONICAL_ORIGIN is invalid: {error}"))
            })?;
            if parsed.host_str() == canonical.host_str() {
                return Err(ServerError::Internal(
                    "AH_EXECUTOR_GATEWAY_URL must use a hostname separate from the browser/API origin"
                        .to_string(),
                ));
            }
        }
    }
    Ok(())
}

/// Session-Sharing M6 boot-time origin validation (see `Session-Sharing.md`,
/// the "Custom Domains and Permalink Base URL" section). Reuses the M5
/// `validate_boot` resolver to fail closed on a malformed `public_base_url` (an
/// unambiguous config bug), and to surface fail-closed warnings for an
/// externally-scoped ceiling against a loopback origin.
///
/// The plaintext-external refusal is enforced at the mint boundary
/// (`handlers::sharing::mint_share` calls `check_mint`), which is where an
/// externally-reachable link is actually handed out; boot only hard-fails on a
/// malformed origin so existing loopback/test deployments still boot.
fn validate_share_origin_at_boot(config: &ServerConfig) -> ServerResult<()> {
    use ah_rest_api_contract::sharing::{ShareOriginError, SharingConfig, validate_boot};
    let port = config.bind_addr.port();
    match validate_boot(
        config.public_base_url.as_deref(),
        &SharingConfig::default(),
        port,
    ) {
        Ok(report) => {
            for warning in &report.warnings {
                tracing::warn!(target: "session_sharing", "{warning}");
            }
            Ok(())
        }
        Err(ShareOriginError::Malformed { key, value, reason }) => Err(ServerError::Internal(
            format!("share permalink origin misconfigured: {key} = {value:?} ({reason})"),
        )),
        // A non-loopback plaintext external origin is only a problem when an
        // external link is actually minted; do not block boot on it.
        Err(other) => {
            tracing::warn!(target: "session_sharing", "share origin advisory: {other}");
            Ok(())
        }
    }
}

/// Whether `config` selects the REAL-HOSTED platform surface: the DB-backed
/// `ah_platform_api::platform_router` served over a forced-RLS PostgreSQL request
/// pool + the front-door layer. This is the production hosted plane and is
/// mutually exclusive with the in-memory readiness harness (which requires
/// `local_identity_fixtures_enabled`). This function selects topology only;
/// fail-closed security validation separately rejects a non-PostgreSQL backend.
fn is_real_hosted(config: &ServerConfig) -> bool {
    config.is_real_hosted()
}

/// Start the `[inbound-email.imap]` source of `config`, if any. A function of
/// its own so its temporaries stay out of the server start-up future's poll
/// frame, which debug builds already keep close to a test thread's stack.
#[inline(never)]
fn start_imap_inbound_source(
    config: &ServerConfig,
    state: &AppState,
) -> ServerResult<Option<tokio::task::AbortHandle>> {
    let source = crate::inbound_email::imap::ImapInboundSource::from_config(
        &config.inbound_email,
        config.inbound_email_imap_password.as_ref(),
        std::sync::Arc::clone(&state.inbound_email),
    )
    .map_err(|e| ServerError::Internal(format!("inbound email IMAP source: {e}")))?;
    Ok(source.map(|(source, interval)| std::sync::Arc::new(source).spawn(interval).abort_handle()))
}

/// The named starting-point read routes, relative to `/api/v1`
/// (`specs/Named-Starting-Points.md` § "Command line and REST"). Built here,
/// not in `build_app`'s route chain, like [`budget_approval_routes`]: chained
/// inline, they pushed a server test that starts a server from its body
/// (`feedback_channel_symmetry`'s
/// `test_a_withdrawal_after_an_uncertain_delivery_posts_a_notice`) past a
/// 2 MiB debug test-thread stack.
#[inline(never)]
fn named_starting_point_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/workspaces/:id/starting-points",
            get(handlers::named_starting_points::list_named_starting_points),
        )
        .route(
            "/workspaces/:id/starting-points/:name",
            get(handlers::named_starting_points::get_named_starting_point),
        )
        .route(
            "/workspaces/:id/starting-points/:name/resolution",
            get(handlers::named_starting_points::resolve_named_starting_point),
        )
}

/// The captcha ledger's routes, relative to `/api/v1`
/// (`crate::captcha_ledger`). Built here, not in `build_app`'s route chain
/// (see [`ServerFuture`]).
#[inline(never)]
fn captcha_ledger_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/browser-helpers/captcha-reservations",
            post(crate::captcha_ledger::post_reservation),
        )
        .route(
            "/browser-helpers/captcha-settlements",
            post(crate::captcha_ledger::post_settlement),
        )
        .route(
            "/captcha-solvers/:provider/reenable",
            post(crate::captcha_ledger::post_reenable),
        )
        // AQ13: a daemon of the organization forwards its helpers'
        // reservations and settlements here, with its own credential.
        .route(
            "/captcha-ledger/reservations",
            post(crate::captcha_ledger::post_hub_reservation),
        )
        .route(
            "/captcha-ledger/settlements",
            post(crate::captcha_ledger::post_hub_settlement),
        )
}

/// The routes a person's terminal command registers its handoff view
/// with, relative to `/api/v1` (`crate::handoff_hosts`, "A person's
/// terminal command"; `crate::handoff_view_proxy::register_terminal_host`).
/// Built here, not in `build_app`'s route chain, whose frame in an
/// unoptimized build is already close to a test thread's stack (see
/// [`ServerFuture`]).
#[inline(never)]
fn terminal_handoff_host_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/browser-handoff-hosts",
            post(crate::handoff_view_proxy::register_terminal_host),
        )
        .route(
            "/browser-handoff-hosts/:id",
            delete(crate::handoff_view_proxy::unregister_terminal_host),
        )
}

/// The capability policy routes, relative to `/api/v1`
/// (`specs/Interactive-Login-Requests.md` APR-AREQ7 to APR-AREQ11): the
/// policy, its presets, preview and pending settlements, the registry, and a
/// session's effective policy. Built here, not in `build_app`'s route chain,
/// whose frame in an unoptimized build is already close to a test thread's
/// stack (see [`ServerFuture`]): chained inline, they pushed three server
/// tests that start a server from their body past a 2 MiB debug stack.
#[inline(never)]
fn capability_policy_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/capability-policy",
            get(handlers::capability_policy::get_capability_policy),
        )
        .route(
            "/capability-policy/presets",
            get(handlers::capability_policy::list_policy_presets),
        )
        .route(
            "/capability-policy/:scope/pending-settlements",
            get(handlers::capability_policy::list_pending_settlements)
                .post(handlers::capability_policy::settle_pending_requests),
        )
        .route(
            "/capability-policy/:scope/preview",
            post(handlers::capability_policy::preview_capability_policy),
        )
        .route(
            "/capability-policy/:scope",
            put(handlers::capability_policy::put_capability_policy)
                .patch(handlers::capability_policy::patch_capability_policy),
        )
        .route(
            "/capabilities",
            get(handlers::capability_policy::list_capabilities),
        )
        .route(
            "/sessions/:id/capability-policy",
            get(handlers::capability_policy::get_session_capability_policy),
        )
}

/// The budget-approval routes, relative to `/api/v1`
/// (`specs/Spend-Circuit-Breakers.md` § "Authority Check and Audit Trail",
/// and the workspace breaker's approval, § "Workspace-Template Circuit
/// Breaker" item 11).
/// Built here, not in `build_app`'s route chain, whose frame in an
/// unoptimized build is already close to a test thread's stack (see
/// [`ServerFuture`]).
#[inline(never)]
fn budget_approval_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/sessions/:id/approve-budget",
            post(crate::budget_approval::approve_session_budget),
        )
        .route(
            "/tasks/:id/approve-budget",
            post(crate::budget_approval::approve_task_budget),
        )
        // The approval of a tripped workspace circuit breaker's window
        // (§ "Workspace-Template Circuit Breaker", item 11).
        .route(
            "/workspaces/:id/breaker/approve",
            post(crate::workspace_breaker_approval::approve_workspace_breaker),
        )
}

/// The usage summary routes, relative to `/api/v1` (API.md § Session Usage
/// Summary): the one-shot read and its own SSE stream, which is never part of
/// the session event stream. Built in a function of its own, like
/// [`llm_proxy_routes`], so its router temporaries do not enlarge
/// `build_app`'s frame, which debug builds keep close to a test thread's
/// stack size (two server tests that start a server from their body overflow
/// a 2 MiB thread when these routes are chained inline).
#[inline(never)]
fn usage_summary_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/sessions/:id/usage-summary",
            get(handlers::usage_summary::get_usage_summary),
        )
        .route("/sessions/:id/watch", get(handlers::watch::watch_session))
}

/// The Manager decision route, relative to `/api/v1`
/// (`specs/REST-Service/API.md` § Deliver a Manager decision): a decision a
/// Manager's scheduler on another server made about one of this server's
/// sessions. Built in a function of its own, like [`account_switch_routes`],
/// so its router temporaries do not enlarge `build_app`'s frame, which debug
/// builds keep close to a test thread's stack size.
#[inline(never)]
fn manager_decision_routes() -> Router<AppState> {
    Router::new().route(
        "/sessions/:id/manager-decision",
        post(handlers::manager_decision::deliver_manager_decision),
    )
}

/// The operator-initiated account switch, relative to `/api/v1`
/// (`specs/REST-Service/API.md` § Switch Session Account;
/// `specs/Remote-LLM-Proxy-Account-Selection.md` § Operator-initiated switch):
/// moves the session's LLM account now, performed by the proxy that holds its
/// credential. Built in a function of its own, like [`usage_summary_routes`],
/// so its router temporaries do not enlarge `build_app`'s frame, which debug
/// builds keep close to a test thread's stack size (chained inline, this route
/// overflowed the 2 MiB thread of every server test that starts a server from
/// its body).
#[inline(never)]
fn account_switch_routes() -> Router<AppState> {
    Router::new().route(
        "/sessions/:id/account-switch",
        post(handlers::account_switch::post_account_switch),
    )
}

/// The remote LLM proxy routes, relative to `/api/v1` (specs/Remote-LLM-Proxy.md,
/// milestone M3): device tokens, device revocation, the proxy service token,
/// introspection and the CA fingerprint report. Mounted on the open server
/// only: a remote proxy serves one user's or one team's devices; hosted
/// multi-tenant proxying is a non-goal. `tokens/introspect` (POST) and
/// `registration` (PUT) authenticate a proxy service token themselves and are
/// tenant-exempt (`middleware::tenant::is_llm_proxy_service_request`). Built in
/// a function of its own, like [`inbound_email_routes`], so its router
/// temporaries do not enlarge `build_app`'s frame, which debug builds keep
/// close to a test thread's stack size.
#[inline(never)]
fn llm_proxy_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/llm-proxy/device-tokens",
            post(handlers::llm_proxy::issue_device_token),
        )
        .route(
            "/llm-proxy/service-tokens",
            post(handlers::llm_proxy::issue_service_token),
        )
        .route("/llm-proxy/tokens", get(handlers::llm_proxy::list_tokens))
        .route(
            "/llm-proxy/tokens/introspect",
            post(handlers::llm_proxy::introspect),
        )
        .route(
            "/llm-proxy/tokens/:token_id",
            axum::routing::delete(handlers::llm_proxy::revoke_token),
        )
        .route(
            "/llm-proxy/devices/:device_id/revoke",
            post(handlers::llm_proxy::revoke_device),
        )
        .route(
            "/llm-proxy/devices/:device_id/allow",
            post(handlers::llm_proxy::allow_device),
        )
        .route(
            "/llm-proxy/registration",
            get(handlers::llm_proxy::get_registration).put(handlers::llm_proxy::put_registration),
        )
        // LRC-AREQ1: the remote proxy's usage records, forwarded on the
        // sessions' event streams.
        .route("/llm-proxy/usage", post(handlers::llm_proxy::post_usage))
        // LRC-AREQ4: how the hub reaches the proxy that holds a session's
        // request bodies. The proxy polls for asks and answers them.
        .route(
            "/llm-proxy/context-requests",
            get(handlers::context_breakdown::get_context_requests),
        )
        .route(
            "/llm-proxy/context-requests/:id",
            post(handlers::context_breakdown::post_context_answer)
                // An answer is at most 256 KiB (plus its envelope).
                .layer(axum::extract::DefaultBodyLimit::max(
                    ah_rest_api_contract::CONTEXT_BREAKDOWN_BYTES_MAX + 4096,
                )),
        )
        // M7: how the hub reaches the proxy that holds a session's credential
        // for the operator's account switch. The proxy polls and answers.
        .route(
            "/llm-proxy/switch-requests",
            get(handlers::account_switch::get_switch_requests),
        )
        .route(
            "/llm-proxy/switch-requests/:id",
            post(handlers::account_switch::post_switch_answer),
        )
}

/// The telemetry badge routes, relative to `/api/v1`
/// (`specs/Public-Telemetry-Badges.md` § "HTTP Endpoints & Caching
/// Contract", badge milestone M4): the public JSON badge, the signed-in
/// user's settings and the organization opt-out (`handlers::badges`). Served
/// on every plane; on the real-hosted one the badge stores run on the badge
/// service pool. Built in a function of its own, like [`llm_proxy_routes`],
/// to keep its router temporaries out of `build_app`'s frame.
#[inline(never)]
fn telemetry_badge_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/users/:handle/telemetry-badge.json",
            get(handlers::badges::get_badge_json),
        )
        .route(
            "/user/telemetry-badge-config",
            get(handlers::badges::get_badge_config).put(handlers::badges::put_badge_config),
        )
        .route(
            "/org/telemetry-badge-settings",
            get(handlers::badges::get_org_badge_settings)
                .put(handlers::badges::put_org_badge_settings),
        )
        .route(
            "/user/badge-observations",
            post(handlers::badges::post_badge_observations),
        )
}

/// The cloud-session registry's routes, relative to `/api/v1`
/// (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Registry (CLD-AREQ1)":
/// the hub store). They take the server's normal authentication (the tenant
/// middleware's [`ah_local_db::TenantContext`]), not a data-endpoint
/// credential. Open server only: `cloud_sessions` is one of the real-hosted
/// posture's unserved tenant tables
/// (`dependencies::REAL_HOSTED_UNSERVED_TENANT_TABLES`).
#[inline(never)]
fn cloud_session_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/cloud-sessions",
            get(handlers::cloud_sessions::list_cloud_sessions)
                .post(handlers::cloud_sessions::exchange_cloud_sessions),
        )
        .route(
            "/cloud-sessions/:id",
            get(handlers::cloud_sessions::get_cloud_session),
        )
        // Live event capture of an existing remote session, by id or URL
        // (`specs/Cloud-Session-Event-Capture.md` CACP-AREQ2): the capture
        // feeds an ordinary session's `/sessions/:id/events`.
        .route(
            "/cloud/sessions/attach",
            post(handlers::cloud_capture::attach_cloud_session),
        )
        .route(
            "/cloud/sessions/detach",
            post(handlers::cloud_capture::detach_cloud_session),
        )
}

/// The account limits dashboard's routes, relative to `/api/v1`
/// (`specs/Account-Limits-Dashboard.md` § REST API: the reads of milestone
/// AL3, the ingest of AL15 and the manual refresh of AL11). An SDS5 data
/// endpoint of the `account-limits` source (`crate::data_auth`). Open server
/// only: its tables are among the real-hosted posture's unserved tenant
/// tables (`dependencies::REAL_HOSTED_UNSERVED_TENANT_TABLES`). Built in a
/// function of its own, like [`llm_proxy_routes`], to keep its router
/// temporaries out of `build_app`'s frame.
#[inline(never)]
fn account_limits_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/account-limits",
            get(handlers::account_limits::list_account_limits),
        )
        .route(
            "/account-limits/events",
            get(handlers::account_limits::account_limits_events),
        )
        // The pull of a synchronizing device (AL16): the stored latest rows.
        // `sync` names no account (an account id always holds `:`).
        .route(
            "/account-limits/sync/windows",
            get(handlers::account_limits::sync_account_limit_windows),
        )
        // The exchange of account standing records (Account-Onboarding.md
        // § Synchronised, milestone ASC2). `standings` names no account (an
        // account id always holds `:`), so the static route and the
        // `{account_id}` pattern never overlap.
        .route(
            "/account-limits/standings",
            post(handlers::account_standings::exchange_account_standings),
        )
        // `POST /account-limits/observations:batch` (AL15) shares the
        // `{account_id}` pattern: an account id always holds `:`, so the
        // ingest's segment names no account (see the handler).
        // The plan-worth listing (AL-AREQ12). Static, so it is matched before
        // the `{account_id}` pattern below.
        .route(
            "/account-limits/plan-worth",
            get(handlers::account_limits::get_plan_worth),
        )
        .route(
            "/account-limits/:account_id",
            get(handlers::account_limits::get_account_limits)
                .post(handlers::account_limits::post_account_limits_item),
        )
        // Manual refresh (AL11). `refresh` names no account (an account id
        // always holds `:`), so the static route and the `{account_id}`
        // pattern never overlap.
        .route(
            "/account-limits/refresh",
            post(handlers::account_limits::refresh_all_account_limits),
        )
        .route(
            "/account-limits/:account_id/refresh",
            post(handlers::account_limits::refresh_account_limits),
        )
        // One window's stored history (AL18), a read like the others.
        .route(
            "/account-limits/:account_id/history",
            get(handlers::account_limits::account_limit_history),
        )
        // The account picker's items (ACCP-AREQ1): the same data, as the
        // picker lists it. It serves the `account-limits` source too, so the
        // same grants admit it (`crate::data_auth::data_endpoint_sources`).
        .route(
            "/account-picker",
            get(handlers::account_picker::get_account_picker),
        )
}

/// The device daemon's breakage-report outbox routes, relative to `/api/v1`
/// (`specs/Breakage-Ingestion-API.md` § Architecture, milestone BI5b):
/// `POST /breakage-reports/outbox` and `GET /breakage-reports/preview`.
/// Local routes, admitted by
/// `crate::data_auth::authorize_breakage_reports_route` (the GUI token or a
/// validated REST credential, never a session capability token). Open server
/// only: the hosted ingest service is a different program
/// (`platform/crates/ah-breakage-ingest`).
#[inline(never)]
fn breakage_reports_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/breakage-reports/outbox",
            post(handlers::breakage_reports::post_outbox_event).layer(DefaultBodyLimit::max(
                handlers::breakage_reports::OUTBOX_BODY_LIMIT,
            )),
        )
        .route(
            "/breakage-reports/preview",
            get(handlers::breakage_reports::get_preview),
        )
}

/// The inbound-email routes, relative to `/api/v1`. Built in a function of
/// their own so their router temporaries do not enlarge `build_app`'s frame,
/// which debug builds already keep close to a test thread's stack size.
#[inline(never)]
fn inbound_email_routes() -> Router<AppState> {
    Router::new()
        // Inbound Email M2: the provider-neutral inbound message API.
        // Adapters authenticate with their own request signature (the
        // route is tenant-exempt) and the handler enforces its own,
        // configurable size limit while streaming the body, so axum's
        // default 2 MiB extractor limit is lifted here.
        .route(
            "/inbound-email/messages",
            post(handlers::inbound_email::receive_message).layer(DefaultBodyLimit::disable()),
        )
        // Inbound Email M8: relay-provider webhooks for agent mailboxes.
        // Authenticated by each provider's own scheme (tenant-exempt);
        // the handler bounds the payload against inbound-email
        // max-message-bytes while streaming it.
        .route(
            "/inbound-email/relay/mailgun/mime",
            post(handlers::inbound_email::receive_mailgun).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/inbound-email/relay/sendgrid",
            post(handlers::inbound_email::receive_sendgrid).layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/inbound-email/relay/postmark",
            post(handlers::inbound_email::receive_postmark).layer(DefaultBodyLimit::disable()),
        )
}

fn should_start_unported_global_supervisors(config: &ServerConfig) -> bool {
    !is_real_hosted(config)
}

impl BoundServer {
    /// Also serve the application on `listener` as the daemon's **session
    /// listener** (SDS5): every request there must carry a session capability
    /// token (on a data endpoint) or an SDK token, and is refused with `401`
    /// otherwise ([`crate::data_auth::session_listener_gate`]). It is the only
    /// daemon port a sandbox is allowed to reach (the Linux per-port exception,
    /// the macOS Seatbelt carve-out), because the main port's other routes
    /// take the unauthenticated tenant-zero path.
    ///
    /// `ah daemon` attaches the listener it bound before the server was built
    /// (it keeps that port across an in-place exec) and names it in
    /// [`crate::config::ServerConfig::session_listener_addr`], so the server
    /// bound none of its own. A listener attached to a server that did bind
    /// its own replaces it: sessions launched from now on are told the
    /// attached one, never two listeners.
    pub fn with_session_listener(mut self, listener: TcpListener) -> Self {
        // An address that cannot be read leaves later sessions told none, so
        // their launches fail closed rather than wait on an unserved port
        // (`SessionListenerSlot::serve_attached`).
        if let Err(error) = self.session_listener_slot.serve_attached(listener.local_addr()) {
            tracing::error!(
                %error,
                "cannot read the attached session listener's address; sessions launched \
                 from now on are told no session listener and refuse to start"
            );
        }
        self.session_listener = Some(listener);
        self
    }

    /// Serve the main listener over HTTPS with the certificate directory's
    /// files, re-read when their modification time changes
    /// ([`crate::tls_serve`]). The session listener stays plain loopback HTTP.
    pub fn with_tls(mut self, tls: std::sync::Arc<crate::tls_serve::TlsDirSource>) -> Self {
        self.tls = Some(tls);
        self
    }

    /// Get the actual local address the server is bound to.
    ///
    /// This is particularly useful when the server was configured to bind to port 0,
    /// as it returns the actual port assigned by the operating system.
    pub fn local_addr(&self) -> SocketAddr {
        // local_addr() was already checked in bind(), so this should not fail
        self.listener.local_addr().expect("listener has valid local address")
    }

    /// Signal the background Scheduled-Tasks Runner to shut down
    /// gracefully.  See
    /// [`Server::shutdown_scheduled_tasks_runner`] for the design
    /// rationale.  Idempotent: subsequent calls after the sender was
    /// taken are no-ops.
    ///
    /// Production deployments typically invoke this from their
    /// SIGTERM signal handler before awaiting the [`Self::serve`]
    /// future to complete.
    pub fn shutdown_scheduled_tasks_runner(&self) {
        let sender = self.scheduled_tasks_shutdown_tx.lock().unwrap().take();
        if let Some(tx) = sender {
            // The receiver may have already been dropped (the Runner
            // exited for another reason — error path, etc.) in which
            // case `send` returns Err; that's a successful no-op for
            // our purposes.
            let _ = tx.send(());
        }
    }

    /// Signal the tracked-ref branch-maintenance worker to shut down.
    pub fn shutdown_branch_maintenance_worker(&self) {
        let sender = self.branch_maintenance_shutdown_tx.lock().unwrap().take();
        if let Some(tx) = sender {
            let _ = tx.send(true);
        }
    }

    /// Borrow the shared shutdown-channel handle.  Used by tests +
    /// integration callers that want to defer the actual `send` call
    /// to a tokio signal handler installed by the caller.
    pub fn scheduled_tasks_shutdown_handle(
        &self,
    ) -> std::sync::Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>> {
        self.scheduled_tasks_shutdown_tx.clone()
    }

    /// Borrow the shared branch-maintenance shutdown handle.
    pub fn branch_maintenance_shutdown_handle(
        &self,
    ) -> std::sync::Arc<std::sync::Mutex<Option<tokio::sync::watch::Sender<bool>>>> {
        self.branch_maintenance_shutdown_tx.clone()
    }

    /// Start serving requests.
    ///
    /// This prints the listening port in a format that can be parsed by callers
    /// who spawn the server as a subprocess (similar to `llm-api-proxy`).
    ///
    /// The announcement format is:
    /// ```text
    /// [ah-rest-server] Server listening on port {PORT}
    /// ```
    pub async fn serve(self) -> ServerResult<()> {
        self.serve_with_shutdown(shutdown_signal()).await
    }

    /// Serve through the production graceful-shutdown path using a caller-owned
    /// signal future.
    ///
    /// Production [`Self::serve`] supplies SIGINT/SIGTERM. Integration tests use
    /// this seam to trigger the exact same teardown deterministically: product
    /// workers are stopped, the owned hosted cell closes both restricted pools,
    /// and all three platform sweepers are joined before this returns.
    pub async fn serve_with_shutdown<F>(self, shutdown: F) -> ServerResult<()>
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let addr = self.local_addr();

        // Print the port announcement for subprocess discovery.
        // This uses the same pattern as llm-api-proxy to enable dynamic port allocation
        // when the server is spawned as a subprocess with bind_addr 127.0.0.1:0.
        // Note: println! is intentionally used here (not tracing) because this is a
        // machine-readable protocol for parent processes to discover the bound port.
        #[allow(clippy::disallowed_methods)]
        {
            println!("{}{}", PORT_ANNOUNCEMENT_PREFIX, addr.port());
        }

        // The announcement through tracing as well, with the log file's path,
        // so the journal and the log say where the hub listens and logs
        // (HHP-M1; `specs/CLI/server.md` § `ah server start`).
        info!(
            target: ah_hub_metrics::PERF_TARGET,
            port = addr.port(),
            %addr,
            log_file = %ah_logging::get_current_log_file_path()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "(stderr)".to_string()),
            "Server listening"
        );

        let BoundServer {
            listener,
            session_listener,
            session_listener_slot: _,
            tls,
            session_tokens,
            app,
            acp_gateway,
            bot_supervisor,
            scheduled_tasks_shutdown_tx,
            branch_maintenance_shutdown_tx,
            plugin_host_supervisor,
            dependency_tasks,
            hosted_cell,
            product_pools,
            metrics_listen,
        } = self;

        // The plain listeners drop a client-supplied TLS marker; only
        // `serve_tls` sets it (`crate::tls_serve::TLS_MARKER_HEADER`).
        let plain_app = app.clone().layer(axum::middleware::from_fn(
            crate::tls_serve::strip_tls_marker,
        ));

        // HHP-M1: the runtime watchdog (once per process) and `GET /metrics`
        // on its own listener while this server runs. A metrics listener that
        // cannot bind is reported and the hub serves without it.
        ah_hub_metrics::watchdog::start(&tokio::runtime::Handle::current());
        let _metrics_listener_guard = match metrics_listen {
            Some(metrics_addr) => match TcpListener::bind(metrics_addr).await {
                Ok(metrics_listener) => Some(crate::channel_inbound::AbortOnDrop(
                    crate::perf::spawn_metrics_listener(metrics_listener),
                )),
                Err(error) => {
                    tracing::error!(%metrics_addr, %error, "cannot serve metrics: bind failed");
                    None
                }
            },
            None => None,
        };

        // SDS5: the session listener serves the same application behind the
        // token-only gate. It lives exactly as long as the main listener: the
        // guard aborts it when `serve` returns.
        let _session_listener_guard = session_listener.map(|session_listener| {
            if let Ok(addr) = session_listener.local_addr() {
                info!("Serving the token-only session listener on {addr}");
            }
            let gated = plain_app.clone().layer(axum::middleware::from_fn_with_state(
                session_tokens,
                crate::data_auth::session_listener_gate,
            ));
            crate::channel_inbound::AbortOnDrop(tokio::spawn(async move {
                if let Err(error) = axum::serve(
                    session_listener,
                    gated.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .tcp_nodelay(true)
                .await
                {
                    warn!(%error, "the session listener stopped");
                }
            }))
        });

        // The peer address reaches handlers as `ConnectInfo`: the remote LLM
        // proxy routes refuse to issue a token over plain HTTP to a
        // non-loopback peer (`handlers::llm_proxy`, decision Q29).
        //
        // `TCP_NODELAY` on every accepted connection: the terminal WebSocket
        // sends an echo and the agent's redraw as two small frames moments
        // apart, and Nagle's algorithm holds the second until the client
        // acknowledges the first, a whole network round trip later
        // (specs/WebUI-Terminal-Size.md TSIZE-AREQ8;
        // issues/2026-11-06-hub-listener-does-not-set-tcp-nodelay.org).
        // https://www.rfc-editor.org/rfc/rfc896
        let rest_server: std::pin::Pin<
            Box<dyn std::future::Future<Output = std::io::Result<()>> + Send>,
        > = match tls {
            Some(tls) => Box::pin(crate::tls_serve::serve_tls(
                listener, app, tls, true, shutdown,
            )),
            None => Box::pin(std::future::IntoFuture::into_future(
                axum::serve(
                    listener,
                    plain_app.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .tcp_nodelay(true)
                .with_graceful_shutdown(shutdown),
            )),
        };

        // M3: the supervisor's per-bot workers run as a detached task
        // tree owned by the BotSupervisorHandle.  We park the handle on
        // the future below so the supervisor's lifetime matches the REST
        // server; if `serve` exits, the handle drops and every worker
        // gets aborted.
        let supervisor_guard = bot_supervisor;

        // X8a: park the plugin-host supervisor for the server's lifetime. When
        // `serve` exits, the guard drops and the supervised child is terminated
        // (no orphan). `None` on the default flag-off product.
        let plugin_host_guard = plugin_host_supervisor;
        let dependency_task_guard = dependency_tasks;

        let serving = if let Some(acp_gateway) = acp_gateway {
            let mut acp_task = tokio::spawn(acp_gateway.run());
            tokio::select! {
                rest = rest_server => {
                    acp_task.abort();
                    let _ = acp_task.await;
                    rest.map_err(|error| ServerError::Internal(format!("REST server error: {error}")))
                }
                acp = &mut acp_task => {
                    match acp {
                        Ok(Ok(())) => Err(ServerError::Internal(
                            "ACP gateway exited while the REST server was still serving".to_string(),
                        )),
                        Ok(Err(error)) => Err(error.into()),
                        Err(error) => Err(ServerError::Internal(format!(
                            "ACP gateway task failed: {error}"
                        ))),
                    }
                }
            }
        } else {
            rest_server
                .await
                .map_err(|error| ServerError::Internal(format!("REST server error: {error}")))
        };

        if let Some(sender) = scheduled_tasks_shutdown_tx.lock().unwrap().take() {
            let _ = sender.send(());
        }
        if let Some(sender) = branch_maintenance_shutdown_tx.lock().unwrap().take() {
            let _ = sender.send(true);
        }
        drop(supervisor_guard);
        drop(plugin_host_guard);
        drop(dependency_task_guard);

        let close_product_pools = product_pools.close();
        let shutdown_hosted_cell = async {
            match hosted_cell {
                Some(cell) => cell.shutdown().await.map_err(|error| error.to_string()),
                None => Ok(()),
            }
        };
        let (_, cell_shutdown) = tokio::join!(close_product_pools, shutdown_hosted_cell);
        match (serving, cell_shutdown) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(primary), Ok(())) => Err(primary),
            (Ok(()), Err(shutdown)) => Err(ServerError::Internal(shutdown)),
            (Err(primary), Err(shutdown)) => Err(ServerError::Internal(format!(
                "server exited with {primary}; additionally, hosted cell shutdown failed: {shutdown}"
            ))),
        }
    }
}

/// Rebuild the channel router so it carries a TelegramChannel built
/// from the platform-bot `TelegramApiClient`.  Used by
/// `Server::with_state` when `AppState::platform_telegram_client` is
/// `Some` and the existing router has no `telegram` channel.
///
/// M3: this router is **outbound-only**.  The supervisor's per-bot
/// worker owns inbound polling — calling `enable_inbound` here would
/// race the worker's `getUpdates` loop for the same long-poll cursor
/// (see the doc comment on `build_initial_channel_router_from_store`).
fn rebuild_router_with_platform_bot(
    existing: std::sync::Arc<ah_core::communication::ChannelRouter>,
    api: std::sync::Arc<dyn ah_bot_manager::TelegramApiClient>,
) -> ah_core::communication::ChannelRouter {
    use ah_core::communication::{ChannelRouter, CliChannel, CommunicationChannel};
    use ah_core::telegram_channel::TelegramChannel;
    if existing.has_channel_of_type("telegram") {
        // Existing router already has a telegram channel from a DB row;
        // do not double-mount.  Return a fresh router that mirrors the
        // existing one's types (best-effort: we always re-add Cli + the
        // existing has_channel_of_type categories).  The Arc<existing>
        // remains live for any other holders, but the dispatcher's
        // outbound path will go through the new router we return.
        return ChannelRouter::new(vec![Box::new(CliChannel) as Box<dyn CommunicationChannel>]);
    }
    let telegram_channel = TelegramChannel::from_api(api, String::new());
    let channels: Vec<Box<dyn CommunicationChannel>> =
        vec![Box::new(CliChannel), Box::new(telegram_channel)];
    // NOTE: intentionally do NOT call `enable_inbound` here.  See M3
    // outbound-only-router doc on `build_initial_channel_router_from_store`.
    let _ = existing;
    ChannelRouter::new(channels)
}

/// Ensure a `purpose = 'platform'` row exists in the channels table
/// whenever the server is wired with a platform-bot
/// [`ah_bot_manager::TelegramApiClient`] override.
///
/// The supervisor reads rows from the DB; production deployments persist
/// the platform-bot row when they provision the bot, but in-process
/// tests inject the client directly via `AppState::platform_telegram_client`
/// without going through the M2 onboarding REST surface.  Without a
/// matching DB row, the supervisor would have nothing to spawn a worker
/// for.  This helper closes that gap by seeding a synthetic row keyed by
/// `purpose='platform'` if none exists yet.  Idempotent.
async fn ensure_synthetic_platform_row(state: &AppState) {
    let tenant = ah_local_db::TenantContext::default();
    let channel_store = if is_real_hosted(&state.config) {
        &state.background_channel_store
    } else {
        &state.channel_store
    };
    let existing = match channel_store.list(&tenant).await {
        Ok(rows) => rows,
        Err(err) => {
            warn!(error = %err, "ensure_synthetic_platform_row: list failed");
            return;
        }
    };
    if existing.iter().any(|m| m.record.purpose.as_deref() == Some("platform")) {
        return;
    }
    let params = ah_bot_manager::CreateChannelParams {
        channel_type: "telegram".to_string(),
        purpose: Some("platform".to_string()),
        config: HashMap::new(),
        ..Default::default()
    };
    if let Err(err) = channel_store.create(&tenant, &params).await {
        warn!(error = %err, "ensure_synthetic_platform_row: create failed");
    }
}

/// Build the M3 bot supervisor (and its per-bot worker factory) from
/// the freshly-bound server's state.  Returns `None` when the supervisor
/// cannot be started (e.g. the channel store is transiently unavailable).
async fn start_bot_supervisor_from_state(
    config: &ServerConfig,
    state: &AppState,
    pending_handler: Option<std::sync::Arc<dyn crate::channel_inbound::MessageHandler>>,
) -> ServerResult<Option<ah_bot_manager::BotSupervisorHandle>> {
    use crate::bot_supervisor::{
        DefaultHandlerFactory, DispatcherBotFactory, HandlerFactory, StaticHandlerFactory,
    };
    use crate::channel_inbound::PlatformBotHooks;
    use std::sync::Arc;

    let handler_factory: Arc<dyn HandlerFactory> = match pending_handler {
        Some(handler) => Arc::new(StaticHandlerFactory(handler)),
        None => Arc::new(DefaultHandlerFactory),
    };

    // M2 + M5: build the deep-link onboarding hooks unconditionally so
    // both platform-bot workers (M2) and branded-bot workers (M5) get
    // their `/start <token>` handler wired up.  The binding store +
    // start-token signer + jti seen-set are tenant-agnostic primitives
    // owned by `AppState`; per-row scoping happens via the dispatcher's
    // `with_bot_channel_id` configuration done inside the supervisor.
    let real_hosted = is_real_hosted(config);
    let worker_db = if real_hosted {
        state.background_db.clone()
    } else {
        state.db.clone()
    };
    let worker_channel_store = if real_hosted {
        state.background_channel_store.clone()
    } else {
        state.channel_store.clone()
    };
    let worker_bindings = if real_hosted {
        state.background_chat_bindings.clone()
    } else {
        state.chat_bindings.clone()
    };
    let worker_room_bindings = if real_hosted {
        state.background_chat_room_bindings.clone()
    } else {
        state.chat_room_bindings.clone()
    };
    let platform_hooks = Some(PlatformBotHooks {
        bindings: worker_bindings,
        start_token_signer: state.start_token_signer.clone(),
        start_token_seen: Arc::new(ah_bot_manager::DbJtiSeenSet::new(worker_db.clone()))
            as std::sync::Arc<dyn ah_bot_manager::JtiSeenSet>,
        room_bindings: Some(worker_room_bindings),
        workspace_access: state.chat_workspace_access.clone(),
        workspace_list: state.chat_workspace_list.clone(),
        picker_state: Some(state.chat_picker_state.clone()),
        attention: state.chat_attention_classifier.clone(),
        rbac_policy: state.chat_rbac_policy.clone(),
        roles_lookup: state.chat_roles_lookup.clone(),
    });

    // If the AppState carries a per-row API resolver (used by M4
    // tests so PATCH-handler `setWebhook` and per-bot worker outbound
    // both land on the same Mock), bridge it into the supervisor's
    // PerRowTelegramApiFactory shape.
    let supervisor_per_row: Option<crate::bot_supervisor::PerRowTelegramApiFactory> =
        state.telegram_api_per_row.clone().map(|resolver| {
            let resolver = resolver.clone();
            Arc::new(
                move |row: &ah_bot_manager::SupervisorChannelRow|
                    -> Arc<dyn ah_bot_manager::TelegramApiClient> {
                    resolver.resolve(row)
                },
            ) as crate::bot_supervisor::PerRowTelegramApiFactory
        });
    let factory = DispatcherBotFactory {
        db: worker_db,
        store: worker_channel_store.clone(),
        platform_hooks,
        handler_factory,
        telegram_api_override: state.platform_telegram_client.clone(),
        telegram_api_per_row: supervisor_per_row,
        // WA5: a row that names an agent or an execution profile dispatches
        // its messages onto tasks through this server's admission.
        conversation_state: Some(state.clone()),
        webhook_inboxes: state.webhook_inboxes.clone(),
    };

    match ah_bot_manager::BotSupervisor::start(
        worker_channel_store,
        state.channel_change_notifier.clone(),
        Arc::new(factory) as Arc<dyn ah_bot_manager::BotWorkerFactory>,
        ah_bot_manager::DEFAULT_BACKSTOP_INTERVAL,
    )
    .await
    {
        Ok(handle) => Ok(Some(handle)),
        Err(err) => {
            if is_real_hosted(config) {
                return Err(ServerError::Internal(format!(
                    "real-hosted BotSupervisor worker startup failed: {err}"
                )));
            }
            warn!(error = %err, "BotSupervisor::start failed; chat dispatcher disabled");
            Ok(None)
        }
    }
}

/// Legacy single-bot dispatcher builder, retained for back-compat with
/// tests that drive the dispatcher directly via
/// [`crate::channel_inbound::ChannelInboundDispatcher`].
///
/// M1: reads the dispatcher's single bot row from
/// [`ChannelStore::list_for_supervisor`] and picks the first `active`
/// row.  Multi-bot is the M3 supervisor's job.  Defaults to the bundled
/// [`AckHandler`] which acknowledges every inbound message with a
/// canned reply.
///
/// M2 (Telegram-Chat): when a platform-bot Telegram client is configured
/// on `AppState` (via `ServerConfig::platform_bot_token_source` or a
/// test injection), the dispatcher is constructed with the M2 platform
/// hooks installed so `/start <token>` and binding-routed dispatch work.
#[allow(dead_code)]
async fn build_default_chat_dispatcher(
    config: &ServerConfig,
    state: &AppState,
) -> Option<crate::channel_inbound::ChannelInboundDispatcher> {
    use crate::channel_inbound::{
        AckHandler, MessageHandler, PlatformBotHooks, dispatcher_from_state,
    };
    use ah_local_db::{TenantContext, TenantId};

    // Build a transient ChannelRegistry snapshot from the DB.  This is
    // the same snapshot that built the shared channel_router at startup;
    // we rebuild it here so the dispatcher's authz gate (the `chat_id`
    // match) sees the same row shape.
    let real_hosted = is_real_hosted(config);
    let worker_db = if real_hosted {
        state.background_db.clone()
    } else {
        state.db.clone()
    };
    let worker_channel_store = if real_hosted {
        state.background_channel_store.clone()
    } else {
        state.channel_store.clone()
    };
    let worker_bindings = if real_hosted {
        state.background_chat_bindings.clone()
    } else {
        state.chat_bindings.clone()
    };
    let worker_room_bindings = if real_hosted {
        state.background_chat_room_bindings.clone()
    } else {
        state.chat_room_bindings.clone()
    };
    let mut registry = match crate::dependencies::build_channel_registry_snapshot(
        worker_channel_store.as_ref(),
    )
    .await
    {
        Ok(reg) => reg,
        Err(err) => {
            warn!(error = %err, "failed to load channel registry from DB; chat dispatcher disabled");
            return None;
        }
    };

    // M2: when a platform-bot Telegram client is wired on AppState but
    // no `telegram` row exists in the DB, synthesize a transient
    // platform-bot registration so the dispatcher has something to
    // route on.  We always insert it under the `telegram` key — branded
    // bots (M5) will use a per-channel registry keyed by channel id.
    let has_platform_client = state.platform_telegram_client.is_some();
    if has_platform_client && !registry.channels.contains_key("telegram") {
        let mut cfg: HashMap<String, String> = HashMap::new();
        cfg.insert("purpose".to_string(), "platform".to_string());
        // chat_id is intentionally left out — the platform bot routes
        // by binding lookup, not by chat_id.
        registry.channels.insert(
            "telegram".to_string(),
            ah_core::channel_registry::ChannelRegistration {
                channel_type: "telegram".to_string(),
                config: cfg,
                registered_at: chrono::Utc::now().to_rfc3339(),
            },
        );
    }

    // Pick the dispatcher tenant from the first supervisor row so the
    // ChannelMessageStore inserts land in the right tenant scope.
    let dispatcher_tenant = match worker_channel_store.list_for_supervisor().await {
        Ok(rows) => rows
            .first()
            .and_then(|r| TenantId::new(&r.org_id).ok())
            .map(TenantContext::new)
            .unwrap_or_default(),
        Err(_) => TenantContext::default(),
    };

    // A registration that names an agent or an execution profile dispatches
    // its messages onto tasks through admission (WA5 conversation dispatch);
    // otherwise the bundled acknowledgement handler answers.
    let conversation_dispatch = registry.channels.values().any(|reg| {
        reg.agent().is_some()
            || reg
                .config
                .get(crate::conversation_dispatch::EXECUTION_PROFILE_KEY)
                .is_some_and(|value| !value.trim().is_empty())
    });
    let handler: std::sync::Arc<dyn MessageHandler> = std::sync::Arc::new(AckHandler);

    // Determine which channel types carry the M2 `purpose = "platform"`
    // marker so the dispatcher knows to route those by binding lookup.
    let platform_channel_types: Vec<String> = registry
        .channels
        .iter()
        .filter_map(|(ct, reg)| {
            if reg.config.get("purpose").map(String::as_str) == Some("platform") {
                Some(ct.clone())
            } else {
                None
            }
        })
        .collect();

    let dispatcher = dispatcher_from_state(
        worker_db,
        state.channel_router.clone(),
        registry,
        dispatcher_tenant,
        handler,
    )?;
    let dispatcher = if conversation_dispatch {
        dispatcher.with_conversation_dispatch(state.clone())
    } else {
        dispatcher
    };

    let dispatcher = platform_channel_types
        .iter()
        .fold(dispatcher, |d, ct| d.with_platform_purpose(ct));
    let dispatcher = if !platform_channel_types.is_empty() {
        dispatcher.with_platform_hooks(PlatformBotHooks {
            bindings: worker_bindings,
            start_token_signer: state.start_token_signer.clone(),
            start_token_seen: state.start_token_seen.clone()
                as std::sync::Arc<dyn ah_bot_manager::JtiSeenSet>,
            room_bindings: Some(worker_room_bindings),
            workspace_access: state.chat_workspace_access.clone(),
            workspace_list: state.chat_workspace_list.clone(),
            picker_state: Some(state.chat_picker_state.clone()),
            attention: state.chat_attention_classifier.clone(),
            rbac_policy: state.chat_rbac_policy.clone(),
            roles_lookup: state.chat_roles_lookup.clone(),
        })
    } else {
        dispatcher
    };
    Some(dispatcher)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_dependencies::MockServerDependencies;
    use std::{
        fs::{File, metadata},
        io::Write,
        path::PathBuf,
    };
    use uuid::Uuid;

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!("ah-rest-server-{}-{}.log", name, Uuid::new_v4()));
            let file = File::create(&path).expect("create log file");
            Self { path, file }
        }

        fn record(&mut self, msg: &str) {
            writeln!(self.file, "{}", msg).expect("write log line");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                if let Ok(meta) = metadata(&self.path) {
                    tracing::info!(
                        "test log available at {} ({} bytes)",
                        self.path.display(),
                        meta.len()
                    );
                } else {
                    tracing::info!("test log available at {}", self.path.display());
                }
            }
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn bind_with_listener_preserves_prebound_socket() {
        let mut log = TestLog::new("bind_with_listener_preserves_prebound_socket");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind dynamic test listener");
        let expected_addr = listener.local_addr().expect("read test listener address");
        log.record(&format!("prebound_addr={expected_addr}"));

        let config = ServerConfig {
            bind_addr: expected_addr,
            ..ServerConfig::default()
        };
        let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
        let server = Server::with_state(config, deps.into_state()).await.expect("server");

        let bound = server
            .bind_with_listener(listener)
            .await
            .expect("attach pre-bound listener without rebinding");
        log.record(&format!("bound_addr={}", bound.local_addr()));
        assert_eq!(bound.local_addr(), expected_addr);
    }

    /// A channel store whose supervisor scan never returns, standing in for a
    /// session database that is write-locked or whose pool waits (a daemon
    /// recorded under a tracer). Everything else is delegated.
    struct StalledSupervisorScan(std::sync::Arc<dyn ah_bot_manager::ChannelStore>);

    #[async_trait::async_trait]
    impl ah_bot_manager::ChannelStore for StalledSupervisorScan {
        async fn create(
            &self,
            tenant: &ah_local_db::TenantContext,
            params: &ah_bot_manager::CreateChannelParams,
        ) -> Result<ah_bot_manager::MaskedChannel, ah_bot_manager::ChannelStoreError> {
            self.0.create(tenant, params).await
        }
        async fn get(
            &self,
            tenant: &ah_local_db::TenantContext,
            id: &str,
        ) -> Result<Option<ah_bot_manager::MaskedChannel>, ah_bot_manager::ChannelStoreError>
        {
            self.0.get(tenant, id).await
        }
        async fn list(
            &self,
            tenant: &ah_local_db::TenantContext,
        ) -> Result<Vec<ah_bot_manager::MaskedChannel>, ah_bot_manager::ChannelStoreError> {
            self.0.list(tenant).await
        }
        async fn update(
            &self,
            tenant: &ah_local_db::TenantContext,
            id: &str,
            update: &ah_bot_manager::ChannelUpdate,
        ) -> Result<ah_bot_manager::MaskedChannel, ah_bot_manager::ChannelStoreError> {
            self.0.update(tenant, id, update).await
        }
        async fn delete(
            &self,
            tenant: &ah_local_db::TenantContext,
            id: &str,
        ) -> Result<(), ah_bot_manager::ChannelStoreError> {
            self.0.delete(tenant, id).await
        }
        async fn set_token(
            &self,
            tenant: &ah_local_db::TenantContext,
            id: &str,
            plaintext: Option<&str>,
        ) -> Result<(), ah_bot_manager::ChannelStoreError> {
            self.0.set_token(tenant, id, plaintext).await
        }
        async fn reveal_token(
            &self,
            tenant: &ah_local_db::TenantContext,
            id: &str,
        ) -> Result<Option<String>, ah_bot_manager::ChannelStoreError> {
            self.0.reveal_token(tenant, id).await
        }
        async fn list_for_supervisor(
            &self,
        ) -> Result<Vec<ah_bot_manager::SupervisorChannelRow>, ah_bot_manager::ChannelStoreError>
        {
            std::future::pending().await
        }
        async fn set_last_error(
            &self,
            tenant: &ah_local_db::TenantContext,
            id: &str,
            reason: &str,
        ) -> Result<(), ah_bot_manager::ChannelStoreError> {
            self.0.set_last_error(tenant, id, reason).await
        }
        async fn list_stats(
            &self,
            tenant: &ah_local_db::TenantContext,
        ) -> Result<Vec<ah_bot_manager::ChannelStats>, ah_bot_manager::ChannelStoreError> {
            self.0.list_stats(tenant).await
        }
        async fn find_by_webhook_secret(
            &self,
            secret: &str,
        ) -> Result<Option<ah_bot_manager::SupervisorChannelRow>, ah_bot_manager::ChannelStoreError>
        {
            self.0.find_by_webhook_secret(secret).await
        }
        async fn count_branded_bots_for_tenant(
            &self,
            tenant: &ah_local_db::TenantContext,
        ) -> Result<u32, ah_bot_manager::ChannelStoreError> {
            self.0.count_branded_bots_for_tenant(tenant).await
        }
    }

    /// Regression (recorded-daemon runs, 2026-11-26): the daemon spawns
    /// `bind_with_listener(..).serve()` and publishes its PID file without
    /// waiting for it, but `bind` awaited the chat-bot supervisor's initial
    /// scan of the channels table before `serve` began. While that query
    /// waited on a busy database, the REST port accepted connections and
    /// answered nothing, not even `GET /api/v1/healthz`, which reads no
    /// database. Liveness must not wait on the database.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn healthz_answers_while_the_bot_supervisor_scan_waits_on_the_database() {
        let mut log =
            TestLog::new("healthz_answers_while_the_bot_supervisor_scan_waits_on_the_database");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind test listener");
        let addr = listener.local_addr().expect("test listener address");
        let config = ServerConfig {
            bind_addr: addr,
            ..ServerConfig::default()
        };
        let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
        let mut state = deps.into_state();
        state.channel_store = std::sync::Arc::new(StalledSupervisorScan(std::sync::Arc::clone(
            &state.channel_store,
        )));
        let server = Server::with_state(config, state).await.expect("server");

        // As the daemon runs it (`ah_cli::daemon::runtime`).
        let serving = tokio::spawn(async move {
            let bound = server.bind_with_listener(listener).await?;
            bound.serve_with_shutdown(std::future::pending()).await
        });

        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("http client");
        let answer = client.get(format!("http://{addr}/api/v1/healthz")).send().await;
        log.record(&format!("healthz answer: {answer:?}"));
        serving.abort();

        let response = answer.expect("healthz answers while the supervisor scan is stalled");
        assert!(
            response.status().is_success(),
            "healthz status {}",
            response.status()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn bind_with_listener_rejects_configured_address_mismatch() {
        let mut log = TestLog::new("bind_with_listener_rejects_configured_address_mismatch");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind dynamic test listener");
        let actual_addr = listener.local_addr().expect("read test listener address");
        log.record(&format!("prebound_addr={actual_addr}"));

        let configured_addr = "127.0.0.1:0".parse().expect("parse configured address");
        let config = ServerConfig {
            bind_addr: configured_addr,
            ..ServerConfig::default()
        };
        let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
        let server = Server::with_state(config, deps.into_state()).await.expect("server");

        let error = match server.bind_with_listener(listener).await {
            Ok(_) => panic!("mismatched listener must be rejected"),
            Err(error) => error,
        };
        log.record(&format!("error={error}"));
        assert_eq!(
            error.to_string(),
            format!(
                "Internal server error: pre-bound listener address {actual_addr} does not match configured server address {configured_addr}"
            )
        );
    }

    /// The rule of `auth::bind_policy` looks at the address the listener really
    /// has: a listener on the IPv4-mapped loopback, which is not a loopback
    /// address to the rule and which only this host reaches, is refused without
    /// a credential although the configuration names `127.0.0.1`. Controls:
    /// with a key the same listener is served, and without one a loopback
    /// listener is.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_address_really_bound_decides_whether_a_credential_is_needed() {
        async fn finish(listen_on: &str, key: Option<&str>) -> Result<SocketAddr, String> {
            let listener = TcpListener::bind(listen_on).await.expect("bind the test listener");
            let config = ServerConfig {
                bind_addr: "127.0.0.1:0".parse().expect("address"),
                api_key: key.map(str::to_string),
                ..ServerConfig::default()
            };
            let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
            let server = Server::with_state(config, deps.into_state()).await.expect("server");
            server
                .finish_bind(listener)
                .await
                .map(|bound| bound.local_addr())
                .map_err(|error| error.to_string())
        }
        const MAPPED: &str = "[::ffff:127.0.0.1]:0";

        let refused = finish(MAPPED, None).await;
        assert_eq!(
            refused,
            Err(
                "Internal server error: refusing to bind unauthenticated REST server to \
                 non-loopback host ::ffff:127.0.0.1; configure a credential (none counts with \
                 [platform] local_identity_fixtures_enabled), or bind REST to 127.0.0.1/::1"
                    .to_string()
            ),
            "the bound address was not checked"
        );

        let with_key = finish(MAPPED, Some("made-up-test-key")).await.expect("served with a key");
        assert_eq!(with_key.ip().to_string(), "::ffff:127.0.0.1");
        let loopback = finish("127.0.0.1:0", None).await.expect("loopback needs no credential");
        assert!(loopback.ip().is_loopback());
    }

    /// The sorted names a local server's dependency tasks should carry:
    /// `names`, plus the repository state fetcher, which starts on a server
    /// with a state directory (the project materializer directory, for an
    /// in-memory database), with its consumers: the workspace feed's commit
    /// producer, which starts whenever the server has a project materializer
    /// directory (both callers give it one of their own, so it never reads
    /// this user's), and the badge periodic merge detector.
    fn expected_dependency_task_names(names: &[&'static str]) -> Vec<&'static str> {
        let mut expected = names.to_vec();
        expected.push(task_names::WORKSPACE_FEED_COMMIT_SWEEP);
        expected.push(task_names::REPOSITORY_FETCHER);
        expected.push(task_names::PLUGIN_REPOSITORY_INTERESTS);
        expected.push(task_names::PLUGIN_REPOSITORY_NOTICES);
        expected.push(task_names::BADGE_PERIODIC_MERGE_DETECTOR);
        expected.sort_unstable();
        expected
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn server_new_owns_and_aborts_dependency_tasks_on_drop() {
        // A project materializer directory of the test's own, so the
        // workspace feed's commit sweep starts without reading this user's.
        let materializer_dir = tempfile::tempdir().expect("materializer dir");
        let mut config = ServerConfig {
            database_path: ":memory:".to_string(),
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            ..ServerConfig::default()
        };
        config.execution.project_materializer_dir = Some(materializer_dir.path().to_path_buf());
        let server = Server::new(config).await.expect("construct production dependencies");
        // Dependency construction spawns seven: the executor, the
        // durable-delivery recovery, the wait-state backfill
        // (`crate::wait_state::start_backfill`, which a single-user server
        // over an in-memory database starts as well), the roster's journal
        // writer and row checks (HHP-M3), and the session topics' eviction
        // and warmth router (HHP-M4 F5, F7).
        assert_eq!(
            server.dependency_tasks.names(),
            expected_dependency_task_names(&[
                task_names::DEPENDENCY_CONSTRUCTION,
                task_names::DEPENDENCY_CONSTRUCTION,
                task_names::DEPENDENCY_CONSTRUCTION,
                task_names::DEPENDENCY_CONSTRUCTION,
                task_names::DEPENDENCY_CONSTRUCTION,
                task_names::DEPENDENCY_CONSTRUCTION,
                task_names::DEPENDENCY_CONSTRUCTION,
                task_names::GITHUB_PAUSE_SWEEPER,
                task_names::WHATSAPP_RATE_LIMIT_SWEEPER,
                task_names::SUGGESTION_AUTO_APPROVAL_REAPER,
                task_names::LOGIN_SURFACE_IDLE_REAPER,
                task_names::LOGIN_REQUEST_EXPIRY_SWEEPER,
                task_names::OPERATION_ORPHAN_SWEEPER,
                task_names::OPERATION_PROGRESS_DRIVER,
                task_names::INBOUND_EMAIL_DISPATCHER,
                task_names::SCHEDULED_TASKS_RUNNER,
                task_names::RATE_LIMIT_WAKE_WORKER,
                task_names::HISTORY_RETENTION,
                task_names::PRACTICE_RESOURCES_RECONCILER,
                task_names::BUDGET_PAUSE_COORDINATOR,
                task_names::PAUSED_PROCESS_RETIRER,
                task_names::TRIP_ESCALATOR,
                task_names::LOGIN_ROTATION,
                task_names::AREQ_LEDGER_REFRESHER,
                task_names::USAGE_BINDING_WRITER,
            ]),
            "local Server::new must own exactly these dependency tasks"
        );
        let handles = server.dependency_tasks.abort_handles();
        assert!(
            handles.iter().any(|handle| !handle.is_finished()),
            "the retained dependency task must be live before Server drops"
        );

        drop(server);
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while handles.iter().any(|handle| !handle.is_finished()) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("dependency-owned tasks did not finish after Server drop");
        assert!(handles.iter().all(tokio::task::AbortHandle::is_finished));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn refused_server_boot_aborts_dependency_tasks() {
        let state_config = ServerConfig::default();
        let deps = MockServerDependencies::new(state_config.clone())
            .await
            .expect("mock dependencies");
        let join = tokio::spawn(std::future::pending::<()>());
        let abort_handle = join.abort_handle();

        let mut invalid_config = state_config;
        invalid_config.deployment_mode = crate::config::DeploymentMode::MultiTenant;
        invalid_config.platform.enabled = true;
        invalid_config.platform.local_identity_fixtures_enabled = false;
        let result = Server::with_state_and_dependency_tasks(
            invalid_config,
            deps.into_state(),
            vec![abort_handle.clone()],
        )
        .await;
        assert!(
            result.is_err(),
            "incomplete real-hosted configuration must refuse boot"
        );

        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !abort_handle.is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("refused boot detached its dependency task");
        assert!(join.await.is_err(), "dependency task must be cancelled");
    }

    /// Verifies ACP gateway binds when enabled in config.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn acp_flag_enables_gateway() {
        let mut log = TestLog::new("acp_flag_enables_gateway");

        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            enable_cors: true,
            // The gateway listens only with a login.
            api_key: Some("made-up-test-key".to_string()),
            acp: {
                AcpConfig {
                    enabled: true,
                    bind_addr: "127.0.0.1:0".parse().unwrap(),
                    ..AcpConfig::default()
                }
            },
            ..ServerConfig::default()
        };

        let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
        let server = Server::with_state(config.clone(), deps.into_state()).await.expect("server");

        let acp_addr = server.acp_bind_addr();
        log.record(&format!("acp_addr_enabled={:?}", acp_addr));
        let bound = acp_addr.expect("ACP gateway should bind when enabled");
        assert_ne!(bound.port(), 0, "gateway should bind to an ephemeral port");

        let mut disabled_config = config;
        disabled_config.acp.enabled = false;
        let deps_disabled =
            MockServerDependencies::new(disabled_config.clone()).await.expect("mock deps");
        let server_disabled = Server::with_state(disabled_config, deps_disabled.into_state())
            .await
            .expect("server");
        log.record(&format!(
            "acp_addr_disabled={:?}",
            server_disabled.acp_bind_addr()
        ));
        assert!(
            server_disabled.acp_bind_addr().is_none(),
            "gateway should remain disabled when flag is off"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn branch_maintenance_worker_is_owned_and_aborted_with_server() {
        // See `server_new_owns_and_aborts_dependency_tasks_on_drop`.
        let materializer_dir = tempfile::tempdir().expect("materializer dir");
        let mut config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            starting_point: Some(ah_config_types::starting_point::StartingPointConfig {
                tracked_refs: Some(vec![ah_config_types::starting_point::TrackedRefConfig {
                    project: "agent-harbor".to_string(),
                    repo_url: "memory://agent-harbor".to_string(),
                    ref_name: "refs/heads/main".to_string(),
                    execution_environments: vec![
                        ah_config_types::starting_point::TrackedExecutionEnvironmentConfig {
                            kind: "local-host".to_string(),
                            name: "host".to_string(),
                            os: "linux".to_string(),
                            arch: "x86_64".to_string(),
                            variant: None,
                            artifact_kind: "filesystem-snapshot".to_string(),
                        },
                    ],
                    refresh_cadence: Some("1h".to_string()),
                    stale_after: None,
                    retention: None,
                }]),
                ..ah_config_types::starting_point::StartingPointConfig::default()
            }),
            ..ServerConfig::default()
        };
        config.execution.project_materializer_dir = Some(materializer_dir.path().to_path_buf());

        let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
        let mut state = deps.into_state();
        state.branch_maintenance_service = Some(crate::state::default_branch_maintenance_service());
        let server = Server::with_state(config, state).await.expect("server");

        assert!(
            server.pending_state.branch_maintenance_shutdown_tx.lock().unwrap().is_some(),
            "configured tracked refs should start a branch-maintenance worker"
        );
        assert_eq!(
            server.pending_state.branch_maintenance_tracked_refs.len(),
            1
        );

        assert_eq!(
            server.dependency_tasks.names(),
            expected_dependency_task_names(&[
                task_names::GITHUB_PAUSE_SWEEPER,
                task_names::WHATSAPP_RATE_LIMIT_SWEEPER,
                task_names::SUGGESTION_AUTO_APPROVAL_REAPER,
                task_names::LOGIN_SURFACE_IDLE_REAPER,
                task_names::LOGIN_REQUEST_EXPIRY_SWEEPER,
                task_names::OPERATION_ORPHAN_SWEEPER,
                task_names::OPERATION_PROGRESS_DRIVER,
                task_names::SCHEDULED_TASKS_RUNNER,
                task_names::RATE_LIMIT_WAKE_WORKER,
                task_names::HISTORY_RETENTION,
                task_names::PRACTICE_RESOURCES_RECONCILER,
                task_names::BRANCH_MAINTENANCE,
                task_names::BUDGET_PAUSE_COORDINATOR,
                task_names::PAUSED_PROCESS_RETIRER,
                task_names::TRIP_ESCALATOR,
                task_names::LOGIN_ROTATION,
                task_names::AREQ_LEDGER_REFRESHER,
                task_names::USAGE_BINDING_WRITER,
            ]),
            "injected local state must own exactly these dependency tasks"
        );
        let handles = server.dependency_tasks.abort_handles();
        let branch_handle = server
            .dependency_tasks
            .handles
            .iter()
            .find(|(name, _)| *name == task_names::BRANCH_MAINTENANCE)
            .map(|(_, handle)| handle.clone())
            .expect("the branch maintenance worker is owned");
        assert!(
            !branch_handle.is_finished(),
            "branch worker must be live before drop"
        );

        drop(server);
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while handles.iter().any(|handle| !handle.is_finished()) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("server drop did not stop every configured product task");
        assert!(handles.iter().all(tokio::task::AbortHandle::is_finished));
    }

    // ========================================================================
    // Fail-closed validation of the REAL-HOSTED surface (no PostgreSQL needed —
    // these drive `validate_security_config` directly, before any pool is opened).
    // ========================================================================

    /// A real-hosted config (multi-tenant + platform + non-fixtures) that, on a
    /// PostgreSQL `database_path`, satisfies every fail-closed invariant. Each test
    /// mutates ONE field to assert the corresponding refusal.
    fn valid_real_hosted_config() -> ServerConfig {
        ServerConfig {
            database_path: "postgres://u:p@localhost/db".to_string(),
            deployment_mode: crate::config::DeploymentMode::MultiTenant,
            jwt_secret: Some("validate-test-secret-long-enough-for-hmac-256-bits".to_string()),
            jwt_issuers: Some(vec!["https://issuer.test".to_string()]),
            jwt_audiences: Some(vec!["agent-harbor-rest".to_string()]),
            platform: crate::config::PlatformConfig {
                enabled: true,
                local_identity_fixtures_enabled: false,
                serving_database_url: Some("postgres://u:p@localhost/db".to_string()),
                worker_database_url: Some("postgres://worker:p@localhost/db".to_string()),
                maintenance_database_url: Some("postgres://jit:p@localhost/db".to_string()),
                org_context_signer: Some(
                    ah_platform_api::test_support::org_context_signer_for_tests(),
                ),
                sdk_token_key: crate::sdk_auth::SdkTokenKey::from_bytes(&[0x51u8; 32]),
                executor_credential_key: ah_local_db::ExecutorCredentialKey::from_bytes(
                    &[0x52u8; 32],
                ),
                sso_secrets_kek: Some((vec![0x42u8; 32], "validate-test-kek".to_string())),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn real_hosted_config_is_accepted() {
        validate_security_config(&valid_real_hosted_config())
            .expect("a complete real-hosted PG config must validate");
        assert!(
            is_real_hosted(&valid_real_hosted_config()),
            "the complete config must select the real-hosted surface"
        );
    }

    /// `[operations.integration-actions]` are operator-global: a multi-tenant
    /// deployment (real-hosted or not) refuses to start with any, while a
    /// single-tenant server keeps them.
    #[test]
    #[serial_test::parallel(env)]
    fn multi_tenant_configs_refuse_an_integration_registry() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("operations.toml");
        std::fs::write(
            &path,
            "[operations.integration-actions.notify]\nurl = \"https://hooks.example.test/n\"\n",
        )
        .expect("write registry");
        let registry = ServerConfig::default()
            .load_toml_file(&path.to_string_lossy())
            .expect("load registry")
            .operations;
        assert_eq!(registry.integration_actions.len(), 1);

        let mut hosted = valid_real_hosted_config();
        hosted.operations = registry.clone();
        let error = validate_security_config(&hosted)
            .expect_err("a real-hosted config with integration actions must be refused")
            .to_string();
        assert!(
            error.contains("do not perform integration operations") && error.contains("notify"),
            "{error}"
        );

        let mut fixtures = valid_real_hosted_config();
        fixtures.platform.local_identity_fixtures_enabled = true;
        fixtures.operations = registry.clone();
        assert!(
            validate_security_config(&fixtures).is_err(),
            "any multi-tenant deployment refuses the operator's registry"
        );

        let single = ServerConfig {
            operations: registry,
            ..ServerConfig::default()
        };
        validate_security_config(&single)
            .expect("a single-tenant server keeps its integration registry");
    }

    /// `[operations.workflow-commands]` names programs on the server: a
    /// deployment that places sessions on the organizations' executors
    /// (real-hosted, with or without its executor gateway) refuses to start
    /// with one, while a deployment whose own executor runs executions —
    /// single-tenant, or the hosted shape's local identity fixtures — keeps
    /// it.
    #[test]
    #[serial_test::parallel(env)]
    fn hosted_configs_refuse_a_server_side_workflow_command_registry() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("operations.toml");
        std::fs::write(
            &path,
            "[operations.workflow-commands.lint-report]\nprogram = \"/opt/tools/lint.sh\"\n",
        )
        .expect("write registry");
        let registry = ServerConfig::default()
            .load_toml_file(&path.to_string_lossy())
            .expect("load registry")
            .operations;
        assert_eq!(registry.workflow_commands.len(), 1);

        for byo in [false, true] {
            let mut hosted = valid_real_hosted_config();
            hosted.platform.byo_executor_enabled = byo;
            hosted.operations = registry.clone();
            let error = validate_security_config(&hosted)
                .expect_err("a hosted config with workflow commands must be refused")
                .to_string();
            assert!(
                error.contains("operations-config") && error.contains("lint-report"),
                "byo={byo}: {error}"
            );
        }

        let mut fixtures = valid_real_hosted_config();
        fixtures.platform.local_identity_fixtures_enabled = true;
        fixtures.operations = registry.clone();
        validate_security_config(&fixtures)
            .expect("the hosted shape's local fixtures run executions on the server's executor");
        let single = ServerConfig {
            operations: registry,
            ..ServerConfig::default()
        };
        validate_security_config(&single)
            .expect("a single-tenant server keeps its workflow-command registry");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn real_hosted_disables_unported_global_supervisors_only_on_strict_topology() {
        assert!(
            !should_start_unported_global_supervisors(&valid_real_hosted_config()),
            "strict real-hosted must keep GitHub, WhatsApp, and auto-approval global loops disabled"
        );

        let mut local = valid_real_hosted_config();
        local.platform.local_identity_fixtures_enabled = true;
        assert!(
            should_start_unported_global_supervisors(&local),
            "fixture/non-hosted behavior must continue starting legacy supervisors"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unified_host_trusts_configured_front_door_origin_hosts() {
        let mut log = TestLog::new("unified-front-door-origin-hosts");
        let mut config = valid_real_hosted_config();
        config.platform.front_door_origin_hosts = crate::config::parse_front_door_origin_hosts(
            " api-origin.agent-harbor.com, ,backup-origin.agent-harbor.com ",
        );
        assert_eq!(
            config.platform.front_door_origin_hosts,
            [
                "api-origin.agent-harbor.com",
                "backup-origin.agent-harbor.com"
            ],
            "origin-host parsing must trim entries and discard empty values"
        );

        let front_door = hosted_front_door_config(&config);
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::HOST,
            axum::http::HeaderValue::from_static("api-origin.agent-harbor.com"),
        );
        headers.insert(
            axum::http::header::ACCEPT,
            axum::http::HeaderValue::from_static("text/html"),
        );
        headers.insert(
            axum::http::HeaderName::from_static("sec-fetch-mode"),
            axum::http::HeaderValue::from_static("navigate"),
        );
        let uri: axum::http::Uri = "/portal".parse().expect("valid app URI");
        let decision = ah_platform_api::front_door::decide(
            &front_door,
            &axum::http::Method::GET,
            &uri,
            &headers,
        );
        log.record(&format!("origin-host decision: {decision:?}"));

        assert!(
            matches!(
                decision,
                ah_platform_api::front_door::FrontDoorDecision::MarketingRedirect { .. }
            ),
            "a configured edge-to-origin host must reach the logged-out navigation flow; log: {}",
            log.path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn sqlite_real_hosted_is_refused() {
        // Forced RLS is PostgreSQL-only; the hosted plane must refuse SQLite.
        let mut c = valid_real_hosted_config();
        c.database_path = "sqlite::memory:".to_string();
        c.platform.serving_database_url = Some("sqlite::memory:".to_string());
        c.platform.worker_database_url = Some("sqlite::memory:".to_string());
        c.platform.maintenance_database_url = Some("sqlite::memory:".to_string());
        let err = validate_security_config(&c)
            .expect_err("a SQLite real-hosted multi-tenant deployment must be refused");
        assert!(
            err.to_string().to_lowercase().contains("postgres"),
            "got: {err}"
        );
        // The topology selects the real-hosted branch; validation then refuses
        // the unsafe backend before dependencies can open it.
        assert!(
            is_real_hosted(&c),
            "platform + multi-tenant + non-fixtures selects strict hosted validation"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn missing_or_aliased_serving_configuration_is_refused() {
        let mut missing_request = valid_real_hosted_config();
        missing_request.platform.serving_database_url = None;
        assert!(
            validate_security_config(&missing_request)
                .unwrap_err()
                .to_string()
                .contains("AH_SERVING_DATABASE_URL")
        );

        let mut missing_maintenance = valid_real_hosted_config();
        missing_maintenance.platform.maintenance_database_url = None;
        assert!(
            validate_security_config(&missing_maintenance)
                .unwrap_err()
                .to_string()
                .contains("AH_MAINTENANCE_DATABASE_URL")
        );

        let mut missing_worker = valid_real_hosted_config();
        missing_worker.platform.worker_database_url = None;
        assert!(
            validate_security_config(&missing_worker)
                .unwrap_err()
                .to_string()
                .contains("AH_WORKER_DATABASE_URL")
        );

        let mut owner_path_retained = valid_real_hosted_config();
        owner_path_retained.database_path = "postgres://owner:p@localhost/db".to_string();
        assert!(
            validate_security_config(&owner_path_retained)
                .unwrap_err()
                .to_string()
                .contains("cannot retain")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn missing_jwt_trust_is_refused() {
        let mut no_issuer = valid_real_hosted_config();
        no_issuer.jwt_issuers = None;
        assert!(
            validate_security_config(&no_issuer)
                .unwrap_err()
                .to_string()
                .to_lowercase()
                .contains("issuer"),
            "missing JWT issuer must be refused (M15 invariant)"
        );

        let mut no_audience = valid_real_hosted_config();
        no_audience.jwt_audiences = None;
        assert!(
            validate_security_config(&no_audience)
                .unwrap_err()
                .to_string()
                .to_lowercase()
                .contains("audience"),
            "missing JWT audience must be refused (M15 invariant)"
        );

        let mut no_secret = valid_real_hosted_config();
        no_secret.jwt_secret = None;
        validate_security_config(&no_secret).expect_err("an empty JWT secret must be refused");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn missing_org_context_signer_is_refused_without_fallback() {
        let mut log = TestLog::new("missing_org_context_signer_is_refused_without_fallback");
        let mut config = valid_real_hosted_config();
        config.platform.org_context_signer = None;
        let error = validate_security_config(&config)
            .expect_err("a real-hosted server without the explicit signer must fail closed");
        log.record(&format!("refused={error}"));
        assert!(error.to_string().contains("AH_ORG_CONTEXT_HMAC_KEY"));
    }

    /// Batch S2: a real-hosted server signs SDK tokens with the deployment's
    /// key and seals executor credential grants with another; without either
    /// it refuses to start, naming the variable, rather than falling back to a
    /// key of its own.
    #[test]
    #[serial_test::parallel(env)]
    fn missing_sdk_token_or_executor_credential_key_is_refused_without_fallback() {
        let mut log = TestLog::new(
            "missing_sdk_token_or_executor_credential_key_is_refused_without_fallback",
        );
        let mut config = valid_real_hosted_config();
        config.platform.sdk_token_key = None;
        let error = validate_security_config(&config)
            .expect_err("a real-hosted server without the SDK token key must fail closed");
        log.record(&format!("no sdk key refused={error}"));
        assert!(error.to_string().contains("AH_SDK_TOKEN_HMAC_KEY"));

        let mut config = valid_real_hosted_config();
        config.platform.executor_credential_key = None;
        let error = validate_security_config(&config)
            .expect_err("a real-hosted server without the credential key must fail closed");
        log.record(&format!("no credential key refused={error}"));
        assert!(error.to_string().contains("AH_EXECUTOR_CREDENTIAL_KEY"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn missing_or_short_sso_kek_is_refused() {
        let mut no_kek = valid_real_hosted_config();
        no_kek.platform.sso_secrets_kek = None;
        assert!(
            validate_security_config(&no_kek)
                .unwrap_err()
                .to_string()
                .to_lowercase()
                .contains("kek"),
            "a missing SSO KEK must be refused (M15-G2 invariant)"
        );

        let mut short_kek = valid_real_hosted_config();
        short_kek.platform.sso_secrets_kek = Some((vec![0u8; 16], "short".to_string()));
        validate_security_config(&short_kek).expect_err("a non-32-byte SSO KEK must be refused");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn hosted_byo_requires_separate_https_gateway_origin() {
        let mut config = valid_real_hosted_config();
        config.platform.byo_executor_enabled = true;
        config.platform.executor_svid_ca_cert_path = Some("/run/ah/executor-ca.pem".into());
        config.platform.executor_svid_ca_key_path = Some("/run/ah/executor-ca-key.pem".into());
        config.platform.executor_trust_domain = Some("agent-harbor.com".to_string());
        assert!(
            validate_security_config(&config)
                .unwrap_err()
                .to_string()
                .contains("AH_EXECUTOR_GATEWAY_URL")
        );

        config.platform.executor_gateway_url = Some("http://exec.example.test".to_string());
        assert!(validate_security_config(&config).unwrap_err().to_string().contains("https://"));

        config.platform.executor_gateway_url = Some("https://agent-harbor.com:443".to_string());
        assert!(
            validate_security_config(&config)
                .unwrap_err()
                .to_string()
                .contains("hostname separate")
        );

        config.platform.executor_gateway_url =
            Some("https://exec.agent-harbor.com:443".to_string());
        validate_security_config(&config).expect("separate HTTPS gateway URL must validate");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn hosted_byo_refuses_missing_shared_ca_identity() {
        let mut config = valid_real_hosted_config();
        config.platform.byo_executor_enabled = true;
        config.platform.executor_gateway_url =
            Some("https://exec.agent-harbor.com:443".to_string());

        let error = validate_security_config(&config).expect_err("missing CA must fail closed");
        assert!(error.to_string().contains("AH_EXECUTOR_SVID_CA_CERT_FILE"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn readiness_fixtures_path_skips_real_hosted_checks() {
        // The OSS / readiness fixtures path (local_identity_fixtures_enabled) is
        // NOT subject to the real-hosted invariants — it may run on SQLite without
        // a KEK / JWT trust, and is never the real-hosted surface.
        let mut fixtures = valid_real_hosted_config();
        fixtures.database_path = "sqlite::memory:".to_string();
        fixtures.platform.local_identity_fixtures_enabled = true;
        fixtures.platform.sso_secrets_kek = None;
        fixtures.jwt_issuers = None;
        fixtures.jwt_audiences = None;
        validate_security_config(&fixtures)
            .expect("the readiness fixtures path must not require the hosted invariants");
        assert!(
            !is_real_hosted(&fixtures),
            "the fixtures path must not select the real-hosted surface"
        );
    }
}

/// The response compression of every route (HHP-M2 X6,
/// `milestones/2026-11-24-Hub-Hot-Path-Performance.milestones.org`): brotli,
/// gzip or zstd at the codecs' fastest level, not their defaults (brotli's
/// default compresses a large JSON list for many milliseconds on the async
/// worker), and never for what is already compressed or must not be
/// buffered: tower-http's default predicate skips small bodies, images, gRPC
/// and `text/event-stream` (SSE), and the AHR download
/// (`application/vnd.ah.ahr`) is skipped too, since a recording's blocks are
/// brotli already.
pub(crate) fn compression_layer() -> CompressionLayer<
    tower_http::compression::predicate::And<
        tower_http::compression::predicate::And<
            tower_http::compression::predicate::DefaultPredicate,
            tower_http::compression::predicate::NotForContentType,
        >,
        tower_http::compression::predicate::NotForContentType,
    >,
> {
    use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate as _};
    CompressionLayer::new()
        .quality(tower_http::CompressionLevel::Fastest)
        .compress_when(
            DefaultPredicate::new()
                .and(NotForContentType::const_new(
                    ah_rest_api_contract::SESSION_RECORDING_AHR_CONTENT_TYPE,
                ))
                // Binary range-addressable chunks (`AHCF`/`AHCR`) are already
                // compressed and must keep `Accept-Ranges: bytes` + `Content-Length`.
                .and(NotForContentType::const_new("application/octet-stream")),
        )
}

#[cfg(test)]
mod compression_tests {
    use axum::{Router, body::Body, http::Request, response::IntoResponse, routing::get};
    use tower::ServiceExt as _;

    async fn encoding_of(app: Router, path: &str) -> Option<String> {
        let response = app
            .oneshot(
                Request::get(path)
                    .header("accept-encoding", "br, gzip")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        response
            .headers()
            .get("content-encoding")
            .map(|value| value.to_str().expect("header").to_string())
    }

    /// HHP-M2 X6: a large JSON body is compressed; the AHR download and an SSE
    /// stream are not.
    #[tokio::test]
    async fn json_is_compressed_and_ahr_and_sse_are_not() {
        let big = "x".repeat(64 * 1024);
        let app = Router::new()
            .route(
                "/json",
                get({
                    let big = big.clone();
                    move || async move {
                        (
                            [("content-type", "application/json")],
                            format!("{{\"a\":\"{big}\"}}"),
                        )
                            .into_response()
                    }
                }),
            )
            .route(
                "/ahr",
                get({
                    let big = big.clone();
                    move || async move {
                        (
                            [(
                                "content-type",
                                ah_rest_api_contract::SESSION_RECORDING_AHR_CONTENT_TYPE,
                            )],
                            big,
                        )
                            .into_response()
                    }
                }),
            )
            .route(
                "/sse",
                get(move || async move {
                    (
                        [("content-type", "text/event-stream")],
                        format!("data: {big}\n\n"),
                    )
                        .into_response()
                }),
            )
            .layer(super::compression_layer());
        assert!(
            encoding_of(app.clone(), "/json").await.is_some(),
            "JSON is compressed"
        );
        assert_eq!(
            encoding_of(app.clone(), "/ahr").await,
            None,
            "the AHR download is not"
        );
        assert_eq!(encoding_of(app, "/sse").await, None, "SSE is not");
    }
}
