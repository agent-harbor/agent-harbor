// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dependency wiring for the REST server

use crate::{
    ahr_events::AhrEventWriterRegistry,
    config::ServerConfig,
    executor::TaskExecutor,
    models::{DatabaseSessionStore, SessionStore},
    state::AppState,
};
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_local_db::Database;
use anyhow::Result;
use async_trait::async_trait;
use std::{path::PathBuf, sync::Arc};
use tokio::sync::broadcast;

/// Task control surface that can be injected into handlers
#[async_trait]
pub trait TaskController: Send + Sync {
    /// Stop a running task/session
    async fn stop_task(&self, session_id: &str) -> anyhow::Result<()>;

    /// Pause a running task/session (best-effort; may be a no-op if backend lacks support).
    async fn pause_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// Resume a paused task/session (best-effort; may be a no-op if backend lacks support).
    async fn resume_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// Inject a user/system message into a running task (best-effort, may noop if backend
    /// does not support live message delivery yet).
    async fn inject_message(&self, _session_id: &str, _message: &str) -> anyhow::Result<()> {
        Ok(())
    }

    /// Inject raw bytes into the PTY (no newline).
    async fn inject_bytes(&self, _session_id: &str, _bytes: &[u8]) -> anyhow::Result<()> {
        Ok(())
    }

    /// Optional follower session socket path for attaching terminals.
    async fn session_socket_path(&self, _session_id: &str) -> anyhow::Result<Option<PathBuf>> {
        Ok(None)
    }

    /// Subscribe to PTY stream for a session, returning backlog and a live receiver.
    /// Default is unimplemented for backends that do not expose PTY data.
    async fn subscribe_pty(
        &self,
        _session_id: &str,
    ) -> anyhow::Result<(
        Vec<TaskManagerMessage>,
        broadcast::Receiver<TaskManagerMessage>,
    )> {
        Err(anyhow::anyhow!(
            "PTY subscription not supported by this TaskController"
        ))
    }
}

#[async_trait]
impl TaskController for TaskExecutor {
    async fn stop_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.stop_task(session_id).await?;
        Ok(())
    }

    async fn pause_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.pause_task(session_id).await
    }

    async fn resume_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.resume_task(session_id).await
    }

    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        self.inject_message(session_id, message).await
    }

    async fn inject_bytes(&self, session_id: &str, bytes: &[u8]) -> anyhow::Result<()> {
        self.inject_bytes(session_id, bytes).await
    }

    async fn session_socket_path(&self, session_id: &str) -> anyhow::Result<Option<PathBuf>> {
        Ok(TaskExecutor::session_socket_path(self, session_id).await)
    }

    async fn subscribe_pty(
        &self,
        session_id: &str,
    ) -> anyhow::Result<(
        Vec<TaskManagerMessage>,
        broadcast::Receiver<TaskManagerMessage>,
    )> {
        TaskExecutor::subscribe_pty(self, session_id).await
    }
}

/// Default dependency builder that mirrors the legacy in-process setup
pub struct DefaultServerDependencies {
    state: AppState,
    executor_abort_handle: tokio::task::AbortHandle,
}

impl DefaultServerDependencies {
    /// Build default dependencies (SQLite + TaskExecutor) and start background workers
    pub async fn new(config: ServerConfig) -> Result<Self> {
        let db = if config.database_path == ":memory:" {
            Arc::new(Database::open_in_memory().await?)
        } else {
            // Ensure the database path has a proper URL scheme prefix.
            // If a raw path is provided (e.g., "/path/to/db.sqlite"), we add "sqlite:".
            // If it already has a scheme (e.g., "sqlite:" or "postgres:"), use as-is.
            let db_url = if config.database_path.starts_with("sqlite:")
                || config.database_path.starts_with("postgres:")
                || config.database_path.starts_with("postgresql:")
            {
                config.database_path.clone()
            } else {
                format!("sqlite:{}", config.database_path)
            };
            Arc::new(Database::open(&db_url, &Default::default()).await?)
        };

        // Create AHR event writer registry if recordings directory is configured
        let ahr_event_writers = config.recordings_dir.as_ref().map(|recordings_dir| {
            Arc::new(AhrEventWriterRegistry::new(
                recordings_dir.clone(),
                config.event_storage_policy,
            ))
        });

        let session_store = if let Some(ref writers) = ahr_event_writers {
            Arc::new(DatabaseSessionStore::with_ahr_writers(
                Arc::clone(&db),
                Arc::clone(writers),
            ))
        } else {
            Arc::new(DatabaseSessionStore::new(Arc::clone(&db)))
        };

        let task_executor = Arc::new(TaskExecutor::new(
            Arc::clone(&db),
            Arc::clone(&session_store),
            config.config_file.clone(),
        ));
        let executor_abort_handle = task_executor.start();

        let session_store_trait: Arc<dyn SessionStore> = session_store.clone();
        let task_controller: Arc<dyn TaskController> = task_executor.clone();

        // For now, use the baked-in default catalog; once remote discovery is wired,
        // this can be constructed from configuration.
        let agent_catalog = Arc::new(ah_core::agent_catalog::RemoteAgentCatalog::default_catalog());

        let state = AppState {
            db,
            config,
            session_store: session_store_trait,
            task_controller: Some(task_controller),
            agent_catalog,
            mock_control_state: None,
            starting_point_provider: None,
            host_registry: Arc::new(
                crate::fleet_assignment::DynamicHostRegistry::with_standard_hosts(),
            ),
            server_port: None,
            ahr_event_writers,
            tray_metrics: None,
            task_context_files: Arc::new(crate::state::TaskContextFileRegistry::new()),
        };

        Ok(Self {
            state,
            executor_abort_handle,
        })
    }

    /// Consume the dependency builder and return the resulting app state.
    ///
    /// The executor abort handle is intentionally dropped here — in production
    /// the executor runs for the lifetime of the process. Use
    /// `into_state_with_abort_handles()` in tests where cleanup matters.
    pub fn into_state(self) -> AppState {
        self.state
    }

    /// Consume the dependency builder, returning state and abort handles for cleanup.
    ///
    /// The returned abort handles allow tests to cancel background tasks
    /// (e.g. the TaskExecutor poll loop) so the tokio runtime can shut down.
    pub fn into_state_with_abort_handles(self) -> (AppState, Vec<tokio::task::AbortHandle>) {
        (self.state, vec![self.executor_abort_handle])
    }
}
