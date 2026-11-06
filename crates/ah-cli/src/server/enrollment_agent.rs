// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server enrollment-agent` — the per-host enrollment-daemon.
//!
//! M9 shipped the skeleton: bind the control socket, read the
//! enrollments registry, log each entry, and serve the control-socket
//! protocol so `ah enroll {reload,status,pause,resume,…}` can drive
//! the running daemon over Unix-domain IPC.
//!
//! M10 replaces the placeholder per-name TaskHandle with a real
//! [`EnrollmentPool`] that owns one tokio task per enrollment. Each
//! task drives a [`crate::server::enrollment_pool::ConnectionContext`]
//! (identity provider + QUIC connection + heartbeat loop). Per-task
//! failures (disconnect, identity error, panic) are isolated; the
//! supervisor logs them and the affected enrollment enters
//! reconnect-with-backoff while every other enrollment continues
//! heartbeating.
//!
//! M10 also brings up the per-host IPC router socket
//! ([`enrollment_ipc`]). Local AHR producers post records tagged with
//! `X-AH-Enrollment: <name>`; the router resolves the name against
//! the pool's shared handle map. Actual byte-forwarding to the
//! per-enrollment QUIC stream is QC1's deliverable.

#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use clap::Args;
use tokio::sync::{Notify, RwLock};
use tracing::{info, warn};

use crate::enroll::control_protocol::{self, EnrollmentStatus, EnrollmentStatusState};
use crate::enroll::daemon_config::{self, IdleShutdown};
use crate::enroll::paths::EnrollmentPaths;
use crate::server::enrollment_ipc;
use crate::server::enrollment_pool::{
    EnrollmentPool, IdlePolicy, IpcRouter, PoolConfig, RuntimeState,
    production_connector::ProductionConnector,
};
#[cfg(unix)]
use crate::server::perm_setup::{self, GroupIds, LiveFsBackend, PermTarget};
use ah_enroll_config::{EnrollmentRegistry, EnrollmentState};

#[derive(Debug, Clone, Args)]
pub struct EnrollmentAgentArgs {
    /// Override the state-directory root. Defaults to
    /// `$XDG_STATE_HOME/agent-harbor/enrollment-daemon` (or the
    /// platform equivalent). The runtime control socket is derived
    /// from `$XDG_RUNTIME_DIR` independently — use
    /// `--control-socket` if you need to pin both.
    #[arg(long = "state-dir")]
    pub state_dir: Option<PathBuf>,

    /// Override the control-socket path. Defaults to
    /// `$XDG_RUNTIME_DIR/agent-harbor/enrollment-daemon.ctl.sock`.
    #[arg(long = "control-socket")]
    pub control_socket: Option<PathBuf>,

    /// Dev-mode escape hatch: skip the M11 §2.3.1 group-ownership
    /// setup and fall back to mode-0600 daemon-UID-only socket
    /// permissions. Required for the legacy M9 / M10 integration
    /// tests that spawn the daemon under the test runner's UID
    /// without first creating the `ah-enroll{,-admin,-client}`
    /// groups. Production deployments must NOT set this — leaving it
    /// unset is the §2.3.1 happy path and the daemon refuses to
    /// start if the groups are missing, directing the operator to
    /// the postinstall script.
    #[arg(long = "dev-mode-allow-missing-groups", hide = true)]
    pub dev_mode_allow_missing_groups: bool,

    /// LR1 test-only override for the idle-shutdown window. Accepts a
    /// human-readable duration (`500ms`, `2s`, `5m`) or the literal
    /// `never` to disable the idle-shutdown ticker. When present this
    /// takes precedence over the persistent `config.toml` knob set
    /// by `ah enroll daemon set --idle-shutdown ...`. Hidden because
    /// the production knob is the persistent config file; this flag
    /// exists for the LR1 integration tests so they don't have to
    /// stage a config file just to drive a tight window.
    #[arg(long = "idle-shutdown", hide = true)]
    pub idle_shutdown: Option<String>,

    /// M12: publish a PID file at this path while the daemon is up and
    /// remove it on a clean exit. The OS-service definitions written by
    /// `ah enroll daemon enable` always pass it (systemd reads it as
    /// `PIDFile=`, and it is how an operator — and the M12 E2E — tell a
    /// drained daemon from a killed one). Left unset the daemon
    /// publishes nothing, which keeps the M9/M10/M14 integration tests
    /// free to run several daemons against one state root.
    #[arg(long = "pid-file")]
    pub pid_file: Option<PathBuf>,

    /// M12 internal: this process was launched by the Windows Service
    /// Control Manager, so hand the thread to
    /// `StartServiceCtrlDispatcherW`, register a control handler, and
    /// report START_PENDING / RUNNING / STOP_PENDING / STOPPED instead
    /// of running as an ordinary console process. The value is the SCM
    /// service name this process was registered under. Set
    /// automatically in the `ImagePath` written by
    /// `ah enroll daemon enable`; passing it by hand fails with
    /// `ERROR_FAILED_SERVICE_CONTROLLER_CONNECT`.
    #[arg(long = "windows-service", hide = true, value_name = "SERVICE_NAME")]
    pub windows_service: Option<String>,
}

/// M12: RAII guard for the daemon's PID file. Removing it in `Drop`
/// means every exit path — clean drain, `?` on a bind failure, or a
/// panic unwinding out of `run_with_control` — leaves no stale file
/// behind claiming the daemon is up.
struct PidFileGuard {
    path: PathBuf,
}

impl Drop for PidFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl EnrollmentAgentArgs {
    pub async fn run(self) -> Result<()> {
        // M12: under the SCM the process must not behave like a console
        // program. `run_service_dispatcher` blocks for the whole life of
        // the service and builds its own runtime, so it has to run on a
        // thread with no tokio runtime attached — hence the plain
        // `std::thread` plus a `spawn_blocking` join rather than a
        // direct call or a `block_in_place`.
        #[cfg(windows)]
        if let Some(service_name) = self.windows_service.clone() {
            let handle = std::thread::Builder::new()
                .name("scm-dispatcher".to_string())
                .spawn(move || {
                    crate::service::windows_scm::run_service_dispatcher(self, &service_name)
                })
                .context("spawn the SCM service-control-dispatcher thread")?;
            return tokio::task::spawn_blocking(move || handle.join())
                .await
                .context("await the SCM service-control-dispatcher thread")?
                .map_err(|_| anyhow::anyhow!("the SCM dispatcher thread panicked"))?;
        }
        #[cfg(not(windows))]
        if self.windows_service.is_some() {
            anyhow::bail!(
                "--windows-service is only meaningful under the Windows Service \
                 Control Manager"
            );
        }

        self.run_with_control(None, None).await
    }

    /// The daemon body, with two optional hooks the Windows SCM
    /// dispatcher needs and nothing else uses:
    ///
    /// * `external_stop` — an SCM stop request arrives through the
    ///   service control handler, *not* as a console control event, so
    ///   the `ctrl_c` arm below never sees it. Notifying this handle
    ///   enters the very same drain: emit Goodbye, tear the pool down,
    ///   unlink the sockets, remove the PID file. The caller must use
    ///   `Notify::notify_one` so a stop racing the `select!` is held as
    ///   a permit rather than dropped.
    /// * `on_ready` — invoked once the control and router sockets are
    ///   bound and the enrollment pool has started. The SCM back-end
    ///   reports `SERVICE_RUNNING` here, so the service is not
    ///   advertised as up before it can actually answer.
    pub async fn run_with_control(
        self,
        external_stop: Option<Arc<Notify>>,
        on_ready: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<()> {
        // Fleet Connect M2 (§2.4.4) splits one registry between two owners: this
        // daemon runs the `operator` rows and the per-user daemon runs the
        // `auto` rows. Both therefore have to resolve the same
        // `enrollments.toml`, which is what `[enrollment] state-dir` declares
        // and what `resolve_for_host` reads. Loading the merged configuration is
        // best-effort: a malformed config file must not stop the per-host daemon
        // from serving the enrollments already on disk.
        let resolved_config = match crate::config::load_config(None, None, None) {
            Ok(config) => config.resolved_json,
            Err(err) => {
                warn!(
                    component = "ah-enrollment-daemon",
                    error = %format!("{err:#}"),
                    "could not load the merged configuration; falling back to the default \
                     enrollment state dir"
                );
                serde_json::Value::Null
            }
        };
        let paths = EnrollmentPaths::resolve_for_host(
            &resolved_config,
            self.state_dir.as_deref(),
            self.control_socket.as_deref(),
        )
        .context("resolve enrollment-daemon paths")?;

        // A `--state-dir` that disagrees with the configured one is the exact
        // shape that produces two registries — this daemon's `operator` rows in
        // one file, the per-user daemon's `auto` rows in another — so it is
        // never allowed to be silent.
        if let (Some(flag), Some(configured)) = (
            self.state_dir.as_deref(),
            crate::enroll::paths::configured_state_dir(&resolved_config),
        ) {
            if flag != configured.as_path() {
                warn!(
                    component = "ah-enrollment-daemon",
                    flag_state_dir = %flag.display(),
                    configured_state_dir = %configured.display(),
                    "--state-dir overrides [enrollment] state-dir; the per-user daemon \
                     resolves the configured directory, so `auto` and `operator` rows will \
                     live in two different enrollments.toml files"
                );
            }
        }

        info!(
            component = "ah-enrollment-daemon",
            state_dir = %paths.state_dir.display(),
            control_socket = %paths.control_socket.display(),
            "starting enrollment-daemon"
        );
        // The directories this daemon actually runs with are its own: no
        // hosted workspace root or agent `cwd` may reach them, and no
        // configured session account may read its registry or connect to its
        // control socket (`specs/Executor-Enrollment.md` §6.9, §2.3.3).
        crate::server::enrollment_pool::executor_workspace_state().protect_enrollment_paths(&paths);

        // M11: resolve §2.3.1 group GIDs up-front so a startup failure
        // is detected before we touch any persistent state. The
        // dev-mode escape hatch (`--dev-mode-allow-missing-groups`)
        // skips this — see the flag's doc comment.
        #[cfg(unix)]
        let groups: Option<GroupIds> = if self.dev_mode_allow_missing_groups {
            warn!(
                component = "ah-enrollment-daemon",
                "SECURITY: --dev-mode-allow-missing-groups is set; skipping §2.3.1 \
                 group-ownership enforcement. This is intended for the M9/M10 \
                 integration tests only and MUST NOT be used in production."
            );
            match GroupIds::resolve_from_system() {
                Ok(g) => Some(g),
                Err(err) => {
                    warn!(
                        component = "ah-enrollment-daemon",
                        warning = %err,
                        "dev-mode: §2.3.1 groups missing; sockets will use legacy 0600 daemon-only mode"
                    );
                    None
                }
            }
        } else {
            Some(GroupIds::resolve_from_system().with_context(|| {
                "M11: §2.3.1 Unix groups missing. Run packaging/linux/postinstall.sh \
                 or enable the NixOS module `services.agent-harbor.enrollment-daemon`. \
                 Pass --dev-mode-allow-missing-groups only for non-production testing."
            })?)
        };
        #[cfg(not(unix))]
        let _groups: Option<()> = None;

        std::fs::create_dir_all(&paths.state_dir)
            .with_context(|| format!("create state dir {}", paths.state_dir.display()))?;

        // M12: publish the PID file before any long-running setup, so a
        // service that dies during startup still leaves the operator a
        // pid to look at — and remove it on every exit path via the
        // guard's `Drop`.
        let _pid_guard = match self.pid_file.as_ref() {
            Some(path) => {
                let contents = crate::daemon::DaemonPidFile {
                    pid: std::process::id(),
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    started_at: chrono::Utc::now().to_rfc3339(),
                    control_sock: paths.control_socket.clone(),
                    rest: None,
                    fleet: None,
                    acp_sock: None,
                    task_manager_sock: None,
                    database: None,
                    // Like the unified daemon, record this build's channel
                    // and checkout id (Local-State-Channels.md § Runtime
                    // endpoints and the handshake).
                    build: Some(ah_domain_types::BuildIdentity::current()),
                    commit: crate::daemon::own_build_commit(),
                    log_file: crate::daemon::own_log_file(),
                };
                crate::daemon::write_pid_file_atomic(path, &contents).with_context(|| {
                    format!("write enrollment-daemon PID file {}", path.display())
                })?;
                info!(
                    component = "ah-enrollment-daemon",
                    pid_file = %path.display(),
                    pid = std::process::id(),
                    "published PID file"
                );
                Some(PidFileGuard { path: path.clone() })
            }
            None => None,
        };

        let registry = EnrollmentRegistry::load_or_default(&paths.registry_path())
            .context("load enrollments.toml")?;

        // M14: real production connector — files-based identity provider
        // (SPIFFE wiring lands alongside M15's pull-RPC work). Tasks whose
        // identity material is missing still surface a clear error in
        // `ah enroll status`; the daemon stays up so siblings continue
        // to heartbeat.
        let mut pool_config = PoolConfig::new(Arc::new(ProductionConnector::new()));
        // Account Limits AL17: a fleet executor reports the limit
        // observations of the sessions it runs to each enrollment's server.
        // Only this operator-installed multiplexer does: a workstation's own
        // daemon sends its observations to a server only when its user
        // configuration names a `sync-server` (AL16).
        if let Some(reporting) =
            crate::server::enrollment_pool::AccountLimitsReporting::for_this_host().await
        {
            pool_config = pool_config.with_account_limits_reporting(reporting);
        }
        let state = Arc::new(DaemonState::new_with_config(pool_config));

        // LR1: resolve the idle-shutdown policy. The `--idle-shutdown`
        // CLI flag (test-only) wins over the persistent
        // `config.toml`; absent both, the daemon uses the production
        // default (5-minute window).
        let idle_policy = resolve_idle_policy(&paths, self.idle_shutdown.as_deref())?;
        state.pool.set_idle_policy(idle_policy).await;
        match idle_policy.window {
            Some(w) => info!(
                component = "ah-enrollment-daemon",
                idle_window_secs = w.as_secs_f64(),
                poll_interval_secs = idle_policy.poll.as_secs_f64(),
                "LR1: idle-shutdown ticker armed"
            ),
            None => info!(
                component = "ah-enrollment-daemon",
                "LR1: idle-shutdown disabled (idle-shutdown=never)"
            ),
        }

        // Fleet Connect M2 §2.4.4: `auto` rows belong to the per-user daemon
        // (`ah server start`), which mints them, owns their lifetime and says
        // Goodbye for them. This daemon is the §2.3 per-host multiplexer an
        // operator installs; running the same auto row here too would open a
        // second QUIC connection for one executor id and make the server
        // arbitrate between two claimants of the same identity.
        let operator_rows = operator_owned_rows(&registry);
        state.pool.start(&operator_rows).await;
        state.log_initial_inventory(&operator_rows).await;

        // M11: pick the secure bind variant when the groups resolved;
        // fall back to the legacy 0600 variant in dev mode.
        #[cfg(unix)]
        let listener = match &groups {
            Some(g) => control_protocol::bind_control_socket_secure(
                &paths.control_socket,
                &LiveFsBackend,
                g,
            )
            .with_context(|| {
                format!(
                    "bind control socket at {} (M11 secure mode)",
                    paths.control_socket.display()
                )
            })?,
            None => {
                control_protocol::bind_control_socket(&paths.control_socket).with_context(|| {
                    format!(
                        "bind control socket at {} (dev mode)",
                        paths.control_socket.display()
                    )
                })?
            }
        };
        #[cfg(not(unix))]
        let listener =
            control_protocol::bind_control_socket(&paths.control_socket).with_context(|| {
                format!("bind control socket at {}", paths.control_socket.display())
            })?;

        let router_socket_path = enrollment_ipc::router_socket_path(&paths.control_socket);
        #[cfg(unix)]
        let router_listener = match &groups {
            Some(g) => {
                enrollment_ipc::bind_router_socket_secure(&router_socket_path, &LiveFsBackend, g)
                    .with_context(|| {
                        format!(
                            "bind router socket at {} (M11 secure mode)",
                            router_socket_path.display()
                        )
                    })?
            }
            None => enrollment_ipc::bind_router_socket(&router_socket_path).with_context(|| {
                format!(
                    "bind router socket at {} (dev mode)",
                    router_socket_path.display()
                )
            })?,
        };
        #[cfg(not(unix))]
        let router_listener = enrollment_ipc::bind_router_socket(&router_socket_path)
            .with_context(|| format!("bind router socket at {}", router_socket_path.display()))?;

        // M11: chgrp `enrollments.toml` (if it already exists from a
        // prior `ah enroll install`) and pre-mint per-enrollment state
        // dirs with the daemon-only perms.
        #[cfg(unix)]
        if let Some(g) = &groups {
            apply_state_dir_perms(&paths, &registry, g).with_context(|| {
                format!(
                    "M11: apply state-dir perms under {}",
                    paths.state_dir.display()
                )
            })?;
        }

        info!(
            component = "ah-enrollment-daemon",
            router_socket = %router_socket_path.display(),
            "control + router sockets bound"
        );

        let shutdown = Arc::new(Notify::new());
        let registry_path = paths.registry_path();
        // LR1: shared flag the idle ticker flips so the run loop's
        // shutdown-emit code knows to emit the structured
        // `idle_shutdown` log line.
        let idle_triggered = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let server_state = state.clone();
        let server_shutdown = shutdown.clone();
        let server_registry_path = registry_path.clone();
        let server_handle = tokio::spawn(async move {
            control_protocol::serve(
                listener,
                server_state,
                server_registry_path,
                server_shutdown,
            )
            .await
        });

        let router = Arc::new(IpcRouter::new(
            state.pool.handles(),
            state.pool.default_slot(),
        ));
        let router_shutdown = shutdown.clone();
        let router_handle = tokio::spawn(async move {
            enrollment_ipc::serve(router_listener, router, router_shutdown).await;
        });

        // LR1: spawn the idle-shutdown ticker. When the configured
        // window elapses with every enrollment quiet (no open
        // sessions, no in-flight recordings, no pending pull-RPCs,
        // no recent activity), the ticker notifies the shutdown
        // channel; the run loop emits the structured `idle_shutdown`
        // log line, broadcasts Goodbye, and exits 0.
        let ticker_state = state.clone();
        let ticker_shutdown = shutdown.clone();
        let ticker_flag = idle_triggered.clone();
        let ticker_handle = tokio::spawn(async move {
            run_idle_ticker(ticker_state, ticker_shutdown, ticker_flag).await;
        });

        #[cfg(unix)]
        let ctrl_c_fut = async {
            use tokio::signal::unix::{SignalKind, signal};
            let mut sigterm = signal(SignalKind::terminate()).expect("install SIGTERM handler");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = sigterm.recv() => {},
            }
        };

        #[cfg(not(unix))]
        let ctrl_c_fut = async {
            let _ = tokio::signal::ctrl_c().await;
        };

        // M12: the sockets are bound, the pool is started and the idle
        // ticker is armed — this, and not the moment the process was
        // spawned, is when the executor can actually answer. The SCM
        // back-end reports SERVICE_RUNNING from here.
        if let Some(ready) = on_ready {
            ready();
        }

        // M12: an SCM stop request comes through the service control
        // handler, so it is a third shutdown source alongside the
        // control-socket `shutdown` verb and the console control
        // events. When no external handle was supplied this future is
        // `pending()`, which `select!` simply never picks.
        let external_stop_fut = async {
            match external_stop {
                Some(n) => n.notified().await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            _ = external_stop_fut => {
                info!(
                    component = "ah-enrollment-daemon",
                    reason = "shutting down",
                    signal = "service-control-stop",
                    "service manager requested stop; emitting Goodbye and draining sessions"
                );
                shutdown.notify_waiters();
            }
            _ = shutdown.notified() => {
                if idle_triggered.load(std::sync::atomic::Ordering::SeqCst) {
                    // LR1: structured log line operators / the test
                    // harness asserts on.
                    info!(
                        component = "ah-enrollment-daemon",
                        event = "idle_shutdown",
                        reason = "all enrollments idle past window",
                        "idle-shutdown triggered; tearing down"
                    );
                } else {
                    info!(
                        component = "ah-enrollment-daemon",
                        reason = "shutting down",
                        "shutdown verb received over control socket"
                    );
                }
            }
            _ = ctrl_c_fut => {
                info!(
                    component = "ah-enrollment-daemon",
                    reason = "shutting down",
                    signal = "SIGTERM/SIGINT",
                    "received signal; emitting Goodbye and draining sessions"
                );
                shutdown.notify_waiters();
            }
        }

        // M15: emit the structured Goodbye marker for systemd / the
        // operator dashboard, then walk every connected enrollment and
        // announce Goodbye on each. The on-wire frame ride-along
        // depends on the connection-ref refactor that pulls
        // `quinn::Connection` out of `drive_connection` — see
        // `crate::server::enrollment_pool::broadcast_goodbye` for the
        // current behavior.
        info!(
            component = "ah-enrollment-daemon",
            event = "goodbye",
            reason = "shutting down",
            "draining enrollment pool before exit"
        );
        let announced = crate::server::enrollment_pool::broadcast_goodbye(
            state.pool.handles(),
            "shutting down",
        )
        .await;
        info!(
            component = "ah-enrollment-daemon",
            announced, "broadcast goodbye to connected enrollments"
        );

        // Tear down the pool before dropping the sockets so the
        // per-enrollment tasks observe `JoinSet::abort_all` cleanly.
        state.pool.shutdown().await;

        // Best-effort socket cleanup.
        let _ = std::fs::remove_file(&paths.control_socket);
        let _ = std::fs::remove_file(&router_socket_path);

        // M12: join the three background loops with a bound, then abort
        // whatever is left.
        //
        // `Notify::notify_waiters` only wakes tasks parked at
        // `notified()` at the instant it is called. An accept loop that
        // happened to be inside its `accept()` branch when the drain
        // started therefore never sees the notification, comes back
        // around to a `select!` with no permit pending, and waits
        // forever — a hang observed in practice when a router
        // connection landed in exactly that window, which under the SCM
        // means the service never reports STOPPED and the stop times
        // out. The loops hold no state that needs unwinding (their
        // sockets are already unlinked above and the pool is already
        // torn down), so aborting a straggler is the correct terminal
        // step rather than a papering-over.
        drain_task("control-socket", server_handle).await;
        drain_task("router-socket", router_handle).await;
        drain_task("idle-ticker", ticker_handle).await;

        info!(component = "ah-enrollment-daemon", "exiting cleanly");
        Ok(())
    }
}

/// How long a shutdown-notified background loop gets to notice before
/// [`drain_task`] aborts it. Generous enough that a loop mid-`accept`
/// finishes its current connection, short enough that an SCM stop stays
/// well inside the 20-second `dwWaitHint` the service reports.
const DRAIN_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// Await `handle` for at most [`DRAIN_GRACE`], then abort it.
async fn drain_task<T>(name: &str, mut handle: tokio::task::JoinHandle<T>) {
    match tokio::time::timeout(DRAIN_GRACE, &mut handle).await {
        Ok(_) => {}
        Err(_) => {
            warn!(
                component = "ah-enrollment-daemon",
                task = name,
                grace_secs = DRAIN_GRACE.as_secs_f64(),
                "background loop did not observe the shutdown notification in time; aborting"
            );
            handle.abort();
            let _ = handle.await;
        }
    }
}

/// LR1: resolve the final [`IdlePolicy`] by walking the precedence
/// chain (CLI override → persistent config.toml → production default).
fn resolve_idle_policy(paths: &EnrollmentPaths, cli_override: Option<&str>) -> Result<IdlePolicy> {
    let spec_from_disk = if cli_override.is_none() {
        daemon_config::DaemonConfig::load_or_default(&paths.daemon_config_path())?.idle_shutdown
    } else {
        None
    };
    let spec = cli_override.map(str::to_string).or(spec_from_disk);
    let policy = match spec {
        Some(s) => match daemon_config::parse_idle_shutdown(&s)? {
            IdleShutdown::Never => IdlePolicy::disabled(),
            IdleShutdown::After(window) => {
                let mut p = IdlePolicy::production().with_window(window);
                // For tight test windows we want the poll to be smaller
                // than the window itself; otherwise the first tick
                // arrives after the window has already passed twice.
                if window < p.poll {
                    p = p.with_poll(window / 3 + std::time::Duration::from_millis(5));
                }
                p
            }
        },
        None => IdlePolicy::production(),
    };
    Ok(policy)
}

/// LR1: idle-shutdown ticker body. Polls `EnrollmentPool::all_enrollments_idle`
/// on the configured cadence. On the first idle-positive observation
/// it broadcasts Goodbye (M15) and signals the shutdown notify so the
/// `run()` loop exits cleanly.
async fn run_idle_ticker(
    state: Arc<DaemonState>,
    shutdown: Arc<Notify>,
    idle_triggered: Arc<std::sync::atomic::AtomicBool>,
) {
    loop {
        let policy = state.pool.current_idle_policy().await;
        let Some(window) = policy.window else {
            // Disabled — sleep for the poll interval and re-check (an
            // operator may have flipped the knob via a hot-reload in a
            // future milestone; for LR1 we just idle here).
            tokio::select! {
                _ = tokio::time::sleep(policy.poll) => {}
                _ = shutdown.notified() => return,
            }
            continue;
        };

        let is_idle = state.pool.all_enrollments_idle(window).await;
        if is_idle {
            // First-positive observation: broadcast Goodbye to every
            // connected enrollment so the access point can clean up
            // the connection-level routing eagerly rather than
            // waiting for the QUIC idle-timeout.
            let announced = crate::server::enrollment_pool::broadcast_goodbye(
                state.pool.handles(),
                "idle_shutdown",
            )
            .await;
            tracing::info!(
                component = "ah-enrollment-daemon",
                event = "idle_shutdown",
                window_secs = window.as_secs_f64(),
                announced,
                "all enrollments idle past window; initiating graceful shutdown"
            );
            idle_triggered.store(true, std::sync::atomic::Ordering::SeqCst);
            shutdown.notify_waiters();
            return;
        }

        tokio::select! {
            _ = tokio::time::sleep(policy.poll) => {}
            _ = shutdown.notified() => return,
        }
    }
}

/// The rows `ah server enrollment-agent` is responsible for: the operator-owned
/// ones (Executor-Enrollment.md §2.3).
///
/// Fleet Connect M2 splits enrollment ownership by provenance rather than by
/// file: `source = "auto"` rows are minted, connected and torn down by the
/// per-user daemon (§2.4), and `source = "operator"` rows by this one. The
/// registry stays a single file — `ah enroll list` still shows both, and
/// `ah enroll install` still promotes an auto row in place — but exactly one
/// process dials for any given row.
///
/// The registry's `default` is carried through unchanged: it names the
/// enrollment local sessions use, which is an operator-facing choice, and
/// dropping it here would silently change which enrollment untagged AHR records
/// route to on an operator host.
pub(crate) fn operator_owned_rows(registry: &EnrollmentRegistry) -> EnrollmentRegistry {
    let enrollments: Vec<_> = registry
        .enrollments
        .iter()
        .filter(|row| !row.is_daemon_owned())
        .cloned()
        .collect();
    let default = registry
        .default
        .clone()
        .filter(|name| enrollments.iter().any(|row| &row.name == name));
    EnrollmentRegistry {
        version: registry.version,
        default,
        enrollments,
    }
}

/// In-memory view of the running daemon. M10 holds:
/// - the [`EnrollmentPool`] (one task per enrollment),
/// - the on-disk [`EnrollmentRegistry`] snapshot (so `reload` can
///   diff cleanly),
/// - the daemon start time.
pub struct DaemonState {
    pub(crate) registry: RwLock<EnrollmentRegistry>,
    pub pool: EnrollmentPool,
    #[allow(dead_code)]
    pub(crate) started_at: Instant,
}

impl DaemonState {
    /// Tests construct this with their own [`PoolConfig`] so the pool
    /// can be wired to an in-process mock connector.
    pub fn new_with_config(config: PoolConfig) -> Self {
        Self {
            registry: RwLock::new(EnrollmentRegistry::default()),
            pool: EnrollmentPool::new(config),
            started_at: Instant::now(),
        }
    }

    async fn log_initial_inventory(&self, registry: &EnrollmentRegistry) {
        for entry in &registry.enrollments {
            info!(
                component = "ah-enrollment-daemon",
                enrollment = %entry.name,
                remote_server = %entry.remote_server,
                reason = "initial load",
                "spawned per-enrollment task"
            );
        }
        *self.registry.write().await = registry.clone();
    }

    /// Diff the on-disk registry against the running pool and add /
    /// remove / update tasks to match. Returns the (added, removed,
    /// updated) name tuples.
    pub(crate) async fn reload(
        &self,
        new_registry: EnrollmentRegistry,
    ) -> (Vec<String>, Vec<String>, Vec<String>) {
        // Fleet Connect M2 §2.4.4: only operator rows are this daemon's to run.
        let operator_rows = operator_owned_rows(&new_registry);
        let triple = self.pool.reload(&operator_rows).await;
        *self.registry.write().await = operator_rows;
        triple
    }

    /// Snapshot every enrollment's status for the `status` verb. The
    /// runtime `RuntimeState` is squashed into the M9 `Active|Paused`
    /// public shape so the existing control-protocol clients don't
    /// have to learn the M10 vocabulary in the same release.
    pub async fn snapshot_status(&self) -> Vec<EnrollmentStatus> {
        let default = self.pool.current_default().await;
        let entries = self.pool.list().await;
        let mut out = Vec::with_capacity(entries.len());
        for (name, handle) in entries {
            let status = handle.current_status().await;
            out.push(EnrollmentStatus {
                name: name.clone(),
                remote_server: handle.entry.remote_server.clone(),
                state: match status.state {
                    RuntimeState::Paused => EnrollmentStatusState::Paused,
                    _ => EnrollmentStatusState::Active,
                },
                spawned_secs: handle.spawned_secs(),
                is_default: default.as_deref() == Some(name.as_str()),
                last_error: status.last_error,
                // §2.4.4: the row's provenance travels with its status so the
                // CLI can distinguish daemon-owned rows from operator rows.
                source: handle.entry.source,
                // Fleet Connect M3: re-mint activity travels with the status for
                // the same reason the error does — it is the difference between
                // "not connected and doing something about it" and "not
                // connected and not".
                remint_attempts: status.remint_attempts,
                remints_succeeded: status.remints_succeeded,
            });
        }
        out
    }

    pub(crate) async fn set_state(&self, name: &str, state: EnrollmentState) -> Option<()> {
        self.pool.set_state(name, state).await
    }
}

/// M11 startup helper: apply §2.3.1 ownership/mode to `enrollments.toml`
/// (if it exists) and to every per-enrollment subdir referenced by the
/// loaded registry. Identity material inside each subdir is also
/// chmodded; if the files have not yet been minted (M14 owns the
/// production connector), the dir alone gets the daemon-only perms.
#[cfg(unix)]
pub fn apply_state_dir_perms(
    paths: &EnrollmentPaths,
    registry: &EnrollmentRegistry,
    groups: &GroupIds,
) -> Result<()> {
    apply_state_dir_perms_with(&LiveFsBackend, paths, registry, groups)
}

/// Same as [`apply_state_dir_perms`] but uses a caller-supplied
/// backend so the unit tests can record the (path, spec) sequence
/// without performing real syscalls.
#[cfg(unix)]
pub fn apply_state_dir_perms_with(
    backend: &dyn perm_setup::PermBackend,
    paths: &EnrollmentPaths,
    registry: &EnrollmentRegistry,
    groups: &GroupIds,
) -> Result<()> {
    let registry_path = paths.registry_path();
    if registry_path.exists() {
        perm_setup::apply_perm_spec(backend, &registry_path, PermTarget::EnrollmentsToml, groups)
            .with_context(|| format!("apply M11 perms to {}", registry_path.display()))?;
    }

    for entry in &registry.enrollments {
        let dir = paths.per_enrollment_dir(&entry.name);
        ensure_per_enrollment_dir(backend, &dir, groups)?;
    }
    Ok(())
}

/// Create `dir` (mode 0700) and chmod/chgrp any existing
/// `identity.{crt,key}` inside it. Idempotent.
#[cfg(unix)]
pub fn ensure_per_enrollment_dir(
    backend: &dyn perm_setup::PermBackend,
    dir: &Path,
    groups: &GroupIds,
) -> Result<()> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("create per-enrollment dir {}", dir.display()))?;
    perm_setup::apply_perm_spec(backend, dir, PermTarget::PerEnrollmentDir, groups)
        .with_context(|| format!("apply M11 perms to dir {}", dir.display()))?;

    for leaf in [
        "identity.crt",
        "identity.key",
        "cert.pem",
        "key.pem",
        "ca.pem",
    ] {
        let p = dir.join(leaf);
        if p.exists() {
            perm_setup::apply_perm_spec(backend, &p, PermTarget::IdentityMaterial, groups)
                .with_context(|| format!("apply M11 perms to {}", p.display()))?;
        }
    }
    Ok(())
}
