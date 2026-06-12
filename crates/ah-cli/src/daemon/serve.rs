// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah daemon serve` — the unified daemon's serve loop. Binds the
//! control socket, REST listener, optional ACP UDS, and recording
//! aggregator's task-manager UDS; writes the PID file once every
//! advertised endpoint is bound; then races the accept loop against
//! SIGTERM / SIGINT for graceful shutdown.

#[cfg(unix)]
use std::collections::BTreeMap;
use std::fs;
#[cfg(unix)]
use std::io::ErrorKind;
use std::net::IpAddr;
#[cfg(unix)]
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use anyhow::Context;
use anyhow::{Result, bail};
#[cfg(unix)]
use chrono::Utc;
use clap::Args;
#[cfg(unix)]
use tracing::{info, warn};

#[cfg(unix)]
use super::upgrade::{
    request_upgrade_drain, should_fail_upgrade_before_drain, signal_readiness_if_requested,
    validate_upgrade_before_drain,
};
#[cfg(unix)]
use super::{
    DaemonPidFile, RestEndpoint, absolutize, default_webui_pid_shim_path, is_pid_alive,
    read_pid_file_opt, resolve_control_socket_path, resolve_pid_file_path, write_pid_file_atomic,
    write_webui_pid_shim,
};

/// Default REST port. Mirrors the convention webui used historically.
#[cfg(unix)]
const DEFAULT_REST_PORT: u16 = 3001;
/// Maximum number of sequential ports to try before giving up.
#[cfg(unix)]
const MAX_REST_PORT_ATTEMPTS: u16 = 100;

/// Arguments for `ah daemon serve`.
#[derive(Args, Debug, Clone)]
pub struct ServeArgs {
    /// Idle shutdown timer in seconds. The daemon exits after this many
    /// seconds without any activity on the control socket.
    #[arg(long, default_value = "86400")]
    pub idle_timeout: u64,

    /// Internal: marks the process as a detached daemon child spawned by
    /// the auto-daemonize path. Currently a placeholder; M3 wires the
    /// auto-spawn integration.
    #[arg(long, hide = true)]
    pub daemon_child: bool,

    /// Override the PID file path (test/dev helper). When unset, the
    /// platform-specific default from `ah_daemon::paths` is used.
    #[arg(long, hide = true)]
    pub pid_file: Option<PathBuf>,

    /// Override the control socket path (test/dev helper). When unset,
    /// the platform-specific default is used.
    #[arg(long, hide = true)]
    pub control_sock: Option<PathBuf>,

    /// REST host. Honors `AH_REST_HOST` env var; defaults to `127.0.0.1`.
    #[arg(long, default_value = "127.0.0.1")]
    pub rest_host: IpAddr,

    /// REST port. Honors `AH_REST_PORT` env var; when unset and not
    /// overridden, allocates the first free port starting at 3001.
    #[arg(long)]
    pub rest_port: Option<u16>,

    /// Disable the REST server. The daemon still binds the control
    /// socket; the legacy `webui.pid` shim is NOT written when this is
    /// set. Useful for daemon-only test configurations.
    #[arg(long, hide = true)]
    pub no_rest: bool,

    /// Override the legacy `webui.pid` shim path (test/dev helper).
    /// When unset, `AH_WEBUI_PID_FILE`/`AH_HOME`/platform defaults
    /// apply.
    #[arg(long, hide = true)]
    pub webui_pid_file: Option<PathBuf>,

    /// Override the ACP UDS path (test/dev helper). When unset, the
    /// `ah_acp_bridge::default_uds_path()` value is used.
    #[arg(long, hide = true)]
    pub acp_sock: Option<PathBuf>,

    /// Disable the ACP UDS listener. When set the daemon does not bind
    /// `acp_sock` and the PID file's `acp_sock` field is left unset.
    #[arg(long, hide = true)]
    pub no_acp: bool,

    /// Override the recording aggregator's task-manager UDS path
    /// (test/dev helper). When unset, `task_manager_socket_path()` from
    /// `ah_core::task_manager_wire` is used.
    #[arg(long, hide = true)]
    pub task_manager_sock: Option<PathBuf>,

    /// Internal/test helper for daemon hot upgrades. When set, a live
    /// daemon recorded in this PID file is asked to drain via SIGTERM and
    /// this process takes over the same advertised sockets after it exits.
    #[arg(long, hide = true)]
    pub upgrade_from: Option<PathBuf>,

    /// Disable the recording aggregator's task-manager UDS listener.
    /// When set the daemon does not bind `task_manager_sock` and the PID
    /// file's `task_manager_sock` field is left unset. The shared
    /// `RecordingAggregator` is not constructed.
    #[arg(long, hide = true)]
    pub no_recording: bool,

    /// Override the recordings root directory (test/dev helper).
    /// Each session gets a `{recordings_dir}/{session_id}/events.ahr`
    /// file. When unset, `${data_dir}/agent-harbor/recordings/` is used.
    #[arg(long, hide = true)]
    pub recordings_dir: Option<PathBuf>,

    /// Upstream URL the ACP bridge forwards to. WebSocket URLs (`ws://`,
    /// `wss://`) and REST base URLs (`http://`, `https://`) are
    /// supported. When unset the daemon falls back to an inline ACP
    /// gateway equivalent to `--daemonize=never`.
    #[arg(long = "remote-server")]
    pub remote_server: Option<String>,

    /// Target tokens-per-second value reported in the M8 tray feed.
    /// Honors `AH_TARGET_TOKENS_PER_SEC` env var; defaults to 0.
    #[arg(long = "target-tokens-per-sec")]
    pub target_tokens_per_sec: Option<f64>,
}

impl ServeArgs {
    pub async fn run(self) -> Result<()> {
        run_serve(self).await
    }
}

#[cfg(not(unix))]
async fn run_serve(args: ServeArgs) -> Result<()> {
    let _ = args;
    bail!("ah daemon serve is not yet supported on this platform");
}

#[cfg(unix)]
async fn run_serve(args: ServeArgs) -> Result<()> {
    // Install signal handlers FIRST, before any other work. The B5
    // `sigterm_triggers_graceful_shutdown` integration test sends
    // SIGTERM to the test process within ~40 ms of spawning the
    // daemon — which can land before slow startup steps (e.g. the
    // `LocalTaskManager` build) finish. Without an installed handler
    // the kernel default action is process termination, killing the
    // test runner. Registering `tokio::signal::Signal` here ensures
    // the daemon catches SIGTERM/SIGINT throughout startup, not just
    // once it reaches the accept loop.
    use tokio::signal::unix::{SignalKind, signal};
    let mut sigterm = signal(SignalKind::terminate()).context("install SIGTERM handler")?;
    let mut sigint = signal(SignalKind::interrupt()).context("install SIGINT handler")?;
    let _runtime_root_pin =
        pin_daemon_runtime_root_if_configured().context("pinning daemon runtime root")?;

    let pid_file_path = resolve_pid_file_path(args.pid_file.as_deref());
    let control_sock_path = resolve_control_socket_path(args.control_sock.as_deref());
    let upgrade_from = args.upgrade_from.clone();

    // Convert to absolute paths so the PID file always records canonical
    // locations (consumers of `control_sock` should not need to know our cwd).
    let control_sock_path = absolutize(&control_sock_path);

    let acp_sock_path = if args.no_acp {
        None
    } else {
        Some(absolutize(
            &args.acp_sock.clone().unwrap_or_else(ah_acp_bridge::default_uds_path),
        ))
    };

    let task_manager_sock_path = if args.no_recording {
        None
    } else {
        Some(absolutize(&args.task_manager_sock.clone().unwrap_or_else(
            ah_core::task_manager_wire::task_manager_socket_path,
        )))
    };

    ah_daemon::paths::ensure_parent_dir(&pid_file_path)
        .with_context(|| format!("creating parent dir for {}", pid_file_path.display()))?;
    ah_daemon::paths::ensure_parent_dir(&control_sock_path)
        .with_context(|| format!("creating parent dir for {}", control_sock_path.display()))?;
    if let Some(acp) = acp_sock_path.as_ref() {
        ah_daemon::paths::ensure_parent_dir(acp)
            .with_context(|| format!("creating parent dir for {}", acp.display()))?;
    }
    if let Some(tm) = task_manager_sock_path.as_ref() {
        ah_daemon::paths::ensure_parent_dir(tm)
            .with_context(|| format!("creating parent dir for {}", tm.display()))?;
    }

    // Reject startup if a live daemon already owns the PID file unless this
    // process is explicitly a hot-upgrade successor for that PID file.
    if let Some(existing) = read_pid_file_opt(&pid_file_path)? {
        if is_pid_alive(existing.pid) {
            if upgrade_from.as_deref() == Some(pid_file_path.as_path()) {
                validate_upgrade_before_drain()?;
                if should_fail_upgrade_before_drain() {
                    bail!("daemon hot-upgrade fault injection: failing before old daemon drain");
                }
                // Generous drain budget: the outgoing daemon must finish
                // in-flight requests + flush recordings before exiting, which
                // under heavy load takes well over 10s while still making
                // progress. A tight budget aborts a hot upgrade that would
                // otherwise succeed.
                request_upgrade_drain(
                    existing.pid,
                    &pid_file_path,
                    ah_daemon::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT,
                )
                .await?;
                if let Ok(raw) = std::env::var("AH_DAEMON_UPGRADE_REBIND_DELAY_MS") {
                    let delay_ms = raw
                        .parse::<u64>()
                        .with_context(|| "parsing AH_DAEMON_UPGRADE_REBIND_DELAY_MS")?;
                    if delay_ms > 0 {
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

    // Pre-clean any stale sockets so `lifecycle::bind_paths` can bind
    // without racing against itself; `bind_paths` also clears them but
    // doing it here keeps the PID file write and socket bind consistent.
    if control_sock_path.exists() {
        let _ = fs::remove_file(&control_sock_path);
    }
    if let Some(acp) = acp_sock_path.as_ref() {
        if acp.exists() {
            let _ = fs::remove_file(acp);
        }
    }
    if let Some(tm) = task_manager_sock_path.as_ref() {
        if tm.exists() {
            let _ = fs::remove_file(tm);
        }
    }

    // Resolve the REST host/port (env vars override the clap defaults so
    // `ah webui` can pass overrides via env without needing custom argv).
    let rest_host = resolve_rest_host(args.rest_host)?;
    let rest_port_pref = resolve_rest_port_pref(args.rest_port);

    // M8: shared tray-metrics aggregator. Constructed once and shared
    // between the recording aggregator (producer) and the REST server's
    // AppState (consumer). When the daemon runs without recording, we
    // still construct the aggregator so the SSE endpoint serves an
    // empty snapshot rather than a 503.
    let target_tokens_per_sec = resolve_target_tokens_per_sec(args.target_tokens_per_sec);
    let tray_metrics = Arc::new(
        ah_rest_server::tray_metrics::TokenRateAggregator::with_threshold(
            target_tokens_per_sec,
            resolve_active_threshold(),
        ),
    );

    // Probe a free REST port (drop the probe listener, then let the REST
    // server re-bind it). The brief window between probe-drop and rebind
    // is the same race the legacy `ah webui` had; not worse.
    let (rest_endpoint, rest_join, rest_started_at) = if args.no_rest {
        (None, None, None)
    } else {
        let probe = bind_rest_listener(rest_host, rest_port_pref)
            .context("binding REST listener for daemon-hosted server")?;
        let bound: SocketAddr = probe.local_addr().context("reading REST local_addr")?;
        drop(probe);
        let started_at = Utc::now().to_rfc3339();

        // Persist the channels DB across daemon restarts.  ServerConfig's
        // default is `:memory:`, which is fine for tests but wrong for a
        // long-running daemon — channel registrations and chat history
        // would vanish on every restart.
        let daemon_db_path = ah_daemon::recorder::default_daemon_db_path();
        if let Some(parent) = daemon_db_path.parent() {
            if let Err(err) = std::fs::create_dir_all(parent) {
                warn!(?parent, ?err, "failed to ensure daemon DB parent directory");
            }
        }
        let database_path = daemon_db_path.to_string_lossy().into_owned();

        // Master key for the M1 TokenCipher (encrypts bot tokens at rest).
        // Honors AH_TOKEN_ENCRYPTION_KEY_PATH; without it the Telegram
        // channel-store CRUD path can't encrypt new tokens, so the daemon
        // can still serve non-Telegram traffic but `ah manager join
        // telegram` will fail.
        let token_encryption_key_path =
            std::env::var("AH_TOKEN_ENCRYPTION_KEY_PATH").ok().map(std::path::PathBuf::from);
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
            if let Ok(path) = std::env::var("AH_PLATFORM_BOT_TOKEN_FILE") {
                let trimmed = path.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(ah_bot_manager::PlatformTokenSource::File(
                        std::path::PathBuf::from(trimmed),
                    ))
                }
            } else if std::env::var_os("AH_PLATFORM_BOT_TOKEN").is_some() {
                Some(ah_bot_manager::PlatformTokenSource::EnvVar(
                    "AH_PLATFORM_BOT_TOKEN".to_string(),
                ))
            } else {
                None
            };

        let server_config = ah_rest_server::ServerConfig {
            bind_addr: bound,
            enable_cors: true,
            enable_webui: true,
            rendezvous_url: load_daemon_rendezvous_url(),
            recordings_dir: args
                .recordings_dir
                .clone()
                .or_else(|| Some(ah_daemon::recorder::default_recordings_dir())),
            database_path,
            token_encryption_key_path,
            public_base_url,
            platform_bot_token_source,
            ..ah_rest_server::ServerConfig::default()
        };

        let deps =
            ah_rest_server::dependencies::DefaultServerDependencies::new(server_config.clone())
                .await
                .context("constructing REST server dependencies")?;
        let mut state = deps.into_state();
        state.tray_metrics = Some(tray_metrics.clone());
        // LR1: install the platform-default service activator so the
        // REST dispatch path can materialize a currently-offline
        // enrolled executor before forwarding the request. Also share
        // the activator with the presence registry so its
        // `Lost → Reaped` transition tries to revive the executor
        // before applying RestartPolicy.
        let activator = crate::server::service_activator::platform_default();
        state.executor_activator = activator.clone();
        state.executor_presence.set_activator(activator).await;

        // LR3: install the production Tart-backed VM session launcher
        // so the new `POST /api/v1/vm-sessions/launch` endpoint can
        // stage the BI1 share + boot a Tart VM in-process. The
        // launcher is wired only when Tart is available on the host
        // (it builds the orchestrator lazily); other platforms keep
        // the default unconfigured launcher and surface a clear
        // 200+status="error" REST response.
        #[cfg(target_os = "macos")]
        {
            match ah_vm::backends::tart::TartOrchestrator::new_macos() {
                Ok(orch) => {
                    let launcher = crate::agent::vm_session_launcher::TartVmSessionLauncher::new(
                        std::sync::Arc::new(orch),
                    );
                    state.vm_session_launcher = launcher;
                }
                Err(err) => {
                    tracing::debug!(
                        error = %err,
                        "LR3: TartOrchestrator unavailable; vm-sessions/launch will surface a configuration error"
                    );
                }
            }
        }

        let server = ah_rest_server::Server::with_state(server_config, state)
            .await
            .context("constructing ah_rest_server::Server")?;

        let join = tokio::spawn(async move {
            if let Err(err) = server.run().await {
                warn!(?err, "REST server exited with error");
            }
        });

        info!(
            host = %rest_host,
            port = bound.port(),
            "daemon REST server listening"
        );
        (
            Some(RestEndpoint {
                host: rest_host.to_string(),
                port: bound.port(),
            }),
            Some(join),
            Some(started_at),
        )
    };

    let pid_started_at = rest_started_at.clone().unwrap_or_else(|| Utc::now().to_rfc3339());

    let idle_timeout = Duration::from_secs(args.idle_timeout);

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
            recording_disabled: false,
            config_file: None,
            mcp_config_path: None,
            tui_user_shell: None,
            snapshot_provider: None,
        },
        ah_domain_types::MultiplexerType::Tmux,
    )
    .await
    .map_err(|e| anyhow::anyhow!("daemon failed to construct LocalTaskManager: {e}"))?;

    // Phase 2a: pre-bind every UDS listener. The bind step is
    // synchronous and fast; once past it, every advertised socket path
    // is guaranteed to exist on disk and the kernel will queue
    // connections until accept() is invoked.
    //
    // Binds happen BEFORE the PID file write so a fast observer (e.g.
    // an integration test polling for the PID file) cannot read
    // `acp_sock`/`task_manager_sock` from the PID file before
    // `UnixListener::bind` has taken hold. (M8 invariant —
    // `pid_file_carries_acp_sock`.)
    //
    // If bind fails we have NOT written the PID file yet, so the
    // unhappy path also cannot leak a stale PID file.
    let mut bind_paths: Vec<PathBuf> = Vec::with_capacity(3);
    bind_paths.push(control_sock_path.clone());
    if let Some(p) = acp_sock_path.as_ref() {
        bind_paths.push(p.clone());
    }
    if let Some(p) = task_manager_sock_path.as_ref() {
        bind_paths.push(p.clone());
    }
    let mut pre_bound =
        ah_daemon::lifecycle::bind_paths(bind_paths).context("binding daemon UDS listeners")?;

    // Phase 2b: pair each pre-bound listener with its accept handler in
    // the same input order used for `bind_paths` above. The
    // LocalTaskManager constructed in Phase 1 is captured by the
    // control-socket handler closure here.
    let pre_listeners = pre_bound.take_listeners();
    let mut pre_iter = pre_listeners.into_iter();
    let mut handlers: Vec<ah_daemon::lifecycle::BoundListenerWithHandler> = Vec::with_capacity(3);
    let remote_workspace_proxy = match args.remote_server.as_deref() {
        Some(url) if url.starts_with("http://") || url.starts_with("https://") => Some(
            ah_daemon::rpc::server::RemoteWorkspaceProxy::from_url(url).map_err(|err| {
                anyhow::anyhow!("daemon failed to construct remote workspace proxy: {err}")
            })?,
        ),
        _ => None,
    };

    let control_pre = pre_iter.next().expect("control_sock pre-bound listener must be present");
    let task_manager_for_loop = task_manager.clone();
    let remote_workspace_for_loop = remote_workspace_proxy.clone();
    handlers.push(ah_daemon::lifecycle::BoundListenerWithHandler::new(
        control_pre,
        move |stream| {
            let tm = task_manager_for_loop.clone();
            let remote_workspace = remote_workspace_for_loop.clone();
            async move {
                if let Err(err) = ah_daemon::rpc::server::serve_control_socket_with_remote(
                    tm,
                    stream,
                    remote_workspace,
                )
                .await
                {
                    warn!(?err, "control-socket session ended with error");
                }
            }
        },
    ));

    if acp_sock_path.is_some() {
        let acp_pre = pre_iter.next().expect("acp pre-bound listener must be present");
        let upstream = args.remote_server.as_deref().map(crate::acp::parse_upstream);
        let idle_secs = args.idle_timeout;
        handlers.push(ah_daemon::lifecycle::BoundListenerWithHandler::new(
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

    let mut shutdown_uploader: Option<ah_daemon::uploader::AhrUploader> = None;
    if task_manager_sock_path.is_some() {
        let tm_pre = pre_iter.next().expect("task-manager pre-bound listener must be present");
        let recordings_dir = args
            .recordings_dir
            .clone()
            .unwrap_or_else(ah_daemon::recorder::default_recordings_dir);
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
        let self_rest_url =
            rest_endpoint.as_ref().map(|rest| format!("http://{}:{}", rest.host, rest.port));
        let uploader = match args.remote_server.as_deref() {
            Some(url) if Some(url) == self_rest_url.as_deref() => {
                info!(
                    remote = %url,
                    "daemon ACP REST bridge points at this daemon; disabling upstream AHR uploader"
                );
                None
            }
            Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
                match ah_daemon::uploader::AhrUploader::new(url, recordings_dir.clone()) {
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
        shutdown_uploader = uploader.clone();
        let aggregator = ah_daemon::recorder::RecordingAggregator::with_uploader(
            recordings_dir,
            Some(tray_metrics.clone()),
            uploader,
        );
        if should_reconcile_stale_recordings_on_startup(upgrade_from.as_deref()) {
            aggregator.spawn_startup_stale_recording_reconciliation();
        }
        info!(
            path = %tm_pre.socket_path.display(),
            "daemon recording aggregator listening"
        );
        handlers.push(ah_daemon::lifecycle::BoundListenerWithHandler::new(
            tm_pre,
            move |stream| {
                let agg = aggregator.clone();
                async move {
                    if let Err(err) = agg.handle_connection(Box::new(stream)).await {
                        warn!(?err, "task_manager_sock session ended with error");
                    }
                }
            },
        ));
    }

    // Phase 3: spawn the accept loop as a background tokio task BEFORE
    // writing the PID file. Once `tokio::spawn` returns, the spawned
    // task is scheduled and the accept loop will start consuming queued
    // connections at the next runtime tick. Because every advertised
    // UDS was already bound in Phase 2a, the kernel buffers any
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
    let daemon_handle = tokio::spawn(ah_daemon::lifecycle::run_bound_with_handlers(
        handlers,
        pre_bound,
        idle_timeout,
    ));

    // Phase 4: write the PID file. At this point all three invariants
    // hold simultaneously:
    //   - Every advertised UDS path is bound (M8 invariant —
    //     `pid_file_carries_acp_sock`).
    //   - The accept loop is spawned and will pump connections on every
    //     advertised UDS (metrics-test invariant —
    //     `idle_since_ms_set_when_no_active_sessions`).
    //   - REST is serving (existing invariant —
    //     `wait_for_pid_file_with_rest`).
    let contents = DaemonPidFile {
        pid: std::process::id(),
        version: std::env::var("AH_DAEMON_PAYLOAD_VERSION")
            .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string()),
        started_at: pid_started_at.clone(),
        control_sock: control_sock_path.clone(),
        rest: rest_endpoint.clone(),
        acp_sock: acp_sock_path.clone(),
        task_manager_sock: task_manager_sock_path.clone(),
    };
    write_pid_file_atomic(&pid_file_path, &contents)
        .with_context(|| format!("writing PID file {}", pid_file_path.display()))?;
    info!(path = %pid_file_path.display(), pid = contents.pid, "daemon PID file written");

    // Install the PID-file cleanup guard only AFTER the PID file was
    // successfully written; otherwise a write failure would still leave
    // the guard trying to unlink a non-existent file (harmless, just
    // noisy in logs).
    let pid_for_cleanup = pid_file_path.clone();
    let cleanup = scopeguard::guard(pid_for_cleanup, |p| {
        if let Err(err) = fs::remove_file(&p) {
            if err.kind() != ErrorKind::NotFound {
                warn!(path = %p.display(), error = %err, "failed to remove PID file");
            }
        }
    });

    // Legacy `webui.pid` shim — only when REST is enabled, per the spec
    // (no shim should exist if no REST endpoint is being advertised).
    let webui_shim_path = if let Some(rest) = rest_endpoint.as_ref() {
        let path = resolve_webui_shim_path(args.webui_pid_file.as_deref());
        ah_daemon::paths::ensure_parent_dir(&path)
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
        scopeguard::guard(p, |p| {
            if let Err(err) = fs::remove_file(&p) {
                if err.kind() != ErrorKind::NotFound {
                    warn!(path = %p.display(), error = %err, "failed to remove webui.pid shim");
                }
            }
        })
    });

    // Phase 4b: signal the launcher / upgrade coordinator that we are ready.
    // Every readiness invariant now holds (PID file written, all UDS bound, the
    // accept loop pumping, REST serving), so this is the precise "serving" point.
    // Best-effort and never fatal: a daemon that cannot signal must still serve,
    // and a launcher that predates this protocol simply never set the token.
    signal_readiness_if_requested();

    // Phase 5: race the daemon's accept-loop join handle against the OS
    // shutdown signals so SIGTERM/SIGINT trigger a graceful exit. If
    // signals fire first we abort the accept-loop task; in both cases
    // dropping the join handle / PreBoundListeners cascades into the
    // socket-file cleanup.
    let mut daemon_handle = daemon_handle;
    let result = tokio::select! {
        join_res = &mut daemon_handle => {
            match join_res {
                Ok(inner) => inner,
                Err(join_err) if join_err.is_cancelled() => Ok(()),
                Err(join_err) => Err(anyhow::anyhow!(
                    "daemon accept-loop task panicked: {join_err}"
                )),
            }
        }
        _ = sigterm.recv() => {
            info!(signal = "SIGTERM", "received shutdown signal; exiting daemon");
            daemon_handle.abort();
            let _ = daemon_handle.await;
            Ok(())
        }
        _ = sigint.recv() => {
            info!(signal = "SIGINT", "received shutdown signal; exiting daemon");
            daemon_handle.abort();
            let _ = daemon_handle.await;
            Ok(())
        }
    };

    if let Some(uploader) = shutdown_uploader.take() {
        uploader.flush_all_for_shutdown(Duration::from_secs(5)).await;
    }

    if let Some(handle) = rest_join {
        handle.abort();
        let _ = handle.await;
    }

    drop(webui_cleanup);
    drop(cleanup);
    result
}

#[cfg(unix)]
fn should_reconcile_stale_recordings_on_startup(upgrade_from: Option<&Path>) -> bool {
    if upgrade_from.is_some() {
        return false;
    }

    let Some(store_path) = std::env::var_os("AH_ACTIVATION_STORE").map(PathBuf::from) else {
        return true;
    };

    let store = match ah_activation_store::ActivationStore::open(&store_path) {
        Ok(store) => store,
        Err(error) => {
            warn!(
                path = %store_path.display(),
                %error,
                "failed to open activation store while checking live runners; keeping startup stale-session reconciliation enabled"
            );
            return true;
        }
    };
    let references = match store.live_references() {
        Ok(references) => references,
        Err(error) => {
            warn!(
                path = %store_path.display(),
                %error,
                "failed to read activation live references; keeping startup stale-session reconciliation enabled"
            );
            return true;
        }
    };

    !references.iter().any(|reference| {
        matches!(
            &reference.kind,
            ah_activation_store::LiveReferenceKind::Runner
        ) && reference.pid.is_none_or(is_pid_alive)
    })
}

#[cfg(unix)]
struct RuntimeRootLiveReferenceGuard {
    store: ah_activation_store::ActivationStore,
    reference_id: String,
}

#[cfg(unix)]
impl Drop for RuntimeRootLiveReferenceGuard {
    fn drop(&mut self) {
        if let Err(err) = self.store.remove_live_reference(&self.reference_id) {
            warn!(
                reference_id = %self.reference_id,
                error = %err,
                "failed to remove daemon runtime-root live reference"
            );
        }
    }
}

#[cfg(unix)]
fn pin_daemon_runtime_root_if_configured() -> Result<Option<RuntimeRootLiveReferenceGuard>> {
    let Some(store_path) = std::env::var_os("AH_ACTIVATION_STORE").map(PathBuf::from) else {
        return Ok(None);
    };
    let Some(runtime_root) = runtime_root_from_env("AH_DAEMON_PAYLOAD_ROOT") else {
        return Ok(None);
    };
    let runtime_gc_root = std::env::var_os("AH_RUNTIME_GC_ROOT").map(PathBuf::from);
    let runtime_channel =
        std::env::var("AH_RUNTIME_ROOT_CHANNEL").unwrap_or_else(|_| "package".to_string());

    let store = ah_activation_store::ActivationStore::open(&store_path)
        .with_context(|| format!("opening activation store {}", store_path.display()))?;
    let reference_id = format!("daemon-{}", std::process::id());
    let mut metadata = BTreeMap::new();
    metadata.insert(
        "runtime_root".to_string(),
        runtime_root.to_string_lossy().into_owned(),
    );
    metadata.insert(
        "runtime_version".to_string(),
        std::env::var("AH_RUNTIME_VERSION")
            .or_else(|_| std::env::var("AH_DAEMON_PAYLOAD_VERSION"))
            .unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string()),
    );
    store
        .record_immutable_live_reference(ah_activation_store::ImmutableLiveReferenceRecord {
            reference_id: reference_id.clone(),
            kind: ah_activation_store::LiveReferenceKind::Daemon,
            pid: std::process::id(),
            channel: runtime_channel,
            root: runtime_root,
            gc_root: runtime_gc_root,
            metadata,
        })
        .context("recording daemon runtime-root live reference")?;
    Ok(Some(RuntimeRootLiveReferenceGuard {
        store,
        reference_id,
    }))
}

#[cfg(unix)]
fn runtime_root_from_env(legacy_fallback: &str) -> Option<PathBuf> {
    std::env::var_os("AH_RUNTIME_ROOT")
        .or_else(|| std::env::var_os(legacy_fallback))
        .map(PathBuf::from)
}

#[cfg(unix)]
fn load_daemon_rendezvous_url() -> Option<String> {
    let paths = config_core::paths::discover_paths(None);
    match config_core::load_all(&paths, None) {
        Ok(resolved) => resolved
            .json
            .pointer("/rendezvous/url")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        Err(err) => {
            warn!(error = %err, "failed to load daemon rendezvous configuration");
            None
        }
    }
}

#[cfg(unix)]
async fn handle_acp_connection(
    stream: tokio::net::UnixStream,
    upstream: Option<crate::acp::DaemonUpstream>,
    auth: ah_rest_client::auth::AuthConfig,
    idle_timeout: u64,
) -> Result<()> {
    if let Some(up) = upstream {
        crate::acp::handle_daemon_connection(stream, up, auth, idle_timeout).await
    } else {
        // No upstream configured: bridge the accepted ACP connection through
        // the inline gateway's stdio interface.
        crate::acp::run_inline_acp_for_stream(stream, idle_timeout).await
    }
}

#[cfg(unix)]
fn resolve_rest_host(default_from_clap: IpAddr) -> Result<IpAddr> {
    if let Ok(s) = std::env::var("AH_REST_HOST") {
        let parsed: IpAddr =
            s.parse().with_context(|| format!("invalid AH_REST_HOST value: {s}"))?;
        return Ok(parsed);
    }
    Ok(default_from_clap)
}

#[cfg(unix)]
fn resolve_active_threshold() -> Duration {
    if let Ok(s) = std::env::var("AH_TRAY_ACTIVE_THRESHOLD_MS") {
        if let Ok(ms) = s.parse::<u64>() {
            return Duration::from_millis(ms);
        }
    }
    ah_rest_server::tray_metrics::DEFAULT_ACTIVE_THRESHOLD
}

#[cfg(unix)]
fn resolve_target_tokens_per_sec(cli: Option<f64>) -> f64 {
    if let Some(v) = cli {
        return v;
    }
    if let Ok(s) = std::env::var("AH_TARGET_TOKENS_PER_SEC") {
        if let Ok(v) = s.parse::<f64>() {
            return v;
        }
    }
    0.0
}

#[cfg(unix)]
fn resolve_rest_port_pref(default_from_clap: Option<u16>) -> Option<u16> {
    if let Ok(s) = std::env::var("AH_REST_PORT") {
        if let Ok(p) = s.parse::<u16>() {
            return Some(p);
        }
    }
    default_from_clap
}

#[cfg(unix)]
fn bind_rest_listener(host: IpAddr, port_pref: Option<u16>) -> std::io::Result<TcpListener> {
    if let Some(port) = port_pref {
        return TcpListener::bind((host, port));
    }
    let mut last_err: Option<std::io::Error> = None;
    for offset in 0..MAX_REST_PORT_ATTEMPTS {
        let port = DEFAULT_REST_PORT.saturating_add(offset);
        match TcpListener::bind((host, port)) {
            Ok(l) => return Ok(l),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::AddrInUse, "no REST port available")
    }))
}

#[cfg(unix)]
fn resolve_webui_shim_path(override_path: Option<&Path>) -> PathBuf {
    if let Some(p) = override_path {
        return p.to_path_buf();
    }
    default_webui_pid_shim_path()
}
