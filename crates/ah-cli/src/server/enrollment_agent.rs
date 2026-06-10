// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server enrollment-agent` — the per-host enrollment-daemon.
//!
//! M9 ships the skeleton: bind the control socket, read the enrollments
//! registry, log each entry, and serve the control-socket protocol so
//! `ah enroll {reload,status,pause,resume,…}` can drive the running
//! daemon over Unix-domain IPC. The actual per-enrollment QUIC pool
//! lands in M10.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use clap::Args;
use tokio::sync::RwLock;
use tracing::info;

use crate::enroll::control_protocol::{self, EnrollmentStatus, EnrollmentStatusState};
use crate::enroll::paths::EnrollmentPaths;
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
            "starting enrollment-daemon (M9 skeleton)"
        );

        std::fs::create_dir_all(&paths.state_dir)
            .with_context(|| format!("create state dir {}", paths.state_dir.display()))?;

        // Load initial registry and announce every entry. M10 replaces
        // this with real QUIC connection bring-up; for M9 we just log.
        let registry = EnrollmentRegistry::load_or_default(&paths.registry_path())
            .context("load enrollments.toml")?;

        let state = Arc::new(DaemonState::new(registry));
        state.log_initial_inventory();

        let listener =
            control_protocol::bind_control_socket(&paths.control_socket).with_context(|| {
                format!("bind control socket at {}", paths.control_socket.display())
            })?;

        info!(
            component = "ah-enrollment-daemon",
            "control socket bound; awaiting reload/status/pause/resume/shutdown verbs"
        );

        let shutdown = Arc::new(tokio::sync::Notify::new());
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

        // Best-effort cleanup: drop the socket file.
        let _ = std::fs::remove_file(&paths.control_socket);

        // Stop accepting new connections; the server task observes the
        // notification and exits on its own.
        let _ = server_handle.await;

        info!(component = "ah-enrollment-daemon", "exiting cleanly");
        Ok(())
    }
}

/// In-memory view of the running enrollment pool. M9 stores just the
/// per-name state + a placeholder "would-connect" log line; M10 will
/// hold real `ConnectionContext` values keyed by name.
pub struct DaemonState {
    pub(crate) registry: RwLock<EnrollmentRegistry>,
    pub(crate) tasks: RwLock<HashMap<String, TaskHandle>>,
    #[allow(dead_code)]
    pub(crate) started_at: Instant,
}

#[derive(Debug, Clone)]
pub(crate) struct TaskHandle {
    pub(crate) remote_server: String,
    pub(crate) state: EnrollmentState,
    pub(crate) spawned_at: Instant,
}

impl DaemonState {
    fn new(registry: EnrollmentRegistry) -> Self {
        let mut tasks = HashMap::new();
        for entry in &registry.enrollments {
            tasks.insert(
                entry.name.clone(),
                TaskHandle {
                    remote_server: entry.remote_server.clone(),
                    state: entry.state,
                    spawned_at: Instant::now(),
                },
            );
        }
        Self {
            registry: RwLock::new(registry),
            tasks: RwLock::new(tasks),
            started_at: Instant::now(),
        }
    }

    fn log_initial_inventory(&self) {
        // Borrow synchronously is fine here — caller is the daemon
        // bootstrap before any clients can race.
        let tasks = self.tasks.try_read().expect("no contention at startup");
        for (name, handle) in tasks.iter() {
            announce_task(name, &handle.remote_server, "initial load");
        }
    }

    /// Diff the on-disk registry against the running task table and
    /// add/remove/update entries to match. Returns the names that were
    /// (added, removed, updated).
    pub(crate) async fn reload(
        &self,
        new_registry: EnrollmentRegistry,
    ) -> (Vec<String>, Vec<String>, Vec<String>) {
        let mut tasks = self.tasks.write().await;
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let mut updated = Vec::new();

        let new_names: std::collections::HashSet<String> =
            new_registry.enrollments.iter().map(|e| e.name.clone()).collect();

        // Drop tasks that disappeared.
        let to_remove: Vec<String> =
            tasks.keys().filter(|k| !new_names.contains(k.as_str())).cloned().collect();
        for name in to_remove {
            tasks.remove(&name);
            removed.push(name);
        }

        // Add or update tasks.
        for entry in &new_registry.enrollments {
            match tasks.get_mut(&entry.name) {
                Some(existing) => {
                    let changed = existing.remote_server != entry.remote_server
                        || existing.state != entry.state;
                    if changed {
                        existing.remote_server = entry.remote_server.clone();
                        existing.state = entry.state;
                        existing.spawned_at = Instant::now();
                        announce_task(&entry.name, &entry.remote_server, "reload (updated)");
                        updated.push(entry.name.clone());
                    }
                }
                None => {
                    tasks.insert(
                        entry.name.clone(),
                        TaskHandle {
                            remote_server: entry.remote_server.clone(),
                            state: entry.state,
                            spawned_at: Instant::now(),
                        },
                    );
                    announce_task(&entry.name, &entry.remote_server, "reload (added)");
                    added.push(entry.name.clone());
                }
            }
        }

        *self.registry.write().await = new_registry;
        (added, removed, updated)
    }

    pub(crate) async fn snapshot_status(&self) -> Vec<EnrollmentStatus> {
        let tasks = self.tasks.read().await;
        let registry = self.registry.read().await;
        let default = registry.default.clone();
        let mut out: Vec<EnrollmentStatus> = tasks
            .iter()
            .map(|(name, handle)| EnrollmentStatus {
                name: name.clone(),
                remote_server: handle.remote_server.clone(),
                state: match handle.state {
                    EnrollmentState::Active => EnrollmentStatusState::Active,
                    EnrollmentState::Paused => EnrollmentStatusState::Paused,
                },
                spawned_secs: handle.spawned_at.elapsed().as_secs(),
                is_default: default.as_deref() == Some(name.as_str()),
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    pub(crate) async fn set_state(&self, name: &str, state: EnrollmentState) -> Option<()> {
        let mut tasks = self.tasks.write().await;
        let handle = tasks.get_mut(name)?;
        handle.state = state;
        handle.spawned_at = Instant::now();
        announce_task(
            name,
            &handle.remote_server,
            match state {
                EnrollmentState::Active => "resume",
                EnrollmentState::Paused => "pause",
            },
        );
        Some(())
    }
}

/// Placeholder until M10 spawns a real per-enrollment QUIC task.
fn announce_task(name: &str, remote_server: &str, reason: &str) {
    info!(
        component = "ah-enrollment-daemon",
        enrollment = %name,
        remote_server = %remote_server,
        reason = %reason,
        "would connect to {}", remote_server
    );
}
