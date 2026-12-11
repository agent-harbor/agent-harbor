// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unified daemon/server runtime: the long-lived process that binds
//! the REST listener, control socket, optional ACP IPC endpoint, recording
//! aggregator's task-manager IPC endpoint, and (in SC3+) fleet QUIC endpoint
//! all in one process.
//!
//! The body of this module is the work `ah daemon serve` used to do
//! inline in `daemon::serve::run_serve`. SC2 extracts it so both
//! `ah daemon serve` (the deprecation alias) and `ah server start`
//! (the SC2 destination) can drive the same lifecycle without
//! duplicating the PID-file dance, hot-upgrade dance, socket binds,
//! and signal handling.
//!
//! Public API:
//! - [`UnifiedServerConfig`] — fully resolved inputs (env vars,
//!   defaults, and CLI overrides already applied).
//! - [`run_unified_server`] — runs the server to completion (returns
//!   when the accept loop exits or the OS asks the process to shut down:
//!   SIGTERM/SIGINT on POSIX, a console control event on Windows — see
//!   `ShutdownSignals`).

// `run_unified_server` is cross-platform: the control socket, ACP socket, and
// recording aggregator socket are all bound through `ah_ipc::IpcListener`
// (Unix domain sockets on POSIX, named pipes on Windows) and the REST listener
// is plain TCP. Only two sub-features remain genuinely POSIX-only and stay
// gated at their use sites inside the function:
//
//   * the activation-store runtime-root pin (`AH_ACTIVATION_STORE`), whose
//     live-reference/GC-root lifetime protocol is part of the Unix packaging
//     story, and
//   * daemon hot-upgrade, which hands bound listener fds to a successor across
//     `exec` — a Unix mechanism with no Windows analogue.
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::net::IpAddr;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use ah_rest_server::enrollment::svid::SvidIssuer;

use anyhow::Context;
use anyhow::{Result, bail};
use chrono::Utc;
use tracing::{debug, error, info, warn};

use super::handover::{HandoverPhase, SuccessorHandover};
use super::live_runners::{LiveRunners, startup_stale_session_reconciliation};
#[cfg(unix)]
use super::serve::pin_daemon_runtime_root_if_configured;
use super::serve::{
    bind_rest_listener, configured_inbox_settings, configured_manager,
    configured_semantic_index_embedding, handle_acp_connection, load_daemon_rendezvous_url,
    resolve_active_threshold, resolve_webui_shim_path,
};
use super::shutdown::{OwnedEndpoints, ShutdownWatchdog, StallPoint};
use super::startup_progress::StartupProgress;
use super::upgrade::{
    commit_and_drain, should_fail_upgrade_before_drain, signal_readiness_if_requested,
    test_prepare_delay_if_requested, validate_upgrade_before_drain,
};
use super::{
    DaemonPidFile, RestEndpoint, absolutize, is_pid_alive, read_pid_file_opt,
    write_pid_file_atomic, write_webui_pid_shim,
};

/// Fully-resolved inputs to the unified server. Constructed by
/// [`super::serve::run_serve`] (from `ah daemon serve` `ServeArgs`)
/// and, in SC3+, by `ah server start` from `AccessPointArgs`. Every
/// field is already past env-var / clap default resolution.
#[derive(Clone)]
pub struct UnifiedServerConfig {
    /// Where to publish the PID file. Already absolutized.
    pub pid_file_path: PathBuf,
    /// This start is the per-user startup service (`ah server start
    /// --at-startup`). It never waits on the instance lock: a daemon that
    /// holds it, serving, starting or draining for a hand-over, makes the
    /// service exit at once, and a hand-over that began meanwhile makes it
    /// let go of a lock it just took (Auto-Daemonization.md § Toggling
    /// afterwards, "A hand-over in progress").
    pub startup_service: bool,
    /// Control socket path. Already absolutized.
    pub control_sock_path: PathBuf,
    /// ACP IPC path. `None` disables the ACP listener.
    pub acp_sock_path: Option<PathBuf>,
    /// Task-manager (recording aggregator) IPC path. `None` disables
    /// recording.
    pub task_manager_sock_path: Option<PathBuf>,
    /// REST bind host.
    pub rest_host: IpAddr,
    /// Preferred REST port. `None` allocates the first free port from
    /// the daemon's default range.
    pub rest_port_pref: Option<u16>,
    /// When `true`, the REST listener is not bound and no
    /// `webui.pid` shim is written.
    pub no_rest: bool,
    /// HTTPS for the REST listener from `<dir>/server-chain.crt` and
    /// `<dir>/server.key` (`ah server start --rest-tls-dir`, M7).
    pub rest_tls_dir: Option<PathBuf>,
    /// Allow a non-loopback REST bind without TLS on a hub serving the
    /// bootstrap-token redemption (`--rest-allow-plain-http`, M7).
    pub rest_allow_plain_http: bool,
    /// Override path for the legacy `webui.pid` shim.
    pub webui_pid_file: Option<PathBuf>,
    /// Override path for the recordings directory.
    pub recordings_dir: Option<PathBuf>,
    /// Optional remote server URL for the ACP REST bridge / upstream
    /// AHR uploader.
    pub remote_server: Option<String>,
    /// Target tokens-per-second value forwarded to the M8 tray feed.
    pub target_tokens_per_sec: f64,
    /// The `--manager-*` flags of the Manager's event-fork lifetime, which
    /// outrank the configuration layers.
    pub manager_forks: crate::manager_session_agent::ManagerForkFlags,
    /// Whether this process idles out, and the `--idle-timeout` override of
    /// `daemon.idle-timeout-secs` when one was given
    /// (Auto-Daemonization.md §_Activity and idle shutdown_).
    pub idle_shutdown: crate::daemon::idle::IdleShutdownPolicy,
    /// When `Some(p)` and `p == pid_file_path`, the process performs
    /// the hot-upgrade dance against the existing live daemon.
    pub upgrade_from: Option<PathBuf>,
    /// Optional pre-constructed SVID issuer shared with peer
    /// subsystems in the same process.
    ///
    /// SC2: when `ah server start` hosts both REST and the fleet QUIC
    /// service in one process, the leaf SVIDs handed out via
    /// `POST /api/v1/executors/enroll` must be presentable over the
    /// fleet QUIC channel, which requires both sides to anchor at the
    /// same in-process CA. The runtime injects this issuer into the
    /// REST stack's `EnrollmentService` so subsequent `issue_leaf`
    /// calls chain to the caller-provided CA. `None` keeps the legacy
    /// behavior: each rebuild of `DefaultServerDependencies` mints its
    /// own ephemeral CA, which is fine for the `ah daemon serve`
    /// REST-only path.
    pub svid_issuer: Option<Arc<SvidIssuer>>,

    /// SC3 / LR4: optional pre-constructed presence registry shared
    /// with the fleet-side access point so an in-VM enrollment
    /// daemon's `Hello` (received on the QUIC channel) registers a
    /// presence row in the SAME registry the REST
    /// `/vm-sessions/launch` handler polls. `None` keeps the legacy
    /// behavior: `DefaultServerDependencies` mints a fresh registry
    /// that only REST endpoints see, which is fine for `ah daemon
    /// serve` (no fleet-QUIC listener) but breaks LR4 end-to-end.
    pub executor_presence: Option<Arc<ah_rest_server::executor_presence::ExecutorPresenceRegistry>>,
    /// Shared fleet-assignment host registry.
    ///
    /// Same reason as `executor_presence`: the fleet QUIC accept loop registers
    /// a connected executor as an assignable host, and the REST assignment path
    /// resolves `fleet.requiredHosts` against this registry. Two separate
    /// instances mean an executor registers somewhere no handler reads, which
    /// is why naming a real machine failed while seeded fictional hosts worked.
    pub host_registry: Option<Arc<ah_rest_server::fleet_assignment::DynamicHostRegistry>>,

    /// SC22 D1: optional pre-constructed static executor router. When
    /// `Some`, the runtime installs this exact instance into
    /// `AppState::executor_session_router` instead of creating a
    /// fresh one. The fleet-side `handle_executor_connection` keeps a
    /// clone of the same `Arc<StaticExecutorRouter>` so it can call
    /// `forget_routes_for_executor` on disconnect — without this
    /// sharing, the REST stack and the fleet QUIC service would
    /// observe two different routers and the disconnect cleanup
    /// would be a no-op for the REST side.
    pub executor_session_router:
        Option<Arc<ah_rest_server::executor_routing::StaticExecutorRouter>>,

    /// Self-Hosted-Fleet M3: the hub's persistent token-signing key, loaded
    /// from `ah server start --server-token-key`. When `Some`, bootstrap tokens
    /// are signed with a key derived from it (so a token minted before a
    /// restart still redeems after it) and, when API-key authentication is
    /// configured without an explicit `AH_JWT_SECRET`, so are the sessions the
    /// API-key exchange mints (so `ah login` sessions survive restarts too).
    /// `None` keeps the per-process ephemeral token key.
    pub token_signing_key: Option<Arc<ah_rest_server::enrollment::persistent::TokenSigningKey>>,

    /// Self-Hosted-Fleet M5: the signer of enrolled executors'
    /// recording-upload tokens shared with this process's fleet gateway
    /// (`AccessPointArgs::recording_upload_tokens`). `None`: the REST stack
    /// derives it from its session secret, if it has one.
    pub recording_upload_tokens:
        Option<ah_rest_server::recording_upload_auth::RecordingUploadTokens>,

    /// Account limits (AL10): run the refresh scheduler
    /// (`crate::daemon::account_limits_scheduler`). Set only for a **device
    /// daemon** (`ah daemon serve`, and the auto-daemonization spawn target
    /// `ah server start --no-access-point-loop`); `ah server start`, the fleet
    /// hub and the executor gateway are servers and never run it
    /// (`specs/Account-Limits-Dashboard.md` § Refresh scheduler).
    pub account_limits_scheduler: bool,
    /// The server `[llm-proxy]` section (`specs/Configuration.md`
    /// § "`[llm-proxy]` Section (server)"), taken from the configuration the
    /// command already loaded ([`crate::llm_proxy_client::server_llm_proxy_section`]).
    /// `None` loads the configuration when the server starts.
    pub llm_proxy: Option<ah_rest_server::config::TomlLlmProxyConfig>,
    /// The leaf certificate the fleet listener in this process serves (empty
    /// when there is none). Cloud launches derive their guests' server TLS
    /// pin from it (`crate::agent::cloud_callbacks`).
    pub fleet_server_leaf: crate::agent::cloud_callbacks::ServerLeafCertificate,
    /// Set to `true` once this server has written its PID file (and the
    /// legacy `daemon.pid` shim, when it writes one), so a subsystem of the
    /// same process that adds to the PID file can wait for that event instead
    /// of polling the file under a wall-clock deadline. `ah server start`'s
    /// fleet QUIC listener publishes its endpoint this way
    /// (`specs/Auto-Daemonization.md` § "Startup: what the PID file waits
    /// for"): the unified server's startup can take arbitrarily long (a
    /// recorder slows it by an order of magnitude) and the listener must not
    /// give up on its own process. `None` when nothing in the process waits.
    pub pid_file_written: Option<tokio::sync::watch::Sender<bool>>,
    /// Take in-place hand-over requests (`super::exec_in_place`,
    /// `specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)"). Set for
    /// the per-user daemon only (`ah server start --no-access-point-loop`
    /// without a fleet listener), whose listening sockets are all ones the
    /// exec passes.
    pub exec_in_place: bool,
    /// Where the REST server serves `GET /metrics` (`--metrics-listen`);
    /// `None` serves no metrics (HHP-M1).
    pub metrics_listen: Option<std::net::SocketAddr>,
}

/// Read through `server_secrets::var`: the daemon took its secrets out of its
/// environment at start-up, and several of these names are secrets.
pub(crate) fn nonempty_env(name: &str) -> Option<String> {
    ah_proc_contain::server_secrets::var(name)
        .ok()
        .and_then(|value| (!value.trim().is_empty()).then_some(value))
}

/// The hub's session signing secret: `AH_JWT_SECRET`, or, on an
/// API-key-authenticated hub with a persistent token-signing key, the secret
/// derived from that key (Self-Hosted-Fleet.md §3.3).
///
/// Never derived for an unauthenticated server: a JWT secret alone would make
/// every unauthenticated loopback client fail. This is the one resolution both
/// the REST stack (which signs and verifies sessions and recording-upload
/// tokens) and the fleet gateway (which issues recording-upload tokens to
/// enrolled executors, §3.5) use, so the two cannot disagree about the key.
pub fn session_signing_secret(
    token_signing_key: Option<&ah_rest_server::enrollment::persistent::TokenSigningKey>,
    api_key_auth_configured: bool,
) -> Option<String> {
    nonempty_env("AH_JWT_SECRET").or_else(|| {
        api_key_auth_configured
            .then(|| token_signing_key.map(|key| key.session_jwt_secret()))
            .flatten()
    })
}

/// Whether the process environment configures REST API-key authentication
/// (`AH_API_KEY`, `AH_API_KEY_FILE` or `AH_API_KEYS_DIR`). An unreadable key
/// source counts as not configured here; the REST stack refuses to start on
/// it.
pub fn api_key_auth_configured_from_env() -> bool {
    ah_rest_server::config::ApiKeySources::from_process_env()
        .resolve()
        .is_ok_and(|(shared, named)| shared.is_some() || named.is_some())
        // A bootstrap-token hub (`AH_HUB_STATE_DIR`) requires API-key
        // authentication from its first start, before any key exists, so its
        // sessions are signed with the persistent token key like any API-key
        // hub's.
        || nonempty_env(ah_rest_server::bootstrap_token::STATE_DIR_ENV).is_some()
}

/// Environment variable selecting the daemon's production sandbox VM backend.
///
/// Scoped to the sandbox/`vm-sessions/launch` path only, deliberately distinct
/// from the `ah vm` CLI's `AH_VM_ORCHESTRATOR` so a developer's CLI convenience
/// setting cannot silently flip a production daemon's backend.
// Consumed by the sandbox VM launch path, which is `#[cfg(target_os =
// "linux")]`, and by this module's tests. Gated to match, so a macOS or
// Windows build does not carry it as dead code.
#[cfg(any(target_os = "linux", test))]
pub(crate) const SANDBOX_VM_ORCHESTRATOR_ENV: &str = "AH_SANDBOX_VM_ORCHESTRATOR";

/// Whether the deployment has opted this host's sandbox VM path onto gosti.
///
/// `gosti` (case-insensitive) selects the gosti `vm-harness` binding; unset,
/// `qemu`, and `auto` all keep the default `QemuKvmOrchestrator`. Any other
/// value is treated as "not gosti" and leaves the default in place.
// Consumed by the sandbox VM launch path, which is `#[cfg(target_os =
// "linux")]`, and by this module's tests. Gated to match, so a macOS or
// Windows build does not carry it as dead code.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn sandbox_vm_orchestrator_is_gosti() -> bool {
    nonempty_env(SANDBOX_VM_ORCHESTRATOR_ENV)
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("gosti"))
}

/// How long a starting daemon waits for the instance lock: long enough to ride
/// out a client's momentary liveness probe, short enough to fail promptly when
/// a daemon really is running.
const DAEMON_INSTANCE_LOCK_WAIT: Duration = Duration::from_secs(5);

/// The exit status of a daemon start that found another daemon holding the
/// instance lock (CLI/server.md § `ah server start`). It differs from the
/// status of every other failed start so that a supervisor can tell "a daemon
/// is already serving" from "the daemon could not start": the per-user login
/// unit lists it in `SuccessExitStatus=`, so `Restart=on-failure` does not
/// start the unit again beside the running daemon.
pub const DAEMON_ALREADY_RUNNING_EXIT_STATUS: i32 = 3;

/// A daemon start refused because another daemon holds the instance lock for
/// the same PID file (Auto-Daemonization.md, "The instance lock"). `main`
/// reports it and exits with [`DAEMON_ALREADY_RUNNING_EXIT_STATUS`].
#[derive(Debug)]
pub struct DaemonAlreadyRunning {
    pid_file: PathBuf,
    /// The running daemon's pid, when its PID file names one.
    holder: Option<u32>,
}

impl std::fmt::Display for DaemonAlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let holder = self.holder.map(|pid| format!(" (pid {pid})")).unwrap_or_default();
        write!(
            f,
            "another daemon is already running for {}{holder}: it holds {}",
            self.pid_file.display(),
            ah_server::pidfile::instance_lock_path(&self.pid_file).display()
        )
    }
}

impl std::error::Error for DaemonAlreadyRunning {}

/// Take the per-PID-file daemon instance lock or explain who holds it.
async fn acquire_daemon_instance_lock(
    pid_file_path: &Path,
    wait: Duration,
) -> Result<ah_server::pidfile::DaemonInstanceLock> {
    let deadline = std::time::Instant::now() + wait;
    match ah_server::pidfile::acquire_instance_lock(pid_file_path, deadline).await? {
        Some(lock) => Ok(lock),
        None => Err(DaemonAlreadyRunning {
            pid_file: pid_file_path.to_path_buf(),
            holder: read_pid_file_opt(pid_file_path).ok().flatten().map(|pf| pf.pid),
        }
        .into()),
    }
}

/// SDS5: the control socket's UI-credential minter over the REST server's
/// credential store. The wire kind selects a WebUI login code or the GUI's
/// token; anything else is refused (the control socket mints a
/// connection-bound token as a GUI token, and revokes it through the same
/// store when its connection closes). The control socket calls it only for a
/// peer `ah_server::rpc::server::authorize_ui_credential_peer` accepted.
pub(crate) fn ui_credential_minter_for(
    ui_auth: Arc<ah_rest_server::data_auth::UiAuth>,
) -> ah_server::rpc::server::UiCredentialMinter {
    use ah_core::control_plane_wire::{UI_CREDENTIAL_GUI_TOKEN, UI_CREDENTIAL_LOGIN_CODE};
    use ah_rest_server::data_auth::UiCredentialKind;
    let revoker = Arc::clone(&ui_auth);
    ah_server::rpc::server::UiCredentialMinter::new(
        move |kind| {
            let kind = match kind {
                UI_CREDENTIAL_LOGIN_CODE => UiCredentialKind::LoginCode,
                UI_CREDENTIAL_GUI_TOKEN => UiCredentialKind::GuiToken,
                other => return Err(format!("unknown UI credential kind {other}")),
            };
            ui_auth.mint(kind).map_err(|error| error.to_string())
        },
        move |id| revoker.revoke(id).map_err(|error| error.to_string()),
    )
}

/// Account Limits Dashboard AL2c: the control socket's minter of a capture
/// wrapper's limit-ingest capability (`MintSessionCapability`): a session
/// capability token from the REST server's issuer that grants no data source
/// and names the accounts the wrapper may post limit observations for, and
/// the URL of the token-only session listener it posts them to. The control
/// socket calls it only for a peer
/// `ah_server::rpc::server::authorize_ui_credential_peer` accepted, and
/// releases a connection-bound token's lease through the same issuer when
/// the launcher's connection closes.
pub(crate) fn session_capability_minter_for(
    issuer: Arc<ah_rest_server::sdk_auth::SdkTokenIssuer>,
    session_listener: SocketAddr,
) -> ah_server::rpc::server::SessionCapabilityMinter {
    let session_url = ah_rest_server::data_auth::session_listener_url(session_listener);
    let releaser = Arc::clone(&issuer);
    ah_server::rpc::server::SessionCapabilityMinter::new(
        move |session_id, accounts, binding| {
            let grant = issuer
                .mint_limit_ingest_token(session_id, accounts, binding)
                .map_err(|error| error.to_string())?;
            Ok(ah_server::rpc::server::MintedSessionCapability {
                token: grant.token,
                session_url: session_url.clone(),
                lease: grant.lease,
            })
        },
        move |lease| releaser.release_limit_ingest_lease(lease),
    )
}

/// AQ6: the control socket's starter of a directly launched sandboxed
/// agent's browser session (`MintBrowserSession`;
/// `ah_rest_server::direct_sessions`): the session is recorded in the REST
/// server's state, its token signed by the issuer the session listener
/// verifies, and it lives as long as the lease, which the control socket
/// holds for the launcher's connection. Called only for a peer
/// `ah_server::rpc::server::authorize_ui_credential_peer` accepted.
pub(crate) fn browser_session_minter_for(
    state: ah_rest_server::state::AppState,
    session_listener: SocketAddr,
) -> ah_server::rpc::server::BrowserSessionMinter {
    let session_url = ah_rest_server::data_auth::session_listener_url(session_listener);
    ah_server::rpc::server::BrowserSessionMinter::new(move |session_id, sources, allow_network| {
        let state = state.clone();
        let session_url = session_url.clone();
        async move {
            let started = std::sync::Arc::clone(&state.direct_sessions)
                .start(&state, &session_url, &session_id, &sources, allow_network)
                .await?;
            Ok(ah_server::rpc::server::MintedBrowserSession {
                session_id: started.session_id,
                env: started.env,
                lease: Box::new(started.lease),
            })
        }
    })
}

/// `AH_MANAGER_WORKSPACE_ROOT`: the workspace root repository a Manager is
/// seeded from (`specs/Manager-Agent.md` § The seed). Set, the server starts
/// its Manager on the fresh-spawn mechanism with the default Manager context
/// (`[manager_agent.context]`) and journal window, so Manager conversations
/// get answers; unset, it starts none.
pub const MANAGER_WORKSPACE_ROOT_ENV: &str = "AH_MANAGER_WORKSPACE_ROOT";

/// The fresh-spawn Manager's settings from [`MANAGER_WORKSPACE_ROOT_ENV`], or
/// `None` (logged) when it is unset or unusable. Its sessions' working
/// directory and the proxy-fed feed state sit beside the daemon database,
/// outside any git repository, as the fresh spawn requires.
fn manager_spawn_from_env(
    daemon_db_path: &std::path::Path,
) -> Option<ah_rest_server::manager_fresh_spawn::ManagerSpawnConfig> {
    let root = std::env::var_os(MANAGER_WORKSPACE_ROOT_ENV).filter(|v| !v.is_empty())?;
    let role_prompt = match ah_lib_loader::AhLib::embedded().agent_prompt("Manager-Agent") {
        Ok(prompt) => prompt,
        Err(err) => {
            warn!(%err, "no Manager role prompt; no Manager is started");
            return None;
        }
    };
    let workdir = daemon_db_path.with_file_name("manager-workdir");
    let feed_state = daemon_db_path.with_file_name("manager-feed-state");
    for dir in [&workdir, &feed_state] {
        if let Err(err) = std::fs::create_dir_all(dir) {
            warn!(path = %dir.display(), %err, "could not create a Manager directory; no Manager is started");
            return None;
        }
    }
    Some(ah_rest_server::manager_fresh_spawn::ManagerSpawnConfig {
        seed: std::sync::Arc::new(ah_manager_agent::spawn::ManagerContextSource {
            root: std::path::PathBuf::from(root),
            context: ah_config_types::manager::ManagerContextConfig::default(),
            role_prompt,
            window: ah_manager_agent::seed::JournalWindow::default(),
        }),
        workdir,
        feed_state,
    })
}

/// The task-manager sockets a daemon serves (`specs/Auto-Daemonization.md`
/// AD-AREQ10 and § Sockets and ports).
///
/// A daemon with its own `AH_HOME` (and no `AH_SOCKET_DIR`) configured with
/// either of that home's task-manager sockets — the default
/// `$AH_HOME/run/task-manager/task-manager.sock`, or the transition path
/// `$AH_HOME/task-manager.sock` that an older recorder spawns it with and a
/// hot-upgrade successor inherits from a predecessor's PID file — serves
/// both. Every other daemon serves the one it is configured with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TaskManagerSockets {
    /// The bind and registration order: the transition path first, so that
    /// an in-place exec passes it first and an image that predates `run/`,
    /// which takes the first task-manager socket by role alone, takes the
    /// path it knows.
    bind_order: Vec<PathBuf>,
    /// `$AH_HOME/run/task-manager/task-manager.sock`, when served.
    run: Option<PathBuf>,
}

impl TaskManagerSockets {
    /// The sockets of a daemon configured with `configured` (absolute, or
    /// `None` without recording), in this process's environment.
    fn for_daemon(configured: Option<&Path>) -> Self {
        let layout = ah_core::task_manager_wire::ah_home_task_manager_sockets().map(|layout| {
            ah_core::task_manager_wire::AhHomeTaskManagerSockets {
                run: absolutize(&layout.run),
                legacy: absolutize(&layout.legacy),
            }
        });
        Self::of(configured, layout.as_ref())
    }

    /// [`Self::for_daemon`] with the `AH_HOME` layout passed in.
    pub(crate) fn of(
        configured: Option<&Path>,
        layout: Option<&ah_core::task_manager_wire::AhHomeTaskManagerSockets>,
    ) -> Self {
        let Some(configured) = configured else {
            return Self {
                bind_order: Vec::new(),
                run: None,
            };
        };
        match ah_core::task_manager_wire::daemon_task_manager_socket_paths(configured, layout)
            .as_slice()
        {
            [run, legacy] => Self {
                bind_order: vec![legacy.clone(), run.clone()],
                run: Some(run.clone()),
            },
            paths => Self {
                bind_order: paths.to_vec(),
                run: None,
            },
        }
    }

    /// Every socket, in bind and registration order.
    pub(crate) fn bind_order(&self) -> std::slice::Iter<'_, PathBuf> {
        self.bind_order.iter()
    }

    /// The PID file's `task_manager_sock`: the transition path when both are
    /// served (older readers read only that field), else the one socket.
    pub(crate) fn advertised(&self) -> Option<&PathBuf> {
        self.bind_order.first()
    }

    /// The PID file's `task_manager_run_sock`.
    pub(crate) fn run(&self) -> Option<&PathBuf> {
        self.run.as_ref()
    }

    /// Serve the transition path alone: the `run/` socket's directory was
    /// refused (AD-AREQ10).
    pub(crate) fn drop_run(&mut self) {
        if let Some(run) = self.run.take() {
            self.bind_order.retain(|path| *path != run);
        }
    }
}

/// Removal of a stale on-disk socket file before rebinding it.
///
/// On Unix an abandoned `AF_UNIX` path blocks `bind()` until it is unlinked, so
/// this is load-bearing. On Windows the listener is a named pipe, which the
/// kernel reclaims when its last instance handle closes and which has no
/// filesystem entry to unlink — and for an endpoint written directly as
/// `\\.\pipe\<name>` (what `task_manager_socket_path()` returns there) calling
/// `remove_file` would be an operation against the NPFS device namespace. Skip
/// those explicitly; a plain path that happens to hold a stray regular file
/// left by an older build is still cleaned up.
///
/// With `refuse_live`, a path that another process still serves is refused
/// rather than unlinked, naming that process (`specs/Auto-Daemonization.md`
/// § Sockets and ports). A daemon with a state root of its own
/// ([`daemon_has_own_state_root`]) passes it: the instance lock keeps
/// two daemons of one PID file apart, but a daemon of another `AH_HOME` that
/// names the user's socket would otherwise unlink the live one and take every
/// client that connects afterwards from the user's daemon (issue
/// `2026-11-17-a-daemon-started-under-another-ah-home-takes-over-the-per-user-task-manager-socket-so-new-sessions-never-reach-the-hub`).
/// The user's own daemon does not: its default paths are its own, and it
/// still reclaims them from a stray daemon an older build left there. Nor
/// does a hot-upgrade successor, which rebinds the sockets its drained
/// predecessor hands over.
async fn remove_stale_socket_file(path: &std::path::Path, refuse_live: bool) -> Result<()> {
    if ah_ipc::is_named_pipe_path(path) {
        return Ok(());
    }
    if refuse_live {
        if let SocketOccupant::Live { pid } = socket_occupant(path).await {
            let by = pid.map_or_else(|| "another process".to_string(), |pid| format!("pid {pid}"));
            bail!(
                "{by} is serving the socket {}: refusing to unlink it and take it over. \
                 Stop that process, or give this daemon sockets of its own (AH_SOCKET_DIR, \
                 or the socket flags of `ah daemon serve`)",
                path.display()
            );
        }
    }
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

/// Whether something serves the Unix-domain socket at a path now.
#[derive(Debug, PartialEq, Eq)]
enum SocketOccupant {
    /// Nothing does: the path is missing, not a socket, or its listener is
    /// gone (the connection is refused). Only then is it safe to unlink.
    Stale,
    /// A listener accepted a connection (its pid, when the kernel says), or
    /// could not be told apart from one: a connection still pending after
    /// [`SOCKET_PROBE_TIMEOUT`] (a full accept queue) or refused for another
    /// reason (such as permissions). Matched everywhere, but only the Unix
    /// probe finds one (elsewhere [`socket_occupant`] answers `Stale`).
    #[cfg_attr(not(unix), allow(dead_code))]
    Live { pid: Option<i32> },
}

/// How long [`socket_occupant`] waits for a connection: a listener with a
/// full accept queue keeps a blocking connect waiting indefinitely on Linux.
#[cfg(unix)]
const SOCKET_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(unix)]
async fn socket_occupant(path: &std::path::Path) -> SocketOccupant {
    match tokio::time::timeout(SOCKET_PROBE_TIMEOUT, tokio::net::UnixStream::connect(path)).await {
        Ok(Ok(stream)) => SocketOccupant::Live {
            pid: ah_ipc::PeerProcess::of_unix_stream(&stream).pid(),
        },
        Ok(Err(error))
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) || error.raw_os_error() == Some(libc::ENOTSOCK) =>
        {
            SocketOccupant::Stale
        }
        Ok(Err(_)) | Err(_) => SocketOccupant::Live { pid: None },
    }
}

#[cfg(not(unix))]
async fn socket_occupant(_path: &std::path::Path) -> SocketOccupant {
    SocketOccupant::Stale
}

/// Resolve a local recorder session-socket path for the daemon's
/// `OpenSessionSocketTunnel` resolver (Session-Sharing M12). Maps
/// `(session_id, execution_id)` onto the on-disk topology written by
/// `agent access-point` / `terminal_executor`:
/// `$XDG_RUNTIME_DIR/ah-sess/<short-session-id>/<execution-id>.sock`. Returns a
/// `String` error (the resolver's error channel) when the socket is absent.
/// Build the daemon's `OpenSessionSocketTunnel` resolver (Session-Sharing M12).
/// Exposed so the wiring is exercised by the same code the daemon runs (see the
/// `session_view_remote_via_daemon` integration test), not a test-only copy.
pub fn build_session_socket_resolver() -> ah_server::rpc::server::SessionSocketResolver {
    Arc::new(|session_id: &str, execution_id: &str| {
        let session_id = session_id.to_string();
        let execution_id = execution_id.to_string();
        Box::pin(async move { resolve_local_session_socket(&session_id, &execution_id) })
    })
}

fn resolve_local_session_socket(
    session_id: &str,
    execution_id: &str,
) -> std::result::Result<PathBuf, String> {
    let mut candidates = crate::session_cmd::local_session_socket_dirs_to_search(session_id)
        .into_iter()
        .map(|dir| dir.join(format!("{execution_id}.sock")));
    let candidate = candidates.next().expect("the current location is always searched");
    if candidate.exists() {
        Ok(candidate)
    } else if let Some(legacy) = candidates.find(|legacy| legacy.exists()) {
        Ok(legacy)
    } else {
        Err(format!(
            "no session-socket registered for session={session_id} execution={execution_id} \
             (expected {})",
            candidate.display()
        ))
    }
}

fn resolve_presence_tick_interval() -> Duration {
    std::env::var("AH_PRESENCE_TICK_INTERVAL_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or_else(|| Duration::from_millis(500))
        .max(Duration::from_millis(25))
}

/// Resolve the remote server URL and authenticated [`ServerAccess`] for a
/// daemon instance.
///
/// - When `--remote-server` was passed explicitly, resolves it against the
///   `[servers.<name>]` catalog and `SessionStore` if available, falling back
///   to the raw value if config/catalog resolution is unavailable.
/// - When `--remote-server` was not passed (e.g. when `ah <agent>` auto-spawns
///   the local daemon), activates remote session persistence and workspace
///   proxying if and only if a remote server is configured
///   (`startup.remote_server`, `network.service_base_url`, `AH_REMOTE_SERVER`,
///   `AH_REST_BASE_URL`, or a single enabled `[servers.<name>]` catalog entry)
///   **and** the user has a logged-in session for that server in `SessionStore`
///   (`access.renewal.is_some()`).
pub(crate) fn resolve_daemon_remote_server(
    explicit_remote_server: Option<String>,
    cfg: Option<&crate::config::ConfigResult>,
) -> (Option<String>, Option<crate::server_access::ServerAccess>) {
    match explicit_remote_server {
        Some(value) => {
            if let Some(cfg) = cfg {
                let ctx =
                    crate::server_access::ServerAccessContext::from_config_result(cfg).read_only();
                if let Ok(access) = crate::server_access::resolve_server_access(&value, &ctx) {
                    return (Some(access.url.clone()), Some(access));
                }
            }
            (Some(value), None)
        }
        None => {
            let Some(cfg) = cfg else {
                return (None, None);
            };
            let Ok(url) = crate::login::resolve_server_read_only(None, cfg) else {
                return (None, None);
            };
            let ctx =
                crate::server_access::ServerAccessContext::from_config_result(cfg).read_only();
            match crate::server_access::resolve_server_access(&url, &ctx) {
                Ok(access) if access.renewal.is_some() => (Some(access.url.clone()), Some(access)),
                _ => (None, None),
            }
        }
    }
}

fn spawn_executor_presence_tick_loop(
    presence: Arc<ah_rest_server::executor_presence::ExecutorPresenceRegistry>,
    interval: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let outcomes = presence.tick_all(Instant::now()).await;
            for outcome in outcomes {
                tracing::debug!(
                    executor_id = %outcome.executor_id,
                    from = %outcome.from.as_str(),
                    to = %outcome.to.as_str(),
                    action_count = outcome.actions.len(),
                    "executor presence tick advanced executor state"
                );
            }
        }
    })
}

/// OS shutdown-request source for the daemon's `tokio::select!` shutdown arm.
///
/// The runtime must be able to await "an orderly shutdown was requested"
/// without knowing *which* OS mechanism delivered it, because the mechanisms
/// have no common shape: POSIX delivers real signals, Windows delivers console
/// control events through a completely different API. This type is the seam —
/// [`ShutdownSignals::install`] arms every source that platform offers and
/// [`ShutdownSignals::recv`] resolves with a human-readable name for whichever
/// fired first, purely for the shutdown log line.
///
/// Unix behaviour is byte-identical to the pre-Windows implementation:
/// SIGTERM and SIGINT, installed with the same contexts, reported with the
/// same two strings.
///
/// A daemon bound to a test run ([`super::test_run_binding`]) also takes the
/// release of that binding as a shutdown request, on every platform.
#[cfg(unix)]
struct ShutdownSignals {
    sigterm: tokio::signal::unix::Signal,
    sigint: tokio::signal::unix::Signal,
    test_run: Option<super::test_run_binding::TestRunRelease>,
}

#[cfg(unix)]
impl ShutdownSignals {
    fn install() -> Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            sigterm: signal(SignalKind::terminate()).context("install SIGTERM handler")?,
            sigint: signal(SignalKind::interrupt()).context("install SIGINT handler")?,
            test_run: None,
        })
    }

    async fn recv(&mut self) -> &'static str {
        tokio::select! {
            _ = self.sigterm.recv() => "SIGTERM",
            _ = self.sigint.recv() => "SIGINT",
            reason = test_run_released(self.test_run.as_ref()) => reason,
        }
    }
}

/// The release of a test-run binding, or never without one.
async fn test_run_released(
    release: Option<&super::test_run_binding::TestRunRelease>,
) -> &'static str {
    match release {
        Some(release) => release.released().await,
        None => std::future::pending().await,
    }
}

/// Windows console-control-event counterpart of the POSIX signal set above.
///
/// The mapping is chosen so the daemon reacts to every orderly-termination
/// request Windows can deliver to a console process, which together cover the
/// same ground as SIGINT + SIGTERM:
///
/// * `CTRL_C_EVENT` / `CTRL_BREAK_EVENT` — the interactive interrupts, the
///   direct analogue of SIGINT. `CTRL_BREAK_EVENT` matters in particular
///   because it is the only one of the two that can be *sent* to another
///   process group programmatically (`GenerateConsoleCtrlEvent`), so it is
///   what a supervisor uses in place of `kill -TERM`.
/// * `CTRL_CLOSE_EVENT` / `CTRL_LOGOFF_EVENT` / `CTRL_SHUTDOWN_EVENT` — the
///   system-initiated terminations (console closed, user logging off, machine
///   shutting down), the analogue of SIGTERM. Windows grants only a few
///   seconds after these before killing the process, which is why the shutdown
///   arm's work is limited to aborting the accept loop and dropping the
///   cleanup guards.
///
/// A daemon started detached has no console attached, so these simply never
/// fire; the accept-loop / REST arms of the `select!` still govern its
/// lifetime, exactly as on Unix when no signal arrives.
#[cfg(windows)]
struct ShutdownSignals {
    ctrl_c: tokio::signal::windows::CtrlC,
    ctrl_break: tokio::signal::windows::CtrlBreak,
    ctrl_close: tokio::signal::windows::CtrlClose,
    ctrl_logoff: tokio::signal::windows::CtrlLogoff,
    ctrl_shutdown: tokio::signal::windows::CtrlShutdown,
    test_run: Option<super::test_run_binding::TestRunRelease>,
}

#[cfg(windows)]
impl ShutdownSignals {
    fn install() -> Result<Self> {
        use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_logoff, ctrl_shutdown};
        Ok(Self {
            ctrl_c: ctrl_c().context("install CTRL_C_EVENT handler")?,
            ctrl_break: ctrl_break().context("install CTRL_BREAK_EVENT handler")?,
            ctrl_close: ctrl_close().context("install CTRL_CLOSE_EVENT handler")?,
            ctrl_logoff: ctrl_logoff().context("install CTRL_LOGOFF_EVENT handler")?,
            ctrl_shutdown: ctrl_shutdown().context("install CTRL_SHUTDOWN_EVENT handler")?,
            test_run: None,
        })
    }

    async fn recv(&mut self) -> &'static str {
        tokio::select! {
            _ = self.ctrl_c.recv() => "CTRL_C_EVENT",
            _ = self.ctrl_break.recv() => "CTRL_BREAK_EVENT",
            _ = self.ctrl_close.recv() => "CTRL_CLOSE_EVENT",
            _ = self.ctrl_logoff.recv() => "CTRL_LOGOFF_EVENT",
            _ = self.ctrl_shutdown.recv() => "CTRL_SHUTDOWN_EVENT",
            reason = test_run_released(self.test_run.as_ref()) => reason,
        }
    }
}

fn image_gc_reconciliation_counters(
    outcome: &crate::gc::ImageGcReconcileOutcome,
) -> ah_local_db::ImageGcReconciliationCounters {
    ah_local_db::ImageGcReconciliationCounters {
        adopted_in_flight_builds: outcome.adopted_in_flight_builds,
        deleted_orphaned_cloud_images: outcome.deleted_orphaned_cloud_images,
        stale_locks_removed: outcome.stale_locks_removed,
        partial_finalizations_removed: outcome.partial_finalizations_removed,
        stale_create_intents_removed: outcome.stale_create_intents_removed,
        reclaimed_cloud_storage_cost_micros: outcome.reclaimed_cloud_storage_cost_micros,
    }
}

fn reconcile_startup_image_artifacts(
    db: &ah_local_db::Database,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
    Box::pin(async move {
        let tenant = ah_local_db::TenantContext::default();
        let starting_point_store = ah_local_db::StartingPointStore::new(db.pool(), &tenant);
        let image_gc_reconciliation_store =
            ah_local_db::ImageGcReconciliationStore::new(db, &tenant);
        let image_gc_started_at = Utc::now();
        match crate::gc::ProductionImageGcBackend::with_default_backends_async(db, &tenant).await {
            Ok(backend) => {
                // HHP-M1: timed as the `gc` job.
                match ah_hub_metrics::time_job(
                    ah_hub_metrics::Job::Gc,
                    crate::gc::reconcile_image_artifacts(&starting_point_store, &backend, false),
                )
                .await
                {
                    Ok(outcome) => {
                        let image_gc_finished_at = Utc::now();
                        if let Err(err) = image_gc_reconciliation_store
                            .record_success(
                                ah_local_db::ImageGcReconciliationSource::DaemonStartup,
                                image_gc_started_at,
                                image_gc_finished_at,
                                false,
                                image_gc_reconciliation_counters(&outcome),
                            )
                            .await
                        {
                            warn!(
                                error = %err,
                                "failed to persist image artifact startup reconciliation success"
                            );
                        }
                        if outcome.stale_locks_removed > 0
                            || outcome.partial_finalizations_removed > 0
                            || outcome.stale_create_intents_removed > 0
                        {
                            info!(
                                stale_locks_removed = outcome.stale_locks_removed,
                                partial_finalizations_removed =
                                    outcome.partial_finalizations_removed,
                                stale_create_intents_removed = outcome.stale_create_intents_removed,
                                "reconciled image artifacts before publishing daemon REST endpoint"
                            );
                        }
                    }
                    Err(err) => {
                        let image_gc_finished_at = Utc::now();
                        if let Err(record_err) = image_gc_reconciliation_store
                            .record_failure(
                                ah_local_db::ImageGcReconciliationSource::DaemonStartup,
                                image_gc_started_at,
                                image_gc_finished_at,
                                false,
                                ah_local_db::ImageGcReconciliationCounters::default(),
                                err.to_string(),
                            )
                            .await
                        {
                            warn!(
                                error = %record_err,
                                "failed to persist image artifact startup reconciliation failure"
                            );
                        }
                        warn!(
                            error = %err,
                            "image artifact startup reconciliation failed; continuing with fail-closed GC"
                        );
                    }
                }
            }
            Err(err) => {
                let image_gc_finished_at = Utc::now();
                if let Err(record_err) = image_gc_reconciliation_store
                    .record_unavailable(
                        ah_local_db::ImageGcReconciliationSource::DaemonStartup,
                        image_gc_started_at,
                        image_gc_finished_at,
                        false,
                        err.to_string(),
                    )
                    .await
                {
                    warn!(
                        error = %record_err,
                        "failed to persist image artifact startup reconciliation unavailable status"
                    );
                }
                warn!(
                    error = %err,
                    "image artifact startup reconciliation failed; continuing with fail-closed GC"
                );
            }
        }
    })
}

/// Whether the local resource reconciler runs (`AH_FS_RECONCILE_ENABLED`,
/// default on).
fn fs_reconcile_enabled() -> bool {
    std::env::var(ah_fs_snapshots::reestablish::FS_RECONCILE_ENABLED_ENV)
        .ok()
        .map(|v| !matches!(v.trim(), "0" | "false" | "no" | "off"))
        .unwrap_or(true)
}

/// Start the LOCAL resource reconciler (Task-Resource-Management M3/M4/M10)
/// in the background and return its task. `None` when it is disabled.
///
/// The engine and providers live in `ah-fs-snapshots` (the crate that sees
/// both the provider contract and the ledger); this entry point links them.
/// The task opens the daemon database, runs the startup re-establishment pass
/// (re-mount/re-attach durable branches, reap intents whose on-disk data is
/// gone), the startup reconcile pass and the cleanup-candidate publish, then
/// the background full inventory and the periodic loop, in that order.
///
/// None of it is awaited before the PID file is written. Those passes do work
/// per ledger row — existence probes, lease renewals, re-establishment, reaps
/// — and every one of them is a substrate command (`zfs list`, `zfs set` via
/// the privileged daemon, a mount). On a busy host with a large ledger and a
/// loaded pool they took longer than the hot-upgrade coordinator's 600 s
/// backstop, with the daemon unreachable all that time (issue
/// `2026-10-29-hot-upgrade-successor-stuck-starting`). Accepting connections
/// needs none of it: new launches create their own intents, a resumed session
/// re-mounts its branch on demand, and the periodic pass already runs while
/// the daemon serves (`specs/Task-Resource-Management.md` § 7). All passes are
/// best-effort: a substrate or database error is logged, never fatal.
/// Where the local resource reconciler keeps its intent ledger, and where it
/// publishes its cleanup candidates: the ledger is the host's own file in
/// every mode (the intents name this host's datasets, and another replica of
/// a hub must never act on them); the notification store is the hub's
/// database (`hub`).
fn reconciler_databases(
    hub: &super::hub_database::HubDatabase,
    daemon_db_path: &std::path::Path,
) -> (super::hub_database::HubDatabase, String) {
    (
        super::hub_database::HubDatabase::Sqlite {
            path: daemon_db_path.to_path_buf(),
        },
        hub.url(),
    )
}

fn spawn_local_resource_reconciler() -> Option<tokio::task::JoinHandle<()>> {
    if !fs_reconcile_enabled() {
        info!(
            "Task-Resource-Management: local resource reconciler disabled via AH_FS_RECONCILE_ENABLED"
        );
        return None;
    }
    Some(tokio::spawn(async move {
        // No relative `daemon.sqlite` fallback: a ledger in whatever directory
        // the daemon runs in is not the host's.
        let fs_db_path = match host_resource_ledger_path() {
            Ok(path) => path,
            Err(error) => {
                warn!(
                    %error,
                    "Task-Resource-Management: the daemon database path cannot be resolved; \
                     local resource reconciler not started"
                );
                return;
            }
        };
        if let Some(parent) = fs_db_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let hub_database =
            match super::hub_database::HubDatabase::from_process_env(fs_db_path.clone()) {
                Ok(hub_database) => hub_database,
                Err(err) => {
                    warn!(
                        error = %err,
                        "Task-Resource-Management: the hub database selection is invalid; local \
                         resource reconciler not started"
                    );
                    return;
                }
            };
        // The ledger names this host's datasets, branches and workspaces: it
        // is the host's own file in every mode, where the snapshot service and
        // the resume machinery write it. The cleanup candidates go to the
        // notification store, the hub's database on a PostgreSQL hub
        // (`issues/2026-12-09-on-a-postgresql-hub-the-resource-intent-writers-use-the-local-file-and-the-reconciler-reads-postgresql.org`).
        let (ledger, fs_db_url) = reconciler_databases(&hub_database, &fs_db_path);
        let db = match ledger.open().await {
            Ok(db) => db,
            Err(err) => {
                warn!(
                    error = %err,
                    "Task-Resource-Management: could not open the daemon DB; local resource \
                     reconciler not started"
                );
                return;
            }
        };
        let deployment_id =
            std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "ah-local".to_string());
        let interval_secs = std::env::var("AH_FS_RECONCILE_INTERVAL_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(300);
        let config = ah_fs_snapshots::reconciler::ReconcileConfig::new(deployment_id);
        // The cloned pool is an Arc-backed handle that keeps the file-backed
        // connections alive after `db` drops.
        let pool = db.pool().clone();
        // M10: passing the daemon DB URL turns on the cleanup inbox publish +
        // response-consumer loop, in the same store the REST inbox serves.
        // M16: a control-transport BranchControl gives the reconciler an
        // inventory of logical AgentHarborFS branches; it lists nothing when
        // no AgentHarborFS control plane is mounted.
        let branch_control: std::sync::Arc<dyn ah_fs_snapshots::resource_provider::BranchControl> =
            std::sync::Arc::new(crate::agent::branch::TransportBranchControl::new(None));
        let started = Instant::now();
        // Returns once the startup passes are done; the periodic loop it
        // spawns keeps running detached, as before.
        let _periodic = ah_fs_snapshots::reestablish::spawn_local_reconciler(
            pool,
            config,
            Duration::from_secs(interval_secs.max(1)),
            Some(fs_db_url),
            Some(branch_control),
        )
        .await;
        info!(
            interval_secs,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "Task-Resource-Management M3/M4/M10: startup re-establishment + reconcile + \
             cleanup-candidate publish complete (in the background); periodic reaper running"
        );
    }))
}

/// Whether this daemon holds the machine's reverse stream on each connected
/// server (`GET /api/v1/daemon-channel`).
///
/// Every session of the machine registers under one device id, and a server
/// keeps one reverse stream per device, a newer one replacing the older. So
/// only the user's primary daemon holds it: the one on the default ACP socket
/// that auto-daemonization starts, in an environment that does not isolate its
/// state. A secondary daemon, on a custom `--acp-uds` or an isolated state root,
/// would replace the primary's stream, and be replaced by it in turn.
fn holds_reverse_stream(acp_sock: Option<&Path>, default_acp_sock: &Path, isolated: bool) -> bool {
    !isolated && acp_sock == Some(default_acp_sock)
}

/// Whether this daemon was given a state root of its own: a non-empty
/// `AH_HOME` or `AH_SOCKET_DIR`, or a dev-mode worktree of a `dev` build.
/// Such a daemon's sockets default into that root (a dev-mode worktree's
/// task-manager socket into `ah-dev/<checkout>/`,
/// `specs/Local-State-Channels.md` § State roots), so a live socket at the
/// path it is about to bind is someone else's, and it refuses to take it over
/// ([`remove_stale_socket_file`]).
fn daemon_has_own_state_root() -> bool {
    has_own_state_root(
        |name| std::env::var_os(name),
        ah_domain_types::workspace::get_worktree_suffix,
    )
}

/// The decision behind [`daemon_has_own_state_root`], with the environment
/// and the worktree suffix passed in so it can be tested.
///
/// Dev mode counts as it applies to paths (the worktree suffix), not as the
/// raw `AH_DEV_MODE`: a `release` build ignores `AH_DEV_MODE` and uses the
/// user's own paths, so a release daemon started from a dev shell is the
/// user's daemon and still reclaims them. `worktree_suffix` is asked only when
/// the environment does not already decide.
fn has_own_state_root(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
    worktree_suffix: impl FnOnce() -> Option<String>,
) -> bool {
    ["AH_HOME", "AH_SOCKET_DIR"]
        .iter()
        .any(|name| var(name).is_some_and(|value| !value.is_empty()))
        || worktree_suffix().is_some()
}

/// Whether this daemon's environment gives it state of its own, apart from the
/// user's primary daemon: an `AH_HOME` or `AH_SOCKET_DIR`, or a dev-mode worktree
/// of a `dev` build (a `release` build never takes the worktree suffix).
fn daemon_is_isolated() -> bool {
    std::env::var_os("AH_HOME").is_some()
        || std::env::var_os("AH_SOCKET_DIR").is_some()
        || ah_domain_types::workspace::get_worktree_suffix().is_some()
}

/// The daemon every registration with a connected server names
/// (`specs/Fleet-Observability.md` D6, operator decision of 2026-11-04): the
/// version `ah --version` prints, the commit the build embeds (none for a
/// build that embeds no `GIT_SHA`), and which daemon of the machine this is.
///
/// `primary` is the machine's primary daemon, the one that holds the reverse
/// stream ([`holds_reverse_stream`]); any other daemon names its worktree
/// suffix, or `isolated` when it has none (an `AH_HOME`, an `AH_SOCKET_DIR`
/// or a custom `--acp-uds`), so it is never mistaken for the primary one.
fn registered_daemon(primary: bool) -> ah_rest_api_contract::DirectSessionDaemon {
    let commit = crate::version::GIT_SHA;
    ah_rest_api_contract::DirectSessionDaemon {
        version: Some(ah_rest_api_contract::daemon_version(
            &crate::version::version_string(),
        )),
        commit: (!commit.is_empty()).then(|| commit.to_string()),
        instance: Some(ah_rest_api_contract::daemon_instance(
            ah_domain_types::workspace::get_worktree_suffix().as_deref(),
            !primary,
        )),
    }
    .sanitized()
}

/// Log `daemon_started` once the daemon serves (specs/Fleet-Observability.md
/// § 3.2): what an operator needs to tell this daemon from another one of the
/// machine, or from the one it replaced. `isolated` is a daemon other than the
/// machine's primary one ([`holds_reverse_stream`]). A value the build or the
/// platform does not know is logged as `not reported`.
fn log_daemon_started(pid_file: &DaemonPidFile, isolated: bool) {
    const NOT_REPORTED: &str = "not reported";
    let exe = std::env::current_exe().map_or_else(
        |_| NOT_REPORTED.to_string(),
        |path| path.display().to_string(),
    );
    // Only Unix exposes the parent in the standard library; the field is part
    // of the event on every platform, so elsewhere it is not reported.
    #[cfg(unix)]
    let parent_pid = std::os::unix::process::parent_id().to_string();
    #[cfg(not(unix))]
    let parent_pid = NOT_REPORTED.to_string();
    info!(
        event = "daemon_started",
        version = %pid_file.version,
        commit = %pid_file.commit.as_deref().unwrap_or(NOT_REPORTED),
        exe = %exe,
        pid = pid_file.pid,
        parent_pid = %parent_pid,
        log_file = %pid_file
            .log_file
            .as_ref()
            .map_or_else(|| NOT_REPORTED.to_string(), |path| path.display().to_string()),
        isolated,
        "daemon started"
    );
}

/// Write or remove the queue-location marker beside the daemon database at
/// `database`, at every start (`ah_notification_routing::queue_location`;
/// `specs/Agent-Notification-Channel.md` § "The queue-location marker"): a
/// hub whose agent-notification queue is in PostgreSQL says so, so a reader
/// that finds this daemon gone never reads the file, which holds none of the
/// queue; a daemon on SQLite removes a marker left from an earlier start.
///
/// A failure is logged and does not stop the start. A reader that cannot use
/// the marker fails closed (it does not fall back to the file), so a marker
/// that could not be removed costs a SQLite host its no-daemon fallback, and
/// one that could not be written leaves a PostgreSQL hub's reader as it was
/// before the marker existed.
fn record_queue_location(database: &std::path::Path, postgres: bool) {
    let outcome = if postgres {
        let deployment_id =
            std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "ah-local".to_string());
        ah_notification_routing::queue_location::write_postgres(database, &deployment_id)
    } else {
        ah_notification_routing::queue_location::remove(database)
    };
    if let Err(error) = outcome {
        warn!(
            marker = %ah_notification_routing::queue_location::marker_path(database).display(),
            postgres,
            %error,
            "could not record where the agent-notification queue is"
        );
    }
}

/// Run the unified per-user server until it shuts down.
///
/// The body is boxed: its future is very large (it holds every listener,
/// pool and background service of the daemon across its awaits), and every
/// caller that awaits it inline — `ah daemon serve`, `ah server start`, and
/// through them the whole `ah` command dispatch — would otherwise carry that
/// state in its own frame, on the 16 MiB entrypoint stack every `ah` command
/// runs on (`ah_core::async_entrypoint`).
/// The daemon database this server opens, as an absolute path: the REST
/// server's database and the pid file's `database` both come from here, so
/// `ah server set-password` writes beside the file the server reads even when
/// `AH_DAEMON_DB_PATH` or `AH_HOME` was relative to the server's own working
/// directory (<https://doc.rust-lang.org/std/path/fn.absolute.html>).
/// The host's own `daemon.sqlite`, the resource-intent ledger that the REST
/// server's intent writers and the local reconciler share (FHA-M4 row 6):
/// [`ah_local_db::Database::default_daemon_path`] made absolute, with no
/// relative fallback, so the two can never point at different files.
fn host_resource_ledger_path() -> Result<std::path::PathBuf> {
    let path = ah_local_db::Database::default_daemon_path()
        .context("resolving the host's daemon.sqlite, the resource-intent ledger")?;
    Ok(std::path::absolute(&path).unwrap_or(path))
}

fn opened_daemon_database() -> std::path::PathBuf {
    let database = ah_server::recorder::default_daemon_db_path();
    std::path::absolute(&database).unwrap_or(database)
}

/// SDS3 step 4 (`specs/Encrypted-Chat-History-Database.md` § "Encrypting
/// `daemon.sqlite` (SDS3)"): load the daemon key, open `daemon.sqlite` under
/// it, and install it for every later open of the file in this process
/// (`ah_local_db::daemon_db_key`). Nothing happens unless
/// [`ah_local_db::daemon_db_key::keying_enabled`]: on in a release build on
/// Linux (plan step 6), off in a release build elsewhere, and in a debug
/// build only under the test hook.
///
/// A still-plaintext file is converted only when no other process has it
/// open (decision 3b); otherwise the daemon runs on it as before, logs why,
/// and tries again at its next start. A key that cannot be loaded is fatal
/// only when the file is already encrypted, since the daemon cannot run
/// without its database; a plaintext or missing file stays as it is.
async fn key_daemon_database() -> Result<()> {
    if !ah_local_db::daemon_db_key::keying_enabled() {
        return Ok(());
    }
    let path = opened_daemon_database();
    // Once per file per process: the fleet hub's access point keys before it
    // opens the file for its fleet service, and the unified server it then
    // runs reaches this again (`key_daemon_database_before_opening`).
    let once = {
        let mut keyed = KEYED_DATABASES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match keyed.iter().find(|(keyed, _)| *keyed == path) {
            Some((_, once)) => std::sync::Arc::clone(once),
            None => {
                let once = std::sync::Arc::new(tokio::sync::OnceCell::new());
                keyed.push((path.clone(), std::sync::Arc::clone(&once)));
                once
            }
        }
    };
    once.get_or_init(|| async {
        key_daemon_database_at(path).await.map_err(|error| format!("{error:#}"))
    })
    .await
    .clone()
    .map_err(anyhow::Error::msg)
}

/// The databases this process has keyed (or tried to), each with the
/// outcome of its one keying ([`key_daemon_database`]).
type KeyedDatabases = Vec<(
    std::path::PathBuf,
    std::sync::Arc<tokio::sync::OnceCell<Result<(), String>>>,
)>;
static KEYED_DATABASES: std::sync::Mutex<KeyedDatabases> = std::sync::Mutex::new(Vec::new());

/// SDS3 item 11 (`specs/Encrypted-Chat-History-Database.md` § "Who loads the
/// daemon key"): key `daemon.sqlite` before a caller outside the unified
/// server opens it. The fleet hub's access point (`ah server start
/// --fleet-listen --db-path`) opens the file for its fleet service before it
/// runs the unified server; opened first, a new file would be created
/// without the daemon key installed for it. The unified server's own keying
/// is the same call and does nothing a second time. (Until 2026-12-01 this
/// keying also converted a plaintext file; no start converts one now,
/// SDS-AREQ14.)
pub(crate) async fn key_daemon_database_before_opening() -> Result<()> {
    key_daemon_database().await
}

/// [`key_daemon_database`]'s one keying of `path`.
///
/// An existing plaintext file is left as it is, and the key is not loaded
/// for it: no start converts an existing database, on any platform
/// (SDS-AREQ14, `specs/Encrypted-Chat-History-Database.md` § "Converting an
/// existing database is a gated step"). It is converted only by `ah server
/// encrypt-database`, which an operator runs with a backup and a key escrow.
async fn key_daemon_database_at(path: std::path::PathBuf) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating the directory of {}", path.display()))?;
    }
    if ah_local_db::sqlite_file_is_plaintext(&path)
        .with_context(|| format!("reading the header of {}", path.display()))?
    {
        warn!(
            path = %path.display(),
            "daemon.sqlite is plaintext and stays plaintext: a start never converts an existing \
             database; an operator converts it with `ah server encrypt-database` (SDS-AREQ14)"
        );
        return Ok(());
    }
    let loader = crate::chat_history_cmd::host_daemon_database_key_loader(&path);
    let loaded = tokio::task::spawn_blocking(move || loader.load_or_provision())
        .await
        .context("the daemon key loader stopped unexpectedly")?;
    let key = match loaded {
        Ok(key) => key,
        Err(error) => {
            let encrypted = path.is_file()
                && std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() > 0)
                && !ah_local_db::sqlite_file_is_plaintext(&path).unwrap_or(false);
            if encrypted {
                return Err(anyhow::anyhow!(
                    "{} is encrypted and the daemon key cannot be loaded: {error}",
                    path.display()
                ));
            }
            warn!(path = %path.display(), %error, "the daemon key cannot be loaded; daemon.sqlite stays plaintext (SDS3)");
            return Ok(());
        }
    };
    let (database, keying) = ah_local_db::Database::open_daemon_database(
        &path,
        &ah_local_db::PoolConfig::default(),
        key.clone(),
    )
    .await
    .with_context(|| format!("opening {} under the daemon key", path.display()))?;
    database.close().await;
    match keying {
        ah_local_db::DaemonDatabaseKeying::Keyed => {
            ah_local_db::daemon_db_key::install_daemon_database_key(&path, key);
            info!(path = %path.display(), "daemon.sqlite is encrypted under the daemon key (SDS3)");
        }
        // Logged here as well as by `open_daemon_database`: the daemon's log
        // filter need not include `ah_local_db`'s target. Reached when the
        // file became plaintext after the check above (another process
        // created it meanwhile).
        ah_local_db::DaemonDatabaseKeying::LeftPlaintext(reason) => warn!(
            path = %path.display(),
            %reason,
            "daemon.sqlite is plaintext and stays plaintext: a start never converts an existing \
             database; an operator converts it with `ah server encrypt-database` (SDS-AREQ14)"
        ),
    }
    Ok(())
}

/// Make this process one that never parses a foreign database itself, and
/// install the helpers that do it instead: the session writer helper
/// (`ah_agents::session_writer_helper`) and the generic foreign-database
/// helper (`ah_foreign_helper`), both this build's `ah` (`AH_BIN`, else
/// this executable).
///
/// Isolation is declared first and unconditionally, so a daemon whose
/// executable cannot be located fails every foreign-database operation
/// instead of running it next to the history key (SDS3, "Foreign opens leave
/// the daemon").
pub(crate) fn install_foreign_database_helpers() {
    ah_foreign_helper::require_isolation();
    let program = match std::env::var_os("AH_BIN").filter(|value| !value.is_empty()) {
        Some(launcher) => Ok(std::path::PathBuf::from(launcher)),
        None => std::env::current_exe(),
    };
    match program {
        Ok(program) => {
            ah_foreign_helper::install_for_process(ah_foreign_helper::ForeignHelper::with_program(
                program.clone(),
            ));
            ah_agents::session_writer_helper::install_for_process(
                ah_agents::session_writer_helper::SessionWriterHelper::with_program(program),
            );
        }
        Err(error) => tracing::error!(
            error = %error,
            "could not locate this ah executable; operations on foreign databases (the goose \
             and opencode session writers, cookie stores, Cursor's state) will fail"
        ),
    }
}

/// Run `setup` (a slow, non-fatal startup step) to completion here, or, when
/// `defer`, in the background, returning at once with a value requests wait
/// for (`ah_rest_server::deferred_capability`). The background step logs how
/// long it took, as a startup step does.
///
/// A background step starts only once `database_ready` is: in the image
/// started as the new build of an in-place hand-over, that is the commit
/// point, after the migrations held back until then are applied, so the step
/// never runs against the schema the previous build left (where a new
/// migration it depends on would fail it, leaving its capability off until
/// the next restart). When the start ends before the commit, the step never
/// runs and its readers get `None`. Nothing before the commit may wait for a
/// deferred value, or the start would never reach it.
async fn ready_or_deferred<T>(
    defer: bool,
    database_ready: &ah_rest_server::deferred_capability::Deferred<()>,
    what: &'static str,
    setup: impl std::future::Future<Output = T> + Send + 'static,
) -> ah_rest_server::deferred_capability::Deferred<T>
where
    T: Clone + Send + Sync + 'static,
{
    use ah_rest_server::deferred_capability::Deferred;
    if !defer {
        return Deferred::ready(setup.await);
    }
    let (deferred, init) = Deferred::pending();
    let database_ready = database_ready.clone();
    tokio::spawn(async move {
        if database_ready.get().await.is_none() {
            // The start ended before its commit: dropping `init` releases
            // every reader with `None`.
            return;
        }
        let started = Instant::now();
        let value = setup.await;
        info!(
            step = what,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "deferred startup step finished (in the background, after the image answered)"
        );
        init.set(value);
    });
    deferred
}

pub async fn run_unified_server(config: UnifiedServerConfig) -> Result<()> {
    let result = Box::pin(run_unified_server_inner(config)).await;
    // The new build of an in-place hand-over that cannot start runs the
    // previous build in place instead (`super::exec_in_place`); it returns
    // here only when that is not possible.
    if let Err(error) = &result {
        super::exec_in_place::fall_back_after_failed_start(error);
    }
    result
}

/// Whether this start selects a hub whose state is in PostgreSQL, by the one
/// predicate every writer with no daemon asks too
/// (`ah_domain_types::hub_mode::selects_single_owner_postgres`). A selector
/// that is set but cannot be honoured is an error, not SQLite mode: the start
/// stops before anything opens `daemon.sqlite` or touches the queue-location
/// marker (FHA-M4; ra-cli-start's review of the SessionWrite step).
fn selected_postgres_hub(lookup: impl Fn(&str) -> Option<String>, database: &Path) -> Result<bool> {
    if !ah_domain_types::hub_mode::selects_single_owner_postgres(&lookup) {
        return Ok(false);
    }
    super::hub_database::HubDatabase::from_lookup(lookup, database.to_path_buf())
        .context("resolving the hub database")?;
    Ok(true)
}

async fn run_unified_server_inner(config: UnifiedServerConfig) -> Result<()> {
    // FHA-M4: a hub selection that cannot be honoured stops the start before
    // anything below opens the daemon database or rewrites the marker.
    let postgres_hub_selected =
        selected_postgres_hub(|name| std::env::var(name).ok(), &opened_daemon_database())?;
    // Install shutdown handlers FIRST, before any other work. The B5
    // `sigterm_triggers_graceful_shutdown` integration test can send
    // SIGTERM to the test process within ~40 ms of spawning the daemon,
    // before slow startup steps finish. On Unix we catch SIGTERM/SIGINT;
    // on Windows we catch the console control events (see `ShutdownSignals`).
    let mut shutdown_signals = ShutdownSignals::install()?;
    // Installed as early, for the same reason: a request may arrive at any
    // time once the coordinator sees the PID file. Never resolves for a
    // daemon that does not take in-place hand-overs.
    let mut exec_requests =
        super::exec_in_place::ExecRequests::install(config.exec_in_place, &config.pid_file_path)?;
    super::exec_in_place::log_startup();
    // FHA-M8: before anything touches the database. A hub replica sharing its
    // database is never handed over in place; the new build of such a
    // hand-over stops here, and the previous build keeps serving.
    super::exec_in_place::refuse_a_replica_sharing_its_database()?;
    // The new build of an in-place hand-over opens its databases without
    // migrating them until it commits, right before it serves: until then a
    // failure runs the previous build again, which must find its database as
    // it left it (`specs/Daemon-Hot-Upgrades.md` § "In-place hand-over
    // (macOS)", step 6, "The database"; DBISO-AREQ1). The startup steps
    // before the commit run against the schema as the previous build left
    // it, so a step that reads or writes the rows of a table a migration may
    // change runs at the commit instead, right after the held-back migrations
    // are applied: the start-up reconciliation of the persisted sessions. The
    // REST server serves only after `database_ready`, as the accept loops
    // start only after the commit.
    // Test hook of the in-place hand-over: while the named file exists, this
    // daemon's opens hold back pending migrations, standing in for a previous
    // build that does not know them (`TEST_HOLD_MIGRATIONS_ENV`).
    #[cfg(unix)]
    if let Some(path) = std::env::var_os(ah_server::exec_handover::TEST_HOLD_MIGRATIONS_ENV) {
        ah_local_db::connection::deferred_migrations::hold_while_file_exists(PathBuf::from(path));
    }
    let (database_ready, mut database_ready_init) = if super::exec_in_place::started_as_new_build()
    {
        ah_local_db::connection::deferred_migrations::defer();
        // `exec_handover` is `#[cfg(unix)]`-gated in `ah-server` (in-place
        // hand-over is unix-only; `started_as_new_build()` above always
        // returns `false` off unix, so this body never runs there, but it
        // still has to type-check).
        #[cfg(unix)]
        if std::env::var_os(ah_server::exec_handover::TEST_EXTRA_MIGRATION_ENV).is_some() {
            ah_local_db::connection::deferred_migrations::enable_test_extra_migration();
        }
        let (ready, init) = ah_rest_server::deferred_capability::Deferred::pending();
        (ready, Some(init))
    } else {
        (
            ah_rest_server::deferred_capability::Deferred::ready(()),
            None,
        )
    };
    // SDS3: the goose and opencode session writers parse SQLite databases
    // Agent Harbor did not create. The daemon will hold the history key, which
    // must never share a process with such a parse (the SDS2 isolation rule),
    // so every writer set built in this process runs that work in a helper
    // process of this build's `ah` (`ah session-file writer-helper`).
    install_foreign_database_helpers();
    // SDS3 step 4: key `daemon.sqlite` before anything in this process opens
    // it, so the conversion's exclusivity check sees only other processes.
    key_daemon_database().await?;
    // OpenTelemetry M4: the daemon's own exporter, from its effective
    // `[telemetry.otel]` table (exported into this process's environment by
    // `ah`'s startup, so the sessions it launches inherit the same table);
    // flushed at the end of the shutdown sequence below.
    let daemon_telemetry = crate::telemetry::DaemonTelemetry::install();
    // Before any descriptor is opened: the daemon holds one per SQLite
    // connection and per socket, and a macOS login starts it with a soft limit
    // of 256 (`daemon::nofile`). A failed raise is logged, not fatal: the
    // daemon runs at the limit it was given, as it did before.
    #[cfg(unix)]
    match super::nofile::raise_soft_nofile_limit() {
        Ok(limits) => info!(
            soft_before = limits.before,
            soft_after = limits.after,
            hard = limits.hard,
            "raised the daemon's open-file soft limit"
        ),
        Err(error) => warn!(
            error = %error,
            "could not raise the daemon's open-file soft limit; running at the inherited limit"
        ),
    }
    // APR-AREQ6 (milestone AQ10): a daemon that provisions approval surfaces
    // holds the server's ends of each surface browser's debugging channel,
    // so it is made non-dumpable before it opens anything: another process of
    // the user can then neither attach to it nor read its `/proc/<pid>`
    // entries (`fd/`, `environ`, `mem`). The cost, which is why this is gated
    // on surface provisioning (`AH_LOGIN_AUTO_PROVISION=1`, the only path that
    // creates daemon-held surface ends) rather than done for every daemon: no
    // core dump when it crashes, no debugger or profiler attach without root,
    // and the same-user `/proc` introspection of the daemon is refused while
    // it runs. The PID file publishes the executable identity, runtime root,
    // activation store and `PATH` that
    // `ah_server::current_build::runs_this_package`,
    // `daemon::activate::daemon_runs_installed_version` and
    // `daemon::upgrade::predecessor_path_env` read instead; `ah daemon
    // footprint` measures a daemon it starts itself and reports an fd count
    // it is refused as an error. `debugging_pipe` makes any
    // process that creates the ends non-dumpable regardless, so a daemon
    // started without the setting still never holds one dumpable.
    #[cfg(target_os = "linux")]
    if std::env::var("AH_LOGIN_AUTO_PROVISION").ok().as_deref() == Some("1") {
        match ah_approval_surface::nodump::make_process_non_dumpable() {
            Ok(()) => {
                info!("the daemon provisions approval surfaces and is non-dumpable (APR-AREQ6)")
            }
            Err(error) => warn!(
                error = %error,
                "could not make the daemon non-dumpable; approval surfaces will be refused (APR-AREQ6)"
            ),
        }
    }
    // The activation store's runtime-root pin is part of the Unix packaging /
    // hot-upgrade story (live references + Nix GC roots), which has no Windows
    // counterpart. Skipping it there costs nothing: `AH_ACTIVATION_STORE` is
    // never set by a Windows install.
    #[cfg(unix)]
    let _runtime_root_pin =
        pin_daemon_runtime_root_if_configured().context("pinning daemon runtime root")?;

    let UnifiedServerConfig {
        pid_file_path,
        startup_service,
        control_sock_path,
        acp_sock_path,
        task_manager_sock_path,
        rest_host,
        rest_port_pref,
        no_rest,
        rest_tls_dir,
        rest_allow_plain_http,
        webui_pid_file,
        recordings_dir,
        remote_server,
        target_tokens_per_sec,
        manager_forks,
        idle_shutdown,
        upgrade_from,
        svid_issuer,
        executor_presence,
        host_registry,
        executor_session_router,
        token_signing_key,
        recording_upload_tokens,
        account_limits_scheduler,
        llm_proxy,
        fleet_server_leaf,
        pid_file_written,
        exec_in_place: _,
        metrics_listen,
    } = config;

    // The sessions a previous run left in the recordings directory, taken
    // before this start serves anything: its REST API answers well before the
    // recording aggregator is built below, and a session launched in between
    // (a task posted as soon as `/healthz` answers) is not a leftover for the
    // startup grace to judge (`specs/Auto-Daemonization.md`, the start's
    // recovery of sessions awaiting a recorder).
    let startup_reconciliation_candidates = task_manager_sock_path.as_ref().map(|_| {
        ah_server::recorder::capture_startup_reconciliation_candidates(
            &recordings_dir
                .clone()
                .unwrap_or_else(ah_server::recorder::default_recordings_dir),
        )
    });

    // Account limits (AL11): the REST refresh routes run on the refresh
    // scheduler, which starts after the REST server; both hold this shared
    // handle, and the scheduler is installed into it once it runs. Without a
    // scheduler (`ah server start`, the fleet hub, the executor gateway) it
    // stays empty and the refresh routes answer 503.
    let account_limits_manual_refresh =
        ah_rest_server::account_limits::manual::ManualRefresh::default();
    // Account limits (AL16): the server synchronization state, published by
    // the device daemon's sync worker (started beside the scheduler) and
    // served by the REST list and stream as `sync_status`. Empty in a server.
    let account_limits_sync = ah_rest_server::account_limits::sync::SyncStatusHandle::default();
    // Account limits (AL40): a device daemon answers the account limits reads
    // through its hub, and the sync worker (OBS-M16 (g)) listens to the same
    // relay's stream, so one value is shared by the REST server's config and
    // the worker. A server (the hub itself) has none.
    let account_limits_hub_relay =
        account_limits_scheduler.then(crate::daemon::account_limits_sync::hub_relay_setup);
    // Self-Hosted-Fleet M14: the REST API's view of the connected servers
    // (the local WebUI's fleet target and executor picker, and a task
    // created on a server through this daemon). The upstream broker starts
    // after the REST server and is installed into this shared handle then.
    let fleet_upstream = ah_rest_server::fleet_upstream::FleetUpstreamSlot::default();
    // Badge milestone M6: where the periodic merge detector delivers the
    // user's session-less merge observations: each server that holds one of
    // the request's sessions (D6), the `--remote-server` uploader's under the
    // user's `ah login` credential and each catalog server over its pooled
    // connection. Installed below with the AHR uploader and the direct
    // upstream; empty otherwise, and then the observations reach this
    // daemon's own ledger only.
    let badge_observation_delivery =
        ah_rest_server::badge_periodic_merge::BadgeObservationDeliverySlot::default();

    // Convert to absolute paths so the PID file always records canonical
    // locations (consumers of `control_sock` should not need to know our cwd).
    let control_sock_path = absolutize(&control_sock_path);
    let acp_sock_path = acp_sock_path.as_deref().map(absolutize);
    let task_manager_sock_path = task_manager_sock_path.as_deref().map(absolutize);
    // Every task-manager socket this daemon serves, in the order it binds and
    // registers them: for a daemon with its own `AH_HOME` configured with
    // either of its sockets, both — the transition path
    // `$AH_HOME/task-manager.sock` first, then `$AH_HOME/run/task-manager/task-manager.sock`
    // (`specs/Auto-Daemonization.md` AD-AREQ10) — otherwise the one
    // configured. Registered in this order, an in-place exec passes the
    // transition path first, which is the one an image that predates `run/`
    // takes ([`TaskManagerSockets`]).
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut task_manager_socks = TaskManagerSockets::for_daemon(task_manager_sock_path.as_deref());

    ah_server::paths::ensure_parent_dir(&pid_file_path)
        .with_context(|| format!("creating parent dir for {}", pid_file_path.display()))?;
    // A daemon started under the test harness ends with its test-suite run
    // and its test's home (`daemon::test_run_binding`). Armed before anything
    // slow, so a daemon whose test is gone during its startup still goes;
    // held until this function returns. Nothing is watched in production.
    let _test_run_watch = super::test_run_binding::TestRunBinding::from_process_env(&pid_file_path)
        .map(|binding| {
            let watch = binding.watch();
            shutdown_signals.test_run = Some(watch.release());
            watch
        });
    ah_server::paths::ensure_parent_dir(&control_sock_path)
        .with_context(|| format!("creating parent dir for {}", control_sock_path.display()))?;
    if let Some(acp) = acp_sock_path.as_ref() {
        ah_server::paths::ensure_parent_dir(acp)
            .with_context(|| format!("creating parent dir for {}", acp.display()))?;
    }
    // The `run/` socket's leaf directory, `$AH_HOME/run/task-manager/`, is
    // created owner-only before anything binds in it, or refused when it
    // exists and is not a `0700` directory this user owns (AD-AREQ10, AQ7
    // (b)). Only when no `run/` listener was passed: an image an in-place
    // exec started from a build with `run/` adopts that listener, and one
    // started from an older build (which passes only the transition path),
    // like an overlapping hand-over's successor, runs no other step that
    // creates the directory, so it is made here too.
    //
    // A refused leaf does not fail the start (the manager's ruling of
    // 2026-11-25): the daemon binds nothing there, serves the transition
    // path alone, logs the path and the reason, and publishes the reason in
    // its PID file (`task_manager_run_sock_problem`), which `ah daemon
    // status` prints and the `daemon` health check reports. The same holds
    // on a fresh start and in a hand-over.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut task_manager_run_sock_problem: Option<String> = None;
    #[cfg(unix)]
    if let Some(run) = task_manager_socks.run().cloned() {
        if !super::exec_in_place::adopted(super::exec_in_place::ListenerRole::TaskManager, &run) {
            if let Some(dir) = run.parent() {
                if let Err(error) = ah_core::task_manager_wire::ensure_private_socket_dir(dir) {
                    warn!(
                        path = %dir.display(),
                        %error,
                        "not binding the task-manager socket in its run/ directory; serving \
                         the transition path alone"
                    );
                    task_manager_run_sock_problem = Some(error.to_string());
                    task_manager_socks.drop_run();
                }
            }
        }
    }
    // Every other socket directory is created owner-only as before.
    for tm in task_manager_socks.bind_order() {
        if task_manager_socks.run() == Some(tm) {
            continue;
        }
        ah_server::paths::ensure_parent_dir(tm)
            .with_context(|| format!("creating parent dir for {}", tm.display()))?;
    }

    // One daemon per PID file, enforced by the instance lock it holds for its
    // whole life (Auto-Daemonization.md, "PID file"). Take it BEFORE touching
    // the PID file or sockets: a second daemon must never delete or rebind a
    // running daemon's coordinates, which is what happened when a client that
    // could not see the first daemon's pid removed its PID file. A hot-upgrade
    // successor takes the lock after its predecessor drains (below).
    let is_upgrade_successor = upgrade_from.as_deref() == Some(pid_file_path.as_path());
    // The predecessor a committed hand-over drains: its REST port is bound
    // until it exits, so the REST bind below waits for it
    // (`serve::bind_successor_rest_listener`).
    let mut drained_predecessor: Option<u32> = None;
    // Names every step between here and the PID file in the log and, for a
    // committed hot-upgrade successor, in the hand-over record.
    let mut startup = StartupProgress::new();
    startup.step("taking the daemon instance lock");
    let mut instance_lock = if is_upgrade_successor {
        None
    } else if startup_service {
        // The startup service takes the lock only if it is free now, and
        // keeps it only if no hand-over began meanwhile: waiting would let it
        // take the lock from a predecessor draining for a hand-over, ahead of
        // the successor, or from a successor that failed.
        let lock = acquire_daemon_instance_lock(&pid_file_path, Duration::ZERO).await?;
        if let Some(successor) = super::handover::handover_in_progress(&pid_file_path) {
            drop(lock);
            return Err(DaemonAlreadyRunning {
                pid_file: pid_file_path.clone(),
                holder: Some(successor),
            }
            .into());
        }
        Some(lock)
    } else {
        Some(acquire_daemon_instance_lock(&pid_file_path, DAEMON_INSTANCE_LOCK_WAIT).await?)
    };

    // Hot-upgrade successor bookkeeping: once this successor commits the
    // hand-over, a guard records `failed-after-commit` in the hand-over record
    // if startup then fails before the PID file is published, so the
    // coordinator can report precisely. Defused (and `serving` recorded) when
    // the PID file is written.
    let mut handover_failure_guard: Option<
        scopeguard::ScopeGuard<SuccessorHandover, fn(SuccessorHandover)>,
    > = None;

    // An image started by an in-place exec finds its own pid in the PID file
    // (the exec kept the pid): the file is its own, and it stays in place
    // until this image rewrites it, so no client ever finds it missing.
    let own_pid_file_after_exec = super::exec_in_place::started_by_exec()
        && read_pid_file_opt(&pid_file_path)?
            .is_some_and(|existing| existing.pid == std::process::id());
    // An image started by an in-place exec answers its inherited listeners
    // first: the slow startup steps (the VM launchers' probes, the sandbox-job
    // manager) run in the background, and a request that needs one waits for
    // it (`specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)",
    // "Answering first").
    let defer_slow_startup = super::exec_in_place::started_by_exec();
    // Reject startup if a live daemon already owns the PID file unless this
    // process is explicitly a hot-upgrade successor for that PID file.
    if let Some(existing) = read_pid_file_opt(&pid_file_path)?.filter(|_| !own_pid_file_after_exec)
    {
        if is_pid_alive(existing.pid) {
            if upgrade_from.as_deref() == Some(pid_file_path.as_path()) {
                // Phase 1 — prepare (specs/Daemon-Hot-Upgrades.md § Current
                // implementation). Nothing here is observable by the
                // predecessor: no PID-file or socket change, and no database
                // open, because opening the daemon DB migrates it and a
                // migration this build adds is one the predecessor's build
                // refuses on its next start (DBISO-AREQ1). If the coordinator
                // gives up during this phase it kills us and the predecessor
                // keeps serving untouched.
                let handover = SuccessorHandover::new(&pid_file_path, existing.pid);
                handover.begin();
                let prepared = async {
                    validate_upgrade_before_drain()?;
                    if should_fail_upgrade_before_drain() {
                        bail!(
                            "daemon hot-upgrade fault injection: failing before old daemon drain"
                        );
                    }
                    test_prepare_delay_if_requested().await
                }
                .await;
                if let Err(err) = prepared {
                    handover.record(HandoverPhase::FailedBeforeCommit, Some(format!("{err:#}")));
                    return Err(err);
                }

                // Phase 2 — commit: ask the predecessor to drain and record
                // the outcome (`committed` only once the signal was delivered),
                // atomically with respect to a coordinator abort. A failed
                // signal fails the hand-over before commit and the predecessor
                // keeps serving. From here on this process must take over; it
                // never gives up on a predecessor that is already shutting
                // down.
                //
                // Phase 3 — bounded drain. A predecessor of this build exits
                // within its shutdown watchdog deadline; one that overruns the
                // drain timeout (an older build with an unbounded shutdown) is
                // force-terminated, so the hand-over always completes. The
                // launchd-started successor of DMI-AREQ1 D6 hands over through
                // the same steps (`upgrade::commit_and_drain`).
                commit_and_drain(&handover, existing.pid, &pid_file_path).await?;
                drained_predecessor = Some(existing.pid);
                handover_failure_guard = Some(scopeguard::guard(
                    handover.clone(),
                    mark_handover_failed_after_commit as fn(SuccessorHandover),
                ));
                startup.step("taking the instance lock the predecessor released");
                // Take the instance lock the predecessor just released before
                // anything slow (the database open and migration below, the
                // cold start). Clients treat a held lock as a running daemon,
                // so this keeps one that finds no PID file meanwhile — a
                // recorder reconnecting, a CLI command — from auto-spawning a
                // second daemon that would win the lock from this successor.
                instance_lock = Some(
                    acquire_daemon_instance_lock(
                        &pid_file_path,
                        ah_server::client::daemon_discovery_timeout(),
                    )
                    .await?,
                );
                // From here until the PID file, `starting` names the step.
                startup.step(
                    "publishing the salvage-window extension (opens and migrates the daemon database)",
                );
                startup.report_into(handover.clone());
                super::upgrade::exit_after_commit_if_asked().await?;

                // Durable-Execution-State-and-HA M6 (§6) — coordinated upgrade.
                // A hot upgrade is a PLANNED crash: the reconciler must NOT reap
                // a `running` cloud-session lease just because the daemon is
                // bouncing. Right after the predecessor has drained (and before
                // this successor's reconciler starts), publish this
                // successor's version in `server_nodes` AND extend the salvage
                // window (durably, in DB time) for the drain interval, so the
                // successor's reconciler startup pass salvages still-reachable
                // executors/leases (they re-heartbeat over fleet QUIC) instead
                // of reaping them. The extension survives the bounce precisely
                // because it is durable. Best-effort: a failure here never
                // blocks the upgrade — the reconciler still honours its
                // configured salvage window, only the extra extension is lost.
                {
                    // Not the discovery timeout: this durably widens the
                    // reconciler's salvage window, during which leases and
                    // executors that really died are not reaped. A harness
                    // that raises `AH_DAEMON_DISCOVERY_TIMEOUT` to hours must
                    // not stretch that window with it, so it stays at the
                    // 120 s the drain has always been granted.
                    let drain_interval = ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT;
                    // An invalid selection stops the start (it would stop it
                    // moments later at the hub database resolution anyway): the
                    // hub never substitutes SQLite for a PostgreSQL selection.
                    let upgrade_database = super::hub_database::HubDatabase::from_process_env(
                        ah_server::recorder::default_daemon_db_path(),
                    )
                    .context("resolving the hub database for the hot-upgrade salvage extension")?;
                    match upgrade_database.open().await {
                        Ok(db) => {
                            let deployment_id = std::env::var("AH_DEPLOYMENT_ID")
                                .unwrap_or_else(|_| "ah-local".to_string());
                            let node_id = std::env::var("AH_NODE_ID").unwrap_or_else(|_| {
                                format!(
                                    "{}-{}",
                                    gethostname::gethostname().to_string_lossy(),
                                    std::process::id()
                                )
                            });
                            let reattach_window = executor_presence
                                .as_ref()
                                .map(|p| p.cfg().reattach_window)
                                .unwrap_or(
                                    ah_rest_server::executor_presence::PresenceConfig::production()
                                        .reattach_window,
                                );
                            crate::agent::reconciler::publish_upgrade_salvage_extension(
                                db.pool(),
                                &deployment_id,
                                &node_id,
                                env!("CARGO_PKG_VERSION"),
                                reattach_window,
                                drain_interval,
                            )
                            .await;
                        }
                        Err(err) => {
                            warn!(
                                error = %err,
                                "M6: could not open the lease DB to extend the salvage window for hot upgrade; proceeding with the configured window"
                            );
                        }
                    }
                }

                if let Ok(raw) = std::env::var("AH_DAEMON_UPGRADE_REBIND_DELAY_MS") {
                    let delay_ms = raw
                        .parse::<u64>()
                        .with_context(|| "parsing AH_DAEMON_UPGRADE_REBIND_DELAY_MS")?;
                    if delay_ms > 0 {
                        startup.step("test hook: delaying the rebind");
                        info!(
                            delay_ms,
                            "delaying daemon rebind for deterministic hot-upgrade tests"
                        );
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                }
            } else {
                bail!(
                    "daemon already running at {} (pid {})",
                    pid_file_path.display(),
                    existing.pid
                );
            }
        } else {
            warn!(
                pid = existing.pid,
                path = %pid_file_path.display(),
                "stale daemon PID file detected; replacing"
            );
        }
        let _ = fs::remove_file(&pid_file_path);
    }

    if instance_lock.is_none() {
        // The drained predecessor releases the lock as it exits.
        instance_lock = Some(
            acquire_daemon_instance_lock(
                &pid_file_path,
                ah_server::client::daemon_discovery_timeout(),
            )
            .await?,
        );
    }
    // Held for the daemon's whole life and released explicitly at the end of
    // the shutdown sequence, right after the PID file (see below).
    let instance_lock_guard = instance_lock;

    // Pre-clean any stale sockets so `lifecycle::bind_paths` can bind
    // without racing against itself; `bind_paths` also clears them but
    // doing it here keeps the PID file write and socket bind consistent.
    // A socket an in-place exec passed is this image's own and stays bound.
    let refuse_live = !is_upgrade_successor && daemon_has_own_state_root();
    use super::exec_in_place::{ListenerRole, adopted};
    if !adopted(ListenerRole::Control, &control_sock_path) {
        remove_stale_socket_file(&control_sock_path, refuse_live).await?;
    }
    if let Some(acp) = acp_sock_path.as_ref().filter(|acp| !adopted(ListenerRole::Acp, acp)) {
        remove_stale_socket_file(acp, refuse_live).await?;
    }
    for tm in task_manager_socks.bind_order() {
        if !adopted(ListenerRole::TaskManager, tm) {
            remove_stale_socket_file(tm, refuse_live).await?;
        }
    }

    startup.step("reading the REST API keys");
    // M8: shared tray-metrics aggregator. Constructed once and shared
    // between the recording aggregator (producer) and the REST server's
    // AppState (consumer). When the daemon runs without recording, we
    // still construct the aggregator so the SSE endpoint serves an
    // empty snapshot rather than a 503.
    let tray_metrics = Arc::new(
        ah_rest_server::tray_metrics::TokenRateAggregator::with_threshold(
            target_tokens_per_sec,
            resolve_active_threshold(),
        ),
    );
    // `None` for a hot-upgrade successor, which adopts its predecessor's
    // sessions and so runs neither startup pass. Any other start reconciles
    // every session its predecessor left, sparing only those whose own
    // runner lives (`live_runners`) or whose recorder returns or still lives.
    let startup_reconciliation = startup_stale_session_reconciliation(
        upgrade_from.as_deref(),
        std::env::var_os("AH_ACTIVATION_STORE").map(PathBuf::from).as_deref(),
    );
    if let Some(live_runners) = startup_reconciliation.as_ref() {
        let mut sessions: Vec<String> = live_runners.sessions().into_iter().collect();
        if !sessions.is_empty() {
            sessions.sort();
            info!(
                ?sessions,
                "the startup reconciliation spares the sessions whose runner process lives"
            );
        }
    }
    // Self-Hosted-Fleet M3: the shared key may come from `AH_API_KEY` or the
    // file `AH_API_KEY_FILE`, and named per-client keys from the directory
    // `AH_API_KEYS_DIR`. Resolve them up front so a broken key file fails
    // startup instead of starting a server that rejects every client.
    let (env_api_key, env_named_api_keys) =
        ah_rest_server::config::ApiKeySources::from_process_env()
            .resolve()
            .map_err(anyhow::Error::msg)
            .context("reading the REST API keys")?;
    // One-Click-Cloud-Launchers: a hub with a state directory
    // (`AH_HUB_STATE_DIR`) serves the first-boot bootstrap-token redemption and
    // authenticates with the owner key it mints. An unreadable state is
    // refused here, like a broken key file: starting with fewer credentials
    // than the operator provisioned would lock the owner out silently.
    let bootstrap_state = ah_rest_server::bootstrap_token::BootstrapState::from_process_env()
        .map_err(anyhow::Error::new)
        .context("opening the hub bootstrap state (AH_HUB_STATE_DIR)")?
        .map(Arc::new);
    let api_key_auth_configured =
        env_api_key.is_some() || env_named_api_keys.is_some() || bootstrap_state.is_some();
    // Without an explicit `AH_JWT_SECRET`, an API-key-authenticated hub with a
    // persistent token-signing key signs its exchanged sessions with a secret
    // derived from that key, so `ah login` works out of the box and sessions
    // survive restarts. Never derived for an unauthenticated server: a JWT
    // secret alone would make every unauthenticated loopback client fail.
    let env_jwt_secret =
        session_signing_secret(token_signing_key.as_deref(), api_key_auth_configured);
    let rest_auth_configured = env_jwt_secret.is_some() || api_key_auth_configured;
    // The scheme of this daemon's own REST URL (M7: HTTPS with `--rest-tls-dir`).
    let rest_scheme = if rest_tls_dir.is_some() {
        "https"
    } else {
        "http"
    };
    // The daemon database the recording aggregator indexes recordings in:
    // the handle, not only its pool, so the aggregator's marks go through
    // the database's group committer (RA-M1a).
    let mut recording_index_db: Option<ah_local_db::Database> = None;
    // The REST server's task controller, handed to the recording aggregator so
    // an ACP client that registers for prompts on `task_manager_sock` lands in
    // the registry `ah session prompt` delivers through. `None` without REST,
    // in which case the aggregator refuses such a registration.
    // Self-Hosted-Fleet M20: the REST state the daemon answers a connected
    // server's attach and diff requests from. `None` without REST.
    let mut direct_upstream_state: Option<ah_rest_server::state::AppState> = None;
    // FHA-M8 (G1): the sessions this replica owns once the REST start-up's
    // reconciliation has adopted its expired peers' ones; `None` on a single
    // node. The recording aggregator's own startup pass is limited to them.
    let mut replica_owned_sessions: Option<HashSet<String>> = None;
    // FHA-M8 (G1): the least the recording aggregator's startup pass waits:
    // with peers, one node lease lifetime (set once the replica identity is
    // resolved, in the REST start-up below); zero on a single node.
    let mut replica_startup_grace_floor = Duration::ZERO;
    let mut prompt_subscriber_controller: Option<
        Arc<dyn ah_rest_server::dependencies::TaskController>,
    > = None;

    // Task-Resource-Management M3/M4/M10: the LOCAL resource reconciler. Its
    // startup passes run in the background and are NOT awaited before the PID
    // file is written (see `spawn_local_resource_reconciler`).
    startup.step("local resource reconciler (background)");
    let _fs_reconciler = spawn_local_resource_reconciler();

    // The leak GC (`specs/Task-Resource-Management.md` § "Owner death and the
    // leak GC"): periodically end this user's orphaned sandboxes and destroy
    // the Agent Harbor ZFS objects its owner registry attributes to a dead
    // owner past the retention bounds. It covers what the ledger reconciler
    // above cannot: objects whose ledger was a deleted test database, and
    // retained snapshots, which the reconciler never reaps. Detached; the
    // first pass runs one interval after startup. `AH_LEAK_GC_ENABLED=0`
    // turns it off.
    #[cfg(unix)]
    let _leak_gc = crate::leak_sweeper::spawn_periodic();

    // Federated-Remote-Daemon M1: one persistent, authenticated upstream
    // connection per enabled `[servers.<name>]` entry (`specs/Remote-Mode.md`
    // §3.1). Built here so the REST stack can attach the tray aggregator to it
    // and the control socket can report it; it starts connecting below, once
    // its observers are attached.
    let servers_catalog_path = ah_rest_server::connected_servers::servers_config_path();
    let server_pool = crate::daemon::server_pool::build(
        crate::server_access::ServerAccessContext::discover(),
        &servers_catalog_path,
    );

    // Bind the REST listener once and retain it through server construction.
    // In particular, port 0 must remain an atomic OS allocation: reading the
    // assigned port and dropping the listener before `Server` re-binds would
    // create a TOCTOU window where another process can claim the port.
    // Breakage Ingestion BI5b: the device daemon is the installation's one
    // sender of breakage reports (`specs/Breakage-Ingestion-API.md`
    // § Architecture). Its outbox is fed by the local
    // `POST /api/v1/breakage-reports/outbox` route and, in process, by the
    // account limits scheduler (milestone AL22), and drained by the sender
    // loop, which asks the consent gate (rebuilt from the configuration)
    // before every cycle, so nothing is sent until the operator ran
    // `ah breakage-reports enable`. Servers hold no outbox.
    let breakage_reports = if account_limits_scheduler {
        crate::breakage_reports_cmd::daemon_outbox_service()
    } else {
        None
    };
    if let Some(service) = &breakage_reports {
        // Detached: the task ends with the runtime when the daemon exits.
        let _sender = crate::breakage_reports_cmd::spawn_daemon_sender(Arc::clone(service));
    }
    // Federated-Remote-Daemon M3: the session routing table calls a session
    // local when the store behind this daemon's REST API holds it — the store
    // the CLI's local path reads. `None` without a REST server.
    let mut local_session_store: Option<Arc<dyn ah_rest_server::models::SessionStore>> = None;
    // The REST executor, whose running sessions hold the daemon up past its
    // idle timer: they end with the daemon. `None` without a REST server.
    let mut idle_session_controller: Option<Arc<dyn ah_rest_server::dependencies::TaskController>> =
        None;
    // The executors this daemon's fleet listener and REST stack track (the
    // VM-session path starts it with `--fleet-listen`). Fleet traffic never
    // touches the IPC sockets or the REST middleware, so a tracked executor
    // holds the idle timer itself. The REST stack's registry is the shared one
    // when the caller passed one in, and its own otherwise.
    let mut idle_executor_presence = executor_presence.clone();
    // Every IPC connection and REST request is recorded here; the idle
    // watcher (Phase 5) reads it (Auto-Daemonization.md §_Activity and idle
    // shutdown_).
    let activity = crate::daemon::idle::DaemonActivity::new();
    startup.step("binding the REST listener and building the REST stack");
    // The supervised-launch gate the control socket serves; none without the
    // REST stack, whose task executor performs the launch.
    let mut supervised_launch_gate: Option<
        std::sync::Arc<ah_server::supervised_launch::SupervisedLaunchGate>,
    > = None;
    // `hub_queue` is `Some` on a hub in the single-owner PostgreSQL mode, holding
    // its queue and feed when they are open: on such a hub the control socket's
    // queue writer never writes the per-host file
    // (`super::queue_writer::DaemonQueueWriter::for_hub`).
    // `hub_registry` likewise holds the hub's database, which the control
    // socket's session writer performs the registry, limit and ledger writes
    // on (`super::session_writer::DaemonSessionWriter::for_hub`): `Some(None)`
    // on a hub whose daemon runs without its REST server.
    let hub_registry: Option<Option<ah_local_db::Database>>;
    // The start-up reconciliation of the persisted sessions, when the image
    // started as the new build of an in-place hand-over must run it after its
    // commit (it is then run right after the held-back migrations are applied).
    let mut session_reconciliation_after_commit: Option<
        std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<StartupSessionReconciliation>> + Send>,
        >,
    > = None;
    // What the start-up reconciliation decided, once it ran (before the REST
    // stack is built on a fresh start, at the commit in the image started as
    // the new build of an in-place hand-over); `None` when it did not run.
    let mut startup_sessions: Option<StartupSessionReconciliation> = None;
    let (rest_endpoint, rest_join, rest_started_at, credential_minters, hub_queue) = if no_rest {
        // No server, so no store: on a PostgreSQL hub the queue is not open.
        let postgres_hub = postgres_hub_selected;
        record_queue_location(&opened_daemon_database(), postgres_hub);
        hub_registry = postgres_hub.then_some(None);
        (None, None, None, None, postgres_hub.then_some(None))
    } else {
        if !rest_host.is_loopback() && !rest_auth_configured {
            bail!(
                "refusing to bind unauthenticated daemon REST to non-loopback host {rest_host}; \
                 set AH_API_KEY or AH_JWT_SECRET, or bind REST to 127.0.0.1/::1"
            );
        }

        // M7: a hub that serves the bootstrap redemption sends the token and
        // the owner key it mints over this listener; off loopback that must
        // not be clear text unless the operator says so.
        if rest_tls_dir.is_none()
            && !rest_host.is_loopback()
            && bootstrap_state.is_some()
            && !rest_allow_plain_http
        {
            bail!(
                "refusing to serve the bootstrap-token hub over plain HTTP on non-loopback host \
                 {rest_host}; pass --rest-tls-dir <DIR> (or AH_REST_TLS_DIR), or \
                 --rest-allow-plain-http when TLS ends in front of the hub"
            );
        }

        // M7: the first-start init of a hub without a first-boot unit (the
        // container image): certificates for an empty `--rest-tls-dir` and the
        // pinned bootstrap token. After the refusals above (a refused start
        // leaves no state behind) and before the certificate directory is
        // opened and anything listens. A failure stops the start. Idempotent,
        // so the appliance's own run (its first-boot unit runs `Before=` the
        // hub) changes nothing. The outcome is logged without any secret.
        match crate::server::first_start::run_from_env(rest_tls_dir.as_deref(), rest_host)
            .context("first-start init of the hub (AH_HUB_STATE_DIR)")?
        {
            crate::server::first_start::FirstStart::NotAHub => {}
            crate::server::first_start::FirstStart::Claimed => {
                info!("first-start init: the hub is claimed, nothing changed");
            }
            crate::server::first_start::FirstStart::Initialised {
                certificates_created,
                outcome,
            } => info!(
                certificates_created,
                token = match outcome {
                    crate::server::bootstrap_token::Outcome::Initialised { .. } =>
                        "a new bootstrap token was minted",
                    _ => "the pending bootstrap token was left unchanged",
                },
                "first-start init done"
            ),
        }

        // M7: HTTPS from the certificate directory. Opened before anything
        // binds so a missing file, a key of the wrong owner or mode, or a key
        // that does not match refuses the start with the reason.
        let rest_tls = match &rest_tls_dir {
            Some(dir) => Some(Arc::new(
                ah_rest_server::tls_serve::TlsDirSource::open(dir).with_context(|| {
                    format!("loading the REST TLS files from {}", dir.display())
                })?,
            )),
            None => None,
        };

        // The listener an in-place exec passed (the same port, never closed
        // in between), else a fresh bind.
        let rest_listener = match super::exec_in_place::adopt_tcp_listener(
            ListenerRole::Rest,
            rest_host,
            rest_port_pref,
        ) {
            Some(listener) => listener,
            None => match (drained_predecessor, rest_port_pref) {
                (Some(predecessor), Some(port)) => {
                    super::serve::bind_successor_rest_listener(
                        rest_host,
                        port,
                        predecessor,
                        super::serve::SUCCESSOR_REST_PORT_WAIT,
                    )
                    .await
                }
                _ => bind_rest_listener(rest_host, rest_port_pref).await,
            }
            .context("binding REST listener for daemon-hosted server")?,
        };
        super::exec_in_place::register_listener(ListenerRole::Rest, &rest_listener);
        let bound: SocketAddr = rest_listener.local_addr().context("reading REST local_addr")?;
        // SDS5: the token-only session listener, the one daemon port a
        // sandbox may reach (`ah_rest_server::data_auth`). Always loopback,
        // on an OS-assigned port, bound now for the same TOCTOU reason as the
        // REST listener. Sessions this daemon launched before an in-place
        // exec still hold its address, so the exec passes it too.
        let session_host = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
        let session_listener = match super::exec_in_place::adopt_tcp_listener(
            ListenerRole::Session,
            session_host,
            None,
        ) {
            Some(listener) => listener,
            None => tokio::net::TcpListener::bind((session_host, 0))
                .await
                .context("binding the daemon's session listener")?,
        };
        super::exec_in_place::register_listener(ListenerRole::Session, &session_listener);
        let session_bound: SocketAddr =
            session_listener.local_addr().context("reading the session listener address")?;
        let started_at = Utc::now().to_rfc3339();

        // Persist the channels DB across daemon restarts.  ServerConfig's
        // default is `:memory:`, which is fine for tests but wrong for a
        // long-running daemon — channel registrations and chat history
        // would vanish on every restart.
        let daemon_db_path = opened_daemon_database();
        if let Some(parent) = daemon_db_path.parent() {
            if let Err(err) = std::fs::create_dir_all(parent) {
                warn!(?parent, ?err, "failed to ensure daemon DB parent directory");
            }
        }
        // SDS6: the enrolled step-up factors live beside the daemon database,
        // in the set every sandbox hides
        // (`ah_domain_types::agent_harbor_state`).
        let step_up_factors_path = daemon_db_path.with_file_name("step-up-factors.json");
        // The connector proposal directory (Department SaaS Connectors M3) is
        // the same kind of state: it holds the approver credential that lets
        // the owner's own tools decide a proposal, so it sits beside the
        // database in the set every sandbox hides. (The proposals themselves
        // are in the database.)
        let connector_proposals_dir = daemon_db_path.with_file_name("connector-proposals");
        // Created here, owner-only and with its approver credential, before
        // the daemon can launch or serve any session: a sandbox hides only the
        // state paths that exist when it starts, so a directory a request
        // created later would be visible to the agent that made the request
        // (`ah_extensions::proposal::credential`). Building the server repeats
        // this idempotently; a failure leaves proposals failing closed.
        if let Err(err) = ah_rest_server::handlers::proposals::initialize_approver_credential(
            &connector_proposals_dir,
        ) {
            warn!(
                path = %connector_proposals_dir.display(),
                %err,
                "failed to initialize the connector proposal directory"
            );
        }
        let webui_password_path =
            ah_rest_server::webui_password::password_file_beside(&daemon_db_path);
        let webui_passkey_path =
            ah_rest_server::webui_passkey::passkey_file_beside(&daemon_db_path);
        let database_path = daemon_db_path.to_string_lossy().into_owned();
        // The AREQ ledger's stage clock and the Manager conversation registry
        // (Manager-Agent.md FM-AREQ40, FM-AREQ45..48) are state beside the
        // database too. The registry's directory is created now, before any
        // session starts, so the sandboxes hide it like the rest of this
        // state (a sandbox hides only paths that exist when it starts).
        let areq_stage_clock_path = daemon_db_path.with_file_name("areq-stage-clock.json");
        let manager_conversations_dir = daemon_db_path.with_file_name("manager-conversations");
        if let Err(err) = std::fs::create_dir_all(&manager_conversations_dir) {
            warn!(
                path = %manager_conversations_dir.display(),
                %err,
                "could not create the Manager conversation directory"
            );
        }
        // M2: keep a copy for the cloud VM lease-store launcher install
        // below — `database_path` itself is moved into the ServerConfig.
        let lease_db_path = database_path.clone();
        // One-Click-Cloud-Launchers (single-owner PostgreSQL): the hub's own
        // database is the daemon's SQLite file unless the hub configuration
        // explicitly selects PostgreSQL (`AH_HUB_POSTGRES_URL`). A selection
        // that cannot be honoured stops the start: the hub never falls back to
        // SQLite after being asked for PostgreSQL.
        let hub_database =
            super::hub_database::HubDatabase::from_process_env(daemon_db_path.clone())
                .context("resolving the hub database")?;
        if hub_database.is_single_owner_postgres() {
            info!(
                database = %hub_database.redacted_url(),
                "hub state lives in PostgreSQL (single-owner mode)"
            );
        }
        record_queue_location(&daemon_db_path, hub_database.is_single_owner_postgres());
        // FHA-M8 (G7): who this replica is and how it coordinates with its
        // peers, resolved once. Several replicas share one database only in
        // the explicit `db-claimed` mode, which needs PostgreSQL and a stable
        // node and deployment id; a start that cannot honour it stops here.
        let replica = super::replica::resolve_replica_identity(&hub_database)
            .context("resolving this hub replica's identity")?;
        if replica.mode.is_multi_replica() {
            replica_startup_grace_floor = replica.node_lease_ttl;
        }
        if replica.mode.is_multi_replica() {
            info!(
                node_id = %replica.node_id,
                deployment_id = %replica.deployment_id,
                node_lease_ttl_secs = replica.node_lease_ttl_secs(),
                "this hub is one replica of several on one database (db-claimed coordination)"
            );
        }

        // Account limits (AL1): import the accounts.toml usage snapshot into
        // the hub database's limit store (PostgreSQL on a single-owner
        // PostgreSQL hub, never the per-host file there; FHA-M4), in the
        // background. Idempotent, so it runs on every start; it never fails
        // the daemon.
        crate::daemon::account_limits_import::spawn_legacy_import(hub_database.clone());

        if let Some(live_runners) = startup_reconciliation.clone() {
            // A row whose recording still awaits its recorder is left to the
            // recording aggregator's grace-aware reconciliation, which stops
            // it only if no recorder returns and adopts it if one does
            // (Auto-Daemonization.md § Foreground reconnection).
            let aggregated_recordings = task_manager_sock_path.as_ref().map(|_| {
                recordings_dir
                    .clone()
                    .unwrap_or_else(ah_server::recorder::default_recordings_dir)
            });
            if database_ready_init.is_some() {
                // The image started as the new build of an in-place hand-over
                // still has the previous build's schema here: the reconciliation
                // reads and writes `sessions`, so it runs once the commit has
                // applied the migrations held back (`specs/Daemon-Hot-Upgrades.md`
                // § "In-place hand-over (macOS)", step 6, "The database"). Run
                // here, a build that changes that table (FES-M2's
                // `origin_front_end`) could never be handed over in place.
                let hub_database = hub_database.clone();
                let replica = replica.clone();
                session_reconciliation_after_commit = Some(Box::pin(async move {
                    reconcile_persisted_sessions_at_startup(
                        &hub_database,
                        &replica,
                        &live_runners,
                        aggregated_recordings.as_deref(),
                    )
                    .await
                }));
            } else {
                startup.step("marking stale persisted sessions interrupted");
                let reconciliation = reconcile_persisted_sessions_at_startup(
                    &hub_database,
                    &replica,
                    &live_runners,
                    aggregated_recordings.as_deref(),
                )
                .await?;
                replica_owned_sessions = reconciliation.replica_owned.clone();
                startup_sessions = Some(reconciliation);
            }
        }

        // Master key for the M1 TokenCipher (encrypts bot tokens at rest).
        // Honors AH_TOKEN_ENCRYPTION_KEY_PATH; without it the Telegram
        // channel-store CRUD path can't encrypt new tokens, so the daemon
        // can still serve non-Telegram traffic but `ah manager join
        // telegram` will fail.
        let token_encryption_key_path =
            ah_proc_contain::server_secrets::var("AH_TOKEN_ENCRYPTION_KEY_PATH")
                .ok()
                .map(std::path::PathBuf::from);
        if token_encryption_key_path.is_none() {
            warn!(
                "AH_TOKEN_ENCRYPTION_KEY_PATH is not set; Telegram bot registration will fail. \
                 Generate one with `just telegram-bot-key-init` and add it to ~/.config/agent-harbor-dev/env."
            );
        }

        // M4 webhook URL construction needs a public base URL.  Optional —
        // the long-poll transport works without it; only `transport=webhook`
        // PATCH calls need it.
        let public_base_url = std::env::var("AH_PUBLIC_BASE_URL").ok().and_then(|v| {
            let trimmed = v.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        });

        // M2 shared platform-bot token source.  Either a literal env var
        // (AH_PLATFORM_BOT_TOKEN) or a file path (AH_PLATFORM_BOT_TOKEN_FILE,
        // typically populated by the infra repo's deployment script that
        // ran `age -d` on the encrypted token).  Branded per-team bots
        // (M5) don't use this path; they live in the channels DB.
        let platform_bot_token_source =
            if let Ok(path) = ah_proc_contain::server_secrets::var("AH_PLATFORM_BOT_TOKEN_FILE") {
                let trimmed = path.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(ah_bot_manager::PlatformTokenSource::File(
                        std::path::PathBuf::from(trimmed),
                    ))
                }
            } else if ah_proc_contain::server_secrets::var_os("AH_PLATFORM_BOT_TOKEN").is_some() {
                Some(ah_bot_manager::PlatformTokenSource::EnvVar(
                    "AH_PLATFORM_BOT_TOKEN".to_string(),
                ))
            } else {
                None
            };

        let manager = configured_manager(&manager_forks);
        let mut server_config = ah_rest_server::ServerConfig {
            bind_addr: bound,
            session_listener_addr: Some(session_bound),
            metrics_listen,
            enable_webui: true,
            rendezvous_url: load_daemon_rendezvous_url(),
            recordings_dir: recordings_dir
                .clone()
                .or_else(|| Some(ah_server::recorder::default_recordings_dir())),
            // Where the sessions this daemon launches write `recording.ahr`;
            // not `recordings_dir` unless AH_HOME makes them one.
            local_recordings_dir: ah_core::AgentExecutor::get_recordings_dir().ok(),
            // Index recordings as they are uploaded (Fleet-Session-Archive.md
            // §4), under the history key this server configures below.
            index_recordings_on_upload: true,
            database_path,
            // FHA-M8 (G1): the sessions this replica inserts are its own.
            replica_node_id: replica.session_owner(),
            token_encryption_key_path,
            public_base_url,
            platform_bot_token_source,
            named_api_keys: env_named_api_keys.clone(),
            bootstrap_state: bootstrap_state.clone(),
            recording_upload_tokens,
            chat_history_key_storage: crate::chat_history_cmd::configured_history_key_storage(),
            history_index_features: crate::chat_history_cmd::configured_history_index_features(),
            data_access_policy: crate::data_access_cmd::configured_data_access_policy(),
            inbox: configured_inbox_settings(),
            semantic_index_embedding: configured_semantic_index_embedding(),
            manager_agent: Some(manager.agent),
            manager_account: manager.account,
            manager_executor: manager.executor,
            manager_acp_command: manager.acp_command,
            manager_agent_ui_style: manager.agent_ui_style,
            manager_event_forks: manager.event_forks,
            // `manager.acting-lifetime` and `manager.acting-bias`, applied to
            // the Manager's setup when the scheduler starts; none when the
            // host sets neither.
            manager_schedule: (!manager.schedule.is_empty()).then(|| Box::new(manager.schedule)),
            inbox_claims: manager.claims,
            step_up_factors_path: Some(step_up_factors_path),
            connector_proposals_dir: Some(connector_proposals_dir),
            // Opt-in: a Manager seeded from `AH_MANAGER_WORKSPACE_ROOT`
            // answers Manager conversations (FM-AREQ47). Unset, no Manager
            // session is made, as before.
            manager_spawn: manager_spawn_from_env(&daemon_db_path),
            areq_ledger: ah_rest_server::areq_ledger::AreqLedgerService::new(
                ah_rest_server::areq_ledger::AreqLedgerSettings {
                    clock_path: Some(areq_stage_clock_path),
                    ..crate::areq_ledger_settings::configured_areq_ledger()
                },
            ),
            manager_conversations: std::sync::Arc::new(
                ah_rest_server::manager_conversations::ConversationStore::open(
                    crate::areq_ledger_settings::configured_conversations(
                        manager_conversations_dir,
                    ),
                ),
            ),
            // Self-Hosted-Fleet §3.9: the WebUI password hash, beside the same
            // database (`ah server set-password` writes the same file).
            webui_password_path: Some(webui_password_path),
            webui_sign_in: crate::webui_sign_in::configured_webui_sign_in(webui_passkey_path),
            // WSIGN-AREQ4, WSIGN-AREQ5: web session lifetimes and trusted proxies.
            webui_session: crate::webui_sign_in::configured_webui_session(),
            // SDS9: the Apple Messages history adapter reads its foreign store
            // through this binary's `ah history read-apple-messages`, in a
            // process that never holds the history key.
            history_store_reader: ah_history_adapters::apple_messages::HelperCommand::current_ah()
                .ok(),
            // Account limits (AL3): `/api/v1/account-limits` lists this
            // daemon's registry. Without it the endpoints still serve the
            // stored observations.
            credential_registry: crate::daemon::account_limits_import::daemon_credentials_config()
                .inspect_err(|err| {
                    tracing::warn!(
                        error = %format!("{err:#}"),
                        "account limits: no credential registry for the REST API"
                    );
                })
                .ok(),
            // Account limits (AL6): the registry's credential expiry facts
            // are derived and kept current under this host's device id.
            account_limits_device_id: crate::daemon::account_limits_import::daemon_device_id()
                .inspect_err(|err| {
                    tracing::warn!(
                        error = %format!("{err:#}"),
                        "account limits: no device id; credential facts are not derived"
                    );
                })
                .ok(),
            // Account limits (AL11): installed below once the scheduler runs.
            account_limits_manual_refresh: account_limits_manual_refresh.clone(),
            account_limits_sync: account_limits_sync.clone(),
            // Account limits (AL40): a device daemon answers the account limits
            // reads through its hub (the `sync-server`), with its own store as
            // the marked fallback; a server (the hub itself) serves its store.
            account_limits_hub: account_limits_hub_relay.clone(),
            breakage_reports: breakage_reports.clone(),
            fleet_upstream: fleet_upstream.clone(),
            badge_observation_delivery: badge_observation_delivery.clone(),
            // RSF-M1 stage 4: the `[repository-fetcher]` section of the user's
            // own configuration (system, managed and user files only), over
            // the daemon's defaults on a device daemon (5 minutes active,
            // blob-less mirrors) and a server's for `ah server start`
            // (`specs/Repository-State-Fetcher.md` § "Configuration"). The
            // device daemon is the process that runs the account limits
            // scheduler, as for the breakage-report outbox above.
            repository_fetcher: crate::repository_fetcher_config::configured_fetcher_config(
                if account_limits_scheduler {
                    ah_repository_fetcher::FetcherConfig::daemon()
                } else {
                    ah_repository_fetcher::FetcherConfig::server()
                },
            ),
            // Badge M6 (D7): the `[badges]` section of the same host files,
            // for the device daemon and `ah server start` alike (one set of
            // defaults); `None`, the detector off, when it is refused.
            badge_merge_detector: crate::badges_config::configured_detector_settings(),
            // VAM-M1: the `[vcs-activity-metrics]` section of the same host
            // files (counting off by default); `None`, the consumer off, when
            // it is refused.
            vcs_activity_metrics: crate::vcs_activity_config::configured_settings(),
            // VAM-M2: the daemon's host emitter, through which the consumer
            // exports when `export = ["otlp"]` (never a session's table).
            vcs_activity_telemetry: daemon_telemetry.emitter(),
            ..ah_rest_server::ServerConfig::default()
        }
        .with_auth_env_fallbacks(env_jwt_secret.clone(), env_api_key.clone())
        // The inbound message API's adapter keys come from the same
        // runtime-secret environment the standalone `ah-rest-server` reads.
        .with_inbound_email_process_env()
        .map_err(anyhow::Error::msg)
        .context("reading the inbound message API keys")?;
        // The server `[llm-proxy]` section reaches the REST stack through the
        // same `ServerConfig` method `ah-rest-server --config` uses
        // (decision Q29: `allow-plain-http` lifts `llm_proxy_plain_http_refused`).
        let llm_proxy =
            llm_proxy.unwrap_or_else(crate::llm_proxy_client::configured_server_llm_proxy_section);
        server_config.apply_llm_proxy_section(&llm_proxy);
        if server_config.llm_proxy_allow_plain_http {
            warn!(
                "[llm-proxy] allow-plain-http is on: device and service proxy tokens are issued \
                 to requests that reach this server over plain HTTP from another host, in clear \
                 text; only for a network that protects the traffic itself"
            );
        }
        // Single-owner PostgreSQL mode: the REST server's own database is the
        // selected PostgreSQL database, the owner principal replaces JWT
        // tenancy (`DeploymentMode::SingleUser`), and the database is opened
        // by `Database::open_single_owner_postgres`.
        let single_owner_postgres = matches!(
            hub_database,
            super::hub_database::HubDatabase::SingleOwnerPostgres { .. }
        );
        if let super::hub_database::HubDatabase::SingleOwnerPostgres { url } = &hub_database {
            server_config = server_config
                .with_single_owner_postgres(url)
                .map_err(anyhow::Error::msg)
                .context("selecting single-owner PostgreSQL mode")?;
            // The resource intents name this host's datasets: they stay in
            // the host's file, which the local reconciler reads (FHA-M4 row 6).
            // A path that cannot be resolved fails the start: a relative
            // fallback would split the writers from the reconciler.
            server_config.host_resource_ledger = Some(host_resource_ledger_path()?);
            // The notification store is in that database too, the
            // agent-notification queue included: the hub holds no state outside
            // its database (FHA-M4, `specs/Durable-Execution-State-and-HA.md`
            // § 10, FHA-AREQ3).
        }
        // Executor enrollment (including Fleet Connect M1's self-enroll mint)
        // is configured through the same `AH_EXECUTOR_*` environment the
        // standalone `ah-rest-server` binary reads, so a host configured once
        // behaves the same under `ah server start`.
        server_config.platform.apply_executor_env_overrides();
        // The call engine's settings (`[voice.call]`), the same way.
        server_config.voice_call.apply_env_overrides();

        startup.step("REST server dependencies (database, background workers)");
        // NSP10: the task executor's `cloud-vm-image` route launches through a
        // backend installed once the cloud VM session launcher exists (below,
        // just before the REST server is built).
        let cloud_vm_image_backend =
            ah_rest_server::cloud_vm_image_launcher::CloudVmImageBackendSlot::new();
        // Agent Session Supervision §3.3: the `[supervision]` keys of the
        // runners this daemon starts, from the host's own layers, once.
        let runner_supervision = crate::daemon::supervision_settings::runner_supervision_settings();
        // In either mode: on a hub in the single-owner PostgreSQL mode,
        // `server_config.single_owner_postgres` puts its state, the
        // notification store included, in PostgreSQL (FHA-M4).
        // The address a supervised runner reconnects to (Agent Session
        // Supervision §4, operator decision 2026-12-06, requirement 2): the
        // task-manager socket this daemon serves at a path that does not
        // depend on its process, `run/` where it is served, else the one
        // socket it binds.
        let daemon_task_manager_socket =
            task_manager_socks.run().or_else(|| task_manager_socks.advertised()).cloned();
        let deps = ah_rest_server::dependencies::DefaultServerDependencies::new_daemon(
            server_config.clone(),
            cloud_vm_image_backend.clone(),
            runner_supervision,
            daemon_task_manager_socket,
        )
        .await
        .context("constructing REST server dependencies")?;
        let mut state = deps.into_state();
        // ServerConfig already carries the concrete address assigned to the
        // retained listener. Publish the same port through AppState so task
        // callbacks and the scheduled-task dispatcher never fall back to 0.
        state.server_port = Some(bound.port());
        // SDS5: the control socket mints UI credentials into the same store
        // the REST server's data endpoints check.
        let ui_credential_minter = ui_credential_minter_for(std::sync::Arc::clone(&state.ui_auth));
        // Account Limits AL2c: and a capture wrapper's limit-ingest
        // capability, signed by the issuer the session listener verifies.
        let session_capability_minter =
            session_capability_minter_for(std::sync::Arc::clone(&state.sdk_tokens), session_bound);
        // AQ6: and a directly launched sandboxed agent's browser session.
        let browser_session_minter = browser_session_minter_for(state.clone(), session_bound);
        // Agent Session Supervision §3.2: the control socket's supervised
        // launch, performed by this REST stack's task executor.
        supervised_launch_gate = Some(std::sync::Arc::new(
            ah_server::supervised_launch::SupervisedLaunchGate::new(std::sync::Arc::new(
                ah_rest_server::supervised_launch::SupervisedLaunchService::new(state.clone()),
            )),
        ));
        recording_index_db = Some(ah_local_db::Database::clone(&state.db));
        // FHA-M4: on a hub whose queue is in PostgreSQL, viewers' forwarded
        // queue writes are performed on that queue and the hub's own feed, not
        // on the SQLite file beside the state directory, which no longer holds
        // either (`super::queue_writer::DaemonQueueWriter::for_hub`).
        let hub_queue = single_owner_postgres.then(|| {
            state
                .notification_routes
                .as_ref()
                .filter(|store| store.queue_in_postgres())
                .map(|store| (store.queue_pool(), ah_local_db::Database::clone(&state.db)))
        });
        hub_registry = single_owner_postgres.then(|| Some(ah_local_db::Database::clone(&state.db)));
        prompt_subscriber_controller = state.task_controller.clone();
        state.tray_metrics = Some(tray_metrics.clone());
        // FBAL-M2: the fleet balance is computed here, by the server's
        // aggregator, for `GET /api/v1/fleet/balance` and the fleet event
        // stream. Ready work comes from the daemon's workspace index
        // (`HostedCheckoutReadyWork`), and is reported under `unknown` only
        // when the server hosts no checkout. The inputs no code measures yet
        // (host room, the operator signals) are reported under `unknown`
        // (`ah_rest_server::fleet_balance::providers`). The burn priors are
        // `[fleet-balance]`'s, from the host's layers.
        state.fleet_balance = Some(ah_rest_server::fleet_balance::FleetBalanceSource::computed(
            ah_rest_server::fleet_balance::FleetBalanceSettings {
                burn_priors: super::serve::configured_fleet_balance_priors(),
                ..ah_rest_server::fleet_balance::FleetBalanceSettings::default()
            },
        ));
        // The sessions whose launch narrowed the browser's network below
        // their stored request keep it narrowed across a restart
        // (`ah_rest_server::browser_network`). A ledger that cannot be read
        // stops the daemon: without it those sessions' browsers would reach
        // the network their sandboxes do not.
        let narrowed_networks_ledger =
            std::path::Path::new(&lease_db_path).with_file_name("browser-session-networks.json");
        state
            .direct_sessions
            .narrowed_networks()
            .persist_at(narrowed_networks_ledger.clone())
            .with_context(|| {
                format!(
                    "reading the narrowed browser network ledger {}",
                    narrowed_networks_ledger.display()
                )
            })?;
        // A session's `ah browser` runs its scripts in browser hosts this
        // daemon starts outside the session's sandbox
        // (`crate::browser_session`, `specs/Browser-Automation/Browser-Command.md`
        // § "From inside a sandbox").
        match std::env::current_exe() {
            Ok(ah_binary) => {
                // Its browsers never reach this daemon's own ports
                // (`crate::browser_session::DAEMON_PORTS_ENV`).
                let mut hosts = crate::browser_session::DaemonBrowserHosts::new(
                    ah_binary,
                    std::path::PathBuf::from(&lease_db_path),
                )
                .with_daemon_ports([bound.port(), session_bound.port()])
                // The proxy of a handoff's view forwards only for a handoff
                // one of these helpers raised (`ah_rest_server::handoff_hosts`).
                .with_handoff_hosts(std::sync::Arc::clone(&state.handoff_hosts))
                // A session's kept instances are stopped when it ends, also
                // across a restart of this daemon.
                .with_ledger(
                    std::path::Path::new(&lease_db_path)
                        .with_file_name("browser-session-instances.json"),
                );
                if let Some(store) = state.notification_routes.clone() {
                    hosts = hosts.with_store(store);
                }
                state.browser_hosts = Some(std::sync::Arc::new(hosts));
                let _ = ah_rest_server::browser_hosts::spawn_session_reaper(state.clone());
            }
            Err(error) => tracing::warn!(
                %error,
                "the daemon cannot find its own executable; sessions' browser runs are unavailable"
            ),
        }

        // Remote-Mode M4: the resident daemon is the desktop tray's aggregator.
        // Its loopback `GET /api/v1/metrics/tokens?scope=fleet` merges local
        // activity with every enabled `[servers.<name>]` entry's frames.
        //
        // Federated-Remote-Daemon M1: those frames arrive on the upstream
        // connection pool's one stream per server, so the subscriber is only
        // the store here and never opens a subscription of its own; the pool
        // keeps it configured and marks a dropped server offline. The pool is
        // also what the `servers` config-reload subsystem reconciles after
        // `ah servers add|remove`.
        {
            let subscriber =
                std::sync::Arc::new(ah_rest_server::tray_metrics::MultiServerSubscriber::new(
                    ah_rest_server::tray_metrics::LOCAL_DEVICE_NAME,
                ));
            server_pool.add_observer(std::sync::Arc::new(subscriber.aggregator().clone()));
            state.multi_server_tray = Some(subscriber);
            state.servers_catalog_observer = Some(std::sync::Arc::new(server_pool.clone()));
        }

        // Fleet-Connect M6: the onboarding endpoints answer from the shared
        // backend, and this is the only place that can supply one —
        // `ah-rest-server` cannot reach the autostart engine, the enrollment
        // registry or the fleet reconciler. Without this the endpoints exist
        // and refuse every call, which is exactly how they shipped until this
        // line was written.
        state.onboarding = Some(std::sync::Arc::new(
            crate::onboard::backend::CliOnboardingBackend::reloading(),
        ));

        // SC2: when the caller provided a shared SVID issuer (e.g.
        // `ah server start` building the fleet QUIC service against
        // the same in-process CA), swap the freshly-minted issuer
        // inside the EnrollmentService for the shared one so leaf
        // SVIDs handed out via `POST /api/v1/executors/enroll` chain
        // to a CA the fleet QUIC side can validate.
        if let Some(shared_issuer) = svid_issuer.clone() {
            if let Some(enrollment) = state.enrollment_service.take() {
                state.enrollment_service = Some(enrollment.with_svid_issuer(shared_issuer));
            }
        }
        // Self-Hosted-Fleet M3: sign bootstrap tokens with the hub's persistent
        // key so a token minted before a restart still redeems after it.
        if let Some(key) = token_signing_key.as_ref() {
            if let Some(enrollment) = state.enrollment_service.take() {
                state.enrollment_service =
                    Some(enrollment.with_token_issuer(Arc::new(key.bootstrap_token_issuer())));
            }
        }

        // SC3 / LR4: when the caller provided a shared
        // ExecutorPresenceRegistry (i.e. `ah server start` building the
        // access-point's fleet QUIC service alongside the REST stack),
        // swap the freshly-minted registry inside AppState for the
        // shared one. Subsequent registrations from
        // `handle_executor_connection` then land in the SAME registry
        // the REST `/vm-sessions/launch` handler polls.
        if let Some(shared_presence) = executor_presence.clone() {
            state.executor_presence = shared_presence;
        }
        // Same for the assignment host registry, so an executor registered by
        // `handle_executor_connection` is visible to the assignment path.
        if let Some(shared_hosts) = host_registry.clone() {
            state.host_registry = shared_hosts;
        }
        startup.step("executor presence and service activator");
        let presence_tick_interval = resolve_presence_tick_interval();
        let _presence_tick_loop = spawn_executor_presence_tick_loop(
            state.executor_presence.clone(),
            presence_tick_interval,
        );
        tracing::info!(
            interval_ms = presence_tick_interval.as_millis(),
            "executor presence tick loop running"
        );
        // LR1: install the platform-default service activator so the
        // REST dispatch path can materialize a currently-offline
        // enrolled executor before forwarding the request. Also share
        // the activator with the presence registry so its
        // `Lost → Reaped` transition tries to revive the executor
        // before applying RestartPolicy.
        let activator = crate::server::service_activator::platform_default();
        state.executor_activator = activator.clone();
        state.executor_presence.set_activator(activator).await;

        // SC9: install a process-local `StaticExecutorRouter` so the
        // `/vm-sessions/launch` handler can register routes for the
        // sessions it dispatches `ExecuteAgent` against. Without this
        // the router is `None` and `GET /sessions/{id}/diff` falls back
        // to the host's local AgentHarborFS / git worktree instead of pulling
        // the live workspace state over the executor's enrollment QUIC
        // channel. The router is read by the REST handler via the
        // `dyn ExecutorSessionRouter` cast; the trait's new
        // `register_executor_route` default is a no-op, so the in-tree
        // `StaticExecutorRouter` is the implementation that actually
        // accepts writes.
        //
        // SC22 D1: prefer the caller-supplied router when one is set so
        // the fleet-side `handle_executor_connection` can call
        // `forget_routes_for_executor` against the SAME instance the
        // REST handlers consult. The fallback path (no shared instance)
        // still mints a private router so the legacy `ah daemon serve`
        // entry point keeps working.
        let session_router = executor_session_router.clone().unwrap_or_else(|| {
            std::sync::Arc::new(ah_rest_server::executor_routing::StaticExecutorRouter::new())
        });
        state.executor_session_router = Some(
            session_router
                as std::sync::Arc<dyn ah_rest_server::executor_routing::ExecutorSessionRouter>,
        );

        // Install the real `ah ask` fan-out behind `POST /api/v1/ask`. The
        // ah-lib loops reach every provider through that endpoint, so that
        // browser profiles, login acquisition and third-party agent session
        // lifetime stay in this process and never cross the SDK boundary into
        // the TypeScript. Without this, the endpoint keeps the unconfigured
        // service and reports that no engine is installed.
        // Local agent CLIs are pinned at the deployment's LLM proxy, the same
        // endpoint spawned sessions use, so an ask carries no provider secret
        // at any layer above this one. `AH_DEFAULT_LLM_PROVIDER_URL` is the env
        // form of `execution.default_llm_provider_url`, for a daemon that was
        // auto-started by a client rather than launched with a config file —
        // which is how the loop-mode E2E matrix points every agent at its mock
        // LLM server without handing the harness a single provider credential.
        let ask_llm_provider_url = std::env::var("AH_DEFAULT_LLM_PROVIDER_URL")
            .ok()
            .filter(|url| !url.trim().is_empty())
            .or_else(|| state.config.execution.default_llm_provider_url.clone());
        // The env form means the SAME thing as the config option, so it has to
        // reach the same places. `POST /tasks` injects
        // `execution.default_llm_provider_url` as a task's `llmProvider` when
        // the caller named none, which is how a SPAWNED SESSION is pinned at
        // the deployment's proxy — and a daemon configured only through the
        // environment left that half unset, so its asks were proxied while its
        // sessions went to whatever provider the agent found for itself.
        if let Some(ref url) = ask_llm_provider_url {
            state.config.execution.default_llm_provider_url = Some(url.clone());
        }
        // …and the MODEL that endpoint serves, on the same two paths.
        //
        // `AH_DEFAULT_LLM_PROVIDER_MODEL` is the env form of
        // `execution.default_model`, symmetric with the URL above and for the
        // same reason: a daemon auto-started by a client is configured through
        // the environment and has no config file to read. It reaches both the
        // ask fan-out and, through `execution.default_model`, the `llmProvider`
        // that `POST /tasks` injects into a spawned SESSION — because an agent
        // that needs a model to start needs it whichever way it was launched.
        let ask_llm_provider_model = std::env::var("AH_DEFAULT_LLM_PROVIDER_MODEL")
            .ok()
            .filter(|model| !model.trim().is_empty())
            .or_else(|| state.config.execution.default_model.clone());
        if let Some(ref model) = ask_llm_provider_model {
            state.config.execution.default_model = Some(model.clone());
        }
        state.ask_service = std::sync::Arc::new(
            crate::ask_engine::CliAskService::from_ambient_config_with_model(
                ask_llm_provider_url,
                ask_llm_provider_model,
            ),
        );

        startup.step("VM and devcontainer session launchers");
        // An image started by an in-place exec answers before this is done
        // (`tart --version` alone can take its full 15 s): the launchers are
        // set up in the background, and a VM launch waits for them
        // (`DeferredVmSessionLauncher`). Every other start sets them up here.
        let unconfigured_vm_launcher = state.vm_session_launcher.clone();
        let vm_hub_database = hub_database.clone();
        let vm_fleet_server_leaf = fleet_server_leaf.clone();
        let vm_deployment_id = replica.deployment_id.clone();
        let vm_launchers = ready_or_deferred(
            defer_slow_startup,
            &database_ready,
            "VM and devcontainer session launchers",
            async move {
                let vm_launcher: std::sync::Arc<
                    dyn ah_rest_server::vm_session_launcher::VmSessionLauncher,
                > = {
                    #[cfg(target_os = "macos")]
                    {
                        // `tart --version` blocks for up to its 15 s timeout.
                        match tokio::task::spawn_blocking(ah_vm::backends::tart::TartOrchestrator::new_macos)
                            .await
                            .unwrap_or_else(|error| {
                                Err(ah_vm::VmError::NotAvailable(if error.is_panic() {
                                    "the tart probe panicked"
                                } else {
                                    "the tart probe was cancelled"
                                }))
                            }) {
                            Ok(orch) => {
                                let l = crate::agent::vm_session_launcher::TartVmSessionLauncher::new(
                                    std::sync::Arc::new(orch),
                                );
                                l as std::sync::Arc<
                                    dyn ah_rest_server::vm_session_launcher::VmSessionLauncher,
                                >
                            }
                            Err(err) => {
                                tracing::debug!(
                                    error = %err,
                                    "LR3: TartOrchestrator unavailable; falling back to \
                                     UnconfiguredVmSessionLauncher for VM requests"
                                );
                                unconfigured_vm_launcher.clone()
                            }
                        }
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        #[cfg(target_os = "linux")]
                        {
                            // GOSTI opt-in: a deployment can point the production
                            // sandbox VM path at the gosti `vm-harness` binding by
                            // setting `AH_SANDBOX_VM_ORCHESTRATOR=gosti` on the daemon
                            // host. This is per-deployment and additive: unset (or
                            // `qemu`/`auto`) keeps the historical QemuKvmOrchestrator,
                            // so hosts without libvirt/cloud-init are unaffected.
                            //
                            // PRECONDITION (deployment's responsibility, not enforced
                            // here): a gosti-selected host must run a cloud-init-capable
                            // gosti backend (libvirt/NoCloud) and have the `vm-harness`
                            // binary (`AH_VM_HARNESS_BIN`/`AH_VM_HARNESS_BACKEND`).
                            // Otherwise gosti's `create_vm` returns `NotAvailable`
                            // LOUDLY at launch — deliberately never a silent boot — so
                            // we do NOT fall back to the unconfigured launcher for the
                            // gosti selection.
                            if sandbox_vm_orchestrator_is_gosti() {
                                let orch = ah_vm::backends::gosti::GostiOrchestrator::new();
                                tracing::info!(
                                    orchestrator = "gosti",
                                    "LR3: sandbox VM backend selected via \
                                     AH_SANDBOX_VM_ORCHESTRATOR=gosti; wrapping the gosti \
                                     vm-harness binding in the cloud-init VM launcher"
                                );
                                let l = crate::agent::vm_session_launcher::CloudInitVmSessionLauncher::new(
                                    std::sync::Arc::new(orch),
                                );
                                l as std::sync::Arc<
                                    dyn ah_rest_server::vm_session_launcher::VmSessionLauncher,
                                >
                            } else {
                                match ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::new() {
                                    Ok(orch) => {
                                        let l =
                                        crate::agent::vm_session_launcher::CloudInitVmSessionLauncher::new(
                                            std::sync::Arc::new(orch),
                                        );
                                        l as std::sync::Arc<
                                            dyn ah_rest_server::vm_session_launcher::VmSessionLauncher,
                                        >
                                    }
                                    Err(err) => {
                                        tracing::debug!(
                                            error = %err,
                                            "LR3: QemuKvmOrchestrator unavailable; falling back to \
                                             UnconfiguredVmSessionLauncher for local VM requests"
                                        );
                                        unconfigured_vm_launcher.clone()
                                    }
                                }
                            }
                        }
                        #[cfg(not(target_os = "linux"))]
                        {
                            unconfigured_vm_launcher.clone()
                        }
                    }
                };

                let dc_launcher: Option<
                    std::sync::Arc<dyn ah_rest_server::vm_session_launcher::VmSessionLauncher>,
                > = tokio::task::spawn_blocking(
                    crate::agent::devcontainer_session_launcher::DevcontainerSessionLauncher::detect,
                )
                .await
                .ok()
                .flatten()
                .map(
                    |l| l as std::sync::Arc<dyn ah_rest_server::vm_session_launcher::VmSessionLauncher>,
                );

                if dc_launcher.is_some() {
                    tracing::info!(
                        "SC10: DevcontainerSessionLauncher available; vm-sessions/launch \
                         routes container requests to docker/podman"
                    );
                }

                // Durable-Execution-State-and-HA M2: install the cloud VM session
                // launcher so cloud orchestrator ids (aws-ec2/gcp-compute/azure-vm/
                // oci-compute/hetzner-cloud/digitalocean/ovh-cloud/openstack/
                // kube-pod/kubevirt/nomad-job) write through the durable lease layer
                // and stop falling through to UnconfiguredVmSessionLauncher. The
                // launcher resolves the per-cloud adapter from env credentials only
                // when a launch for that cloud actually arrives. Installed on every
                // platform (on macOS it sits ALONGSIDE the Tart launcher; on Linux
                // it closes the non-container VM gap).
                let cloud_launcher: Option<
                    std::sync::Arc<dyn ah_rest_server::vm_session_launcher::VmSessionLauncher>,
                > = {
                    match vm_hub_database.open().await {
                        Ok(db) => {
                            let identity = crate::agent::cloud_vm_session_launcher::LeaseIdentity {
                                deployment_id: vm_deployment_id.clone(),
                                org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
                                team_id: "default".to_string(),
                                region: std::env::var("AH_CLOUD_REGION").ok(),
                                // M10: tenants are mutually untrusted by default — the
                                // conservative posture. An operator asserts same-org
                                // trust (and enables bare-executor sharing) via the
                                // explicit AH_ALLOW_CROSS_TENANT_BARE_EXECUTOR_SHARING
                                // knob, which the launcher resolves from the env.
                                tenant_trust:
                                    crate::agent::session_isolation::SessionIsolationConfig::from_env()
                                        .resolved_tenant_trust(),
                            };
                            // NSP9: cloud guests call back on the configured public
                            // address and pin the fleet listener's certificate.
                            let l = crate::agent::cloud_vm_session_launcher::DaemonCloudVmSessionLauncher::with_server_leaf(
                                db.pool().clone(),
                                identity,
                                vm_fleet_server_leaf.clone(),
                            );
                            tracing::info!(
                                "M2: CloudVmSessionLauncher installed; vm-sessions/launch routes \
                                 cloud orchestrator ids through the durable lease layer"
                            );
                            Some(
                                l as std::sync::Arc<
                                    dyn ah_rest_server::vm_session_launcher::VmSessionLauncher,
                                >,
                            )
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "M2: could not open the lease DB; cloud VM launches will surface a \
                                 clear error instead of writing through leases"
                            );
                            None
                        }
                    }
                };
                crate::agent::devcontainer_session_launcher::RoutingVmSessionLauncher::with_cloud(
                    vm_launcher,
                    dc_launcher,
                    cloud_launcher,
                ) as std::sync::Arc<dyn ah_rest_server::vm_session_launcher::VmSessionLauncher>
            },
        )
        .await;
        state.vm_session_launcher = vm_launchers.try_get().unwrap_or_else(|| {
            ah_rest_server::vm_session_launcher::DeferredVmSessionLauncher::shared(vm_launchers)
        });

        // AH2: direct (no-agent) sandbox jobs. Opening the manager runs the
        // startup reconcile (R4: free every job a previous daemon instance
        // left live) before the REST server accepts launches. A failure only
        // disables the endpoints (501), never the daemon.
        // An image started by an in-place exec opens it in the background
        // (the snapshot-provider probe and the reconcile take tens of seconds
        // on a loaded Mac) once it has committed; a sandbox-job request, and
        // the in-use check of a starting point, wait for it, so no launch
        // precedes the R4 reconcile.
        startup.step("sandbox-job manager (frees jobs a previous daemon left live)");
        let open_sandbox_jobs = async {
            match crate::sandbox_jobs::open_daemon_manager().await {
                Ok(manager) => {
                    tracing::info!(?manager, "AH2 sandbox-job manager installed");
                    Some(manager)
                }
                Err(err) => {
                    tracing::warn!(
                        error = %format!("{err:#}"),
                        "AH2 sandbox-job manager unavailable; /api/v1/sandbox-jobs will answer 501"
                    );
                    None
                }
            }
        };
        state.sandbox_jobs = ready_or_deferred(
            defer_slow_startup,
            &database_ready,
            "sandbox-job manager",
            open_sandbox_jobs,
        )
        .await;

        startup.step("durable-execution workers and the admission gate");
        // Durable-Execution-State-and-HA M8 (§4): construct the per-workload DB
        // connection budgets + the DB-saturation-keyed admission gate ONCE, and
        // share them across the operations worker, command poller, reconciler,
        // and the REST launch admission path. The budget partitions the shared
        // DB pool into reserved shares (request/API, command worker, operations
        // worker, reconciler, billing, admin) plus an emergency reserve, so one
        // queue worker cannot starve the request path or the others. The gate
        // reads occupancy from the budget's in-flight accounting and sheds NEW
        // launches before the primary's connection budget is exhausted, while
        // safety/control ops keep their reserved capacity.
        let db_budget = std::sync::Arc::new(ah_local_db::ConnectionBudget::with_defaults(
            ah_local_db::PoolConfig::default().max_connections,
        ));
        {
            let gate = std::sync::Arc::new(
                ah_local_db::AdmissionController::new(state.db.pool().clone())
                    .with_budget(db_budget.clone()),
            );
            state.admission = Some(gate);
            tracing::info!(
                request_share = db_budget.share_of(ah_local_db::Workload::RequestApi),
                ops_share = db_budget.share_of(ah_local_db::Workload::OperationsWorker),
                command_share = db_budget.share_of(ah_local_db::Workload::CommandWorker),
                reconciler_share = db_budget.share_of(ah_local_db::Workload::Reconciler),
                emergency_reserve = db_budget.emergency_reserve(),
                "M8: per-workload DB connection budgets + admission gate installed"
            );
        }

        // Durable-Execution-State-and-HA M8b (§4 "Stop/terminate stays available
        // → an independent safety-action store"): construct the emergency
        // SafetyController, backed by the OLTP-independent FsSafetyActionStore on
        // a configured durable path and the SAME provider orchestrators the M4
        // operations worker uses (provider creds live ONLY in the controller).
        // The production stop/terminate handler falls back to it when the normal
        // OLTP control write fails because Postgres is unavailable, and its
        // recorded actions import into the M4 operations ledger on recovery.
        let safety_controller: Option<Arc<crate::server::safety_controller::SafetyController>> = {
            let safety_dir = std::env::var("AH_SAFETY_ACTION_STORE_DIR")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    daemon_db_path
                        .parent()
                        .map(|p| p.join("safety-action-store"))
                        .unwrap_or_else(|| std::path::PathBuf::from("safety-action-store"))
                });
            match ah_local_db::FsSafetyActionStore::open(&safety_dir) {
                Ok(store) => {
                    // The capability-signing key is a fleet secret. Reuse the
                    // server JWT secret when set (so the same fleet secret rotates
                    // both), else a stable per-deployment fallback.
                    let signing_key = nonempty_env("AH_JWT_SECRET")
                        .unwrap_or_else(|| "ah-safety-capability-signing-key".to_string());
                    // The descriptor sealing root is a separate controller-only
                    // secret (encrypt-then-MAC the sealed projection).
                    let sealer_root = nonempty_env("AH_SAFETY_DESCRIPTOR_KEY")
                        .unwrap_or_else(|| format!("{signing_key}|safety-descriptor-root"));
                    let signer = crate::server::safety_controller::CapabilitySigner::new(
                        signing_key.into_bytes(),
                    );
                    let sealer = crate::server::safety_controller::DescriptorSealer::from_root(
                        sealer_root.as_bytes(),
                    );
                    let orchestrators = resolve_operations_worker_orchestrators().await;
                    let controller =
                        Arc::new(crate::server::safety_controller::SafetyController::new(
                            Arc::new(store),
                            signer,
                            sealer,
                            orchestrators,
                        ));
                    // The fallback adapter pairs the controller with the OLTP
                    // pool so the launch path can pre-mint capabilities while
                    // Postgres is up; the outage stop path never touches the pool.
                    let fallback = Arc::new(
                        crate::server::safety_controller::SafetyControllerFallback::new(
                            controller.clone(),
                            state.db.pool().clone(),
                        ),
                    );
                    state.safety_controller = Some(
                        fallback as Arc<dyn ah_rest_server::safety_fallback::SessionStopFallback>,
                    );
                    tracing::info!(
                        safety_dir = %safety_dir.display(),
                        "M8b: emergency SafetyController installed (independent safety-action \
                         store; stop/terminate stays available during a Postgres outage)"
                    );
                    Some(controller)
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        safety_dir = %safety_dir.display(),
                        "M8b: could not open the safety-action store; emergency stop/terminate \
                         fallback disabled (a stop during a Postgres outage will surface the DB error)"
                    );
                    None
                }
            }
        };

        startup.step("cloud-lease reconciler startup pass");
        // Durable-Execution-State-and-HA M3: run the reconciler/reaper
        // STARTUP PASS before the REST server begins admitting new launches,
        // then spawn the periodic loop. The startup pass re-establishes the
        // durable lease state after a crash/restart/upgrade: it inventories
        // each configured cloud orchestrator ONCE (filtered by
        // `ah-owner=<deployment-id>`), diffs against `instance_leases`, reaps
        // abandoned/orphaned resources, marks failed creates, drives managed
        // executor host stop/start, and quarantines unknown resources. The
        // liveness source is the SAME `ExecutorPresenceRegistry` the REST
        // stack uses, so the salvage window (>= reattach_window) is honoured.
        {
            let presence = state.executor_presence.clone();
            match hub_database.open().await {
                Ok(db) => {
                    let deployment_id = replica.deployment_id.clone();
                    let interval_secs = std::env::var("AH_RECONCILE_INTERVAL_SECS")
                        .ok()
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(60);
                    let _metrics = crate::agent::reconciler::spawn_reconciler(
                        db.pool().clone(),
                        deployment_id,
                        presence,
                        state.config.deployment_mode,
                        Duration::from_secs(interval_secs.max(1)),
                        Some(db_budget.clone()),
                        state.sandbox_jobs.clone(),
                        Duration::from_secs(state.config.platform.max_session_lifetime_secs()),
                        super::replica::singleton_gate(db.pool().clone(), &replica, "reconciler"),
                    )
                    .await;
                    tracing::info!(
                        interval_secs,
                        "M3: reconciler startup pass complete; periodic reaper running"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "M3: could not open the lease DB; reconciler/reaper not started"
                    );
                }
            }
        }

        startup.step(
            "durable-execution background workers (presence checkpoint, outbox, command dispatch)",
        );
        // Durable-Execution-State-and-HA M8d (§4): keep transient executor
        // health OFF the OLTP hot path. Heartbeats only ever mutate the
        // in-memory `ExecutorPresenceRegistry`; the ONLY presence write the
        // primary sees is a PERIODIC minimum-durable-state checkpoint
        // (`last_seen_at` per live executor). Install the checkpoint sink and
        // spawn the slow checkpoint loop, decoupled from the heartbeat cadence,
        // so a heartbeat burst never produces a write.
        {
            match hub_database.open().await {
                Ok(db) => {
                    let presence = state.executor_presence.clone();
                    let sink = std::sync::Arc::new(
                        ah_rest_server::executor_presence::LeaseLastSeenCheckpointSink::new(
                            std::sync::Arc::new(db),
                        ),
                    );
                    presence.set_checkpoint_sink(sink).await;
                    // FHA-M8: not a singleton. Each replica's registry holds
                    // only the executors connected to it, so each checkpoints
                    // its own (FHA-M9 moves presence into rows).
                    let interval_secs = std::env::var("AH_PRESENCE_CHECKPOINT_INTERVAL_SECS")
                        .ok()
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(30);
                    tokio::spawn(async move {
                        let mut tick =
                            tokio::time::interval(Duration::from_secs(interval_secs.max(1)));
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                        loop {
                            tick.tick().await;
                            let n = presence.checkpoint_presence().await;
                            if n > 0 {
                                tracing::debug!(
                                    checkpointed = n,
                                    "M8d: periodic presence checkpoint wrote minimum durable state"
                                );
                            }
                        }
                    });
                    tracing::info!(
                        interval_secs,
                        "M8d: presence checkpoint loop running (transient health stays in-memory)"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "M8d: could not open the lease DB; presence checkpoint loop not started"
                    );
                }
            }
        }

        // Durable-Execution-State-and-HA M4: register this replica in
        // `server_nodes` and spawn the operations-outbox worker. The worker
        // drains `operations` rows (the §5 fenced create/delete effects),
        // running each only while its shard epoch is current, with the stable
        // provider idempotency token — so a stale-owner retry is a provider
        // no-op. The shard coordinator (leaderless claim + DB-time renewal)
        // and the worker are leaderless: any replica may run them.
        {
            match hub_database.open().await {
                Ok(db) => {
                    let pool = db.pool().clone();
                    let deployment_id = replica.deployment_id.clone();
                    let node_id = replica.node_id.clone();
                    // Register the replica (DB-time heartbeat).
                    let node_store = ah_local_db::ServerNodeStore::new(&pool);
                    if let Err(e) =
                        node_store.register(&node_id, env!("CARGO_PKG_VERSION"), "internal").await
                    {
                        tracing::warn!(error = %e, "M4: server_nodes registration failed");
                    }
                    // FHA-M8: keep the node lease live, so peers neither adopt
                    // this replica's sessions nor take its singleton jobs.
                    super::replica::spawn_node_lease_renewal(pool.clone(), &replica);

                    let orchestrators = resolve_operations_worker_orchestrators().await;
                    let interval_secs = std::env::var("AH_OPERATIONS_WORKER_INTERVAL_SECS")
                        .ok()
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(5);
                    crate::agent::operations_worker::spawn_operations_worker(
                        pool,
                        orchestrators,
                        node_id,
                        deployment_id,
                        Duration::from_secs(interval_secs.max(1)),
                        Some(db_budget.clone()),
                    );
                    tracing::info!(
                        interval_secs,
                        "M4: operations-outbox worker running (fenced external effects via provider idempotency tokens)"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "M4: could not open the lease DB; operations worker not started"
                    );
                }
            }
        }

        // Task-Resource-Management M12 (§9): spawn the LIVE non-cooperative
        // crash-recovery loop. This closes M9's deferred live-wiring gap: it calls
        // `take_over_crashed_shard` from a running daemon loop when a PEER's shard
        // lease is observed expired in DB time (a crashed/partitioned replica that
        // published no successor), bumps the shard epoch (fencing the revived owner
        // at the executor-side accepted-epoch gate), runs the production
        // reconcile/salvage pass under the returned window over the SAME presence
        // registry (re-adopting agents that re-heartbeat within the window, reaping
        // those unreachable past it), and triggers the §8 RestartCoordinator fence
        // for each recovered session — durably bumping the session epoch so a
        // revived owner's stale-epoch session outputs are rejected too. Leaderless:
        // any replica runs it. Opt out via `AH_CRASH_RECOVERY_ENABLED=0`.
        {
            let crash_recovery_enabled = std::env::var("AH_CRASH_RECOVERY_ENABLED")
                .ok()
                .map(|v| !matches!(v.trim(), "0" | "false" | "no" | "off"))
                .unwrap_or(true);
            if !crash_recovery_enabled {
                tracing::info!(
                    "M12: non-cooperative crash-recovery loop disabled via AH_CRASH_RECOVERY_ENABLED"
                );
            } else {
                let presence = state.executor_presence.clone();
                match hub_database.open().await {
                    Ok(db) => {
                        // The cloned pool is an Arc-backed handle that keeps the
                        // file-backed connections alive after `db` drops — same
                        // pattern the M4/M5/M7 workers use.
                        let pool = db.pool().clone();
                        let deployment_id = replica.deployment_id.clone();
                        let node_id = replica.node_id.clone();
                        let interval_secs = std::env::var("AH_CRASH_RECOVERY_INTERVAL_SECS")
                            .ok()
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or(15);
                        let lease_ttl_secs = std::env::var("AH_SHARD_LEASE_TTL_SECS")
                            .ok()
                            .and_then(|s| s.parse::<i64>().ok())
                            .filter(|s| *s > 0)
                            .unwrap_or(300);
                        // The non-cooperative crash takes over at the DEFAULT salvage
                        // window == the presence reattach_window (the exact §9 rule).
                        let default_salvage_window = presence.cfg().reattach_window;
                        let orchestrators: std::collections::HashMap<
                            String,
                            Arc<dyn ah_cloud_vm::CloudOrchestrator>,
                        > = resolve_operations_worker_orchestrators().await.into_iter().collect();
                        let gate = super::replica::singleton_gate(
                            pool.clone(),
                            &replica,
                            "crash-recovery",
                        );
                        crate::agent::crash_recovery::spawn_crash_recovery_loop(
                            pool,
                            ah_local_db::DEFAULT_CELL_ID.to_string(),
                            node_id,
                            deployment_id,
                            state.config.deployment_mode,
                            presence,
                            orchestrators,
                            lease_ttl_secs,
                            default_salvage_window,
                            Duration::from_secs(interval_secs.max(1)),
                            gate,
                        );
                        tracing::info!(
                            interval_secs,
                            "M12: non-cooperative crash-recovery loop running (peer lease-expiry \
                             takeover + reconcile/salvage + session-epoch fence)"
                        );
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "M12: could not open the lease DB; crash-recovery loop not started"
                        );
                    }
                }
            }
        }

        // Durable-Execution-State-and-HA M5 (§4): spawn the command-dispatch
        // worker. It is the gateway side of the durable command queue: it claims
        // `commands` rows for the executors whose live QUIC connections THIS
        // replica's access point terminates (gateway ownership, axis 2),
        // dispatches each as a fenced RPC over that connection, and records the
        // result. The worker is leaderless (any gateway runs one) and shares the
        // SAME `ExecutorPresenceRegistry` the access point populates on Hello, so
        // it dispatches exactly the executors this gateway owns. A command for a
        // disconnected executor stays `queued` (backpressure), drained by
        // whichever gateway owns its connection.
        {
            let presence = state.executor_presence.clone();
            match hub_database.open().await {
                Ok(db) => {
                    let pool = db.pool().clone();
                    let gateway_node = crate::agent::access_point::gateway_node_id();
                    let interval_secs = std::env::var("AH_COMMAND_WORKER_INTERVAL_SECS")
                        .ok()
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(2);
                    crate::agent::command_dispatch_worker::spawn_command_dispatch_worker(
                        pool,
                        presence,
                        gateway_node,
                        Duration::from_secs(interval_secs.max(1)),
                        Some(db_budget.clone()),
                    );
                    tracing::info!(
                        interval_secs,
                        "M5: command-dispatch worker running (durable command queue → owned executor connections)"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "M5: could not open the lease DB; command-dispatch worker not started"
                    );
                }
            }
        }

        // Durable-Execution-State-and-HA M7 (§7): spawn the predictive
        // pre-warm cadence loop. AH knows, from the Scheduled-Tasks queue, when
        // a task will fire and therefore when it will need executor capacity;
        // the PreWarmer reads that queue and warms a tagged idle VM ahead of
        // each imminent fire (`now ∈ [fire - lead, fire)`), so the capacity is
        // hot BEFORE the task runs. This loop is the production wiring that
        // closes the library-only gap: the `PreWarmer` + `CloudWarmPool` were
        // real + tested but NEVER spawned in `src/`, so no production pre-warm
        // happened. The spawn mirrors the M3/M4/M5 workers above (detached
        // task, fixed cadence, errors caught + logged at warn, never panics).
        //
        // Opt-in via `AH_PREWARM_ENABLED` (default ON: the M7 deliverable
        // implies pre-warm runs in production). The warm pool drives ONE
        // substrate — `AH_PREWARM_CLOUD` (default `aws-ec2`) — resolved from the
        // SAME per-cloud env credentials the session launcher uses; if that
        // cloud is not configured the loop is skipped with a clear log rather
        // than failing startup.
        //
        // The whole setup runs in a DETACHED task so it never adds latency to
        // the pre-PID-file critical startup path (resolving a cloud adapter can
        // do blocking credential I/O, and opening the lease DB is async): the
        // daemon must publish its PID file + accept loop promptly regardless of
        // pre-warm. The orchestrator resolution itself is done on a blocking
        // thread, matching the M4 operations-worker discipline.
        {
            let prewarm_enabled = std::env::var("AH_PREWARM_ENABLED")
                .ok()
                .map(|v| !matches!(v.trim(), "0" | "false" | "no" | "off"))
                .unwrap_or(true);
            if !prewarm_enabled {
                tracing::info!(
                    "M7: predictive pre-warm disabled via AH_PREWARM_ENABLED; the warm pool loop is not started"
                );
            } else {
                let prewarm_database = hub_database.clone();
                let prewarm_replica = replica.clone();
                let server_url = format!("{rest_scheme}://{bound}");
                tokio::spawn(async move {
                    let prewarm_cloud = std::env::var("AH_PREWARM_CLOUD")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| "aws-ec2".to_string());
                    let resolve_cloud = prewarm_cloud.clone();
                    let orchestrator = match tokio::task::spawn_blocking(move || {
                        crate::agent::cloud_vm_session_launcher::resolve_cloud_orchestrator(
                            &resolve_cloud,
                        )
                    })
                    .await
                    {
                        Ok(Ok(orch)) => orch,
                        Ok(Err(err)) => {
                            tracing::info!(
                                cloud = %prewarm_cloud,
                                reason = %err,
                                "M7: pre-warm substrate not configured; predictive pre-warm loop not started"
                            );
                            return;
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "M7: pre-warm orchestrator resolution task failed; pre-warm loop not started"
                            );
                            return;
                        }
                    };
                    let db = match prewarm_database.open().await {
                        Ok(db) => db,
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "M7: could not open the lease DB; predictive pre-warm loop not started"
                            );
                            return;
                        }
                    };
                    // The cloned pool is an Arc-backed handle that keeps the
                    // file-backed connections alive after `db` drops — same
                    // pattern as the M4/M5 workers.
                    let pool = db.pool().clone();
                    let deployment_id = replica.deployment_id.clone();
                    // Deployment-wide enrollment coordinates the warm VM dials
                    // once booted. `server_url` is this daemon's REST endpoint;
                    // the leaf-cert pin is a deployment secret
                    // (`AH_SERVER_CA_PIN_SHA256`), empty disables pinning
                    // (mock-cloud / dev lanes).
                    let ca_pin = std::env::var("AH_SERVER_CA_PIN_SHA256").unwrap_or_default();
                    let warm_pool = crate::agent::prewarm::CloudWarmPool::new(
                        orchestrator,
                        deployment_id,
                        server_url,
                        ca_pin,
                    );
                    let lead_secs = std::env::var("AH_PREWARM_LEAD_SECS")
                        .ok()
                        .and_then(|s| s.parse::<i64>().ok())
                        .filter(|s| *s > 0);
                    let config = match lead_secs {
                        Some(secs) => crate::agent::prewarm::PreWarmConfig {
                            lead: chrono::Duration::seconds(secs),
                        },
                        None => crate::agent::prewarm::PreWarmConfig::default(),
                    };
                    let gate =
                        super::replica::singleton_gate(pool.clone(), &prewarm_replica, "prewarm");
                    crate::agent::prewarm::spawn_prewarmer_with_system_clock(
                        pool, warm_pool, config, gate,
                    );
                    tracing::info!(
                        cloud = %prewarm_cloud,
                        "M7: predictive pre-warm loop running (warms capacity ahead of scheduled-task fires)"
                    );
                });
            }
        }

        // Durable-Execution-State-and-HA M8b (§4): recovery import hook. On
        // Postgres recovery, emergency safety actions recorded during an outage
        // must land in the M4 operations ledger. Spawn a background loop that
        // periodically calls `import_into_ledger` (idempotent: a no-op when the
        // store is empty / records are already reconciled, and it simply skips
        // when the primary is still unavailable). This mirrors how M4/M5 wired
        // their pollers in this runtime. Any replica may run it (the import is
        // conditional on `operation_id == action_id`).
        if let Some(controller) = safety_controller.clone() {
            match hub_database.open().await {
                Ok(db) => {
                    let pool = db.pool().clone();
                    let interval_secs = std::env::var("AH_SAFETY_IMPORT_INTERVAL_SECS")
                        .ok()
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(15);
                    tokio::spawn(async move {
                        // Keep the DB handle alive for the lifetime of the loop.
                        let _db = db;
                        let mut tick =
                            tokio::time::interval(Duration::from_secs(interval_secs.max(1)));
                        loop {
                            tick.tick().await;
                            match controller.import_into_ledger(&pool).await {
                                Ok(0) => {}
                                Ok(n) => tracing::info!(
                                    imported = n,
                                    "M8b: imported deferred safety actions into the operations ledger on recovery"
                                ),
                                Err(e) => tracing::debug!(
                                    error = %e,
                                    "M8b: safety-action ledger import skipped (primary unavailable or transient error)"
                                ),
                            }
                        }
                    });
                    tracing::info!(
                        interval_secs,
                        "M8b: safety-action recovery import loop running (deferred emergency \
                         actions reconcile into the M4 operations ledger on Postgres recovery)"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "M8b: could not open the lease DB; safety-action recovery import loop not started"
                    );
                }
            }
        }

        // Self-Hosted-Fleet M20: the daemon serves its sessions to every
        // connected server from this same state (`direct_upstream`).
        direct_upstream_state = Some(state.clone());
        local_session_store = Some(Arc::clone(&state.session_store));
        idle_session_controller = state.task_controller.clone();
        idle_executor_presence = Some(state.executor_presence.clone());
        // NSP10: REST tasks whose selected artifact is an `aws-ec2` cloud image
        // launch through the cloud launcher installed above, by the same path
        // as `vm-sessions/launch`. The backend holds this (final) state.
        cloud_vm_image_backend.install(
            crate::agent::cloud_image_task_backend::DaemonCloudImageTaskBackend::new(
                state.clone(),
                crate::agent::cloud_image_task_backend::DaemonEndpoints::PidFile(
                    pid_file_path.clone(),
                ),
            ),
        );
        startup.step("constructing the REST server");
        let server = ah_rest_server::Server::with_state(server_config, state)
            .await
            .context("constructing ah_rest_server::Server")?
            .with_request_activity(Arc::new(activity.clone()));
        let rest_database_ready = database_ready.clone();
        let join = tokio::spawn(async move {
            // Connections wait in the listener's queue until the database is
            // migrated (an image started by an in-place exec); a start that
            // fails before that never serves.
            if rest_database_ready.get().await.is_none() {
                return Ok(());
            }
            let mut bound_server = server
                .bind_with_listener(rest_listener)
                .await
                .context("attaching retained REST listener to daemon-hosted server")?
                .with_session_listener(session_listener);
            if let Some(tls) = rest_tls {
                bound_server = bound_server.with_tls(tls);
            }
            bound_server.serve().await.context("daemon REST server exited with error")
        });

        info!(
            host = %bound.ip(),
            port = bound.port(),
            "daemon REST server listening"
        );
        (
            Some(RestEndpoint {
                host: bound.ip().to_string(),
                port: bound.port(),
            }),
            Some(join),
            Some(started_at),
            Some((
                ui_credential_minter,
                session_capability_minter,
                browser_session_minter,
            )),
            hub_queue,
        )
    };

    let pid_started_at = rest_started_at.clone().unwrap_or_else(|| Utc::now().to_rfc3339());

    startup.step("constructing the local task manager");
    // Phase 1: construct the LocalTaskManager BEFORE binding sockets
    // and BEFORE writing the PID file. Construction can take several
    // hundred milliseconds (tmux mux setup, recorder wiring, etc.) and
    // we must not let that latency leak into the "PID file is published"
    // moment — the daemon_metrics tests assert the daemon is fully
    // serving (accept loop pumping, REST aggregator updating from
    // events on `task_manager_sock`) within 3 s of the PID file
    // appearing.
    //
    // If construction fails we have NOT bound any sockets and have NOT
    // written the PID file, so the unhappy path leaves no on-disk
    // residue. (M4 daemon-default config: recording enabled, no MCP,
    // tmux multiplexer.)
    let task_manager = ah_tui_multiplexer::create_local_task_manager_with_multiplexer(
        ah_tui_multiplexer::TaskManagerConfig {
            recording_disabled: task_manager_sock_path.is_none(),
            config_file: None,
            mcp_config_path: None,
            tui_user_shell: None,
            snapshot_provider: None,
            // The daemon lives as long as its sessions; it finishes their
            // worktree removals itself and, at its next start, the ones a
            // restart interrupted.
            outlives_sessions: true,
        },
        ah_domain_types::MultiplexerType::Tmux,
    )
    .await
    .map_err(|e| anyhow::anyhow!("daemon failed to construct LocalTaskManager: {e}"))?;

    startup.step("binding the IPC sockets");
    // Phase 2a: pre-bind every IPC listener. The bind step is
    // synchronous and fast; once past it, every advertised socket path
    // is guaranteed to exist on disk and the kernel will queue
    // connections until accept() is invoked.
    //
    // Binds happen BEFORE the PID file write so a fast observer (e.g.
    // an integration test polling for the PID file) cannot read
    // `acp_sock`/`task_manager_sock` from the PID file before
    // the IPC listener has taken hold. (M8 invariant —
    // `pid_file_carries_acp_sock`.)
    //
    // If bind fails we have NOT written the PID file yet, so the
    // unhappy path also cannot leak a stale PID file.
    let mut bind_paths: Vec<PathBuf> = Vec::with_capacity(4);
    bind_paths.push(control_sock_path.clone());
    if let Some(p) = acp_sock_path.as_ref() {
        bind_paths.push(p.clone());
    }
    bind_paths.extend(task_manager_socks.bind_order().cloned());
    // The roles of the paths, in the same order: an in-place exec passes
    // (and the next image takes) each socket by role and bound path, so a
    // passed socket is adopted only at the path it is bound to; a path no
    // passed socket is bound at (`run/`, after an image that predates it)
    // is bound afresh.
    let ipc_roles: Vec<(PathBuf, ListenerRole)> =
        std::iter::once((control_sock_path.clone(), ListenerRole::Control))
            .chain(acp_sock_path.clone().map(|p| (p, ListenerRole::Acp)))
            .chain(task_manager_socks.bind_order().cloned().map(|p| (p, ListenerRole::TaskManager)))
            .collect();
    let role_of =
        |path: &Path| ipc_roles.iter().find(|(p, _)| p.as_path() == path).map(|(_, role)| *role);
    let mut pre_bound = ah_server::lifecycle::bind_paths_adopting(bind_paths, |path| {
        role_of(path).and_then(|role| super::exec_in_place::adopt_ipc_listener(role, path))
    })
    .context("binding daemon IPC listeners")?;
    for listener in &pre_bound.listeners {
        if let Some(role) = role_of(&listener.socket_path) {
            super::exec_in_place::register_listener(role, &listener.listener);
        }
    }
    // Test hook of an image started as the new build of an in-place
    // hand-over: a start that fails (or hangs, or dies) after taking the
    // passed sockets and before it is ready.
    super::exec_in_place::test_fault_before_ready()?;

    // Phase 2b: pair each pre-bound listener with its accept handler in
    // the same input order used for `bind_paths` above. The
    // LocalTaskManager constructed in Phase 1 is captured by the
    // control-socket handler closure here.
    let pre_listeners = pre_bound.take_listeners();
    let mut pre_iter = pre_listeners.into_iter();
    let mut handlers: Vec<ah_server::lifecycle::BoundListenerWithHandler> = Vec::with_capacity(3);

    startup.step("loading the configuration (autostart self-heal, fleet inputs)");
    // Load configuration once for autostart self-heal, fleet reconciliation,
    // and remote-server resolution (when a remote server is configured and the
    // user is logged in, an auto-spawned daemon enables session persistence and
    // workspace proxying automatically even when `--remote-server` was not
    // passed on the CLI).
    let loaded_config = match daemon_configuration() {
        Ok(cfg) => {
            heal_stale_autostart_registration(&cfg);
            Some(cfg)
        }
        Err(err) => {
            warn!(
                error = %format!("{err:#}"),
                "could not load configuration; skipping the autostart self-heal"
            );
            None
        }
    };
    // `daemon.idle-timeout-secs`, unless `--idle-timeout` overrides it; `None`
    // when this process never idles out. Read from the host's own layers only,
    // not from a workspace the daemon's working directory may be in
    // (Configuration.md); the configuration loaded above includes one.
    let idle_window = match idle_shutdown {
        crate::daemon::idle::IdleShutdownPolicy::Never => None,
        policy => policy.window(crate::daemon::idle::host_resolved_config().as_ref()),
    };
    match idle_window {
        Some(window) => info!(window_secs = window.as_secs(), "daemon idle shutdown armed"),
        None => info!("daemon idle shutdown disabled"),
    }
    // Self-Hosted-Fleet M20: the M10 uploader below serves an explicit
    // `--remote-server` only. A catalog server is served by `direct_upstream`
    // over the upstream connection pool, which needs no `ah login`; giving
    // the same server both would upload each session twice.
    let explicit_remote_server = remote_server.is_some();
    let (remote_server, remote_server_access) =
        resolve_daemon_remote_server(remote_server, loaded_config.as_ref());

    let remote_workspace_proxy = match remote_server.as_deref() {
        Some(url) if url.starts_with("http://") || url.starts_with("https://") => Some(
            ah_server::rpc::server::RemoteWorkspaceProxy::from_url(url).map_err(|err| {
                anyhow::anyhow!("daemon failed to construct remote workspace proxy: {err}")
            })?,
        ),
        _ => None,
    };

    let fleet_context = match loaded_config
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("configuration unavailable"))
        .and_then(crate::fleet::FleetContext::for_daemon)
    {
        Ok(ctx) => Some(ctx),
        Err(err) => {
            // Step 3: a reconciliation problem never stops the daemon from
            // serving local work.
            warn!(
                error = %format!("{err:#}"),
                "could not resolve fleet-reconciliation inputs; automatic fleet enrollment disabled for this daemon"
            );
            None
        }
    };

    startup.step("fleet enrollment pool");
    // Fleet Connect M2: the per-user daemon owns this machine's membership in
    // the user's fleet (Auto-Daemonization.md §_Automatic fleet enrollment_).
    // It holds one connection loop per `source = "auto"` enrollment row, in the
    // same process — "automatic enrollment adds rows to that pool; it does not
    // add a process, a unit, or a second transport". Operator rows stay with
    // `ah server enrollment-agent`, the §2.3 per-host multiplexer an operator
    // installs; this pool is only ever handed daemon-owned rows.
    //
    // Fleet Connect M3: because the rows are daemon-owned, this is also the one
    // pool that may re-mint them. §2.4.1's "long absence" — the laptop slept
    // long enough to be reaped, so §6.7.1 revoked its SVID — is recovered here
    // and nowhere else: `SelfEnrollRecovery` holds the same `FleetContext` the
    // reconciler uses, so "which session backs this row" has one answer. A
    // daemon whose fleet inputs could not be resolved gets no recovery, exactly
    // as it gets no reconciliation.
    // `network.quic-handshake-timeout` (FOBS-AREQ12): the connector bounds
    // each handshake by it, and the whole dial is given room to outlast it.
    let fleet_connector =
        crate::server::enrollment_pool::production_connector::ProductionConnector::from_host_configuration();
    let fleet_connect_timeout =
        crate::server::enrollment_pool::production_connector::connect_timeout_covering(
            fleet_connector.handshake_timeout(),
        );
    let mut fleet_pool_config =
        crate::server::enrollment_pool::PoolConfig::new(Arc::new(fleet_connector));
    fleet_pool_config.connect_timeout = fleet_connect_timeout;
    if let Some(ctx) = fleet_context.clone() {
        fleet_pool_config = fleet_pool_config
            .with_revocation_recovery(Arc::new(crate::fleet::SelfEnrollRecovery::new(ctx)));
    }
    let fleet_pool: Arc<crate::server::enrollment_pool::EnrollmentPool> = Arc::new(
        crate::server::enrollment_pool::EnrollmentPool::new(fleet_pool_config),
    );
    // The pool's own idle-shutdown ticker belongs to the enrollment daemon's
    // lifecycle, not this one. In this daemon the dependency runs the other
    // way: an active enrollment in this pool holds the daemon's own idle timer
    // off (the `IdleHold` below), so the pool must never end itself for
    // idleness either.
    fleet_pool
        .set_idle_policy(crate::server::enrollment_pool::IdlePolicy::disabled())
        .await;

    // Federated-Remote-Daemon M1: every observer is attached; connect.
    crate::daemon::server_pool::start(&server_pool, servers_catalog_path.clone());
    // Federated-Remote-Daemon M2: follow every server's coarse lifecycle feed
    // into the index of remote sessions, and elevate a remote session to its
    // full event and PTY streams while a local surface subscribes to it. Both
    // ride the pool's one connection per server.
    let mut upstream = ah_server::upstream::UpstreamBroker::start(server_pool.clone());
    // Federated-Remote-Daemon M3: route session commands — local when this
    // daemon's REST store holds the session, else to its connected server.
    if let Some(store) = local_session_store.clone() {
        upstream = upstream.with_local_sessions(Arc::new(
            ah_server::session_router::StoreSessionLookup(store),
        ));
    }
    // Self-Hosted-Fleet M13: and attach a remote session's terminal for
    // `ah session attach` with no `--server`, through the same transport an
    // attach with `--server` uses, with the server's pooled credential.
    upstream = upstream.with_terminal_opener(crate::session_attach::daemon_terminal_opener());
    // Self-Hosted-Fleet M14: and serve the connected servers to the REST API,
    // so the local WebUI launches on the fleet through this daemon.
    fleet_upstream.install(Arc::new(upstream.clone()));
    // FES-M2: and put the fleet's sessions on this daemon's own lifecycle
    // feed, with their front-ends, so a surface following the local daemon
    // sees the federated fleet appear, change and go (OPERATOR DECISION, Note
    // 373: the local daemon must be properly federated).
    let fleet_lifecycle_relay = local_session_store.and_then(|store| {
        ah_rest_server::fleet_lifecycle_relay::spawn_fleet_lifecycle_relay(
            store,
            Arc::new(upstream.clone()),
        )
    });

    let control_pre = pre_iter.next().expect("control_sock pre-bound listener must be present");
    let task_manager_for_loop = task_manager.clone();
    let remote_workspace_for_loop = remote_workspace_proxy.clone();
    // The `ReconcileFleet` RPC `ah login` / `ah logout` poke so a membership
    // change takes effect immediately rather than at the next daemon start.
    let fleet_reconciler: Option<ah_server::rpc::server::FleetReconciler> =
        fleet_context.clone().map(|ctx| {
            let pool = fleet_pool.clone();
            let reconciler: ah_server::rpc::server::FleetReconciler = Arc::new(move || {
                let mut ctx = ctx.clone();
                let pool = pool.clone();
                Box::pin(async move {
                    // Fleet Connect M4: re-read `daemon.accept-remote-tasks`
                    // on every pass. `ah server remote-tasks disable` writes
                    // the key and *then* pokes this RPC, so a context frozen
                    // at daemon start would reconcile against the value the
                    // user just changed and leave the machine contributing
                    // capacity it was told to stop contributing. Only this one
                    // field is refreshed: the state directory and the session
                    // path are process-scoped and changing them under a live
                    // connection pool would be a different daemon.
                    //
                    // The declarations (`[servers.<name>] enroll = true`,
                    // Self-Hosted-Fleet.md §3.2.1) are re-read with it, so a
                    // poke after a configuration change applies the change.
                    match daemon_configuration() {
                        Ok(cfg) => ctx.refresh_from_config(&cfg),
                        Err(err) => warn!(
                            error = %format!("{err:#}"),
                            "could not re-read daemon.accept-remote-tasks; reconciling with \
                             the value this daemon started with"
                        ),
                    }
                    // The RPC reports what happened, including per-row
                    // failures, but a per-row failure is not an RPC failure:
                    // §2.4.2 keeps it off the user's command.
                    let summary = crate::fleet::reconcile_never_failing(&ctx, Some(&pool)).await;
                    Ok(summary.to_json())
                })
            });
            reconciler
        });
    // Login-First-Onboarding M6: `GetFleetEnrollments`, so `ah login status`
    // answers this machine's automatic enrollments from the daemon that runs
    // them (Fleet-Observability.md §4.2) — the pool knows the address each
    // row dials, how long it has been connecting and on which attempt, which
    // the registry on disk does not.
    let fleet_status: ah_server::rpc::server::FleetStatusReporter = {
        let pool = fleet_pool.clone();
        Arc::new(move || {
            let pool = pool.clone();
            Box::pin(async move {
                serde_json::to_string(&pool.snapshot_status().await)
                    .map_err(|err| format!("encode the fleet enrollment rows: {err}"))
            })
        })
    };
    // Daemon-as-single-writer: viewers' writes of the agent notification channel
    // arrive as `QueueWrite` requests and are performed here, on this daemon's
    // database (`specs/Agent-Notification-Channel.md` § "The daemon is the single
    // writer"). Opened lazily, on the first request.
    let queue_writer = match hub_queue {
        Some(Some((queue, feed))) => {
            super::queue_writer::DaemonQueueWriter::for_hub(&opened_daemon_database(), queue, feed)
        }
        Some(None) => {
            super::queue_writer::DaemonQueueWriter::for_hub_without_queue(&opened_daemon_database())
        }
        None => super::queue_writer::DaemonQueueWriter::new(&opened_daemon_database()),
    }
    .into_control_writer();
    // RA-M1b S2: wrappers' writes of the session registry arrive as
    // `SessionWrite` requests and are performed here, so the daemon is the
    // file's only writer. Opened lazily, on the first request that needs it.
    // FHA-M4: on a hub whose state is in PostgreSQL they are performed on the
    // hub's database, and a hub daemon without it fails them rather than
    // opening the file.
    let session_writer = match hub_registry {
        Some(Some(hub)) => {
            super::session_writer::DaemonSessionWriter::for_hub(&opened_daemon_database(), hub)
        }
        Some(None) => super::session_writer::DaemonSessionWriter::for_hub_without_database(
            &opened_daemon_database(),
        ),
        None => super::session_writer::DaemonSessionWriter::new(&opened_daemon_database()),
    }
    .into_control_writer();
    // Session-Sharing M12: serve the M13e2 `OpenSessionSocketTunnel` RPC on the
    // control socket so `ah session view --remote-via-daemon` can tunnel to a
    // local recorder's session socket. The resolver maps
    // `(session_id, execution_id)` → `$XDG_RUNTIME_DIR/ah-sess/<short>/<exec>.sock`
    // (the topology `agent access-point` / `terminal_executor` write to). The
    // cross-machine leg (executor CONNECT over QUIC, M13e2) stays the documented
    // stub in `control_plane_wire`; this resolver only serves local sessions.
    let session_socket_resolver = build_session_socket_resolver();
    // The handler closure below is `move`; keep `upstream` for shutdown.
    let upstream_for_control = upstream.clone();
    // GA7 / DMI-AREQ1: the desktop input service of this daemon, or none when
    // it has no backend. Built once; each connection gets a handle.
    let desktop_service_for_loop =
        crate::daemon::desktop_input::service_for_this_daemon(&pid_file_path);
    // M11 (AUL-AREQ2): the user's registry of TUI dashboards, in memory and
    // shared by every control connection (`specs/Handling-AH-URL-Scheme.md`
    // § "The primary dashboard", decision L6).
    let dashboards_for_loop = ah_server::dashboards::DashboardService::for_this_daemon();
    let supervised_launch_for_loop = supervised_launch_gate.clone();
    // The control socket's closure moves `dashboards_for_loop`; the direct upstream
    // delivers `viewerIntent` into the same registry through this clone.
    let dashboards_for_upstream = dashboards_for_loop.clone();
    // SDS5: the handler is given the kernel's account of each peer, so the
    // control socket can mint UI credentials for attested peers only.
    handlers.push(
        ah_server::lifecycle::BoundListenerWithHandler::new_with_peer(
            control_pre,
            move |stream, peer| {
                let tm = task_manager_for_loop.clone();
                let remote_workspace = remote_workspace_for_loop.clone();
                let resolver = session_socket_resolver.clone();
                let fleet = fleet_reconciler.clone();
                let fleet_status = fleet_status.clone();
                let queue_writer = queue_writer.clone();
                let session_writer = session_writer.clone();
                let upstream = upstream_for_control.clone();
                let desktop = desktop_service_for_loop.clone();
                let dashboards = dashboards_for_loop.clone();
                let supervised_launch = supervised_launch_for_loop.clone();
                let (ui_credential_minter, session_capability_minter, browser_session_minter) =
                    match credential_minters.clone() {
                        Some((ui, session, browser)) => (Some(ui), Some(session), Some(browser)),
                        None => (None, None, None),
                    };
                let control_peer =
                    ah_server::rpc::server::ControlPeer::new(peer, ui_credential_minter)
                        .with_session_capability_minter(session_capability_minter)
                        .with_browser_session_minter(browser_session_minter)
                        .with_desktop_service(desktop)
                        .with_fleet_status(Some(fleet_status))
                        .with_queue_writer(Some(queue_writer))
                        .with_session_writer(Some(session_writer))
                        .with_dashboards(Some(dashboards))
                        .with_supervised_launch(supervised_launch);
                async move {
                    if let Err(err) = ah_server::rpc::server::serve_daemon_control_socket(
                        tm,
                        stream,
                        remote_workspace,
                        Some(resolver),
                        fleet,
                        control_peer,
                        Some(upstream),
                    )
                    .await
                    {
                        warn!(?err, "control-socket session ended with error");
                    }
                }
            },
        ),
    );

    if acp_sock_path.is_some() {
        let acp_pre = pre_iter.next().expect("acp pre-bound listener must be present");
        let upstream = remote_server.as_deref().map(crate::acp::parse_upstream);
        let idle_secs = idle_window
            .map(|window| window.as_secs())
            .unwrap_or(crate::daemon::idle::DEFAULT_IDLE_TIMEOUT_SECS);
        handlers.push(ah_server::lifecycle::BoundListenerWithHandler::new(
            acp_pre,
            move |stream| {
                let upstream = upstream.clone();
                async move {
                    let auth = crate::acp::rest_auth_from_env();
                    if let Err(err) = handle_acp_connection(stream, upstream, auth, idle_secs).await
                    {
                        warn!(?err, "acp-socket session ended with error");
                    }
                }
            },
        ));
    }

    startup.step("recording aggregator and upstream uploader");
    let mut shutdown_uploader: Option<ah_server::uploader::AhrUploader> = None;
    // The recording aggregator, told when the shutdown begins (or this future
    // is dropped, in an embedding process) that a recorder disconnect from
    // then on stops no session (`RecordingAggregator::begin_shutdown`).
    let mut shutdown_aggregator: Option<AggregatorShutdownOnDrop> = None;
    let mut shutdown_direct_upstream: Option<ah_server::direct_upstream::DirectUpstream> = None;
    if task_manager_sock_path.is_some() {
        // One listener per task-manager socket (two for an `AH_HOME` daemon,
        // AD-AREQ10), the last of the pre-bound listeners, each served by the
        // same aggregator.
        let tm_pres: Vec<_> = pre_iter.by_ref().collect();
        assert!(
            !tm_pres.is_empty(),
            "task-manager pre-bound listener must be present"
        );
        let recordings_dir = recordings_dir
            .clone()
            .unwrap_or_else(ah_server::recorder::default_recordings_dir);
        if let Err(err) = std::fs::create_dir_all(&recordings_dir) {
            warn!(
                path = %recordings_dir.display(),
                error = %err,
                "failed to create recordings directory; aggregator may fail to write"
            );
        }
        // M10: construct the upstream uploader iff `--remote-server` was
        // given AND it points at an HTTP(S) endpoint. WebSocket upstreams
        // are still consumed by the ACP gateway path; the M10 uploader is
        // strictly REST-based.
        let self_rest_url = rest_endpoint
            .as_ref()
            .map(|rest| format!("{rest_scheme}://{}:{}", rest.host, rest.port));
        let uploader = match remote_server.as_deref().filter(|_| explicit_remote_server) {
            Some(url) if Some(url) == self_rest_url.as_deref() => {
                info!(
                    remote = %url,
                    "daemon ACP REST bridge points at this daemon; disabling upstream AHR uploader"
                );
                None
            }
            Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
                let env_auth_set = ah_proc_contain::server_secrets::var("AH_REST_TOKEN")
                    .ok()
                    .is_some_and(|s| !s.is_empty())
                    || ah_proc_contain::server_secrets::var("AH_REST_BEARER")
                        .ok()
                        .is_some_and(|s| !s.is_empty());
                let uploader_res = match remote_server_access.as_ref() {
                    Some(access)
                        if !env_auth_set && access.method != ah_rest_client::AuthMethod::None =>
                    {
                        // Badge milestone M6: the same server, under the same
                        // user credential, receives the periodic detector's
                        // observations of the requests whose sessions it
                        // holds (D6; retried by the detector on failure).
                        match access.rest_client(ah_rest_client::AuthConfig::default()) {
                            Ok(client) => badge_observation_delivery.install(
                                ah_server::badge_delivery::REMOTE_SERVER_DELIVERY,
                                Arc::new(
                                    ah_rest_server::badge_periodic_merge::RestObservationDelivery::new(
                                        ah_server::badge_delivery::REMOTE_SERVER_DELIVERY,
                                        client,
                                        ah_server::badge_delivery::uploaded_sessions(
                                            recordings_dir.clone(),
                                        ),
                                    ),
                                ),
                            ),
                            Err(err) => warn!(
                                remote = %url,
                                error = %err,
                                "badge observations are not delivered upstream"
                            ),
                        }
                        access.rest_client(ah_rest_client::AuthConfig::default()).map(|client| {
                            ah_server::uploader::AhrUploader::with_client(
                                client,
                                recordings_dir.clone(),
                            )
                        })
                    }
                    _ => ah_server::uploader::AhrUploader::new(url, recordings_dir.clone()),
                };
                match uploader_res {
                    Ok(u) => {
                        info!(remote = %url, "daemon AHR upstream uploader configured");
                        Some(u)
                    }
                    Err(err) => {
                        warn!(remote = %url, error = %err, "failed to construct AHR uploader; running without upstream");
                        None
                    }
                }
            }
            _ => None,
        };
        // Self-Hosted-Fleet M20 (Auto-Daemonization.md § AHR streaming
        // upstream): every session that registers here is registered with,
        // and streamed to, every enabled `[servers.<name>]` entry over the
        // pool's one connection per server, and served to it over the
        // reverse stream. Needs the REST state (for attach and diff) and
        // this machine's device id (the sessions' origin). A test that stands
        // up several machines on one host marks each machine's daemon primary
        // explicitly (a `test-support` build only; production ignores it).
        let reverse_stream = ah_server::direct_upstream::test_daemon_is_primary()
            || holds_reverse_stream(
                acp_sock_path.as_deref(),
                &ah_acp_bridge::default_uds_path(),
                daemon_is_isolated(),
            );
        if !reverse_stream {
            info!(
                "this daemon is not the machine's primary daemon; it does not hold the reverse stream to connected servers"
            );
        }
        let direct_upstream = direct_upstream_state.clone().map(|state| {
            ah_server::direct_upstream::DirectUpstream::start_resolving_device_id(
                server_pool.clone(),
                recordings_dir.clone(),
                || {
                    crate::daemon::account_limits_import::daemon_device_id()
                        .map_err(|err| format!("{err:#}"))
                },
                Arc::new(
                    ah_server::direct_upstream::AppStateLocalSessions::new(state)
                        .with_dashboards(dashboards_for_upstream),
                ),
                ah_server::direct_upstream::DirectUpstreamConfig {
                    reverse_stream,
                    daemon: registered_daemon(reverse_stream),
                    ..ah_server::direct_upstream::DirectUpstreamConfig::default()
                },
            )
        });
        shutdown_direct_upstream = direct_upstream.clone();
        // Badge milestone M6 (D6): each catalog server the sessions are
        // streamed to receives the periodic detector's observations of the
        // requests whose sessions it holds, over its pooled connection
        // (the access those sessions are streamed with).
        if direct_upstream.is_some() {
            badge_observation_delivery.install(
                ah_server::badge_delivery::POOL_DELIVERY,
                Arc::new(ah_server::badge_delivery::PoolObservationDelivery::new(
                    &server_pool,
                    recordings_dir.clone(),
                )),
            );
        }
        shutdown_uploader = uploader.clone();
        // Where the upload state of each session is kept, for the marks of the
        // sessions a server has not accepted yet (below).
        let upstream_recordings_dir = recordings_dir.clone();
        let aggregator =
            ah_server::recorder::RecordingAggregator::with_uploader_and_recordings_index(
                recordings_dir,
                Some(tray_metrics.clone()),
                uploader,
                recording_index_db.clone(),
            )
            .with_startup_reconciliation_candidates(
                // FHA-M8 (G1): a replica's recordings directory also holds the
                // first events of sessions it inserted and a peer's executor
                // claimed and runs; only the owner may judge them.
                match replica_owned_sessions.as_ref() {
                    Some(owned) => startup_reconciliation_candidates
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|session_id| owned.contains(session_id))
                        .collect(),
                    None => startup_reconciliation_candidates.unwrap_or_default(),
                },
            )
            // FHA-M8 (G1): with peers, a restart within the lease gives the
            // replica's sessions one lease lifetime to reattach; this pass
            // must not judge them sooner.
            .with_startup_reconciliation_grace_at_least(replica_startup_grace_floor)
            .with_prompt_subscriber_controller(prompt_subscriber_controller.clone())
            .with_direct_upstream(direct_upstream)
            .with_live_runner_probe(startup_reconciliation.clone().map(LiveRunners::probe));
        // The sessions this start awaits, shown `reconnecting` over REST until
        // their recorder registers (`specs/Live-Upgrades.md` OD-5).
        let aggregator = match direct_upstream_state.as_ref() {
            Some(state) => aggregator
                .with_reconnect_window(state.reconnect_window.clone())
                // Checkpoint heartbeats are noted in memory, not recorded,
                // and laid over the recording on session reads (RA-M1a).
                .with_checkpoint_liveness(state.checkpoint_liveness.clone()),
            None => aggregator,
        };
        // The recordings the aggregator writes are listed from the REST
        // server's recording summaries, which that server's registry keeps
        // current; this registry writes the same files, so it tells the
        // same maintainer.
        let aggregator = aggregator.with_recording_summaries(
            direct_upstream_state
                .as_ref()
                .and_then(|state| state.ahr_event_writers.as_ref())
                .and_then(|registry| registry.recording_summaries().cloned()),
        );
        // A recorded launch's events land in its recording, not in the REST
        // session store whose writes the cache-warmth and inbox trackers
        // observe; the aggregator tells them directly, so an estimate or an
        // inbox item the server already holds follows the session
        // (`specs/Inbox-Prioritization.md` § "Where it lives").
        let aggregator = match direct_upstream_state.as_ref() {
            Some(state) => aggregator.with_session_observers(vec![
                Arc::new(state.cache_warmth.clone())
                    as Arc<dyn ah_rest_server::models::SessionEventObserver>,
                Arc::new(state.inbox.clone()),
            ]),
            None => aggregator,
        };
        // The running sessions whose runner is on an older build than the
        // installed one, or with an agent upgrade pending, shown over REST
        // (`specs/Live-Upgrades.md` § Display).
        if let Some(state) = direct_upstream_state.as_ref() {
            // One recheck of the sessions' agents serves both the marks and
            // the eager trigger below.
            let recheck = Arc::new(std::sync::Mutex::new(
                crate::upgrade_cmd::AgentRecheck::default(),
            ));
            state.upgrade_marks.install(crate::upgrade_cmd::upgrade_marks_source(
                pid_file_path.clone(),
                Arc::clone(&recheck),
                aggregator.upgrade_frames(),
                upstream_recordings_dir.clone(),
            ));
            // The `eager` agent policy (`specs/Live-Upgrades.md` § Policy): the
            // runner of a session with an upgrade pending is asked to prepare
            // it. The task lives as long as the daemon.
            if let Some(controller) = state.task_controller.clone() {
                tokio::spawn(crate::upgrade_eager::run_eager_upgrades(
                    crate::upgrade_eager::EagerUpgrades::new(recheck),
                    Arc::new(crate::upgrade_eager::DaemonEagerHost {
                        store: Arc::clone(&state.session_store),
                        controller,
                        pid_file: pid_file_path.clone(),
                        transitions: aggregator.version_transitions(),
                    }),
                    crate::upgrade_cmd::UpgradePolicies::load,
                ));
            }
        }
        shutdown_aggregator = Some(AggregatorShutdownOnDrop(aggregator.clone()));
        if startup_reconciliation.is_some() {
            // Once the grace period has told live sessions from the ones a
            // previous daemon left behind, remove the Git worktrees the previous
            // daemon's task manager still owed to the latter
            // (Git-Based-Snapshots.md § Cleanup, "Task session worktrees").
            // Non-fatal: a removal that fails stays recorded for the next start.
            let task_manager = task_manager.clone();
            aggregator.spawn_startup_stale_recording_reconciliation_then(
                move |live_sessions| async move {
                    match task_manager.reconcile_session_workspaces(&live_sessions).await {
                        Ok(0) => {}
                        Ok(removed) => info!(
                            removed,
                            "removed the workspaces of task sessions that ended before this daemon started"
                        ),
                        Err(error) => warn!(
                            %error,
                            "could not reconcile the workspaces a previous daemon's task sessions left behind"
                        ),
                    }
                },
            );
        }
        for tm_pre in tm_pres {
            info!(
                path = %tm_pre.socket_path.display(),
                "daemon recording aggregator listening"
            );
            let aggregator = aggregator.clone();
            handlers.push(
                ah_server::lifecycle::BoundListenerWithHandler::new_with_peer(
                    tm_pre,
                    move |stream, peer| {
                        let agg = aggregator.clone();
                        async move {
                            if let Err(err) = agg.handle_connection_from(stream, peer).await {
                                warn!(?err, "task_manager_sock session ended with error");
                            }
                        }
                    },
                ),
            );
        }
    }

    // The commit point of an in-place hand-over: every step that can still
    // run the previous build instead is behind; apply the migrations held
    // back, then serve. A failure from here on is not replaced by a fallback.
    if let Some(init) = database_ready_init.take() {
        startup.step("committing the in-place hand-over and applying the deferred migrations");
        super::exec_in_place::commit();
        ah_local_db::connection::deferred_migrations::apply()
            .await
            .context("applying the database migrations deferred until the hand-over committed")?;
        if let Some(reconciliation) = session_reconciliation_after_commit.take() {
            startup.step("marking stale persisted sessions interrupted (after the commit)");
            startup_sessions = Some(reconciliation.await?);
        }
        init.set(());
    }

    // The sessions the start-up's database pass interrupted are marked in
    // their recordings as the start's own interruption, so a recorder that
    // registers for one later revives it (`specs/Auto-Daemonization.md`
    // § Adoption, steps 1 and 3; G7). Before the accept loops start, so no
    // recorder registers between the pass and its mark.
    if let Some(sessions) = startup_sessions.as_ref() {
        if shutdown_aggregator.is_some() && !sessions.interrupted.is_empty() {
            startup.step("marking the start's interruptions in the sessions' recordings");
        }
        apply_startup_reconciliation(
            sessions,
            shutdown_aggregator.as_ref().map(|aggregator| &aggregator.0),
            shutdown_direct_upstream.as_ref(),
        )
        .await;
    }

    startup.step("spawning the accept loop and publishing the PID file");
    // Phase 3: spawn the accept loop as a background tokio task BEFORE
    // writing the PID file. Once `tokio::spawn` returns, the spawned
    // task is scheduled and the accept loop will start consuming queued
    // connections at the next runtime tick. Because every advertised
    // IPC endpoint was already bound in Phase 2a, the kernel buffers any
    // connections that arrive between `spawn` and the first poll of the
    // task — those connections are then drained by the accept loop, so
    // observers do not stall.
    //
    // This ordering closes the metrics-test race: a client that reads
    // the PID file, connects to `task_manager_sock`, and writes a
    // `SessionEvent` is GUARANTEED that some thread is running
    // `accept()` and that the recording aggregator handler is wired up
    // — which means `tray_metrics` will be updated and the SSE feed
    // will reflect the event within the test's poll budget.
    //
    // `run_bound_with_handlers` consumes both the handler vec and the
    // `PreBoundListeners` (so its `SocketCleanup` guards unlink the
    // socket files when the accept loop ends, regardless of how it
    // ended).
    //
    // The accept loop runs no idle timer of its own: it would see only IPC
    // accepts. Each connection is recorded as activity for as long as it is
    // open, and the idle watcher (Phase 5) decides when the daemon is idle.
    let handlers = handlers
        .into_iter()
        .map(|listener| crate::daemon::idle::hold_while_connected(listener, activity.clone()))
        .collect();
    let daemon_handle = tokio::spawn(ah_server::lifecycle::run_bound_with_handlers_without_idle(
        handlers, pre_bound,
    ));

    // Phase 4: write the PID file. At this point all three invariants
    // hold simultaneously:
    //   - Every advertised IPC path is bound (M8 invariant —
    //     `pid_file_carries_acp_sock`).
    //   - The accept loop is spawned and will pump connections on every
    //     advertised IPC endpoint (metrics-test invariant —
    //     `idle_since_ms_set_when_no_active_sessions`).
    //   - REST is serving (existing invariant —
    //     `wait_for_pid_file_with_rest`).
    let contents = DaemonPidFile {
        pid: std::process::id(),
        version: crate::daemon::own_payload_version(),
        started_at: pid_started_at.clone(),
        control_sock: control_sock_path.clone(),
        rest: rest_endpoint.clone(),
        fleet: None,
        acp_sock: acp_sock_path.clone(),
        // AD-AREQ10: the transition path stays in the field every reader
        // knows; `run/` is the new field a current client prefers.
        task_manager_sock: task_manager_socks.advertised().cloned(),
        task_manager_run_sock: task_manager_socks.run().cloned(),
        task_manager_run_sock_problem: task_manager_run_sock_problem.clone(),
        // The database the REST server opened, from the same function, so a
        // command acting on this server writes beside it (SETPW-AREQ1).
        database: Some(opened_daemon_database()),
        // The daemon records its own channel and checkout id, which clients
        // compare with theirs in the handshake (Local-State-Channels.md
        // § Runtime endpoints and the handshake).
        build: Some(ah_domain_types::BuildIdentity::current()),
        // What `ah daemon status` names besides the version (Fleet-Observability.md
        // § 4.2): the build's commit when it embeds one, and the log file.
        commit: crate::daemon::own_build_commit(),
        log_file: crate::daemon::own_log_file(),
        // The executable and runtime root a client compares to tell whether
        // this daemon runs its own package. It reads them from
        // `/proc/<pid>/{exe,environ}`, which the kernel refuses for a
        // non-dumpable daemon (APR-AREQ6), and reads these instead
        // (`ah_server::current_build::runs_this_package`).
        executable: ah_server::pidfile::ExecutableIdentity::of_current_process(),
        runtime_root: ah_server::current_build::own_runtime_root(),
        // The activation store and `PATH`, read from the same refused
        // `/proc/<pid>/environ` by the activation keep rule
        // (`daemon::activate`) and a hand-over successor
        // (`daemon::upgrade::predecessor_path_env`).
        activation_store: ah_server::current_build::own_activation_store(),
        path_env: std::env::var("PATH").ok(),
    };
    write_pid_file_atomic(&pid_file_path, &contents)
        .with_context(|| format!("writing PID file {}", pid_file_path.display()))?;
    info!(path = %pid_file_path.display(), pid = contents.pid, "daemon PID file written");
    log_daemon_started(
        &contents,
        !holds_reverse_stream(
            acp_sock_path.as_deref(),
            &ah_acp_bridge::default_uds_path(),
            daemon_is_isolated(),
        ),
    );
    // Stop reporting steps before `serving` is recorded, so nothing overwrites it.
    startup.finish();
    // A hot-upgrade successor has now taken over: record it for the
    // coordinator and disarm the failed-after-commit guard.
    if let Some(guard) = handover_failure_guard.take() {
        scopeguard::ScopeGuard::into_inner(guard).record(HandoverPhase::Serving, None);
    }

    // SC2 (B): write a backward-compat shim at the legacy
    // `daemon.pid` location so pre-SC2 clients that hard-coded the
    // path keep working. We only do this when the active PID file
    // happens to be the new SC2 default location (i.e. the caller did
    // not pass `--pid-file <custom>`). The shim is a regular file
    // copy of the PID-file contents rather than a symlink so JSON
    // readers that do not follow symlinks (e.g. some serde paths in
    // older Windows clients) still see the data; the file is
    // refreshed atomically every time the new PID file is written and
    // removed on graceful shutdown.
    let legacy_pid_path = ah_server::paths::legacy_default_pid_file_path();
    let legacy_shim_written = if pid_file_path == ah_server::paths::default_pid_file_path()
        && legacy_pid_path != pid_file_path
    {
        match write_pid_file_atomic(&legacy_pid_path, &contents) {
            Ok(()) => {
                info!(
                    path = %legacy_pid_path.display(),
                    "wrote legacy daemon.pid backward-compat shim"
                );
                true
            }
            Err(err) => {
                warn!(
                    path = %legacy_pid_path.display(),
                    error = %err,
                    "failed to write legacy daemon.pid shim; old clients may fail discovery"
                );
                false
            }
        }
    } else {
        false
    };

    // Install the PID-file cleanup guard only AFTER the PID file was
    // successfully written; otherwise a write failure would still leave
    // the guard trying to unlink a non-existent file (harmless, just
    // noisy in logs).
    let pid_for_cleanup = pid_file_path.clone();
    let cleanup_pid = std::process::id();
    let cleanup = scopeguard::guard(pid_for_cleanup, move |p| {
        remove_daemon_pid_file_if_owned(&p, cleanup_pid, "PID file");
    });
    let legacy_cleanup = if legacy_shim_written {
        let cleanup_pid = std::process::id();
        Some(scopeguard::guard(legacy_pid_path.clone(), move |p| {
            remove_daemon_pid_file_if_owned(&p, cleanup_pid, "legacy daemon.pid shim");
        }))
    } else {
        None
    };
    // Tell the subsystems of this process that add to the PID file (the hub's
    // fleet listener) that both files exist now. Only after the legacy shim:
    // a writer that read the shim before this point would have its addition
    // overwritten by the shim write above.
    if let Some(pid_file_written) = pid_file_written.as_ref() {
        pid_file_written.send_replace(true);
    }

    // Legacy `webui.pid` shim — only when REST is enabled, per the spec
    // (no shim should exist if no REST endpoint is being advertised).
    let webui_shim_path = if let Some(rest) = rest_endpoint.as_ref() {
        let path = resolve_configured_webui_shim_path(webui_pid_file.as_deref(), &pid_file_path);
        ah_server::paths::ensure_parent_dir(&path)
            .with_context(|| format!("creating parent dir for webui shim {}", path.display()))?;
        write_webui_pid_shim(
            &path,
            std::process::id(),
            &rest.host,
            rest.port,
            &pid_started_at,
        )
        .with_context(|| format!("writing legacy webui.pid shim at {}", path.display()))?;
        info!(path = %path.display(), "daemon legacy webui.pid shim written");
        Some(path)
    } else {
        None
    };
    let webui_cleanup = webui_shim_path.clone().map(|p| {
        let cleanup_pid = std::process::id();
        scopeguard::guard(p, move |p| {
            remove_json_pid_file_if_owned(&p, cleanup_pid, "webui.pid shim");
        })
    });

    // M14: start the background credential-sync driver on a vault device. The
    // driver runs `ah-vault-sync-client`'s `run_interval` on a config-driven
    // interval (the `AH_VAULT_SYNC_INTERVAL_SECS` daemon knob, default 5 min)
    // against the server `ah credentials pull` would use, with the credential
    // it would present: the catalog entry's API key (a self-hosted single-user
    // `ah server`, which issues no `ah login` session) or the session `ah login`
    // stored (Self-Hosted-Fleet.md § 3.6.2, decision of 2026-10-31). That is
    // why the target is resolved from the configuration when the daemon has
    // no `remote_server`: `resolve_daemon_remote_server` requires a login
    // session. A host that does not qualify does not start the driver (no
    // error) and the log says why. The returned handle is shut down cleanly
    // below alongside the other tasks.
    let vault_sync_handle = match crate::daemon::vault_sync_startup::resolve_daemon_sync_target(
        remote_server.as_deref(),
        loaded_config.as_ref(),
    ) {
        Ok(target) => match ah_credentials::CredentialsConfig::default().storage_dir() {
            Ok(credentials_dir) => {
                crate::daemon::vault_sync_startup::start_if_enrolled(&credentials_dir, &target)
            }
            Err(err) => {
                warn!(error = %err, "could not resolve credentials dir; background credential sync disabled");
                None
            }
        },
        Err(skip) => {
            crate::daemon::vault_sync_startup::log_skip(&skip);
            None
        }
    };

    // Account limits (AL10): the opt-in refresh scheduler runs in a device
    // daemon only, beside the background credential-sync driver, and stops
    // with it below. It does nothing until
    // `credentials.account-limits.refresh-enabled` is set, which it re-reads
    // every tick. `ah server start` leaves `account_limits_scheduler` off.
    let account_limits_handle = if account_limits_scheduler {
        crate::daemon::account_limits_scheduler::start(
            &ah_server::recorder::default_daemon_db_path(),
            breakage_reports.clone(),
        )
        .await
    } else {
        None
    };
    if let Some(handle) = &account_limits_handle {
        account_limits_manual_refresh.install(std::sync::Arc::clone(handle.scheduler()));
    }
    // Hub Hot-Path Performance A1: the built-in manifest reads, every
    // ten minutes while they change.
    crate::daemon::manifest_reads_log::start();
    // Account limits (AL16): the server synchronization worker, in a device
    // daemon only, like the scheduler. It does nothing but publish `local`
    // until the user configuration names a `sync-server`, which it re-reads
    // every round.
    let account_limits_sync_handle = if account_limits_scheduler {
        crate::daemon::account_limits_sync::start(
            &ah_server::recorder::default_daemon_db_path(),
            account_limits_sync.clone(),
            account_limits_manual_refresh.clone(),
            account_limits_hub_relay.clone(),
        )
        .await
    } else {
        None
    };

    // Fleet Connect M2 / Auto-Daemonization.md §_Automatic fleet enrollment_
    // step 1: with the REST, control and task-manager listeners bound, run the
    // fleet-reconciliation pass **on a background task**. Two properties are
    // deliberate and load-bearing:
    //
    // * It is spawned, not awaited. The `ah` command that spawned this daemon
    //   is waiting on the PID file, which was written above; a mint against an
    //   unreachable server must not delay it, and step 3 forbids a
    //   reconciliation failure from failing that command at all.
    // * It runs through `reconcile_never_failing`, so an error is logged and
    //   recorded on the row rather than propagated. A machine with no network
    //   is a fully functional Agent Harbor install.
    //
    // The pass counts as activity while it runs: it is what brings up the
    // enrollment that then holds the daemon up, and a short idle window must
    // not end the daemon between the two.
    let fleet_startup_pass = fleet_context.clone().map(|ctx| {
        let pool = fleet_pool.clone();
        let reconciling = activity.begin();
        tokio::spawn(async move {
            crate::fleet::reconcile_never_failing(&ctx, Some(&pool)).await;
            drop(reconciling);
        })
    });
    // Self-Hosted-Fleet.md §3.2.1: a declared enrollment is this daemon's to
    // keep, with nobody to run `ah login` when the first attempt fails. The
    // retry loop runs a pass only while one is unsettled, backing off, and is
    // aborted with the daemon. Only a daemon that started with a declaration
    // runs it; one added later applies at the next start or `ah` poke.
    // A declared vault join (§3.2.2) runs on the same loop, on its own
    // schedule (every 30 s while its request waits for an approval).
    let fleet_declared_retry = fleet_context
        .clone()
        .filter(|ctx| !ctx.declared.entries.is_empty() || ctx.declared.vault_join.is_some())
        .map(|ctx| tokio::spawn(crate::fleet::declared::maintain(ctx, fleet_pool.clone())));

    // The crash-recovery sweep of the lease directory runs here, once per
    // host, on start and every `DAEMON_SWEEP_PERIOD`, instead of at the start
    // of every short-lived `ah` (`specs/Auto-Daemonization.md` R5). Each
    // sweep stamps the directory, which is what tells those processes to
    // skip theirs; a daemon that stops stamping hands the sweep back to them
    // within `SWEEP_INTERVAL`.
    #[cfg(unix)]
    let lease_sweeper = crate::live_anti_halting::spawn_daemon_lease_sweeper();

    // Phase 4b: signal the launcher / upgrade coordinator that we are ready.
    // Every readiness invariant now holds (PID file written, all IPC endpoints bound, the
    // accept loop pumping, REST serving), so this is the precise "serving" point.
    // Best-effort and never fatal: a daemon that cannot signal must still serve,
    // and a launcher that predates this protocol simply never set the token.
    signal_readiness_if_requested();
    // An image started by an in-place exec is serving: its hand-over is done.
    super::exec_in_place::mark_ready();

    // Phase 5: race the daemon's accept-loop join handle against the OS
    // shutdown signals so SIGTERM/SIGINT/Ctrl-C trigger a graceful exit. If
    // signals fire first we abort the accept-loop task; in both cases
    // dropping the join handle / PreBoundListeners cascades into the
    // socket-file cleanup.
    let mut daemon_handle = daemon_handle;
    let rest_enabled = rest_join.is_some();
    let mut rest_handle =
        rest_join.unwrap_or_else(|| tokio::spawn(async { std::future::pending().await }));
    let mut rest_join_completed = false;
    // Endpoints the shutdown watchdog releases if the shutdown sequence
    // overruns its deadline (`daemon::shutdown`).
    let owned_endpoints = OwnedEndpoints {
        owner_pid: std::process::id(),
        pid_file: pid_file_path.clone(),
        extra_pid_files: legacy_shim_written
            .then(|| legacy_pid_path.clone())
            .into_iter()
            .chain(webui_shim_path.clone())
            .collect(),
        sockets: std::iter::once(control_sock_path.clone())
            .chain(acp_sock_path.clone())
            .chain(task_manager_socks.bind_order().cloned())
            .map(super::shutdown::OwnedSocket::bound)
            .collect(),
    };
    // The idle watcher (Auto-Daemonization.md §_Activity and idle shutdown_).
    // Open connections and requests are read from `activity`; the holds are
    // the rest of "not idle": an executor its fleet listener tracks, a running
    // session this daemon's REST executor launched, and an active fleet
    // enrollment ("Enrolled stays up", product
    // owner decision of 2026-11-04). A paused enrollment, or one whose loop has
    // ended for good, does not hold.
    let mut idle_holds: Vec<crate::daemon::idle::IdleHold> = Vec::with_capacity(3);
    if let Some(presence) = idle_executor_presence.take() {
        idle_holds.push(crate::daemon::idle::idle_hold(move || {
            let presence = presence.clone();
            async move {
                presence
                    .has_unreaped_executor()
                    .await
                    .then_some("an executor connected to the fleet listener")
            }
        }));
    }
    if let Some(controller) = idle_session_controller.take() {
        idle_holds.push(crate::daemon::idle::idle_hold(move || {
            let controller = controller.clone();
            async move {
                (controller.running_session_count().await > 0).then_some("a running session")
            }
        }));
    }
    {
        let pool = fleet_pool.clone();
        idle_holds.push(crate::daemon::idle::idle_hold(move || {
            let pool = pool.clone();
            async move { pool.has_active_enrollment().await.then_some("an active fleet enrollment") }
        }));
    }
    // A declared enrollment (Self-Hosted-Fleet.md §3.2.1) holds the daemon up
    // even while it is not connected: this daemon is what retries it, and an
    // idle exit (status 0) is one the service manager does not restart.
    if fleet_context
        .as_ref()
        .is_some_and(|ctx| ctx.accept_remote_tasks && !ctx.declared.entries.is_empty())
    {
        idle_holds.push(crate::daemon::idle::idle_hold(|| async {
            Some("a declared fleet enrollment")
        }));
    }
    // A declared vault join (Self-Hosted-Fleet.md §3.2.2) holds it up until
    // this host is a device of its vault: the daemon is what checks for the
    // approval, and nothing restarts a daemon that idled out.
    if let Some(declared) = fleet_context
        .as_ref()
        .filter(|ctx| ctx.declared.vault_join.is_some())
        .map(|ctx| ctx.declared.clone())
    {
        idle_holds.push(crate::daemon::idle::idle_hold(move || {
            let unsettled = declared.vault_join_unsettled();
            async move { unsettled.then_some("a declared vault join waiting to complete") }
        }));
    }
    let idle_activity = activity.clone();
    let idle_watch = async move {
        match idle_window {
            Some(window) => {
                crate::daemon::idle::wait_until_idle(&idle_activity, window, &idle_holds).await
            }
            None => std::future::pending().await,
        }
    };
    tokio::pin!(idle_watch);
    let mut idled_out = false;
    let mut watchdog: Option<ShutdownWatchdog> = None;
    let mut exec_plan: Option<super::exec_in_place::ExecPlan> = None;
    super::displacement::spawn_test_child_if_requested();
    // A daemon whose coordinates are taken over while it runs leaves once its
    // children are gone, instead of running on unreachable beside its
    // successor (`super::displacement`).
    let displaced = async {
        match instance_lock_guard.as_ref() {
            Some(lock) => {
                super::displacement::wait_until_displaced_and_idle(lock, pid_file_path.clone())
                    .await
            }
            None => std::future::pending().await,
        }
    };
    let result = tokio::select! {
        join_res = &mut daemon_handle => {
            daemon_join_result(join_res)
        }
        join_res = &mut rest_handle, if rest_enabled => {
            rest_join_completed = true;
            daemon_handle.abort();
            let _ = daemon_handle.await;
            rest_join_result(join_res)
        }
        signal = shutdown_signals.recv() => {
            info!(signal, "received shutdown signal; exiting daemon");
            watchdog = Some(ShutdownWatchdog::arm(signal, owned_endpoints.clone(), 0));
            daemon_handle.abort();
            let _ = daemon_handle.await;
            Ok(())
        }
        plan = exec_requests.next() => {
            // In-place hand-over (`super::exec_in_place`): keep the sockets
            // and the PID file for the next image, stop accepting (the
            // sockets stay listening through the duplicates the exec passes,
            // so new connections queue), let in-flight requests finish, run
            // the shutdown sequence, and exec at its end.
            info!(target = %plan.target().display(), "in-place hand-over: draining before the exec");
            super::exec_in_place::retain_endpoints();
            watchdog = Some(ShutdownWatchdog::arm("in-place-hand-over", owned_endpoints.clone(), 0));
            super::exec_in_place::stop_accepting();
            if let Some(watchdog) = watchdog.as_ref() {
                watchdog.phase("exec-drain");
            }
            super::exec_in_place::drain_in_flight(&activity).await;
            daemon_handle.abort();
            let _ = daemon_handle.await;
            rest_handle.abort();
            let _ = (&mut rest_handle).await;
            rest_join_completed = true;
            exec_plan = Some(plan);
            Ok(())
        }
        reason = displaced => {
            warn!(%reason, "the displaced daemon has no children left; exiting");
            watchdog = Some(ShutdownWatchdog::arm("displaced", owned_endpoints.clone(), 0));
            daemon_handle.abort();
            let _ = daemon_handle.await;
            Ok(())
        }
        () = &mut idle_watch => {
            idled_out = true;
            daemon_handle.abort();
            let _ = daemon_handle.await;
            Ok(())
        }
    };
    // The shutdown has begun: recorders that lose their connection to it from
    // now on lose it because this daemon goes away, not because their session
    // ended. The next daemon decides about those sessions.
    if let Some(aggregator) = shutdown_aggregator.as_ref() {
        aggregator.0.begin_shutdown();
    }
    // Every exit path runs the shutdown sequence below under the watchdog, so
    // it is bounded and each phase is reported (`daemon::shutdown`).
    // A shutdown the daemon was asked for (a signal) ends with status 0 even
    // when the watchdog cuts it short; one caused by a failure keeps a failing
    // status, so a supervisor still sees (and restarts after) the failure.
    // A signal can also end the daemon through another arm: the REST server
    // reacts to SIGTERM itself and may finish first, which reports "REST
    // server exited unexpectedly". The signal is then still pending on our
    // handler (tokio delivers it to every registered stream); `timeout` polls
    // the inner future once before it looks at the zero deadline.
    let watchdog = match watchdog {
        Some(watchdog) => watchdog,
        None => {
            let pending_signal =
                tokio::time::timeout(Duration::ZERO, shutdown_signals.recv()).await.ok();
            let (reason, exit_code) = match pending_signal {
                Some(signal) => (signal, 0),
                None if idled_out => ("idle-timeout", 0),
                None if result.is_ok() => ("server-exit", 0),
                None => ("server-failure", 1),
            };
            ShutdownWatchdog::arm(reason, owned_endpoints.clone(), exit_code)
        }
    };

    watchdog.phase("fleet-goodbye");
    // Fleet Connect M2 / Auto-Daemonization.md §_Automatic fleet enrollment_
    // step 4: announce `Goodbye` on every auto enrollment so the server marks
    // this executor offline promptly instead of waiting out the heartbeat
    // timeout, then tear the connection loops down.
    //
    // The startup pass is aborted first: a daemon that is shutting down must
    // not be in the middle of minting a new enrollment it is about to say
    // goodbye to.
    if let Some(handle) = fleet_startup_pass {
        handle.abort();
        let _ = handle.await;
    }
    if let Some(handle) = fleet_declared_retry {
        handle.abort();
        let _ = handle.await;
    }
    // A sweep in flight on the blocking pool finishes within its budget; the
    // runtime's bounded shutdown covers it.
    #[cfg(unix)]
    lease_sweeper.abort();
    //
    // A daemon drained for a hand-over says nothing (step 4, amended
    // 2026-12-08): no `Goodbye`, and its enrollment connections are not
    // closed either, because a server releases the executor on any closed
    // connection, `Goodbye` or not. They stay open until this process exits;
    // the successor's enrollment claims the executor meanwhile, and the
    // server times the old connection out, as it would a crash's. A
    // successful hand-over thus never drops the executor, or its sessions,
    // from the server.
    if super::handover::drained_for_handover(&pid_file_path, std::process::id()) {
        info!(
            "drained for a hand-over: no Goodbye, and the fleet enrollment connections stay open for the successor to take over"
        );
        // Never dropped: dropping the pool's live connections would close
        // them.
        std::mem::forget(fleet_pool);
    } else {
        let announced = crate::server::enrollment_pool::broadcast_goodbye(
            fleet_pool.handles(),
            "daemon shutting down",
        )
        .await;
        if announced > 0 {
            info!(
                announced,
                "announced Goodbye on this host's automatic fleet enrollments"
            );
        }
        fleet_pool.shutdown().await;
    }

    // Federated-Remote-Daemon M1: close every upstream server connection and
    // stop the catalog watch now, rather than whenever the last clone of the
    // pool happens to drop (AppState and in-flight control-socket sessions
    // hold clones and may outlive this function in an embedding process).
    // The elevated streams and the lifecycle feeds ride those connections;
    // stop them first.
    watchdog.phase("upstream-shutdown");
    if let Some(relay) = fleet_lifecycle_relay {
        relay.abort();
    }
    upstream.shutdown();
    // Self-Hosted-Fleet M20: its workers ride the pool's connections; stop them
    // first. What they still owe is on disk and paid by the next daemon.
    if let Some(upstream) = shutdown_direct_upstream.take() {
        upstream.shutdown();
    }
    server_pool.shutdown();

    watchdog.phase("background-workers-stop");

    // M14: stop the background credential-sync driver cleanly so its in-flight
    // pass finishes (or is cancelled at the next tick boundary) before the
    // daemon exits.
    if let Some(handle) = vault_sync_handle {
        let passes = handle.shutdown().await;
        debug!(
            passes,
            "background credential sync driver stopped on daemon exit"
        );
    }
    fleet_upstream.uninstall();
    if let Some(handle) = account_limits_sync_handle {
        handle.shutdown().await;
        debug!("account limits sync worker stopped on daemon exit");
    }
    if let Some(handle) = account_limits_handle {
        account_limits_manual_refresh.uninstall();
        let ticks = handle.shutdown().await;
        debug!(
            ticks,
            "account limits refresh scheduler stopped on daemon exit"
        );
    }

    watchdog.phase("recording-upload-flush");
    if let Some(uploader) = shutdown_uploader.take() {
        uploader.flush_all_for_shutdown(Duration::from_secs(5)).await;
    }

    watchdog.phase("otel-flush");
    daemon_telemetry.shutdown().await;

    watchdog.phase("rest-stop");
    if !rest_join_completed {
        rest_handle.abort();
        let _ = rest_handle.await;
    }
    // Unless this daemon execs in place, its sockets stop listening now, with
    // their servers: the duplicates kept for an exec would hold them until the
    // process exits, after the PID file and the instance lock are released,
    // and a hand-over's successor binding the REST port then fails.
    if exec_plan.is_none() {
        super::exec_in_place::release_listeners();
    }

    watchdog.test_stall_if_requested(StallPoint::BeforePidRelease);
    // Release the PID files and then the instance lock, in that order: a
    // hot-upgrade successor proceeds once both are released, even if this
    // process then takes a while to exit (runtime teardown waits for every
    // running `spawn_blocking` task — still under the watchdog).
    watchdog.phase("release-pid-file");
    drop(webui_cleanup);
    drop(legacy_cleanup);
    drop(cleanup);
    drop(instance_lock_guard);
    watchdog.test_stall_if_requested(StallPoint::AfterPidRelease);
    if let Some(plan) = exec_plan {
        // The PID files stayed (they name this pid, which the next image
        // keeps); the instance lock was released above and the next image
        // takes it again. Returns only when neither the new build nor the
        // previous one could be exec'd.
        watchdog.phase("exec");
        let failed = super::exec_in_place::exec_in_place(&pid_file_path, &plan);
        error!(error = %format!("{failed:#}"), "the in-place hand-over failed");
        watchdog.finished();
        return Err(failed);
    }
    watchdog.finished();
    result
}

/// Tells the recording aggregator the daemon is shutting down when dropped:
/// at the end of the shutdown sequence, or when an embedding process drops the
/// daemon's future without running it.
struct AggregatorShutdownOnDrop(ah_server::recorder::RecordingAggregator);

impl Drop for AggregatorShutdownOnDrop {
    fn drop(&mut self) {
        self.0.begin_shutdown();
    }
}

/// The failed-after-commit guard of a hot-upgrade successor (see
/// `handover_failure_guard` in [`run_unified_server`]).
fn mark_handover_failed_after_commit(handover: SuccessorHandover) {
    handover.record(
        HandoverPhase::FailedAfterCommit,
        Some("the successor stopped after commit before publishing its PID file".to_string()),
    );
}

fn daemon_join_result(
    join_res: std::result::Result<Result<()>, tokio::task::JoinError>,
) -> Result<()> {
    match join_res {
        Ok(inner) => inner,
        Err(join_err) if join_err.is_cancelled() => Ok(()),
        Err(join_err) => Err(anyhow::anyhow!(
            "daemon accept-loop task panicked: {join_err}"
        )),
    }
}

fn rest_join_result(
    join_res: std::result::Result<Result<()>, tokio::task::JoinError>,
) -> Result<()> {
    match join_res {
        Ok(Ok(())) => Err(anyhow::anyhow!("daemon REST server exited unexpectedly")),
        Ok(Err(err)) => Err(err.context("daemon REST server exited unexpectedly")),
        Err(join_err) if join_err.is_cancelled() => Err(anyhow::anyhow!(
            "daemon REST server task was cancelled unexpectedly"
        )),
        Err(join_err) => Err(anyhow::anyhow!(
            "daemon REST server task panicked: {join_err}"
        )),
    }
}

fn remove_daemon_pid_file_if_owned(path: &PathBuf, owner_pid: u32, label: &str) {
    // An in-place exec keeps the pid, and with it the PID files, for the next
    // image (`super::exec_in_place`).
    if super::exec_in_place::endpoints_retained() {
        return;
    }
    match read_pid_file_opt(path) {
        Ok(Some(contents)) if contents.pid == owner_pid => {
            if let Err(err) = fs::remove_file(path) {
                if err.kind() != ErrorKind::NotFound {
                    warn!(path = %path.display(), error = %err, "failed to remove {label}");
                }
            }
        }
        Ok(Some(contents)) => {
            debug!(
                path = %path.display(),
                owner_pid,
                current_pid = contents.pid,
                "not removing {label} because it belongs to another daemon"
            );
        }
        Ok(None) => {}
        Err(err) => {
            warn!(
                path = %path.display(),
                owner_pid,
                error = %err,
                "not removing {label} because ownership could not be verified"
            );
        }
    }
}

fn resolve_configured_webui_shim_path(
    override_path: Option<&std::path::Path>,
    pid_file_path: &std::path::Path,
) -> PathBuf {
    if let Some(path) = override_path {
        return path.to_path_buf();
    }
    pid_file_path
        .parent()
        .map(|parent| parent.join("webui.pid"))
        .unwrap_or_else(|| resolve_webui_shim_path(None))
}

fn remove_json_pid_file_if_owned(path: &PathBuf, owner_pid: u32, label: &str) {
    if super::exec_in_place::endpoints_retained() {
        return;
    }
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == ErrorKind::NotFound => return,
        Err(err) => {
            warn!(path = %path.display(), error = %err, "failed to read {label} for cleanup");
            return;
        }
    };

    let current_pid = match serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|value| value.get("pid").and_then(|pid| pid.as_u64()))
        .and_then(|pid| u32::try_from(pid).ok())
    {
        Some(pid) => pid,
        None => {
            warn!(
                path = %path.display(),
                owner_pid,
                "not removing {label} because ownership could not be verified"
            );
            return;
        }
    };

    if current_pid != owner_pid {
        debug!(
            path = %path.display(),
            owner_pid,
            current_pid,
            "not removing {label} because it belongs to another daemon"
        );
        return;
    }

    if let Err(err) = fs::remove_file(path) {
        if err.kind() != ErrorKind::NotFound {
            warn!(path = %path.display(), error = %err, "failed to remove {label}");
        }
    }
}

async fn resolve_operations_worker_orchestrators()
-> std::collections::BTreeMap<String, Arc<dyn ah_cloud_vm::CloudOrchestrator>> {
    match tokio::task::spawn_blocking(resolve_operations_worker_orchestrators_blocking).await {
        Ok(orchestrators) => orchestrators,
        Err(err) => {
            warn!(
                error = %err,
                "M4: orchestrator resolution task failed; operations worker will start with no cloud adapters"
            );
            std::collections::BTreeMap::new()
        }
    }
}

fn resolve_operations_worker_orchestrators_blocking()
-> std::collections::BTreeMap<String, Arc<dyn ah_cloud_vm::CloudOrchestrator>> {
    // Some adapters construct blocking clients during initialization. Resolve
    // them off the async runtime so daemon startup cannot drop blocking runtime
    // resources from a Tokio worker context.
    let mut orchestrators = std::collections::BTreeMap::new();
    for id in crate::agent::cloud_vm_session_launcher::CLOUD_ORCHESTRATOR_IDS {
        match crate::agent::cloud_vm_session_launcher::resolve_cloud_orchestrator(id) {
            Ok(orch) => {
                orchestrators.insert((*id).to_string(), orch);
            }
            Err(err) => {
                debug!(
                    orchestrator = %id,
                    reason = %err,
                    "M4: orchestrator not configured; skipping in operations worker"
                );
            }
        }
    }
    orchestrators
}

/// The configuration the daemon reads its own settings from: the autostart
/// self-heal (`daemon.autostart`), fleet reconciliation
/// (`daemon.accept-remote-tasks`, the `[servers.<name>]` declarations) and the
/// remote-server resolution. The host's configuration
/// ([`crate::config::load_host_config`]), never the configuration of the
/// directory the daemon was started in (`specs/Configuration.md` § "Key
/// scopes": the daemon applies the same host values whatever workspace it
/// serves).
pub(crate) fn daemon_configuration() -> anyhow::Result<crate::config::ConfigResult> {
    crate::config::load_host_config()
}

/// Rewrite a stale login registration in place, once, at daemon start.
///
/// Only when the user actually asked for autostart (`daemon.autostart`), **and**
/// a registration already exists and is stale, **and** that registration names
/// this daemon's own profile. Four deliberate non-actions:
///
/// * It never *creates* a registration. `daemon.autostart = true` with no
///   registration means the user's intent was recorded and the activation
///   failed, or was removed on purpose; writing a login item on the strength of
///   a config key alone would be the product deciding for the user.
/// * It never removes one.
/// * It never touches a registration that belongs to a *different* daemon. See
///   [`autostart_self_heal_targets_this_daemon`] — this is the one non-action
///   that is not merely conservative but load-bearing, because the paths this
///   function writes to are the **real OS user's** by design.
/// * It never fails the daemon. A daemon that refused to serve local work
///   because it could not touch a login item would be trading the floor for a
///   convenience.
fn heal_stale_autostart_registration(config: &crate::config::ConfigResult) {
    if !run_at_startup_configured(&config.resolved_json) {
        return;
    }

    let spec = match crate::daemon::modes::daemon_autostart_spec() {
        Ok(spec) => spec,
        Err(err) => {
            warn!(
                error = %format!("{err:#}"),
                "could not resolve the daemon's login registration; skipping the autostart self-heal"
            );
            return;
        }
    };
    let engine = match ah_core::resident::AutostartEngine::for_current_host(
        ah_core::resident::DAEMON_APP,
    ) {
        Ok(engine) => engine,
        Err(err) => {
            warn!(
                error = %format!("{err:#}"),
                "could not resolve the login-registration paths; skipping the autostart self-heal"
            );
            return;
        }
    };

    let status = engine.status(&spec);
    if !autostart_self_heal_applies(&status) {
        return;
    }
    // The registration exists and is stale — but "stale" only means it differs
    // from what *this* process would write, and this process may not be the
    // daemon it starts. `AutostartEngine::for_current_host` resolved the real OS
    // user's login items on purpose; the spec above captured this process's
    // environment, which an AH-managed `AH_HOME` or an agent sandbox's `$HOME`
    // may have scoped elsewhere. Writing here on a profile mismatch would
    // silently repoint the human's login item at a sandbox profile.
    //
    // A `None` here means the artifact went away between the status probe and
    // now. It is treated as "carries no profile", which fails the check for any
    // daemon that has one — the safe direction for a race.
    let registered_environment = engine.registration_environment().unwrap_or_default();
    if !autostart_self_heal_targets_this_daemon(&registered_environment, &spec.environment) {
        warn!(
            registration = ?status.registration,
            "the login registration on this machine names a different profile than the \
             daemon that is running; leaving it alone. `ah server autostart enable` from \
             the profile that owns it is what rewrites it"
        );
        return;
    }
    match engine.enable(&self_heal_spec(spec)) {
        Ok(outcome) => info!(
            action = outcome.action.as_str(),
            registration = ?outcome.status.registration,
            "rewrote a stale login registration so this machine keeps starting at startup"
        ),
        Err(err) => warn!(
            error = %format!("{err}"),
            "could not rewrite the stale login registration; \
             `ah server autostart enable` will"
        ),
    }
}

/// The registration the daemon-start self-heal writes: `spec`, registered for
/// the next login but **not started now**.
///
/// The process running the heal is itself the serving daemon, so starting the
/// unit beside it would only find the instance lock held and exit — the
/// spurious start `ah server autostart enable` no longer makes beside a running
/// daemon, reached by another path. It matters most on upgrade: every
/// registration an earlier release wrote lacks `--at-startup` and reads stale,
/// so the first daemon to start after the upgrade is the one that rewrites it.
fn self_heal_spec(spec: ah_core::resident::AutostartSpec) -> ah_core::resident::AutostartSpec {
    spec.with_start_now(false)
}

/// The "run at startup" setting (`daemon.autostart`): whether the user asked
/// for the daemon to start at startup.
///
/// Default **false**: a machine that never ran onboarding has not asked for
/// this (Configuration.md §`daemon.autostart`). A non-boolean value is a
/// configuration mistake, and the safe reading of a mistake here is "not
/// asked for".
///
/// One reading for every consumer: the startup service's `--at-startup` gate
/// ([`startup_service_should_exit`]), `ah server autostart status`, and the
/// daemon-start self-heal ([`heal_stale_autostart_registration`]), which only
/// rewrites a registration the user asked for. Split out so the gate is
/// testable without a daemon: the self-heal resolves the *real* user's login
/// items, which no test may touch.
pub(crate) fn run_at_startup_configured(resolved_json: &serde_json::Value) -> bool {
    const AUTOSTART_POINTER: &str = "/daemon/autostart";
    resolved_json
        .pointer(AUTOSTART_POINTER)
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// The startup service's gate (`ah server start --at-startup`, CLI/server.md
/// § `ah server start`; product-owner decision of 2026-11-04): with run at
/// startup off, the service must exit 0 before it takes the instance lock,
/// binds anything or enrolls the machine. Exit 0 is what keeps the supervisor
/// from restarting it: systemd's `Restart=on-failure` and launchd's
/// `KeepAlive` both leave a successful exit alone.
///
/// Returns the message to print when the service should exit, `None` when it
/// should start the daemon. Without `--at-startup` (an on-demand spawn, a
/// hot-upgrade successor) the setting is never consulted.
pub(crate) fn startup_service_should_exit(
    at_startup: bool,
    resolved_json: &serde_json::Value,
) -> Option<&'static str> {
    (at_startup && !run_at_startup_configured(resolved_json)).then_some(
        "run at startup is off (daemon.autostart is not true), so the startup service exits \
         without starting a daemon; any `ah` command starts one on demand, and \
         `ah server autostart enable` turns run at startup on",
    )
}

/// Whether the observed registration is one the daemon-start self-heal may
/// rewrite.
///
/// This is where two of the three deliberate non-actions live, and it is
/// separated from the I/O for exactly that reason — they are rules, and a rule
/// that is only expressed inline in a function no test can call is a rule
/// nothing holds you to.
///
/// * **Never creates.** `registration: None` means there is no login item. A
///   config key alone is not consent to write one.
/// * **Never rewrites a healthy one.** `stale: false` is the idempotent case.
/// * (The third — never fails the daemon — is structural: the caller logs and
///   returns on every error path.)
fn autostart_self_heal_applies(status: &ah_core::resident::AutostartStatus) -> bool {
    status.registration.is_some() && status.stale
}

/// Whether the registration on disk is the one **this** daemon was registered
/// as — the rule that keeps a scoped daemon away from the human's login item.
///
/// The hazard is structural rather than hypothetical.
/// [`ah_core::resident::AutostartPaths::from_env`] resolves the *real* OS user's
/// home out of the passwd database, deliberately looking past `$HOME` so that an
/// agent sandbox cannot file a login item where the desktop session will never
/// read it. `daemon_autostart_spec()` does the opposite: it captures *this
/// process's* identity environment. A daemon running under an AH-managed
/// `AH_HOME` therefore reads the human's registration, finds that it names a
/// different `AH_HOME`, and — with no gate — concludes it is stale and rewrites
/// it to start a daemon against the sandbox profile. `ah server autostart
/// enable` is safe from this by construction: a person running it from a scoped
/// shell is asking for the scoped registration. An unattended self-heal is not
/// asking anybody.
///
/// **The rule: the self-heal is a no-op unless the registration names this
/// daemon's profile.** "Profile" is [`ah_core::resident::DAEMON_PROFILE_ENV`] —
/// every identity variable that names a *location* (the home, the XDG roots, the
/// PID file, the control socket, the database, the REST endpoint). What a
/// self-heal is allowed to change is [`ah_core::resident::AUTOSTART_HEALABLE_ENV`]
/// (`AH_BIN`) and the program path, which is exactly the drift the feature
/// exists for: a new Nix generation moves the binary and its `AH_BIN` while the
/// profile stays put.
///
/// The comparison is normalized in both directions, so "unset" equals "unset"
/// and a registration that lists the same variables in a different order still
/// matches. A backend whose artifact cannot carry an environment at all (the
/// `HKCU\…\Run` key) therefore heals only for a daemon that is itself running
/// with no profile scoping — the only daemon such a registration can be said to
/// name.
fn autostart_self_heal_targets_this_daemon(
    registered_environment: &[(String, String)],
    running_environment: &[(String, String)],
) -> bool {
    ah_core::resident::daemon_profile_environment(registered_environment)
        == ah_core::resident::daemon_profile_environment(running_environment)
}

/// Mark the persisted `running` sessions a previous daemon left behind
/// `interrupted` (a lost execution nobody decided:
/// `specs/Session-Activity-States.md` § A stop or a lost execution does not
/// end a session), before REST is served, except those whose recording under
/// `recordings_dir` still awaits its recorder, those in
/// `live_runner_sessions`, whose runner lives, and the direct sessions other
/// machines registered here, which their origins decide
/// (`ah_server::session_adoption::interrupt_persisted_running_sessions`),
/// logging each one it marks
/// (`specs/Auto-Daemonization.md` § AHR streaming upstream, "Logged events").
/// Returns how many it marked.
/// The start-up reconciliation of the sessions a previous daemon left in the
/// database: a `running` row whose event log says the session ended takes
/// that end, active VM sessions are marked failed, the other running rows
/// are marked interrupted unless their runner lives (`live_runners`) or their
/// recording awaits its recorder (`aggregated_recordings`), and the image
/// artifacts are reconciled. It reads and writes `sessions`, so it needs the
/// schema of this build: a fresh start runs it after its open migrated the
/// database, the new build of an in-place hand-over after its commit.
///
/// FHA-M8 (G1): with peers on the same database (`replica` in `db-claimed`
/// mode) it touches only the sessions this replica owns, after adopting those
/// whose owner's node lease has expired; its own sessions whose lease was
/// still live are judged after the grace, in the background.
async fn reconcile_persisted_sessions_at_startup(
    hub_database: &super::hub_database::HubDatabase,
    replica: &ah_local_db::coordination_mode::ReplicaIdentity,
    live_runners: &LiveRunners,
    aggregated_recordings: Option<&Path>,
) -> Result<StartupSessionReconciliation> {
    let db_url = hub_database.redacted_url();
    let db = hub_database
        .open()
        .await
        .with_context(|| format!("opening daemon DB for session reconciliation at {db_url}"))?;
    // When this reconciliation began: a row started after it is not one a
    // previous daemon left (G7), and no end it writes precedes it.
    let ended_at = Utc::now().to_rfc3339();
    // `None` on a single node, which owns every session.
    let replica_scope = super::replica::claim_reconciliation_scope(db.pool(), replica)
        .await
        .context("scoping the startup reconciliation to this replica's sessions")?;
    let owned_sessions = replica_scope.as_ref().map(|scope| scope.now.clone());
    let replica_owned: Option<HashSet<String>> = replica_scope
        .as_ref()
        .map(|scope| scope.now.union(&scope.after_grace).cloned().collect());
    let (failed_vm_sessions, stopped_sessions, outcome) = {
        let tenant = ah_local_db::TenantContext::default();
        let session_store = ah_local_db::SessionStore::new(db.pool(), &tenant);
        // Undo what an earlier start got wrong before judging again (G7): a
        // row it interrupted with an end before its start, and a row it
        // interrupted although the session's runner or agent lives.
        let reopened = session_store
            .reopen_sessions_interrupted_before_they_started()
            .await
            .context("reopening sessions interrupted before they started")?;
        if !reopened.is_empty() {
            info!(
                ?reopened,
                "reopened sessions an earlier start had interrupted before they started; judging them again"
            );
        }
        let live_runner_sessions = live_runners.sessions();
        let mut revived = Vec::new();
        for row in session_store
            .list_by_status("interrupted")
            .await
            .context("listing interrupted sessions")?
        {
            // A peer's session is not this replica's to revive: its runner
            // and agent are on the peer's host, so the probes below see
            // nothing of them.
            if owned_sessions.as_ref().is_some_and(|owned| !owned.contains(&row.id)) {
                continue;
            }
            if (live_runner_sessions.contains(&row.id)
                || ah_server::session_adoption::agent_process_lives(row.pid_agent, &row.started_at))
                && session_store
                    .revive_interrupted_session(&row.id)
                    .await
                    .context("reviving an interrupted session whose runner or agent lives")?
            {
                revived.push(row.id);
            }
        }
        if !revived.is_empty() {
            info!(
                ?revived,
                "revived interrupted sessions whose runner or agent lives"
            );
        }
        // First, a `running` row whose event log says the session ended (a
        // server stopped between the two writes) takes that end, so the
        // marking below does not make a finished session Dormant
        // (`ah_rest_server::startup_reconciliation`).
        let settled_sessions =
            ah_rest_server::startup_reconciliation::settle_running_sessions_whose_events_ended(
                db.pool(),
                &tenant,
            )
            .await
            .context("settling persisted running sessions whose event logs ended")?;
        if settled_sessions > 0 {
            info!(
                settled_sessions,
                "settled persisted running sessions whose event logs had ended"
            );
        }
        let failed_vm_sessions = session_store
            .mark_active_vm_sessions_failed_among(&ended_at, owned_sessions.as_ref())
            .await
            .context("marking stale persisted VM sessions failed")?;
        // The running sessions this pass must not interrupt: those whose
        // runner lives, and with peers every session outside this replica's
        // scope (a peer's, or this replica's own still within its grace).
        let mut spared = live_runner_sessions;
        if let Some(owned) = owned_sessions.as_ref() {
            spared.extend(
                super::replica::running_sessions_outside(&session_store, owned)
                    .await
                    .context("listing the running sessions other replicas own")?,
            );
        }
        if let Some(scope) = replica_scope.as_ref() {
            let activation_store = std::env::var_os("AH_ACTIVATION_STORE").map(PathBuf::from);
            super::replica::spawn_reconciliation_after_grace(
                hub_database.clone(),
                replica.node_id.clone(),
                scope,
                aggregated_recordings.map(Path::to_path_buf),
                move || {
                    startup_stale_session_reconciliation(None, activation_store.as_deref())
                        .map(|runners| runners.sessions())
                        .unwrap_or_default()
                },
            );
        }
        let interrupted = mark_stale_persisted_running_sessions_interrupted(
            db.pool(),
            &tenant,
            aggregated_recordings,
            &spared,
            &ended_at,
        )
        .await?;
        // With peers, only this replica's sessions are its to report as left
        // running; a peer's are the peer's.
        let mut left_running: Vec<String> = session_store
            .list_by_status("running")
            .await
            .context("listing the sessions the start-up reconciliation left running")?
            .into_iter()
            .map(|row| row.id)
            .filter(|id| replica_owned.as_ref().is_none_or(|owned| owned.contains(id)))
            .collect();
        left_running.sort();
        let stopped_sessions = interrupted.len() as u64;
        (
            failed_vm_sessions,
            stopped_sessions,
            StartupSessionReconciliation {
                left_running,
                interrupted,
                replica_owned,
            },
        )
    };
    reconcile_startup_image_artifacts(&db).await;
    db.close().await;
    if failed_vm_sessions > 0 {
        info!(
            failed_vm_sessions,
            "marked stale persisted VM sessions as failed before publishing daemon REST endpoint"
        );
    }
    if stopped_sessions > 0 {
        info!(
            stopped_sessions,
            "marked stale persisted running sessions as stopped before publishing daemon REST endpoint"
        );
    }
    Ok(outcome)
}

/// What the start-up reconciliation of the persisted sessions decided
/// ([`reconcile_persisted_sessions_at_startup`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StartupSessionReconciliation {
    /// The sessions it left `running`, in id order: those whose runner or
    /// agent lives, whose recording awaits its recorder, direct sessions, and
    /// those started after it began.
    pub(crate) left_running: Vec<String>,
    /// The sessions it interrupted, in id order. Their recordings are marked
    /// as the start's own interruption once the recording aggregator runs
    /// (`RecordingAggregator::mark_sessions_interrupted_by_startup`).
    pub(crate) interrupted: Vec<String>,
    /// FHA-M8 (G1): the sessions this replica owns once it has adopted its
    /// expired peers' ones, including its own still within their grace;
    /// `None` on a single node, which owns every session. The recording
    /// aggregator's own start-up pass is limited to them.
    pub(crate) replica_owned: Option<HashSet<String>>,
}

/// What the start's reconciliation leaves to the recording aggregator and the
/// upstream once both run, before the accept loops start:
/// - the sessions it interrupted are marked in their recordings as the start's
///   own interruption, so a recorder that registers for one later revives it
///   (G7, `RecordingAggregator::mark_sessions_interrupted_by_startup`);
/// - the sessions it left running are owed to the servers now (G1 f1,
///   `DirectUpstream::sessions_owed_at_start`), not only when each recorder
///   registers again, which an idle session does with its next event.
async fn apply_startup_reconciliation(
    sessions: &StartupSessionReconciliation,
    aggregator: Option<&ah_server::recorder::RecordingAggregator>,
    upstream: Option<&ah_server::direct_upstream::DirectUpstream>,
) {
    if let Some(aggregator) = aggregator {
        if !sessions.interrupted.is_empty() {
            aggregator.mark_sessions_interrupted_by_startup(&sessions.interrupted).await;
        }
    }
    if let Some(upstream) = upstream {
        upstream.sessions_owed_at_start(&sessions.left_running);
    }
}

async fn mark_stale_persisted_running_sessions_interrupted(
    pool: &ah_local_db::AnyPool,
    tenant: &ah_local_db::TenantContext,
    recordings_dir: Option<&Path>,
    live_runner_sessions: &HashSet<String>,
    ended_at: &str,
) -> Result<Vec<String>> {
    let stopped = ah_server::session_adoption::interrupt_persisted_running_sessions(
        pool,
        tenant,
        recordings_dir,
        live_runner_sessions,
        ended_at,
    )
    .await
    .context("marking stale persisted running sessions interrupted")?;
    for session_id in &stopped {
        info!(
            event = "daemon_startup_session_marked_stale",
            session_id = %session_id,
            pass = "persisted_rows",
            reason = "persisted running when this daemon started",
            "marked a stale persisted session interrupted"
        );
    }
    Ok(stopped)
}

#[cfg(test)]
mod reconciliation_logging_tests;

#[cfg(test)]
mod startup_reconciliation_upstream_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// FHA-M4 (ra-cli-start's review): a daemon started without its REST
    /// server, with the hub selector set to something it cannot use, stops
    /// the start: it does not come up on SQLite, makes no `daemon.sqlite`, and
    /// leaves the hub's queue-location marker as it was.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::serial(env)]
    async fn a_hub_selector_it_cannot_use_stops_a_start_without_rest() {
        let dir = tempfile::tempdir().expect("state directory");
        let database = dir.path().join("daemon.sqlite");
        ah_notification_routing::queue_location::write_postgres(&database, "hub-test")
            .expect("the hub's marker");
        let marker = ah_notification_routing::queue_location::marker_path(&database);
        let before = std::fs::read(&marker).expect("read the marker");
        let saved: Vec<(&str, Option<String>)> = ["AH_DAEMON_DB_PATH", "AH_HUB_POSTGRES_URL"]
            .into_iter()
            .map(|name| (name, std::env::var(name).ok()))
            .collect();
        // SAFETY: `serial(env)`, and nextest runs each test in its own process.
        unsafe {
            std::env::set_var("AH_DAEMON_DB_PATH", &database);
            std::env::set_var("AH_HUB_POSTGRES_URL", "not a url");
        }
        let serve = crate::daemon::ServeArgs {
            idle_timeout: Some(60),
            daemon_child: false,
            pid_file: Some(dir.path().join("daemon.pid")),
            control_sock: Some(dir.path().join("control.sock")),
            rest_host: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            rest_port: None,
            no_rest: true,
            webui_pid_file: None,
            acp_sock: None,
            no_acp: true,
            task_manager_sock: Some(dir.path().join("task-manager.sock")),
            no_recording: false,
            recordings_dir: Some(dir.path().join("recordings")),
            remote_server: None,
            target_tokens_per_sec: None,
            upgrade_from: None,
        };
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), serve.run()).await;
        for (name, value) in saved {
            // SAFETY: as above.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
        assert!(
            matches!(outcome, Ok(Err(_))),
            "the start was not stopped: {outcome:?}"
        );
        assert!(!database.exists(), "the start made {}", database.display());
        assert_eq!(
            std::fs::read(&marker).expect("the marker is still there"),
            before,
            "the start rewrote the marker"
        );
    }

    #[test]
    fn the_hub_selection_is_the_writers_predicate_and_must_be_usable() {
        let path = Path::new("/state/daemon.sqlite");
        let with = |value: &'static str| {
            move |name: &str| {
                (name == ah_domain_types::hub_mode::HUB_POSTGRES_URL_ENV).then(|| value.to_string())
            }
        };
        assert!(!selected_postgres_hub(|_| None, path).expect("unset"));
        assert!(selected_postgres_hub(with("postgresql:///hub"), path).expect("a URL"));
        for unusable in ["", "not a url"] {
            assert!(
                selected_postgres_hub(with(unusable), path).is_err(),
                "{unusable:?}"
            );
        }
    }

    fn assert_send<T: Send>(_: T) {}

    /// A daemon must not unlink a socket another process still serves: the
    /// newcomer would take every client that connects afterwards from the
    /// daemon that is serving them (a daemon started under another `AH_HOME`
    /// took a host's per-user task-manager socket this way). Fails if a live
    /// socket is unlinked, or if a refusal leaves the serving listener
    /// unreachable. A socket whose listener is gone is still cleaned up, and a
    /// hot-upgrade successor (`refuse_live` false) still takes its
    /// predecessor's path.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_starting_daemon_refuses_to_unlink_a_socket_another_process_serves() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("task-manager.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind");

        let refusal = remove_stale_socket_file(&path, true)
            .await
            .expect_err("a socket another process serves is refused");
        let refusal = format!("{refusal:#}");
        assert!(
            refusal.contains(&path.display().to_string()),
            "names the socket: {refusal}"
        );
        assert!(
            refusal.contains(&format!("pid {}", std::process::id())),
            "names the process serving it: {refusal}"
        );
        assert!(path.exists(), "the live socket is left in place");
        std::os::unix::net::UnixStream::connect(&path)
            .expect("the serving listener is still reachable after the refusal");

        // The user's own daemon and a hot-upgrade successor take the path.
        remove_stale_socket_file(&path, false).await.expect("taken over");
        assert!(!path.exists(), "unlinked when not refusing");
        drop(listener);

        // A path whose listener is gone is stale, whoever asks.
        let stale = std::os::unix::net::UnixListener::bind(&path).expect("bind again");
        drop(stale);
        assert!(path.exists(), "dropping a listener leaves its path behind");
        assert_eq!(socket_occupant(&path).await, SocketOccupant::Stale);
        remove_stale_socket_file(&path, true)
            .await
            .expect("a stale socket is not refused");
        assert!(!path.exists(), "the stale socket is unlinked");

        // Nothing there, or a regular file where the socket goes.
        remove_stale_socket_file(&path, true).await.expect("a missing path is fine");
        std::fs::write(&path, b"").expect("write a file");
        assert_eq!(socket_occupant(&path).await, SocketOccupant::Stale);
        remove_stale_socket_file(&path, true)
            .await
            .expect("a non-socket is not refused");
        assert!(!path.exists(), "the stray file is removed");
    }

    /// A dev-mode worktree's daemon has its own task-manager socket, so it
    /// refuses a live one at its path rather than unlink it, as an `AH_HOME`
    /// daemon does. The user's own daemon (no root, no suffix: a `release`
    /// build in a dev shell has none) still reclaims its default paths.
    #[test]
    fn a_dev_mode_worktree_daemon_has_its_own_state_root() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| std::ffi::OsString::from(value))
            }
        };
        let suffix = || Some("agent-harbor-0123abcd".to_string());
        let no_suffix = || None;

        assert!(has_own_state_root(env(&[]), suffix), "a dev-mode worktree");
        assert!(
            !has_own_state_root(env(&[]), no_suffix),
            "the user's own daemon"
        );
        assert!(has_own_state_root(env(&[("AH_HOME", "/tmp/h")]), no_suffix));
        assert!(has_own_state_root(
            env(&[("AH_SOCKET_DIR", "/tmp/s")]),
            no_suffix
        ));
        assert!(
            !has_own_state_root(env(&[("AH_HOME", ""), ("AH_SOCKET_DIR", "")]), no_suffix),
            "an empty variable is no root"
        );
    }

    #[test]
    fn only_the_primary_daemon_holds_the_machine_reverse_stream() {
        let default = Path::new("/run/user/1000/agent-harbor/acp.sock");
        // The primary: the default ACP socket, in an environment that isolates nothing.
        assert!(holds_reverse_stream(Some(default), default, false));
        // A secondary daemon on its own socket, with or without isolation.
        let custom = Path::new("/home/u/ws/acp.sock");
        assert!(!holds_reverse_stream(Some(custom), default, false));
        assert!(!holds_reverse_stream(Some(custom), default, true));
        // A daemon on the default socket but in an isolated state root, and one with no socket.
        assert!(!holds_reverse_stream(Some(default), default, true));
        assert!(!holds_reverse_stream(None, default, false));
    }

    /// What a registration names of this daemon (Fleet-Observability.md D6):
    /// the version `ah --version` prints, and an instance that is `primary`
    /// only for the daemon holding the reverse stream. A secondary daemon (a
    /// custom `--acp-uds`) never claims to be the primary one.
    #[test]
    fn a_registration_names_this_daemon_and_only_the_primary_claims_primary() {
        let primary = registered_daemon(true);
        assert_eq!(
            primary.version.as_deref(),
            Some(ah_rest_api_contract::daemon_version(&crate::version::version_string()).as_str())
        );
        assert!(primary.validate().is_ok(), "{primary:?}");
        let secondary = registered_daemon(false);
        assert_ne!(
            secondary.instance.as_deref(),
            Some(ah_rest_api_contract::DAEMON_INSTANCE_PRIMARY),
            "{secondary:?}"
        );
        assert!(secondary.instance.is_some(), "{secondary:?}");
        // The primary daemon names itself primary unless a dev shell gave it a
        // worktree suffix, which then names it.
        let expected = ah_domain_types::workspace::get_worktree_suffix().map_or_else(
            || ah_rest_api_contract::DAEMON_INSTANCE_PRIMARY.to_string(),
            |suffix| ah_rest_api_contract::daemon_instance(Some(&suffix), true),
        );
        assert_eq!(primary.instance.as_deref(), Some(expected.as_str()));
    }

    fn create_test_log(test_name: &str) -> PathBuf {
        let dir = std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("target")
            .join("test-logs")
            .join("daemon-runtime");
        std::fs::create_dir_all(&dir).expect("create daemon runtime test log dir");
        let path = dir.join(format!("{test_name}-{}.log", std::process::id()));
        std::fs::write(&path, format!("test={test_name}\n"))
            .expect("write daemon runtime test log");
        path
    }

    /// RAII guard that sets/removes `AH_SANDBOX_VM_ORCHESTRATOR` for one test
    /// and restores the prior value on drop, so the process-global env does not
    /// leak between cases.
    struct SandboxOrchestratorEnvGuard {
        previous: Option<std::ffi::OsString>,
    }

    impl SandboxOrchestratorEnvGuard {
        fn set(value: Option<&str>) -> Self {
            let previous = std::env::var_os(SANDBOX_VM_ORCHESTRATOR_ENV);
            unsafe {
                match value {
                    Some(v) => std::env::set_var(SANDBOX_VM_ORCHESTRATOR_ENV, v),
                    None => std::env::remove_var(SANDBOX_VM_ORCHESTRATOR_ENV),
                }
            }
            Self { previous }
        }
    }

    impl Drop for SandboxOrchestratorEnvGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(v) => std::env::set_var(SANDBOX_VM_ORCHESTRATOR_ENV, v),
                    None => std::env::remove_var(SANDBOX_VM_ORCHESTRATOR_ENV),
                }
            }
        }
    }

    /// The sandbox VM backend selection signal is opt-in and defaults to QEMU.
    ///
    /// `AH_SANDBOX_VM_ORCHESTRATOR=gosti` (case-insensitive) is the ONLY value
    /// that flips the production sandbox launcher onto the gosti `vm-harness`
    /// binding; unset, `qemu`, and `auto` all preserve the historical
    /// `QemuKvmOrchestrator`, so hosts without libvirt/cloud-init are
    /// unaffected. An unrelated value is treated as "not gosti".
    #[test]
    #[serial_test::serial(env, sandbox_vm_orchestrator_env)]
    fn sandbox_vm_orchestrator_selects_gosti_only_on_explicit_opt_in() {
        let _env = crate::test_env::EnvSnapshot::take();
        for (value, expected) in [
            (Some("gosti"), true),
            (Some("GOSTI"), true),
            (Some("  gosti  "), true),
            (None, false),
            (Some(""), false),
            (Some("qemu"), false),
            (Some("auto"), false),
            (Some("tart"), false),
        ] {
            let _guard = SandboxOrchestratorEnvGuard::set(value);
            assert_eq!(
                sandbox_vm_orchestrator_is_gosti(),
                expected,
                "AH_SANDBOX_VM_ORCHESTRATOR={value:?} must resolve gosti-selection to {expected}"
            );
        }
    }

    /// The daemon-start self-heal rewrites a stale registration without
    /// starting it: the daemon running the heal is the one serving, so a start
    /// would put a second daemon beside it (review of autostart-knob, item 2).
    #[test]
    #[serial_test::parallel(env)]
    fn the_self_heal_registers_without_starting_the_unit() {
        let log = create_test_log("the_self_heal_registers_without_starting_the_unit");
        let spec = ah_core::resident::AutostartSpec::new(
            ah_core::resident::DAEMON_APP,
            "/opt/agent-harbor/bin/ah",
        );
        assert!(
            spec.start_now,
            "the default spec starts; log={}",
            log.display()
        );
        let healed = self_heal_spec(spec.clone());
        assert!(
            !healed.start_now,
            "the self-heal must not start the unit beside itself; log={}",
            log.display()
        );
        assert_eq!(
            healed.with_start_now(true),
            spec,
            "nothing else about the registration changes; log={}",
            log.display()
        );
    }

    /// The startup service's gate: only `--at-startup` consults the setting,
    /// and only a boolean `true` lets the service start a daemon. Every other
    /// reading (absent, `false`, the string `"true"`) exits.
    #[test]
    #[serial_test::parallel(env)]
    fn startup_service_exits_unless_run_at_startup_is_true() {
        let log = create_test_log("startup_service_exits_unless_run_at_startup_is_true");
        let hint = format!("log={}", log.display());
        for (at_startup, document, exits) in [
            (true, serde_json::json!({}), true),
            (
                true,
                serde_json::json!({ "daemon": { "autostart": false } }),
                true,
            ),
            (
                true,
                serde_json::json!({ "daemon": { "autostart": "true" } }),
                true,
            ),
            (
                true,
                serde_json::json!({ "daemon": { "autostart": true } }),
                false,
            ),
            // An on-demand spawn never reads the setting.
            (
                false,
                serde_json::json!({ "daemon": { "autostart": false } }),
                false,
            ),
            (false, serde_json::json!({}), false),
        ] {
            let message = startup_service_should_exit(at_startup, &document);
            assert_eq!(
                message.is_some(),
                exits,
                "at_startup={at_startup} document={document}; {hint}"
            );
            if let Some(message) = message {
                assert!(
                    message.contains("run at startup is off"),
                    "{message}; {hint}"
                );
            }
        }
    }

    /// The daemon-start self-heal acts on exactly one situation, and its three
    /// deliberate non-actions are rules rather than accidents.
    ///
    /// Auto-Daemonization.md §_Resident modes_ puts the self-healing rewrite on
    /// "the next `enable` **or daemon start**", which is why the daemon has this
    /// path at all. The gate is what keeps it from becoming something else: a
    /// daemon that wrote a login item because a config key said so would be
    /// activating a resident mode on the user's behalf, which is precisely what
    /// Packaging.md §_Installed Services vs. Activated Modes_ forbids of an
    /// installer and what the onboarding checkbox exists to obtain.
    #[test]
    #[serial_test::parallel(env)]
    fn autostart_self_heal_acts_only_on_an_existing_stale_registration() {
        let log =
            create_test_log("autostart_self_heal_acts_only_on_an_existing_stale_registration");
        let hint = format!("log={}", log.display());

        // ---- The intent gate -------------------------------------------
        for (document, expected, why) in [
            (serde_json::json!({}), false, "an absent key is not consent"),
            (
                serde_json::json!({ "daemon": {} }),
                false,
                "a daemon table without the key is not consent",
            ),
            (
                serde_json::json!({ "daemon": { "autostart": false } }),
                false,
                "off means off",
            ),
            (
                serde_json::json!({ "daemon": { "autostart": "true" } }),
                false,
                "a stringly-typed value is a configuration mistake, not a yes",
            ),
            (
                serde_json::json!({ "daemon": { "autostart": true } }),
                true,
                "the recorded intent is what turns the self-heal on",
            ),
        ] {
            assert_eq!(
                run_at_startup_configured(&document),
                expected,
                "{why}; document={document}; {hint}"
            );
        }

        // ---- The registration gate -------------------------------------
        let status = |registration: Option<&str>, stale: bool| ah_core::resident::AutostartStatus {
            platform: ah_core::resident::AutostartPlatform::Linux,
            state: ah_core::resident::AutostartState::Enabled,
            registration: registration.map(str::to_owned),
            program: Some(PathBuf::from("/opt/agent-harbor/bin/ah")),
            stale,
            start_scope: None,
            linger: None,
            notes: Vec::new(),
            reason: None,
            managed_by: None,
            last_run: None,
        };
        assert!(
            !autostart_self_heal_applies(&status(None, false)),
            "never creates: no registration and nothing stale; {hint}"
        );
        assert!(
            !autostart_self_heal_applies(&status(None, true)),
            "never creates: a config key alone is not consent to write a login item, \
             even when the daemon would otherwise consider itself stale; {hint}"
        );
        assert!(
            !autostart_self_heal_applies(&status(Some("/x/agent-harbor-daemon.service"), false)),
            "never rewrites a healthy registration: enabling twice is a no-op; {hint}"
        );
        assert!(
            autostart_self_heal_applies(&status(Some("/x/agent-harbor-daemon.service"), true)),
            "the one case it does act on: an existing registration that went stale; {hint}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn webui_shim_defaults_next_to_configured_pid_file() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let pid_file = dir.path().join("isolated-ah-home").join("daemon.pid");
        let explicit = dir.path().join("explicit-webui.pid");

        assert_eq!(
            resolve_configured_webui_shim_path(None, &pid_file),
            pid_file.parent().expect("pid parent").join("webui.pid")
        );
        assert_eq!(
            resolve_configured_webui_shim_path(Some(&explicit), &pid_file),
            explicit
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unified_server_future_remains_send() {
        let log = create_test_log("unified-server-future-remains-send");
        let dir = tempfile::tempdir().expect("tmpdir");
        let config = UnifiedServerConfig {
            pid_file_path: dir.path().join("server.pid"),
            startup_service: false,
            control_sock_path: dir.path().join("daemon.sock"),
            acp_sock_path: None,
            task_manager_sock_path: None,
            rest_host: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            rest_port_pref: Some(0),
            no_rest: false,
            rest_tls_dir: None,
            rest_allow_plain_http: false,
            webui_pid_file: None,
            recordings_dir: None,
            remote_server: None,
            target_tokens_per_sec: 0.0,
            manager_forks: Default::default(),
            idle_shutdown: crate::daemon::idle::IdleShutdownPolicy::PerUserDaemon {
                timeout_override_secs: Some(30),
            },
            upgrade_from: None,
            svid_issuer: None,
            executor_presence: None,
            host_registry: None,
            executor_session_router: None,
            token_signing_key: None,
            recording_upload_tokens: None,
            account_limits_scheduler: false,
            llm_proxy: None,
            fleet_server_leaf: Default::default(),
            pid_file_written: None,
            exec_in_place: false,
            metrics_listen: None,
        };

        assert_send(run_unified_server(config));
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .and_then(|mut file| std::io::Write::write_all(&mut file, b"future_send=true\n"))
            .expect("record Send assertion in daemon runtime test log");
    }

    fn different_pid(pid: u32) -> u32 {
        let next = pid.wrapping_add(1);
        if next == 0 { 1 } else { next }
    }

    fn pid_file_for(path: PathBuf, pid: u32) -> DaemonPidFile {
        DaemonPidFile {
            pid,
            version: "test".to_string(),
            started_at: "2026-06-24T00:00:00Z".to_string(),
            control_sock: path.with_extension("sock"),
            rest: Some(RestEndpoint {
                host: "127.0.0.1".to_string(),
                port: 3001,
            }),
            ..Default::default()
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rest_join_result_treats_clean_rest_exit_as_fatal() {
        let log = create_test_log("rest-join-result-treats-clean-rest-exit-as-fatal");
        let handle = tokio::spawn(async { Ok::<(), anyhow::Error>(()) });

        let err = rest_join_result(handle.await).expect_err("clean REST exit should fail");

        assert!(
            err.to_string().contains("daemon REST server exited unexpectedly"),
            "unexpected error: {err:#}; log={}",
            log.display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn executor_presence_tick_loop_reaps_stale_executor() {
        let log = create_test_log("executor-presence-tick-loop-reaps-stale-executor");
        let presence = Arc::new(
            ah_rest_server::executor_presence::ExecutorPresenceRegistry::new(
                ah_rest_server::executor_presence::PresenceConfig::tight_for_tests(),
            ),
        );
        presence.register("executor-stale", "vm-stale", Instant::now()).await;

        let handle = spawn_executor_presence_tick_loop(presence.clone(), Duration::from_millis(25));
        let wait = async {
            loop {
                if matches!(
                    presence.snapshot("executor-stale").await.map(|row| row.state.presence),
                    Some(ah_rest_server::executor_presence::ExecutorPresence::Reaped)
                ) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        };

        tokio::time::timeout(Duration::from_secs(3), wait).await.unwrap_or_else(|_| {
            handle.abort();
            panic!(
                "presence tick loop did not reap stale executor; log={}",
                log.display()
            )
        });
        handle.abort();
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rest_join_result_preserves_rest_server_error() {
        let log = create_test_log("rest-join-result-preserves-rest-server-error");
        let handle = tokio::spawn(async {
            Err::<(), anyhow::Error>(anyhow::anyhow!("listener accept failed"))
        });

        let err = rest_join_result(handle.await).expect_err("REST server error should fail");
        let rendered = format!("{err:#}");

        assert!(
            rendered.contains("daemon REST server exited unexpectedly"),
            "missing daemon context in {rendered}; log={}",
            log.display()
        );
        assert!(
            rendered.contains("listener accept failed"),
            "missing original REST error in {rendered}; log={}",
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn daemon_pid_cleanup_preserves_successor_pid_file() {
        let log = create_test_log("daemon-pid-cleanup-preserves-successor-pid-file");
        let dir = tempfile::tempdir().expect("tmpdir");
        let path = dir.path().join("server.pid");
        let owner_pid = std::process::id();
        let successor_pid = different_pid(owner_pid);

        let successor = pid_file_for(path.clone(), successor_pid);
        write_pid_file_atomic(&path, &successor).expect("write successor pid file");

        remove_daemon_pid_file_if_owned(&path, owner_pid, "PID file");

        let parsed = crate::daemon::read_pid_file(&path).expect("successor pid file should remain");
        assert_eq!(
            parsed.pid,
            successor_pid,
            "cleanup for pid {owner_pid} must not remove successor pid file; log={}",
            log.display()
        );

        remove_daemon_pid_file_if_owned(&path, successor_pid, "PID file");
        assert!(
            !path.exists(),
            "cleanup for owning pid should remove pid file; log={}",
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn webui_pid_cleanup_preserves_successor_shim() {
        let log = create_test_log("webui-pid-cleanup-preserves-successor-shim");
        let dir = tempfile::tempdir().expect("tmpdir");
        let path = dir.path().join("webui.pid");
        let owner_pid = std::process::id();
        let successor_pid = different_pid(owner_pid);

        std::fs::write(
            &path,
            serde_json::json!({
                "pid": successor_pid,
                "host": "127.0.0.1",
                "port": 3001,
                "started_at": "2026-06-24T00:00:00Z"
            })
            .to_string(),
        )
        .expect("write successor webui shim");

        remove_json_pid_file_if_owned(&path, owner_pid, "webui.pid shim");
        assert!(
            path.exists(),
            "cleanup for pid {owner_pid} must not remove successor webui shim; log={}",
            log.display()
        );

        remove_json_pid_file_if_owned(&path, successor_pid, "webui.pid shim");
        assert!(
            !path.exists(),
            "cleanup for owning pid should remove webui shim; log={}",
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn resolve_daemon_remote_server_activates_when_configured_and_logged_in() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let config_dir = dir.path().join("config");
        let credentials_dir = config_dir.join("credentials");
        std::fs::create_dir_all(&credentials_dir).expect("create credentials dir");
        let user_config_path = config_dir.join("config.toml");
        // A stand-in on loopback: under a test run the CLI refuses a server off
        // this host (Self-Hosted-Fleet.md §"Under a test run").
        std::fs::write(
            &user_config_path,
            "[servers.hub]\nurl = \"https://127.0.0.1:39030\"\nauth_mode = \"oauth2\"\n",
        )
        .expect("write user config");

        let mut cfg = crate::config::load_config_in_workspace(None, None, None, &[], None)
            .expect("load config in workspace");
        cfg.config.startup.remote_server = None;
        cfg.config.network.service_base_url = None;
        cfg.resolved_json = serde_json::json!({ "credentials": { "storage-path": credentials_dir.to_string_lossy() } });
        cfg.paths.user = user_config_path;

        // 1. Configured server, NOT logged in -> returns (None, None) when explicit is None.
        let (url, access) = resolve_daemon_remote_server(None, Some(&cfg));
        assert!(
            url.is_none() && access.is_none(),
            "without a logged-in session, auto-spawned daemon must not enable remote uploader"
        );

        // 2. Store a logged-in session for the configured server -> activates automatically!
        let mut store = crate::login::session::SessionStore::default();
        store.upsert(crate::login::session::SessionEntry {
            server: "https://127.0.0.1:39030".to_string(),
            access_token: "jwt-access".to_string(),
            refresh_token: "jwt-refresh".to_string(),
            access_token_expires_at: Some(chrono::Utc::now().timestamp() + 3600),
            device_name: Some("test-host".to_string()),
            kind: Some(crate::login::session::SessionKind::Platform),
        });
        store
            .save(&crate::login::session::SessionStore::path_in(
                &credentials_dir,
            ))
            .expect("save session store");

        let (url, access) = resolve_daemon_remote_server(None, Some(&cfg));
        assert_eq!(url.as_deref(), Some("https://127.0.0.1:39030"));
        let access = access.expect("authenticated ServerAccess should be returned");
        assert!(
            access.renewal.is_some(),
            "logged-in session renewal should be wired for session persistence"
        );
    }
}

/// Row 6 of FHA-M4's `daemon.sqlite` table: the local resource reconciler
/// reads the host's own intent ledger in every mode.
#[cfg(test)]
mod resource_reconciler_tests {
    use super::*;
    use std::path::Path;

    /// The REST writers' ledger and the reconciler's are one path, and it is
    /// the file the daemon keys (`opened_daemon_database`), so its installed
    /// key opens it.
    #[test]
    #[serial_test::serial(env)]
    fn the_host_ledger_path_is_the_daemons_keyed_file() {
        let dir = tempfile::tempdir().expect("state directory");
        let file = dir.path().join("daemon.sqlite");
        // SAFETY: serial(env); nextest runs each test in its own process.
        unsafe { std::env::set_var("AH_DAEMON_DB_PATH", &file) };
        let ledger = host_resource_ledger_path().expect("resolved");
        assert_eq!(ledger, file);
        assert_eq!(ledger, opened_daemon_database());
        unsafe { std::env::remove_var("AH_DAEMON_DB_PATH") };
    }

    /// On a PostgreSQL hub the reconciler's ledger is the host's file, where
    /// the snapshot service and the resume machinery write the intents; only
    /// its cleanup candidates go to the hub's database. A SQLite host keeps
    /// both in its file.
    #[test]
    fn the_reconcilers_ledger_is_the_hosts_file_in_every_mode() {
        let file = Path::new("/state/daemon.sqlite");
        let hub = super::super::hub_database::HubDatabase::SingleOwnerPostgres {
            url: "postgres://hub.invalid/ah".to_string(),
        };
        let (ledger, notifications) = reconciler_databases(&hub, file);
        assert_eq!(ledger.url(), "sqlite:/state/daemon.sqlite");
        assert_eq!(notifications, "postgres://hub.invalid/ah");
        let host = super::super::hub_database::HubDatabase::Sqlite {
            path: file.to_path_buf(),
        };
        let (ledger, notifications) = reconciler_databases(&host, file);
        assert_eq!(ledger.url(), "sqlite:/state/daemon.sqlite");
        assert_eq!(notifications, "sqlite:/state/daemon.sqlite");
    }

    /// The cleanup candidates' router opens a PostgreSQL hub's notification
    /// store in its database, and never a SQLite file named after the URL.
    #[tokio::test]
    async fn the_cleanup_router_opens_a_hubs_notification_store_in_postgres() {
        let url = crate::daemon::queue_writer::test_support::postgres_hub_with_session(
            "ses-row6", "running",
        )
        .await;
        let router = ah_fs_snapshots::cleanup::open_local_notification_router(&url).await;
        assert!(
            router.is_ok(),
            "the hub's store did not open: {:?}",
            router.err()
        );
    }
}
