// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task management REST API endpoints
//!
//! NOTE: Loop-specific task management has been removed from the database layer.
//! The loop driver now manages its own state in files rather than the database.
//!
//! Most task endpoints are stubs that return NotImplemented until they are
//! redesigned to work with the new architecture where the database only tracks
//! sessions.
//!
//! See: User feedback on layer separation in Long-Horizon Loop Driver spec

use crate::config::ExecutionConfig;
use crate::error::{ServerError, ServerResult};
use crate::services::SessionService;
use crate::state::AppState;
use ah_rest_api_contract::validation::validate_create_task_request;
use ah_rest_api_contract::{
    CreateLongHorizonTaskRequest, CreateLongHorizonTaskResponse, CreateTaskRequest,
    CreateTaskResponse, LongHorizonTaskListResponse, LongHorizonTaskResponse, PauseTaskRequest,
    ResumeTaskRequest, TaskControlResponse, TaskFilterQuery, TaskSessionsResponse,
};
use axum::{
    Json,
    extract::{Path, Query, State},
};
use std::path::Path as FilePath;
use std::path::PathBuf;

// =============================================================================
// Workspace Path Validation
// =============================================================================

/// Validate that a workspace path is within allowed prefixes.
///
/// Returns Ok if the path is allowed, or an error message if not.
pub fn validate_workspace_path(
    workspace_path: &str,
    config: &ExecutionConfig,
) -> Result<(), String> {
    let normalized = normalize_workspace_path(workspace_path)?;

    // If no prefixes are configured, all paths are allowed
    let Some(ref prefixes) = config.allowed_workspace_prefixes else {
        return Ok(());
    };

    // Check if the path is within any of the allowed prefixes
    for prefix in prefixes {
        if normalized.starts_with(&prefix.to_string_lossy().to_string()) {
            return Ok(());
        }
    }

    Err(format!(
        "Workspace path '{}' is not within any of the allowed prefixes: {:?}",
        workspace_path, prefixes
    ))
}

/// Normalize a workspace path for validation.
///
/// Resolves relative paths, symlinks, and validates the path format.
fn normalize_workspace_path(workspace_path: &str) -> Result<String, String> {
    let path = FilePath::new(workspace_path);

    // Must be an absolute path
    if !path.is_absolute() {
        return Err(format!(
            "Workspace path '{}' must be an absolute path",
            workspace_path
        ));
    }

    // Resolve the path to handle .. and . components
    // Note: We use canonicalize only if the path exists, otherwise normalize manually
    let normalized = if path.exists() {
        path.canonicalize()
            .map_err(|e| format!("Failed to canonicalize path '{}': {}", workspace_path, e))?
    } else {
        // For non-existent paths, manually normalize
        normalize_path_components(path)?
    };

    Ok(normalized.to_string_lossy().to_string())
}

/// Manually normalize path components when the path doesn't exist.
fn normalize_path_components(path: &FilePath) -> Result<PathBuf, String> {
    let mut normalized = PathBuf::new();

    for component in path.components() {
        match component {
            std::path::Component::RootDir => {
                normalized.push("/");
            }
            std::path::Component::Normal(c) => {
                normalized.push(c);
            }
            std::path::Component::ParentDir => {
                // Pop the last component, but don't go above root
                if !normalized.pop() {
                    return Err("Path traversal above root not allowed".to_string());
                }
            }
            std::path::Component::CurDir => {
                // Skip . components
            }
            std::path::Component::Prefix(_) => {
                // Windows prefix, skip for Unix systems
            }
        }
    }

    Ok(normalized)
}

// =============================================================================
// Task Endpoints (STUBS - Loop-specific functionality removed)
// =============================================================================

/// Create a new task
///
/// POST /api/v1/tasks
///
/// Compatibility endpoint that forwards task requests to session creation.
/// This preserves `agents[].count` fanout semantics for clients and local tools
/// while loop-driver specific task orchestration is still evolving.
#[utoipa::path(
    post,
    path = "/api/v1/tasks",
    request_body = CreateTaskRequest,
    responses(
        (status = 200, description = "Task accepted and session(s) created", body = CreateTaskResponse),
        (status = 400, description = "Invalid request"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn create_task(
    State(state): State<AppState>,
    Json(request): Json<CreateTaskRequest>,
) -> ServerResult<Json<CreateTaskResponse>> {
    validate_create_task_request(&request)
        .map_err(|err| ServerError::BadRequest(format!("invalid create_task request: {err}")))?;

    if let Some(ws_path) = request.workspace_path.as_deref() {
        validate_workspace_path(ws_path, &state.config.execution)
            .map_err(ServerError::BadRequest)?;
    }

    let service = SessionService::new(state.session_store.clone());
    let response = service.create_session(&request).await?;
    Ok(Json(response))
}

/// Create a new long-horizon task - STUB
///
/// POST /api/v1/tasks (with loop_type field)
pub async fn create_long_horizon_task(
    State(_state): State<AppState>,
    Json(_request): Json<CreateLongHorizonTaskRequest>,
) -> ServerResult<Json<CreateLongHorizonTaskResponse>> {
    Err(ServerError::NotImplemented(
        "Long-horizon task management is now handled by the loop driver in file-based state."
            .to_string(),
    ))
}

/// List all tasks - STUB
///
/// GET /api/v1/tasks
pub async fn list_tasks(
    State(_state): State<AppState>,
    Query(_filters): Query<TaskFilterQuery>,
) -> ServerResult<Json<LongHorizonTaskListResponse>> {
    Err(ServerError::NotImplemented(
        "Task listing is now handled by the loop driver.".to_string(),
    ))
}

/// Get a specific task by ID - STUB
///
/// GET /api/v1/tasks/{task_id}
pub async fn get_task(
    State(_state): State<AppState>,
    Path(_task_id): Path<String>,
) -> ServerResult<Json<LongHorizonTaskResponse>> {
    Err(ServerError::NotImplemented(
        "Task retrieval is now handled by the loop driver.".to_string(),
    ))
}

/// Pause a task - STUB
///
/// POST /api/v1/tasks/{task_id}/pause
pub async fn pause_task(
    State(_state): State<AppState>,
    Path(_task_id): Path<String>,
    Json(_request): Json<PauseTaskRequest>,
) -> ServerResult<Json<TaskControlResponse>> {
    Err(ServerError::NotImplemented(
        "Task pause is now handled by the loop driver.".to_string(),
    ))
}

/// Resume a task - STUB
///
/// POST /api/v1/tasks/{task_id}/resume
pub async fn resume_task(
    State(_state): State<AppState>,
    Path(_task_id): Path<String>,
    Json(_request): Json<ResumeTaskRequest>,
) -> ServerResult<Json<TaskControlResponse>> {
    Err(ServerError::NotImplemented(
        "Task resume is now handled by the loop driver.".to_string(),
    ))
}

/// Cancel a task - STUB
///
/// POST /api/v1/tasks/{task_id}/cancel
pub async fn cancel_task(
    State(_state): State<AppState>,
    Path(_task_id): Path<String>,
) -> ServerResult<Json<TaskControlResponse>> {
    Err(ServerError::NotImplemented(
        "Task cancellation is now handled by the loop driver.".to_string(),
    ))
}

/// Get sessions for a task - STUB
///
/// GET /api/v1/tasks/{task_id}/sessions
pub async fn get_task_sessions(
    State(_state): State<AppState>,
    Path(_task_id): Path<String>,
) -> ServerResult<Json<TaskSessionsResponse>> {
    Err(ServerError::NotImplemented(
        "Task sessions are now managed by the loop driver.".to_string(),
    ))
}
