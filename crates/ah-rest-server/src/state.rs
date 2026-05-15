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
use ah_rest_api_contract::{ContextFile, EditorWindowFocusEvent, EditorWindowInfo};
use ah_starting_point::StartingPointProvider;
use chrono::Utc;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::{RwLock, broadcast};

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

#[derive(Clone)]
struct RegisteredEditorWindow {
    info: EditorWindowInfo,
    focus_tx: broadcast::Sender<EditorWindowFocusEvent>,
}

/// Tenant-scoped in-memory broker for editor window focus requests.
///
/// Editor integrations register their current root path and subscribe to their
/// own window's event stream. Other windows can then request focus by ID without
/// needing direct process or OS-window access.
#[derive(Default)]
pub struct EditorWindowRegistry {
    inner: RwLock<HashMap<String, HashMap<String, RegisteredEditorWindow>>>,
}

impl EditorWindowRegistry {
    /// Construct a new empty editor window registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register or refresh one editor window for a tenant.
    pub async fn register(
        &self,
        tenant_id: &str,
        window_id: &str,
        root_branch_path: &str,
        editor: &str,
        label: Option<String>,
    ) -> Result<EditorWindowInfo, String> {
        let window_id = window_id.trim();
        if window_id.is_empty() {
            return Err("window id cannot be empty".to_string());
        }
        let root_branch_path = root_branch_path.trim();
        if root_branch_path.is_empty() {
            return Err("rootBranchPath cannot be empty".to_string());
        }
        if !Path::new(root_branch_path).is_absolute() {
            return Err(format!(
                "rootBranchPath '{}' must be an absolute path",
                root_branch_path
            ));
        }
        let editor = editor.trim();
        if editor.is_empty() {
            return Err("editor cannot be empty".to_string());
        }

        let now = Utc::now();
        let mut guard = self.inner.write().await;
        let tenant_windows = guard.entry(tenant_id.to_string()).or_default();
        let (registered_at, focus_tx) = tenant_windows
            .get(window_id)
            .map(|existing| (existing.info.registered_at, existing.focus_tx.clone()))
            .unwrap_or_else(|| {
                let (tx, _rx) = broadcast::channel(32);
                (now, tx)
            });

        let info = EditorWindowInfo {
            id: window_id.to_string(),
            root_branch_path: root_branch_path.to_string(),
            editor: editor.to_string(),
            label,
            registered_at,
            last_seen_at: now,
        };
        tenant_windows.insert(
            window_id.to_string(),
            RegisteredEditorWindow {
                info: info.clone(),
                focus_tx,
            },
        );
        Ok(info)
    }

    /// List editor windows registered for a tenant.
    pub async fn list(&self, tenant_id: &str) -> Vec<EditorWindowInfo> {
        let guard = self.inner.read().await;
        let mut windows = guard
            .get(tenant_id)
            .map(|windows| windows.values().map(|window| window.info.clone()).collect())
            .unwrap_or_else(Vec::new);
        windows.sort_by(|left: &EditorWindowInfo, right: &EditorWindowInfo| left.id.cmp(&right.id));
        windows
    }

    /// Subscribe to focus events for one registered tenant/window pair.
    pub async fn subscribe(
        &self,
        tenant_id: &str,
        window_id: &str,
    ) -> Option<broadcast::Receiver<EditorWindowFocusEvent>> {
        let guard = self.inner.read().await;
        guard
            .get(tenant_id)
            .and_then(|windows| windows.get(window_id))
            .map(|window| window.focus_tx.subscribe())
    }

    /// Publish a focus event to one registered window.
    pub async fn request_focus(
        &self,
        tenant_id: &str,
        window_id: &str,
    ) -> Option<(EditorWindowFocusEvent, bool)> {
        let guard = self.inner.read().await;
        let window = guard.get(tenant_id).and_then(|windows| windows.get(window_id))?;
        let event = EditorWindowFocusEvent {
            type_: "editor-window-focus".to_string(),
            window_id: window.info.id.clone(),
            root_branch_path: window.info.root_branch_path.clone(),
            requested_at: Utc::now(),
        };
        let delivered = window.focus_tx.send(event.clone()).is_ok();
        Some((event, delivered))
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

    /// Tenant-scoped in-memory editor window focus broker.
    pub editor_windows: Arc<EditorWindowRegistry>,
}
