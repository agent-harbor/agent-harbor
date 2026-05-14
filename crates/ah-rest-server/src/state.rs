// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server state management

use crate::{
    agentfs_snapshots::AgentFsSnapshotManager,
    ahr_events::AhrEventWriterRegistry,
    config::ServerConfig,
    dependencies::{ConversationPdfRenderer, TaskController},
    fleet_assignment::DynamicHostRegistry,
    models::SessionStore,
    sandbox_defaults::SandboxHostCapacityProvider,
    sdk_auth::SdkTokenIssuer,
    tray_metrics::TokenRateAggregator,
};
use ah_domain_types::AgentCatalog;
use ah_local_db::Database;
use ah_rest_api_contract::ContextFile;
use ah_starting_point::StartingPointProvider;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// In-memory registry of task-associated context files declared at task
/// creation time via `CreateTaskRequest.taskContextFiles`.
///
/// The daemon stores the registered list per task ID. The
/// `/api/v1/tasks/{taskId}/context-files` endpoints read from this registry
/// (merged with auto-discovered entries under `<workspace>/.ah/`).
///
/// Thread-safe; readers do not block each other.
#[derive(Default)]
pub struct TaskContextFileRegistry {
    inner: RwLock<HashMap<String, Vec<ContextFile>>>,
}

impl TaskContextFileRegistry {
    /// Construct a new empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register the list of context files for a task. Replaces any
    /// previously registered list for the same task ID. An empty `files`
    /// vector clears the entry.
    pub async fn register(&self, task_id: &str, files: Vec<ContextFile>) {
        let mut guard = self.inner.write().await;
        if files.is_empty() {
            guard.remove(task_id);
        } else {
            guard.insert(task_id.to_string(), files);
        }
    }

    /// Fetch the registered list for a task, or `None` if no list was
    /// registered. Returns a clone so callers don't hold the lock.
    pub async fn get(&self, task_id: &str) -> Option<Vec<ContextFile>> {
        let guard = self.inner.read().await;
        guard.get(task_id).cloned()
    }

    /// Drop the registered list for a task. Returns true if an entry was
    /// removed.
    pub async fn remove(&self, task_id: &str) -> bool {
        let mut guard = self.inner.write().await;
        guard.remove(task_id).is_some()
    }
}

/// Shared server state
#[derive(Clone)]
pub struct AppState {
    /// Database connection
    pub db: Arc<Database>,

    /// Server configuration
    pub config: ServerConfig,

    /// Session store for managing sessions
    pub session_store: Arc<dyn SessionStore>,

    /// AgentFS task-management snapshot service.
    pub agentfs_snapshots: Arc<dyn AgentFsSnapshotManager>,

    /// Optional task controller for lifecycle operations
    pub task_controller: Option<Arc<dyn TaskController>>,

    /// Catalog of available agents/models (used for ACP model discovery)
    pub agent_catalog: Arc<AgentCatalog>,

    /// Mock control state for E2E testing (optional)
    pub mock_control_state: Option<crate::mock_control::MockControlState>,

    /// Starting point provider for workspace snapshot management.
    ///
    /// Provides CRUD operations for session starting points (clean-clone,
    /// clean-build, dirty snapshots). Exposed via the `/api/v1/starting-points`
    /// REST endpoints.
    ///
    /// When `None`, the starting-points endpoints return 501 Not Implemented.
    pub starting_point_provider: Option<Arc<dyn StartingPointProvider>>,

    /// Dynamic host registry for executor fleet management.
    ///
    /// This registry is shared across all REST handlers and can be updated at
    /// runtime (e.g., by QUIC executor enrollment or E2E test setup).
    /// Pre-populated with standard multi-OS hosts for backwards compatibility.
    pub host_registry: Arc<DynamicHostRegistry>,

    /// Provider for executor-host capacity used by sandbox default resolution.
    ///
    /// Production uses the local system provider. Tests can inject fixed
    /// capacities to prove sandbox memory policy is resolved lazily.
    pub sandbox_host_capacity: Arc<dyn SandboxHostCapacityProvider>,

    /// The port this REST server is listening on, for passing to the loop driver.
    ///
    /// Set after binding so that the `AgentHarborExecutor` can tell the loop
    /// driver where to connect back to the REST API.
    pub server_port: Option<u16>,

    /// AHR event writer registry for persisting session events to AHR files.
    ///
    /// When `Some`, session events are written to per-session `events.ahr` files
    /// according to the configured `EventStoragePolicy`. When `None`, AHR event
    /// writing is disabled (e.g., no recordings_dir configured).
    pub ahr_event_writers: Option<Arc<AhrEventWriterRegistry>>,

    /// Tray-icon token-rate aggregator (M8).
    ///
    /// When `Some`, the `GET /api/v1/metrics/tokens` SSE endpoint emits
    /// `TrayActivity` snapshots driven by this aggregator. When `None`,
    /// the endpoint returns 503; the daemon constructs and shares the
    /// aggregator with its recording aggregator.
    pub tray_metrics: Option<Arc<TokenRateAggregator>>,

    /// In-memory registry of task-associated context files declared at
    /// task creation time. Populated by `POST /api/v1/tasks` whenever
    /// the request body includes `taskContextFiles`, and read by the
    /// `GET/PUT/POST /api/v1/tasks/{taskId}/context-files[/{name}[/append]]`
    /// endpoints.
    pub task_context_files: Arc<TaskContextFileRegistry>,

    /// Optional renderer for raw PDF conversation exports.
    ///
    /// When absent, `format=pdf` returns 501 and platform capabilities report
    /// `pdfExport: false`.
    pub pdf_renderer: Option<Arc<dyn ConversationPdfRenderer>>,

    /// Signer/verifier for task-scoped Manager SDK credentials.
    pub sdk_tokens: Arc<SdkTokenIssuer>,
}
