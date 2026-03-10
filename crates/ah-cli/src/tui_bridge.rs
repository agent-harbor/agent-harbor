// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI-to-TUI bridge for live dashboard integration.
//!
//! When a TUI dashboard is running, the CLI can route commands through the
//! control socket so that state changes are reflected in the live dashboard
//! immediately. This module provides a thin wrapper around
//! [`ah_core::control_socket::ControlClient`] with automatic fallback to
//! standalone (direct DB) mode when no dashboard is running.

use ah_core::control_socket::{ControlClient, ControlResponse};

/// Attempt to connect to a running TUI dashboard's control socket.
///
/// Returns `Some(ControlClient)` if a dashboard is available, `None` otherwise.
/// This is intentionally non-blocking on failure — the caller should fall back
/// to standalone mode (direct DB queries) when `None` is returned.
pub async fn try_connect() -> Option<ControlClient> {
    ControlClient::connect().await.ok()
}

/// Send a request through the control socket and return the response.
///
/// Convenience wrapper that handles connection, request, and response in one call.
/// Returns `None` if the control socket is not available.
pub async fn call(method: &str, params: serde_json::Value) -> Option<ControlResponse> {
    let mut client = try_connect().await?;
    client.call(method, params).await.ok()
}

/// Check if a TUI dashboard is running (control socket is connectable).
pub async fn is_tui_running() -> bool {
    ControlClient::is_available().await
}

/// Route a task.list request through the control socket if a TUI is running,
/// otherwise return `None` to signal the caller to fall back to direct DB.
pub async fn task_list(status: Option<&str>, limit: Option<i64>) -> Option<serde_json::Value> {
    let mut params = serde_json::Map::new();
    if let Some(s) = status {
        params.insert("status".into(), serde_json::Value::String(s.to_string()));
    }
    if let Some(l) = limit {
        params.insert("limit".into(), serde_json::json!(l));
    }
    let resp = call("task.list", serde_json::Value::Object(params)).await?;
    resp.result
}

/// Route a task.stop request through the control socket.
///
/// When a TUI is running, stopping through the control socket ensures the
/// dashboard updates immediately. Returns `None` if no TUI is available.
pub async fn task_stop(task_id: &str, force: bool) -> Option<ControlResponse> {
    call(
        "task.stop",
        serde_json::json!({"task_id": task_id, "force": force}),
    )
    .await
}

/// Route a session.list request through the control socket.
pub async fn session_list(task_id: Option<&str>) -> Option<serde_json::Value> {
    let mut params = serde_json::Map::new();
    if let Some(tid) = task_id {
        params.insert("task_id".into(), serde_json::Value::String(tid.to_string()));
    }
    let resp = call("session.list", serde_json::Value::Object(params)).await?;
    resp.result
}

/// Route a session.status request through the control socket.
pub async fn session_status(session_id: &str) -> Option<serde_json::Value> {
    let resp = call(
        "session.status",
        serde_json::json!({"session_id": session_id}),
    )
    .await?;
    resp.result
}

/// Inject input into a session's PTY through the control socket.
pub async fn session_inject_input(session_id: &str, input: &str) -> Option<ControlResponse> {
    call(
        "session.inject_input",
        serde_json::json!({"session_id": session_id, "input": input}),
    )
    .await
}

/// Route a task.create request through the control socket.
///
/// Creates and launches a task through the TUI's TaskManager, ensuring the
/// dashboard updates immediately. Returns `None` if no TUI is available.
pub async fn task_create(
    repository: &str,
    branch: &str,
    description: &str,
    models: &serde_json::Value,
) -> Option<ControlResponse> {
    call(
        "task.create",
        serde_json::json!({
            "repository": repository,
            "branch": branch,
            "description": description,
            "models": models,
        }),
    )
    .await
}

/// Force a TUI dashboard refresh through the control socket.
pub async fn refresh_tui() -> Option<ControlResponse> {
    call("tui.refresh", serde_json::json!({})).await
}
