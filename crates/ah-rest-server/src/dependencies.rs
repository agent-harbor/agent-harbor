// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dependency wiring for the REST server

use crate::{
    agentfs_snapshots::AgentFsSnapshotService,
    ahr_events::AhrEventWriterRegistry,
    config::ServerConfig,
    executor::TaskExecutor,
    models::{DatabaseSessionStore, SessionStore},
    state::AppState,
};
use ah_core::channel_registry::ChannelRegistry;
use ah_core::communication::ChannelRouter;
use ah_core::task_manager_wire::TaskManagerMessage;
use ah_local_db::Database;
use anyhow::Result;
use async_trait::async_trait;
use std::{path::PathBuf, sync::Arc};
use tokio::sync::broadcast;

/// Injectable renderer for converting deterministic conversation HTML into PDF bytes.
///
/// Production deployments can wire a headless-browser implementation here.
/// Tests can provide a fake renderer without shelling out to a global command.
#[async_trait]
pub trait ConversationPdfRenderer: Send + Sync {
    async fn render_pdf(&self, html: &str) -> anyhow::Result<Vec<u8>>;
}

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

    /// Force-cancel a running task/session.
    ///
    /// This is stronger than `stop_task`: implementations should terminate the
    /// underlying runtime and leave durable session history in a cancelled state.
    async fn cancel_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.stop_task(session_id).await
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

    async fn cancel_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.cancel_task(session_id).await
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
    executor_abort_handle: Option<tokio::task::AbortHandle>,
}

impl DefaultServerDependencies {
    /// Build default dependencies (SQLite + TaskExecutor) and start background workers
    pub async fn new(config: ServerConfig) -> Result<Self> {
        Self::build(config, true).await
    }

    /// Build dependencies for read-only replay/inspection.
    ///
    /// This wires the same database and session-store stack as `new()`, but does
    /// not start the task executor. Historical replay servers must not pick up
    /// queued persisted sessions and execute them as fresh work.
    pub async fn new_read_only(config: ServerConfig) -> Result<Self> {
        Self::build(config, false).await
    }

    async fn build(config: ServerConfig, start_executor: bool) -> Result<Self> {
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

        let (task_controller, executor_abort_handle): (
            Option<Arc<dyn TaskController>>,
            Option<tokio::task::AbortHandle>,
        ) = if start_executor {
            let task_executor = Arc::new(TaskExecutor::with_agent_env_overrides(
                Arc::clone(&db),
                Arc::clone(&session_store),
                config.config_file.clone(),
                config.execution.agent_env_overrides.clone(),
            ));
            let executor_abort_handle = task_executor.start();
            let task_controller: Arc<dyn TaskController> = task_executor.clone();
            (Some(task_controller), Some(executor_abort_handle))
        } else {
            (None, None)
        };

        let session_store_trait: Arc<dyn SessionStore> = session_store.clone();

        // For now, use the baked-in default catalog; once remote discovery is wired,
        // this can be constructed from configuration.
        let agent_catalog = Arc::new(ah_core::agent_catalog::RemoteAgentCatalog::default_catalog());
        let agentfs_snapshots = Arc::new(AgentFsSnapshotService::for_config(&config)?);
        let channel_router = build_initial_channel_router(&config);

        let state = AppState {
            db,
            config,
            session_store: session_store_trait,
            agentfs_snapshots,
            task_controller,
            agent_catalog,
            mock_control_state: None,
            starting_point_provider: None,
            starting_point_ownership: Arc::new(crate::state::StartingPointOwnershipRegistry::new()),
            host_registry: Arc::new(
                crate::fleet_assignment::DynamicHostRegistry::with_standard_hosts(),
            ),
            sandbox_host_capacity: Arc::new(
                crate::sandbox_defaults::SystemSandboxHostCapacityProvider,
            ),
            server_port: None,
            ahr_event_writers,
            tray_metrics: None,
            task_context_files: Arc::new(crate::state::TaskContextFileRegistry::new()),
            pdf_renderer: None,
            sdk_tokens: Arc::new(crate::sdk_auth::SdkTokenIssuer::new_ephemeral()),
            editor_windows: Arc::new(crate::state::EditorWindowRegistry::new()),
            voice_always_on: Arc::new(crate::state::VoiceAlwaysOnStore::new()),
            voice_calls: Arc::new(crate::state::VoiceCallStore::new()),
            manager_thinking_assistants: Arc::new(
                crate::state::ManagerThinkingAssistantStore::new(),
            ),
            hosted_platform: Arc::new(crate::state::HostedPlatformStore::new()),
            channel_router,
        };

        Ok(Self {
            state,
            executor_abort_handle,
        })
    }

    /// Consume the dependency builder and return the resulting app state.
    ///
    /// Any executor abort handle is intentionally dropped here — in production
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
        (self.state, self.executor_abort_handle.into_iter().collect())
    }
}

/// Build the shared `ChannelRouter` for the workspace at server startup.
///
/// Loads `.ah/channels.toml` from the configured `workspace_root` (or cwd
/// fallback) and constructs the router via
/// [`ChannelRouter::from_registry`].  An empty registry yields a router
/// with only the built-in `CliChannel`.
///
/// In multi-tenant deployments only the SingleUser registry is used here;
/// per-tenant channel routing is a follow-up.
pub(crate) fn build_initial_channel_router(config: &ServerConfig) -> Arc<ChannelRouter> {
    let workspace_root = config
        .workspace_root
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let registry = ChannelRegistry::load(&workspace_root);
    Arc::new(ChannelRouter::from_registry(&registry))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_only_dependencies_do_not_start_executor_or_task_controller() -> anyhow::Result<()>
    {
        let config = ServerConfig {
            database_path: ":memory:".to_string(),
            ..Default::default()
        };

        let deps = DefaultServerDependencies::new_read_only(config).await?;
        let (state, abort_handles) = deps.into_state_with_abort_handles();

        assert!(
            state.task_controller.is_none(),
            "read-only dependencies should not expose live task controls"
        );
        assert!(
            abort_handles.is_empty(),
            "read-only dependencies should not start executor background tasks"
        );

        Ok(())
    }
}
