// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! JSON-RPC control socket for CLI-to-TUI communication.
//!
//! The control socket allows the `ah` CLI to send commands to a running TUI
//! dashboard over a Unix domain socket. This enables external agents to
//! create tasks, list sessions, stop tasks, and inject input — with changes
//! reflected in the live TUI immediately.
//!
//! ## Protocol
//!
//! Length-prefixed JSON (4-byte little-endian length + JSON payload).
//!
//! ```text
//! Request:  {"id": 1, "method": "task.list", "params": {...}}
//! Response: {"id": 1, "result": {...}} or {"id": 1, "error": {"code": N, "message": "..."}}
//! ```
//!
//! ## Socket location
//!
//! `socket_dir().join("tui-control.sock")` — uses the existing `socket_dir()`
//! from [`crate::task_manager_wire`].

use crate::task_manager::{StartingPoint, TaskLaunchParams, TaskManager, TaskStopResult};
use ah_local_db::{SessionStore, TaskFilter, TaskId, TaskStore, TenantContext};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{debug, error, info, warn};

// ---------------------------------------------------------------------------
// Socket path helpers
// ---------------------------------------------------------------------------

/// Returns the well-known path for the TUI control socket.
///
/// This mirrors the socket layout used by `task_manager_wire::socket_dir()` but
/// with a dedicated filename so the control socket can coexist alongside the
/// recorder IPC socket.
pub fn control_socket_path() -> PathBuf {
    let instance_name = std::env::var("AH_INSTANCE_NAME").ok();
    control_socket_path_for_name(instance_name.as_deref())
}

/// Returns the control socket path for an explicit dashboard instance name.
pub fn control_socket_path_for_name(name: Option<&str>) -> PathBuf {
    let filename = match name {
        Some(name) if !name.is_empty() => format!("tui-control-{name}.sock"),
        _ => "tui-control.sock".to_string(),
    };
    crate::task_manager_wire::socket_dir().join(filename)
}

// ---------------------------------------------------------------------------
// JSON-RPC request / response types
// ---------------------------------------------------------------------------

/// A JSON-RPC style request from the CLI to the TUI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlRequest {
    /// Request identifier (echoed in the response).
    pub id: u64,
    /// Method name: "task.list", "task.stop", "session.list", etc.
    pub method: String,
    /// Method parameters (method-specific JSON object).
    #[serde(default)]
    pub params: serde_json::Value,
}

/// A JSON-RPC style response from the TUI to the CLI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlResponse {
    /// Echoed request identifier.
    pub id: u64,
    /// Successful result payload (mutually exclusive with `error`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    /// Error payload (mutually exclusive with `result`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ControlError>,
}

/// Error payload within a [`ControlResponse`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlError {
    pub code: i32,
    pub message: String,
}

impl ControlResponse {
    /// Build a success response.
    pub fn ok(id: u64, result: serde_json::Value) -> Self {
        Self {
            id,
            result: Some(result),
            error: None,
        }
    }

    /// Build an error response.
    pub fn err(id: u64, code: i32, message: impl Into<String>) -> Self {
        Self {
            id,
            result: None,
            error: Some(ControlError {
                code,
                message: message.into(),
            }),
        }
    }
}

// ---------------------------------------------------------------------------
// Wire helpers — length-prefixed JSON
// ---------------------------------------------------------------------------

/// Write a length-prefixed JSON message to an async writer.
pub async fn write_message<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    msg: &impl Serialize,
) -> std::io::Result<()> {
    let payload = serde_json::to_vec(msg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let len = (payload.len() as u32).to_le_bytes();
    writer.write_all(&len).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Read a length-prefixed JSON message from an async reader.
pub async fn read_message<R: AsyncReadExt + Unpin, T: serde::de::DeserializeOwned>(
    reader: &mut R,
) -> std::io::Result<T> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_le_bytes(len_buf) as usize;

    // Guard against oversized messages (16 MiB limit)
    if len > 16 * 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("Message too large: {} bytes", len),
        ));
    }

    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    serde_json::from_slice(&buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

// ---------------------------------------------------------------------------
// Server
// ---------------------------------------------------------------------------

/// Hooks that let a running TUI expose richer live-dashboard automation.
type DashboardBridgeFn =
    dyn Fn(&serde_json::Value) -> Result<serde_json::Value, String> + Send + Sync;

#[derive(Clone)]
pub struct DashboardControlBridge {
    /// Produce an inspect snapshot for the current dashboard state.
    pub inspect: Arc<DashboardBridgeFn>,
    /// Resolve a click target and dispatch the click into the live dashboard UI.
    pub click: Arc<DashboardBridgeFn>,
    /// Inject normalized keyboard input into the live dashboard UI.
    pub key_input: Arc<DashboardBridgeFn>,
    /// Replace the contents of a live dashboard draft textarea.
    pub draft_set_text: Arc<DashboardBridgeFn>,
    /// Replace the selected agent set on a live dashboard draft.
    pub draft_set_agents: Arc<DashboardBridgeFn>,
    /// Normalize the live dashboard draft set (e.g. keep one clean draft).
    pub draft_reset: Arc<DashboardBridgeFn>,
}

/// Configuration for the control socket server.
pub struct ControlServerConfig {
    /// The task manager instance (same one driving the TUI ViewModel).
    pub task_manager: Arc<dyn TaskManager>,
    /// Sender for notifying the TUI event loop that something changed.
    /// The server sends `()` on mutation to trigger a redraw.
    pub refresh_tx: Option<crossbeam_channel::Sender<()>>,
    /// Optional bridge for richer live-dashboard automation like inspect/click.
    pub dashboard_bridge: Option<DashboardControlBridge>,
}

/// Spawn the control socket server as a background tokio task.
///
/// Returns a `JoinHandle` and the socket path. The server cleans up the
/// socket file when the handle is dropped or the task exits.
pub fn spawn_control_server(config: ControlServerConfig) -> (tokio::task::JoinHandle<()>, PathBuf) {
    let socket_path = control_socket_path();

    // Remove stale socket file from a previous run
    let _ = std::fs::remove_file(&socket_path);

    // Ensure the parent directory exists
    if let Some(parent) = socket_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let path_clone = socket_path.clone();
    let handle = tokio::spawn(async move {
        if let Err(e) = run_server(&path_clone, config).await {
            error!("Control socket server exited with error: {}", e);
        }
        // Clean up socket file on exit
        let _ = std::fs::remove_file(&path_clone);
    });

    (handle, socket_path)
}

/// Run the control socket server loop.
async fn run_server(path: &Path, config: ControlServerConfig) -> std::io::Result<()> {
    let mut listener = ah_ipc::IpcListener::bind(path)?;
    info!("Control socket listening on {}", path.display());

    // Set socket permissions to owner-only (0700) on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }

    let task_manager = config.task_manager;
    let refresh_tx = config.refresh_tx;
    let dashboard_bridge = config.dashboard_bridge;

    loop {
        match listener.accept().await {
            Ok(stream) => {
                let tm = task_manager.clone();
                let rtx = refresh_tx.clone();
                let bridge = dashboard_bridge.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_connection(stream, tm, rtx, bridge).await {
                        debug!("Control socket connection error: {}", e);
                    }
                });
            }
            Err(e) => {
                warn!("Control socket accept error: {}", e);
                // Brief backoff to avoid busy-looping on persistent errors
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    }
}

/// Handle a single client connection (may serve multiple requests).
async fn handle_connection(
    mut stream: ah_ipc::BoxedIpcStream,
    task_manager: Arc<dyn TaskManager>,
    refresh_tx: Option<crossbeam_channel::Sender<()>>,
    dashboard_bridge: Option<DashboardControlBridge>,
) -> std::io::Result<()> {
    loop {
        let req: ControlRequest = match read_message(&mut stream).await {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                // Client disconnected cleanly
                return Ok(());
            }
            Err(e) => return Err(e),
        };

        let response = dispatch_request(&req, &task_manager, &refresh_tx, &dashboard_bridge).await;
        write_message(&mut stream, &response).await?;
    }
}

/// Route a request to the correct handler.
async fn dispatch_request(
    req: &ControlRequest,
    task_manager: &Arc<dyn TaskManager>,
    refresh_tx: &Option<crossbeam_channel::Sender<()>>,
    dashboard_bridge: &Option<DashboardControlBridge>,
) -> ControlResponse {
    match req.method.as_str() {
        "task.list" => handle_task_list(req).await,
        "task.create" => {
            let resp = handle_task_create(req, task_manager).await;
            notify_refresh(refresh_tx);
            resp
        }
        "task.stop" => {
            let resp = handle_task_stop(req, task_manager).await;
            notify_refresh(refresh_tx);
            resp
        }
        "session.list" => handle_session_list(req).await,
        "session.status" => handle_session_status(req).await,
        "session.inject_input" => handle_session_inject_input(req, task_manager).await,
        "tui.inspect" => handle_tui_inspect(req, dashboard_bridge),
        "tui.click" => handle_tui_click(req, dashboard_bridge),
        "tui.key_input" => handle_tui_key_input(req, dashboard_bridge),
        "tui.draft.set_text" => handle_tui_draft_set_text(req, dashboard_bridge),
        "tui.draft.set_agents" => handle_tui_draft_set_agents(req, dashboard_bridge),
        "tui.draft.reset" => handle_tui_draft_reset(req, dashboard_bridge),
        "tui.refresh" => {
            notify_refresh(refresh_tx);
            ControlResponse::ok(req.id, serde_json::json!({"refreshed": true}))
        }
        _ => ControlResponse::err(req.id, -32601, format!("Unknown method: {}", req.method)),
    }
}

/// Send a refresh notification to the TUI event loop.
fn notify_refresh(refresh_tx: &Option<crossbeam_channel::Sender<()>>) {
    if let Some(tx) = refresh_tx {
        let _ = tx.send(());
    }
}

// ---------------------------------------------------------------------------
// Request handlers
// ---------------------------------------------------------------------------

async fn handle_task_list(req: &ControlRequest) -> ControlResponse {
    let status = req.params.get("status").and_then(|v| v.as_str()).map(String::from);
    let limit = req.params.get("limit").and_then(|v| v.as_i64());

    let result = async {
        let db = ah_local_db::Database::open_default()
            .await
            .map_err(|e| format!("DB error: {}", e))?;
        let tenant_ctx = TenantContext::default();
        let task_store = TaskStore::new(db.pool(), &tenant_ctx);

        let filter = TaskFilter {
            status,
            limit,
            ..Default::default()
        };
        let tasks = task_store.list(&filter).await.map_err(|e| format!("Query error: {}", e))?;

        let items: Vec<serde_json::Value> = tasks
            .iter()
            .map(|t| {
                serde_json::json!({
                    "id": t.id.0,
                    "prompt": t.prompt,
                    "status": t.status,
                    "workspace_path": t.workspace_path,
                    "created_at": t.created_at,
                    "updated_at": t.updated_at,
                })
            })
            .collect();

        Ok::<_, String>(serde_json::json!(items))
    }
    .await;

    match result {
        Ok(v) => ControlResponse::ok(req.id, v),
        Err(msg) => ControlResponse::err(req.id, -32000, msg),
    }
}

/// Create and launch a task through the TUI's TaskManager.
///
/// Required JSON params:
/// - `repository` (string): Path or URL of the repository
/// - `branch` (string): Branch name to work on
/// - `description` (string): Task prompt/description
/// - `models` (array): Agent configurations (see `AgentChoice` schema)
///
/// Optional params:
/// - `task_id` (string): Custom task ID (auto-generated if omitted)
/// - `headless` (bool): Run without TTY (default: true for CLI-originated tasks)
async fn handle_task_create(
    req: &ControlRequest,
    task_manager: &Arc<dyn TaskManager>,
) -> ControlResponse {
    let result = async {
        let params = &req.params;

        // Extract required fields
        let repository = params
            .get("repository")
            .and_then(|v| v.as_str())
            .ok_or("Missing required param: repository")?;
        let branch = params
            .get("branch")
            .and_then(|v| v.as_str())
            .ok_or("Missing required param: branch")?;
        let description = params
            .get("description")
            .and_then(|v| v.as_str())
            .ok_or("Missing required param: description")?;
        let models_json = params
            .get("models")
            .ok_or("Missing required param: models")?;

        // Deserialize agent choices from JSON
        let models: Vec<ah_domain_types::AgentChoice> =
            serde_json::from_value(models_json.clone())
                .map_err(|e| format!("Invalid models param: {}", e))?;

        if models.is_empty() {
            return Err("models array must contain at least one agent".to_string());
        }

        // Build TaskLaunchParams via the builder
        let task_id = params
            .get("task_id")
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        let mut builder = TaskLaunchParams::builder()
            .starting_point(StartingPoint::RepositoryBranch {
                repository: repository.to_string(),
                branch: branch.to_string(),
            })
            .description(description.to_string())
            .agents(models)
            .task_id(task_id.clone())
            .headless(true);

        // Apply optional overrides
        if let Some(true) = params.get("record").and_then(|v| v.as_bool()) {
            builder = builder.record(true);
        }

        let launch_params = builder
            .build()
            .map_err(|e| format!("Failed to build launch params: {}", e))?;

        // Launch through the TaskManager
        let result = task_manager.launch_task(launch_params).await;

        match result {
            crate::task_manager::TaskLaunchResult::Success {
                session_ids,
                working_dirs,
            } => Ok(serde_json::json!({
                "task_id": task_id,
                "session_ids": session_ids,
                "working_dirs": working_dirs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            })),
            crate::task_manager::TaskLaunchResult::Failure { error } => {
                Err(format!("Task launch failed: {}", error))
            }
        }
    }
    .await;

    match result {
        Ok(v) => ControlResponse::ok(req.id, v),
        Err(msg) => ControlResponse::err(req.id, -32000, msg),
    }
}

async fn handle_task_stop(
    req: &ControlRequest,
    task_manager: &Arc<dyn TaskManager>,
) -> ControlResponse {
    let Some(task_id) = req.params.get("task_id").and_then(|v| v.as_str()) else {
        return ControlResponse::err(req.id, -32602, "Missing required param: task_id");
    };

    let force = req.params.get("force").and_then(|v| v.as_bool()).unwrap_or(false);

    let result = if force {
        task_manager.clear_task(task_id).await
    } else {
        task_manager.stop_task(task_id).await
    };

    match result {
        TaskStopResult::Success => ControlResponse::ok(
            req.id,
            serde_json::json!({"stopped": true, "task_id": task_id}),
        ),
        TaskStopResult::Failure { error } => ControlResponse::err(req.id, -32000, error),
    }
}

async fn handle_session_list(req: &ControlRequest) -> ControlResponse {
    let task_id = req.params.get("task_id").and_then(|v| v.as_str()).map(String::from);

    let result = async {
        let db = ah_local_db::Database::open_default()
            .await
            .map_err(|e| format!("DB error: {}", e))?;
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);

        let sessions = if let Some(ref tid) = task_id {
            session_store
                .list_by_task(&TaskId(tid.clone()))
                .await
                .map_err(|e| format!("Query error: {}", e))?
        } else {
            session_store.list().await.map_err(|e| format!("Query error: {}", e))?
        };

        let items: Vec<serde_json::Value> = sessions
            .iter()
            .map(|s| {
                serde_json::json!({
                    "id": s.id,
                    "task_id": s.task_id,
                    "status": s.status,
                    "workspace_path": s.workspace_path,
                    "log_path": s.log_path,
                    "pid_agent": s.pid_agent,
                    "started_at": s.started_at,
                    "ended_at": s.ended_at,
                })
            })
            .collect();

        Ok::<_, String>(serde_json::json!(items))
    }
    .await;

    match result {
        Ok(v) => ControlResponse::ok(req.id, v),
        Err(msg) => ControlResponse::err(req.id, -32000, msg),
    }
}

async fn handle_session_status(req: &ControlRequest) -> ControlResponse {
    let Some(session_id) = req.params.get("session_id").and_then(|v| v.as_str()) else {
        return ControlResponse::err(req.id, -32602, "Missing required param: session_id");
    };

    let result = async {
        let db = ah_local_db::Database::open_default()
            .await
            .map_err(|e| format!("DB error: {}", e))?;
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);

        let session = session_store
            .get(session_id)
            .await
            .map_err(|e| format!("Query error: {}", e))?
            .ok_or_else(|| format!("Session '{}' not found", session_id))?;

        Ok::<_, String>(serde_json::json!({
            "id": session.id,
            "task_id": session.task_id,
            "status": session.status,
            "workspace_path": session.workspace_path,
            "log_path": session.log_path,
            "pid_agent": session.pid_agent,
            "multiplexer_kind": session.multiplexer_kind,
            "mux_session": session.mux_session,
            "mux_window": session.mux_window,
            "started_at": session.started_at,
            "ended_at": session.ended_at,
        }))
    }
    .await;

    match result {
        Ok(v) => ControlResponse::ok(req.id, v),
        Err(msg) => ControlResponse::err(req.id, -32000, msg),
    }
}

async fn handle_session_inject_input(
    req: &ControlRequest,
    task_manager: &Arc<dyn TaskManager>,
) -> ControlResponse {
    let Some(session_id) = req.params.get("session_id").and_then(|v| v.as_str()) else {
        return ControlResponse::err(req.id, -32602, "Missing required param: session_id");
    };
    let Some(input) = req.params.get("input").and_then(|v| v.as_str()) else {
        return ControlResponse::err(req.id, -32602, "Missing required param: input");
    };

    // Use the task manager's inject_input if available. The LocalTaskManager
    // routes input through the recorder sender for the given session. We call
    // stop_task with a special approach — actually we need a dedicated method.
    // For now, route through the existing InjectInput message if the task
    // manager supports it directly.
    //
    // The TaskManager trait doesn't expose inject_input directly, so we
    // dispatch it as a stop_task call that sends the raw bytes instead of
    // Ctrl-C. This is a pragmatic bridge until the trait is extended.
    //
    // For now, fall back to tmux send-keys.
    let result = async {
        let db = ah_local_db::Database::open_default()
            .await
            .map_err(|e| format!("DB error: {}", e))?;
        let tenant_ctx = TenantContext::default();
        let session_store = SessionStore::new(db.pool(), &tenant_ctx);

        let session = session_store
            .get(session_id)
            .await
            .map_err(|e| format!("Query error: {}", e))?
            .ok_or_else(|| format!("Session '{}' not found", session_id))?;

        let mut pane_target = None;
        let pane_output = ah_mux::tmux::tmux_command()
            .args([
                "list-panes",
                "-a",
                "-F",
                "#{pane_id}\t#{pane_dead}\t#{@ah_session_id}",
            ])
            .output()
            .map_err(|e| format!("Failed to enumerate tmux panes: {}", e))?;

        if pane_output.status.success() {
            let mut dead_match = None;
            for line in String::from_utf8_lossy(&pane_output.stdout).lines() {
                let mut parts = line.splitn(3, '\t');
                let pane_id = parts.next().unwrap_or("").trim();
                let pane_dead = parts.next().unwrap_or("").trim() == "1";
                let tagged_session_id = parts.next().unwrap_or("").trim();
                if pane_id.is_empty() || tagged_session_id != session_id {
                    continue;
                }
                if !pane_dead {
                    pane_target = Some(pane_id.to_string());
                    break;
                }
                if dead_match.is_none() {
                    dead_match = Some(pane_id.to_string());
                }
            }
            if pane_target.is_none() {
                pane_target = dead_match;
            }
        }

        if pane_target.is_none() {
            if let (Some(ref mux_session), Some(mux_window)) =
                (&session.mux_session, session.mux_window)
            {
                pane_target = Some(format!("{}:{}", mux_session, mux_window));
            }
        }

        if let Some(target) = pane_target {
            let output = ah_mux::tmux::tmux_command()
                .args(["send-keys", "-t", &target, "-l", input])
                .output()
                .map_err(|e| format!("Failed to run tmux: {}", e))?;

            if output.status.success() {
                return Ok(serde_json::json!({
                    "injected": true,
                    "session_id": session_id,
                    "target": target,
                }));
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("tmux send-keys failed: {}", stderr));
        }

        Err(format!(
            "Session '{}' has no tmux pane info for input injection",
            session_id
        ))
    }
    .await;

    // Suppress unused variable warning — task_manager will be used when the
    // TaskManager trait gains an inject_input() method.
    let _ = task_manager;

    match result {
        Ok(v) => ControlResponse::ok(req.id, v),
        Err(msg) => ControlResponse::err(req.id, -32000, msg),
    }
}

fn handle_tui_inspect(
    req: &ControlRequest,
    dashboard_bridge: &Option<DashboardControlBridge>,
) -> ControlResponse {
    let Some(bridge) = dashboard_bridge else {
        return ControlResponse::err(req.id, -32601, "Dashboard inspect is not available");
    };

    match (bridge.inspect)(&req.params) {
        Ok(value) => ControlResponse::ok(req.id, value),
        Err(message) => ControlResponse::err(req.id, -32000, message),
    }
}

fn handle_tui_click(
    req: &ControlRequest,
    dashboard_bridge: &Option<DashboardControlBridge>,
) -> ControlResponse {
    let Some(bridge) = dashboard_bridge else {
        return ControlResponse::err(req.id, -32601, "Dashboard click is not available");
    };

    match (bridge.click)(&req.params) {
        Ok(value) => ControlResponse::ok(req.id, value),
        Err(message) => ControlResponse::err(req.id, -32000, message),
    }
}

fn handle_tui_key_input(
    req: &ControlRequest,
    dashboard_bridge: &Option<DashboardControlBridge>,
) -> ControlResponse {
    let Some(bridge) = dashboard_bridge else {
        return ControlResponse::err(req.id, -32601, "Dashboard key input is not available");
    };

    match (bridge.key_input)(&req.params) {
        Ok(value) => ControlResponse::ok(req.id, value),
        Err(message) => ControlResponse::err(req.id, -32000, message),
    }
}

fn handle_tui_draft_set_text(
    req: &ControlRequest,
    dashboard_bridge: &Option<DashboardControlBridge>,
) -> ControlResponse {
    let Some(bridge) = dashboard_bridge else {
        return ControlResponse::err(req.id, -32601, "Dashboard draft control is not available");
    };

    match (bridge.draft_set_text)(&req.params) {
        Ok(value) => ControlResponse::ok(req.id, value),
        Err(message) => ControlResponse::err(req.id, -32000, message),
    }
}

fn handle_tui_draft_set_agents(
    req: &ControlRequest,
    dashboard_bridge: &Option<DashboardControlBridge>,
) -> ControlResponse {
    let Some(bridge) = dashboard_bridge else {
        return ControlResponse::err(req.id, -32601, "Dashboard draft control is not available");
    };

    match (bridge.draft_set_agents)(&req.params) {
        Ok(value) => ControlResponse::ok(req.id, value),
        Err(message) => ControlResponse::err(req.id, -32000, message),
    }
}

fn handle_tui_draft_reset(
    req: &ControlRequest,
    dashboard_bridge: &Option<DashboardControlBridge>,
) -> ControlResponse {
    let Some(bridge) = dashboard_bridge else {
        return ControlResponse::err(req.id, -32601, "Dashboard draft control is not available");
    };

    match (bridge.draft_reset)(&req.params) {
        Ok(value) => ControlResponse::ok(req.id, value),
        Err(message) => ControlResponse::err(req.id, -32000, message),
    }
}

// ---------------------------------------------------------------------------
// Client (for CLI usage)
// ---------------------------------------------------------------------------

/// A client for the control socket that sends requests and receives responses.
pub struct ControlClient {
    stream: ah_ipc::BoxedIpcStream,
    next_id: u64,
}

impl ControlClient {
    /// Connect to a running TUI's control socket.
    pub async fn connect() -> std::io::Result<Self> {
        let path = control_socket_path();
        let stream = ah_ipc::connect(&path).await?;
        Ok(Self { stream, next_id: 1 })
    }

    /// Connect to a named dashboard instance's control socket.
    pub async fn connect_named(name: Option<&str>) -> std::io::Result<Self> {
        let path = control_socket_path_for_name(name);
        let stream = ah_ipc::connect(&path).await?;
        Ok(Self { stream, next_id: 1 })
    }

    /// Connect to a control socket at a specific path.
    pub async fn connect_to(path: &Path) -> std::io::Result<Self> {
        let stream = ah_ipc::connect(path).await?;
        Ok(Self { stream, next_id: 1 })
    }

    /// Check if a control socket exists and is connectable.
    pub async fn is_available() -> bool {
        Self::connect().await.is_ok()
    }

    /// Check if a named control socket exists and is connectable.
    pub async fn is_available_named(name: Option<&str>) -> bool {
        Self::connect_named(name).await.is_ok()
    }

    /// Send a request and wait for the response.
    pub async fn call(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> std::io::Result<ControlResponse> {
        let id = self.next_id;
        self.next_id += 1;

        let request = ControlRequest {
            id,
            method: method.to_string(),
            params,
        };

        write_message(&mut self.stream, &request).await?;
        read_message(&mut self.stream).await
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_response_serialization() {
        let ok = ControlResponse::ok(1, serde_json::json!({"tasks": []}));
        let json = serde_json::to_string(&ok).unwrap();
        assert!(json.contains("\"id\":1"));
        assert!(json.contains("\"result\""));
        assert!(!json.contains("\"error\""));

        let err = ControlResponse::err(2, -32601, "Unknown method");
        let json = serde_json::to_string(&err).unwrap();
        assert!(json.contains("\"id\":2"));
        assert!(json.contains("\"error\""));
        assert!(!json.contains("\"result\""));
    }

    #[test]
    fn control_socket_path_is_deterministic() {
        let path1 = control_socket_path();
        let path2 = control_socket_path();
        assert_eq!(path1, path2);
        assert!(path1.to_str().unwrap().contains("tui-control.sock"));
    }

    #[test]
    fn control_socket_path_with_name_is_deterministic() {
        let path1 = control_socket_path_for_name(Some("qa"));
        let path2 = control_socket_path_for_name(Some("qa"));
        assert_eq!(path1, path2);
        assert!(path1.to_str().unwrap().contains("tui-control-qa.sock"));
    }

    #[test]
    fn control_request_task_create_serialization() {
        let req = ControlRequest {
            id: 5,
            method: "task.create".to_string(),
            params: serde_json::json!({
                "repository": "/tmp/repo",
                "branch": "main",
                "description": "Test task",
                "models": [{
                    "agent": {"software": "ClaudeCode", "version": "latest"},
                    "model": "sonnet",
                    "count": 1,
                    "settings": {}
                }]
            }),
        };
        let json = serde_json::to_string(&req).unwrap();
        let parsed: ControlRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.id, 5);
        assert_eq!(parsed.method, "task.create");
        assert!(parsed.params["repository"].as_str().unwrap() == "/tmp/repo");
        assert!(parsed.params["models"].as_array().unwrap().len() == 1);
    }

    #[tokio::test]
    async fn wire_roundtrip() {
        let (mut client, mut server) = tokio::io::duplex(4096);

        let request = ControlRequest {
            id: 42,
            method: "task.list".to_string(),
            params: serde_json::json!({"limit": 10}),
        };

        // Write from client side
        write_message(&mut client, &request).await.unwrap();

        // Read on server side
        let received: ControlRequest = read_message(&mut server).await.unwrap();
        assert_eq!(received.id, 42);
        assert_eq!(received.method, "task.list");

        // Write response from server
        let response = ControlResponse::ok(42, serde_json::json!([]));
        write_message(&mut server, &response).await.unwrap();

        // Read response on client
        let resp: ControlResponse = read_message(&mut client).await.unwrap();
        assert_eq!(resp.id, 42);
        assert!(resp.result.is_some());
        assert!(resp.error.is_none());
    }
}
