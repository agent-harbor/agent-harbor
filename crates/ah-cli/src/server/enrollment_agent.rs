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

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use clap::Args;
use tokio::sync::{Notify, RwLock};
use tracing::info;

use crate::enroll::control_protocol::{self, EnrollmentStatus, EnrollmentStatusState};
use crate::enroll::paths::EnrollmentPaths;
use crate::server::enrollment_ipc;
use crate::server::enrollment_pool::{
    EnrollmentPool, IpcRouter, PoolConfig, RuntimeState,
    production_connector::StubProductionConnector,
};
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

        std::fs::create_dir_all(&paths.state_dir)
            .with_context(|| format!("create state dir {}", paths.state_dir.display()))?;

        let registry = EnrollmentRegistry::load_or_default(&paths.registry_path())
            .context("load enrollments.toml")?;

        // Production wiring: stub connector parks each task in `Lost`
        // until M14 lands the real bootstrap-source pickup + SVID
        // write. The daemon stays up so the control socket continues
        // to answer `status`.
        let pool_config = PoolConfig::new(Arc::new(StubProductionConnector));
        let state = Arc::new(DaemonState::new_with_config(pool_config));
        state.pool.start(&registry).await;
        state.log_initial_inventory(&registry).await;

        let listener =
            control_protocol::bind_control_socket(&paths.control_socket).with_context(|| {
                format!("bind control socket at {}", paths.control_socket.display())
            })?;

        let router_socket_path = enrollment_ipc::router_socket_path(&paths.control_socket);
        let router_listener = enrollment_ipc::bind_router_socket(&router_socket_path)
            .with_context(|| format!("bind router socket at {}", router_socket_path.display()))?;

        info!(
            component = "ah-enrollment-daemon",
            router_socket = %router_socket_path.display(),
            "control + router sockets bound"
        );

        let shutdown = Arc::new(Notify::new());
        let registry_path = paths.registry_path();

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
                info!(
                    component = "ah-enrollment-daemon",
                    "shutdown verb received over control socket"
                );
            }
            _ = ctrl_c_fut => {
                info!(component = "ah-enrollment-daemon", "received signal, shutting down");
                shutdown.notify_waiters();
            }
        }

        // Tear down the pool before dropping the sockets so the
        // per-enrollment tasks observe `JoinSet::abort_all` cleanly.
        state.pool.shutdown().await;

        // Best-effort socket cleanup.
        let _ = std::fs::remove_file(&paths.control_socket);
        let _ = std::fs::remove_file(&router_socket_path);

        let _ = server_handle.await;
        let _ = router_handle.await;

        info!(component = "ah-enrollment-daemon", "exiting cleanly");
        Ok(())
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
            });
        }
        out
    }

    pub(crate) async fn set_state(&self, name: &str, state: EnrollmentState) -> Option<()> {
        self.pool.set_state(name, state).await
    }
}
