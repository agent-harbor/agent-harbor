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
use tracing::info;
// `warn!` is only used from `#[cfg(unix)]` code paths in this file.
#[cfg(unix)]
use tracing::warn;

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
}

impl EnrollmentAgentArgs {
    pub async fn run(self) -> Result<()> {
        let paths =
            EnrollmentPaths::resolve(self.state_dir.as_deref(), self.control_socket.as_deref())
                .context("resolve enrollment-daemon paths")?;

        info!(
            component = "ah-enrollment-daemon",
            state_dir = %paths.state_dir.display(),
            control_socket = %paths.control_socket.display(),
            "starting enrollment-daemon"
        );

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

        let registry = EnrollmentRegistry::load_or_default(&paths.registry_path())
            .context("load enrollments.toml")?;

        // M14: real production connector — files-based identity provider
        // (SPIFFE wiring lands alongside M15's pull-RPC work). Tasks whose
        // identity material is missing still surface a clear error in
        // `ah enroll status`; the daemon stays up so siblings continue
        // to heartbeat.
        let pool_config = PoolConfig::new(Arc::new(ProductionConnector::new()));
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

        state.pool.start(&registry).await;
        state.log_initial_inventory(&registry).await;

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

        tokio::select! {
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

        let _ = server_handle.await;
        let _ = router_handle.await;
        // The ticker exits as soon as `shutdown` is notified, so this
        // await completes promptly. If it doesn't (e.g. the ticker
        // panicked) `tokio::spawn`'s JoinHandle still returns an
        // `Err`, which we drop — the daemon is already exiting.
        let _ = ticker_handle.await;

        info!(component = "ah-enrollment-daemon", "exiting cleanly");
        Ok(())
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
        let triple = self.pool.reload(&new_registry).await;
        *self.registry.write().await = new_registry;
        triple
    }

    /// Snapshot every enrollment's status for the `status` verb. The
    /// runtime `RuntimeState` is squashed into the M9 `Active|Paused`
    /// public shape so the existing control-protocol clients don't
    /// have to learn the M10 vocabulary in the same release.
    pub(crate) async fn snapshot_status(&self) -> Vec<EnrollmentStatus> {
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
