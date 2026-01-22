// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task management REST API endpoints
//!
//! These endpoints provide management for tasks, which are first-class entities
//! that may contain multiple sessions executing a task's strategy
//! (ONE_OFF, PLANNING, RESEARCH, CUSTOM, SPEC_WRITING).
//!
//! A **Task** is a user request that may involve multiple sessions.
//! A **Session** is a single agent execution within a task.
//!
//! This module consolidates:
//! - Simple task creation (single session)
//! - Long-horizon task creation (with loop_type for multi-session execution)
//! - Task lifecycle management (pause, resume, cancel)
//! - Task-to-session relationship queries
//! - Task filtering and listing
//!
//! See: specs/Public/Long-Horizon-Loop-Driver.status.org M10

use crate::config::ExecutionConfig;
use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use ah_local_db::models::{
    CreateLoopTaskParams, LoopTaskFilter, LoopTaskId, LoopTaskRecord, LoopTaskStatus,
    LoopTaskStore, LoopType as DbLoopType,
};
use ah_rest_api_contract::{
    CreateLongHorizonTaskRequest, CreateLongHorizonTaskResponse, CreateTaskRequest,
    CreateTaskResponse, LongHorizonTaskListResponse, LongHorizonTaskResponse,
    LoopType as ApiLoopType, PauseTaskRequest, ResumeTaskRequest, TaskControlResponse,
    TaskFilterQuery, TaskResourceLinks, TaskSessionInfo, TaskSessionsResponse,
    TaskStatus as ApiTaskStatus,
};
use axum::{
    Json,
    extract::{Path, Query, State},
};
use std::path::Path as FilePath;
use std::path::PathBuf;
use std::sync::Arc;

// =============================================================================
// Type Conversion Helpers
// =============================================================================

/// Convert API loop type to database loop type
fn api_to_db_loop_type(api_type: ApiLoopType) -> DbLoopType {
    match api_type {
        ApiLoopType::OneOff => DbLoopType::OneOff,
        ApiLoopType::Planning => DbLoopType::Planning,
        ApiLoopType::Research => DbLoopType::Research,
        ApiLoopType::Custom => DbLoopType::Custom,
        ApiLoopType::SpecWriting => DbLoopType::SpecWriting,
    }
}

/// Convert database loop type to API loop type
fn db_to_api_loop_type(db_type: DbLoopType) -> ApiLoopType {
    match db_type {
        DbLoopType::OneOff => ApiLoopType::OneOff,
        DbLoopType::Planning => ApiLoopType::Planning,
        DbLoopType::Research => ApiLoopType::Research,
        DbLoopType::Custom => ApiLoopType::Custom,
        DbLoopType::SpecWriting => ApiLoopType::SpecWriting,
    }
}

/// Convert database loop task status to API status
fn db_to_api_status(db_status: LoopTaskStatus) -> ApiTaskStatus {
    match db_status {
        LoopTaskStatus::Pending => ApiTaskStatus::Pending,
        LoopTaskStatus::Running => ApiTaskStatus::Running,
        LoopTaskStatus::Paused => ApiTaskStatus::Paused,
        LoopTaskStatus::Completed => ApiTaskStatus::Completed,
        LoopTaskStatus::Failed => ApiTaskStatus::Failed,
        LoopTaskStatus::Cancelled => ApiTaskStatus::Cancelled,
    }
}

/// Parse string status to database status
fn parse_status_filter(s: &str) -> Option<LoopTaskStatus> {
    match s.to_lowercase().as_str() {
        "pending" => Some(LoopTaskStatus::Pending),
        "running" => Some(LoopTaskStatus::Running),
        "paused" => Some(LoopTaskStatus::Paused),
        "completed" => Some(LoopTaskStatus::Completed),
        "failed" => Some(LoopTaskStatus::Failed),
        "cancelled" => Some(LoopTaskStatus::Cancelled),
        _ => None,
    }
}

/// Parse string loop type to database loop type
fn parse_loop_type_filter(s: &str) -> Option<DbLoopType> {
    match s.to_uppercase().as_str() {
        "ONE_OFF" | "ONEOFF" => Some(DbLoopType::OneOff),
        "PLANNING" => Some(DbLoopType::Planning),
        "RESEARCH" => Some(DbLoopType::Research),
        "CUSTOM" => Some(DbLoopType::Custom),
        "SPEC_WRITING" | "SPECWRITING" => Some(DbLoopType::SpecWriting),
        _ => None,
    }
}

/// Create links for a task
fn create_task_links(task_id: &str) -> TaskResourceLinks {
    TaskResourceLinks {
        self_link: format!("/api/v1/tasks/{}", task_id),
        sessions: format!("/api/v1/tasks/{}/sessions", task_id),
        events: format!("/api/v1/tasks/{}/events", task_id),
    }
}

/// Convert a LoopTaskRecord to LongHorizonTaskResponse
fn record_to_response(record: LoopTaskRecord, session_count: i64) -> LongHorizonTaskResponse {
    LongHorizonTaskResponse {
        id: record.id.0.to_string(),
        prompt: record.prompt,
        loop_type: db_to_api_loop_type(record.loop_type),
        loop_state: record.loop_state,
        iteration: record.iteration,
        status: db_to_api_status(record.status),
        workspace_path: record.workspace_path,
        session_count,
        created_at: record.created_at,
        updated_at: record.updated_at,
        links: create_task_links(&record.id.0.to_string()),
    }
}

// =============================================================================
// Workspace Path Validation
// =============================================================================

/// Validates that a workspace path is within one of the allowed prefixes.
///
/// This is a critical safety measure to prevent accidental execution outside
/// of designated test filesystems. When `allowed_workspace_prefixes` is configured
/// in the execution config, any workspace path that doesn't start with one of
/// the allowed prefixes will be rejected.
///
/// The path is canonicalized before checking to prevent bypasses using `../`
/// or symlinks.
///
/// # Arguments
///
/// * `workspace_path` - The workspace path to validate
/// * `execution_config` - The execution configuration containing allowed prefixes
///
/// # Returns
///
/// * `Ok(PathBuf)` - The canonicalized path if validation passes
/// * `Err(String)` - An error message if validation fails
///
/// # Safety
///
/// If `allowed_workspace_prefixes` is `None`, all paths are allowed for backwards
/// compatibility. This should only be used in production where the server is
/// properly secured through other means.
pub fn validate_workspace_path(
    workspace_path: &str,
    execution_config: &ExecutionConfig,
) -> Result<PathBuf, String> {
    // If no prefixes are configured, allow all paths (backwards compatibility)
    let allowed_prefixes = match &execution_config.allowed_workspace_prefixes {
        Some(prefixes) if !prefixes.is_empty() => prefixes,
        _ => return Ok(PathBuf::from(workspace_path)),
    };

    // Parse the path
    let path = FilePath::new(workspace_path);

    // Check that the path exists before canonicalizing
    if !path.exists() {
        return Err(format!(
            "SAFETY: Workspace path '{}' does not exist.\n\
             The workspace directory must exist before creating a task.",
            workspace_path
        ));
    }

    // Canonicalize the path to resolve symlinks and `..` components
    let canonical_path = path.canonicalize().map_err(|e| {
        format!(
            "SAFETY: Failed to canonicalize workspace path '{}': {}\n\
             Ensure the path exists and is accessible.",
            workspace_path, e
        )
    })?;

    // Check if the canonicalized path starts with any of the allowed prefixes
    for prefix in allowed_prefixes {
        let canonical_prefix = if prefix.exists() {
            prefix.canonicalize().unwrap_or_else(|_| prefix.clone())
        } else {
            prefix.clone()
        };

        if canonical_path.starts_with(&canonical_prefix) {
            tracing::debug!(
                workspace_path = %canonical_path.display(),
                matched_prefix = %canonical_prefix.display(),
                "Workspace path validation passed"
            );
            return Ok(canonical_path);
        }
    }

    // Path is not within any allowed prefix - reject with helpful error message
    let prefix_list: Vec<String> =
        allowed_prefixes.iter().map(|p| format!("  - {}", p.display())).collect();

    Err(format!(
        "SAFETY: Workspace path '{}' is outside allowed test filesystems.\n\n\
         Allowed workspace prefixes:\n{}\n\n\
         This safety measure prevents accidental damage to production filesystems.\n\
         To use a different path, update the server's `allowed_workspace_prefixes` configuration.",
        canonical_path.display(),
        prefix_list.join("\n")
    ))
}

// =============================================================================
// Simple Task Creation (Legacy - Single Session)
// =============================================================================

/// Create a new simple task/session (legacy endpoint)
///
/// POST /api/v1/tasks (with CreateTaskRequest body - legacy format)
///
/// This endpoint creates a single session task using the legacy CreateTaskRequest
/// format. For long-horizon tasks with multiple sessions, use the extended
/// CreateLongHorizonTaskRequest format with the loop_type field.
#[utoipa::path(
    post,
    path = "/api/v1/tasks",
    request_body = CreateTaskRequest,
    responses(
        (status = 201, description = "Task created successfully", body = CreateTaskResponse),
        (status = 400, description = "Invalid request"),
        (status = 401, description = "Authentication required"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn create_task(
    State(state): State<AppState>,
    Json(request): Json<CreateTaskRequest>,
) -> ServerResult<Json<CreateTaskResponse>> {
    // Validate workspace path if provided (safety guard)
    if let Some(ref workspace_path) = request.workspace_path {
        validate_workspace_path(workspace_path, &state.config.execution).map_err(|e| {
            tracing::warn!(
                workspace_path = %workspace_path,
                error = %e,
                "Workspace path validation failed - rejecting task creation"
            );
            ServerError::BadRequest(e)
        })?;
    }

    // Create the session in database
    let session_service = crate::services::SessionService::new(Arc::clone(&state.session_store));
    let response = session_service.create_session(&request).await?;
    drop(session_service); // Release the service

    // Verify at least one session was created
    if response.session_ids.is_empty() {
        return Err(ServerError::BadRequest(
            "No sessions were created".to_string(),
        ));
    }

    // Verify the first session was created
    let _session = state
        .session_store
        .get_session(&response.session_ids[0])
        .await?
        .ok_or_else(|| ServerError::BadRequest("Failed to retrieve created session".to_string()))?;

    Ok(Json(response))
}

// =============================================================================
// Long-Horizon Task Management
// =============================================================================

/// Create a new long-horizon task
///
/// POST /api/v1/tasks (with CreateLongHorizonTaskRequest body)
///
/// Creates a task that may involve multiple sessions executing a strategy
/// (ONE_OFF, PLANNING, RESEARCH, CUSTOM, SPEC_WRITING).
#[utoipa::path(
    post,
    path = "/api/v1/tasks",
    request_body = CreateLongHorizonTaskRequest,
    responses(
        (status = 201, description = "Long-horizon task created successfully", body = CreateLongHorizonTaskResponse),
        (status = 400, description = "Invalid request"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn create_long_horizon_task(
    State(state): State<AppState>,
    Json(request): Json<CreateLongHorizonTaskRequest>,
) -> ServerResult<Json<CreateLongHorizonTaskResponse>> {
    // Validate prompt is not empty
    if request.prompt.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "Prompt cannot be empty".to_string(),
        ));
    }

    // Validate workspace path if provided (safety guard)
    if let Some(ref workspace_path) = request.workspace_path {
        validate_workspace_path(workspace_path, &state.config.execution).map_err(|e| {
            tracing::warn!(
                workspace_path = %workspace_path,
                error = %e,
                "Workspace path validation failed - rejecting task creation"
            );
            ServerError::BadRequest(e)
        })?;
    }

    // Create the task in the database
    let conn =
        state.db.connection().lock().map_err(|e| {
            ServerError::Internal(format!("Failed to get database connection: {}", e))
        })?;

    let store = LoopTaskStore::new(&conn);

    let params = CreateLoopTaskParams {
        prompt: request.prompt,
        loop_type: api_to_db_loop_type(request.loop_type),
        loop_state: request.loop_state.unwrap_or(serde_json::json!({})),
        workspace_path: request.workspace_path,
    };

    let task = store.create(&params).map_err(|e| {
        tracing::error!(error = %e, "Failed to create task");
        ServerError::Internal(format!("Failed to create task: {}", e))
    })?;

    tracing::info!(
        task_id = task.id.0,
        loop_type = %task.loop_type,
        "Created long-horizon task"
    );

    Ok(Json(CreateLongHorizonTaskResponse {
        id: task.id.0.to_string(),
        status: db_to_api_status(task.status),
        links: create_task_links(&task.id.0.to_string()),
    }))
}

/// List tasks with optional filtering
///
/// GET /api/v1/tasks
///
/// Query parameters:
/// - status: Filter by task status (pending, running, paused, completed, failed, cancelled)
/// - loop_type: Filter by loop type (ONE_OFF, PLANNING, RESEARCH, CUSTOM, SPEC_WRITING)
/// - workspace_path: Filter by workspace path prefix
/// - limit: Maximum number of results to return
/// - offset: Number of results to skip
#[utoipa::path(
    get,
    path = "/api/v1/tasks",
    responses(
        (status = 200, description = "List of tasks", body = LongHorizonTaskListResponse),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn list_tasks(
    State(state): State<AppState>,
    Query(filters): Query<TaskFilterQuery>,
) -> ServerResult<Json<LongHorizonTaskListResponse>> {
    let conn =
        state.db.connection().lock().map_err(|e| {
            ServerError::Internal(format!("Failed to get database connection: {}", e))
        })?;

    let store = LoopTaskStore::new(&conn);

    // Build filter from query params
    let filter = LoopTaskFilter {
        status: filters.status.as_ref().and_then(|s| parse_status_filter(s)),
        loop_type: filters.loop_type.as_ref().and_then(|s| parse_loop_type_filter(s)),
        workspace_path_prefix: filters.workspace_path,
        limit: filters.limit,
        offset: filters.offset,
    };

    let tasks = store.list(&filter).map_err(|e| {
        tracing::error!(error = %e, "Failed to list tasks");
        ServerError::Internal(format!("Failed to list tasks: {}", e))
    })?;

    // Get session counts for each task
    let task_responses: Vec<LongHorizonTaskResponse> = tasks
        .into_iter()
        .map(|task| {
            let session_count =
                store.get_sessions(task.id).map(|sessions| sessions.len() as i64).unwrap_or(0);
            record_to_response(task, session_count)
        })
        .collect();

    let total = task_responses.len() as i64;

    Ok(Json(LongHorizonTaskListResponse {
        tasks: task_responses,
        total,
        next_page: None, // TODO: Implement pagination
    }))
}

/// Get a specific task by ID
///
/// GET /api/v1/tasks/{id}
#[utoipa::path(
    get,
    path = "/api/v1/tasks/{id}",
    params(
        ("id" = i64, Path, description = "Task ID")
    ),
    responses(
        (status = 200, description = "Task details", body = LongHorizonTaskResponse),
        (status = 404, description = "Task not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn get_task(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Json<LongHorizonTaskResponse>> {
    let id: i64 = task_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid task ID: {}", task_id)))?;

    let conn =
        state.db.connection().lock().map_err(|e| {
            ServerError::Internal(format!("Failed to get database connection: {}", e))
        })?;

    let store = LoopTaskStore::new(&conn);

    let task = store
        .get(LoopTaskId(id))
        .map_err(|e| {
            tracing::error!(error = %e, task_id = id, "Failed to get task");
            ServerError::Internal(format!("Failed to get task: {}", e))
        })?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    let session_count =
        store.get_sessions(task.id).map(|sessions| sessions.len() as i64).unwrap_or(0);

    Ok(Json(record_to_response(task, session_count)))
}

/// List sessions for a task
///
/// GET /api/v1/tasks/{id}/sessions
#[utoipa::path(
    get,
    path = "/api/v1/tasks/{id}/sessions",
    params(
        ("id" = i64, Path, description = "Task ID")
    ),
    responses(
        (status = 200, description = "Sessions for the task", body = TaskSessionsResponse),
        (status = 404, description = "Task not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn get_task_sessions(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Json<TaskSessionsResponse>> {
    let id: i64 = task_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid task ID: {}", task_id)))?;

    let conn =
        state.db.connection().lock().map_err(|e| {
            ServerError::Internal(format!("Failed to get database connection: {}", e))
        })?;

    let store = LoopTaskStore::new(&conn);

    // Verify the task exists
    let _task = store
        .get(LoopTaskId(id))
        .map_err(|e| {
            tracing::error!(error = %e, task_id = id, "Failed to get task");
            ServerError::Internal(format!("Failed to get task: {}", e))
        })?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    // Get sessions for this task
    let sessions = store.get_sessions(LoopTaskId(id)).map_err(|e| {
        tracing::error!(error = %e, task_id = id, "Failed to get sessions for task");
        ServerError::Internal(format!("Failed to get sessions: {}", e))
    })?;

    let session_infos: Vec<TaskSessionInfo> = sessions
        .into_iter()
        .map(|session| TaskSessionInfo {
            id: session.id,
            role: session.session_role,
            iteration: session.session_iteration,
            status: session.status,
            started_at: session.started_at,
            ended_at: session.ended_at,
        })
        .collect();

    let total = session_infos.len() as i64;

    Ok(Json(TaskSessionsResponse {
        task_id: task_id.clone(),
        sessions: session_infos,
        total,
    }))
}

/// Pause a task
///
/// POST /api/v1/tasks/{id}/pause
#[utoipa::path(
    post,
    path = "/api/v1/tasks/{id}/pause",
    params(
        ("id" = i64, Path, description = "Task ID")
    ),
    request_body = PauseTaskRequest,
    responses(
        (status = 200, description = "Task paused successfully", body = TaskControlResponse),
        (status = 400, description = "Task cannot be paused (not running)"),
        (status = 404, description = "Task not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn pause_task(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(_request): Json<PauseTaskRequest>,
) -> ServerResult<Json<TaskControlResponse>> {
    let id: i64 = task_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid task ID: {}", task_id)))?;

    let conn =
        state.db.connection().lock().map_err(|e| {
            ServerError::Internal(format!("Failed to get database connection: {}", e))
        })?;

    let store = LoopTaskStore::new(&conn);

    // Get the current task
    let task = store
        .get(LoopTaskId(id))
        .map_err(|e| {
            tracing::error!(error = %e, task_id = id, "Failed to get task");
            ServerError::Internal(format!("Failed to get task: {}", e))
        })?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    // Verify the task can be paused (must be running or pending)
    if !matches!(
        task.status,
        LoopTaskStatus::Running | LoopTaskStatus::Pending
    ) {
        return Err(ServerError::BadRequest(format!(
            "Cannot pause task in '{}' status. Task must be running or pending.",
            task.status
        )));
    }

    // Update the status to paused
    let update_params = ah_local_db::models::UpdateLoopTaskParams {
        status: Some(LoopTaskStatus::Paused),
        ..Default::default()
    };

    let updated_task = store.update(LoopTaskId(id), &update_params).map_err(|e| {
        tracing::error!(error = %e, task_id = id, "Failed to pause task");
        ServerError::Internal(format!("Failed to pause task: {}", e))
    })?;

    tracing::info!(task_id = id, "Paused task");

    Ok(Json(TaskControlResponse {
        id: task_id,
        status: db_to_api_status(updated_task.status),
        message: Some("Task paused successfully".to_string()),
    }))
}

/// Resume a paused task
///
/// POST /api/v1/tasks/{id}/resume
#[utoipa::path(
    post,
    path = "/api/v1/tasks/{id}/resume",
    params(
        ("id" = i64, Path, description = "Task ID")
    ),
    request_body = ResumeTaskRequest,
    responses(
        (status = 200, description = "Task resumed successfully", body = TaskControlResponse),
        (status = 400, description = "Task cannot be resumed (not paused)"),
        (status = 404, description = "Task not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn resume_task(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(_request): Json<ResumeTaskRequest>,
) -> ServerResult<Json<TaskControlResponse>> {
    let id: i64 = task_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid task ID: {}", task_id)))?;

    let conn =
        state.db.connection().lock().map_err(|e| {
            ServerError::Internal(format!("Failed to get database connection: {}", e))
        })?;

    let store = LoopTaskStore::new(&conn);

    // Get the current task
    let task = store
        .get(LoopTaskId(id))
        .map_err(|e| {
            tracing::error!(error = %e, task_id = id, "Failed to get task");
            ServerError::Internal(format!("Failed to get task: {}", e))
        })?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    // Verify the task can be resumed (must be paused)
    if task.status != LoopTaskStatus::Paused {
        return Err(ServerError::BadRequest(format!(
            "Cannot resume task in '{}' status. Task must be paused.",
            task.status
        )));
    }

    // Update the status to running
    let update_params = ah_local_db::models::UpdateLoopTaskParams {
        status: Some(LoopTaskStatus::Running),
        ..Default::default()
    };

    let updated_task = store.update(LoopTaskId(id), &update_params).map_err(|e| {
        tracing::error!(error = %e, task_id = id, "Failed to resume task");
        ServerError::Internal(format!("Failed to resume task: {}", e))
    })?;

    tracing::info!(task_id = id, "Resumed task");

    Ok(Json(TaskControlResponse {
        id: task_id,
        status: db_to_api_status(updated_task.status),
        message: Some("Task resumed successfully".to_string()),
    }))
}

/// Cancel/delete a task
///
/// DELETE /api/v1/tasks/{id}
#[utoipa::path(
    delete,
    path = "/api/v1/tasks/{id}",
    params(
        ("id" = i64, Path, description = "Task ID")
    ),
    responses(
        (status = 200, description = "Task cancelled successfully", body = TaskControlResponse),
        (status = 400, description = "Task cannot be cancelled (already terminal)"),
        (status = 404, description = "Task not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn cancel_task(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> ServerResult<Json<TaskControlResponse>> {
    let id: i64 = task_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid task ID: {}", task_id)))?;

    let conn =
        state.db.connection().lock().map_err(|e| {
            ServerError::Internal(format!("Failed to get database connection: {}", e))
        })?;

    let store = LoopTaskStore::new(&conn);

    // Get the current task
    let task = store
        .get(LoopTaskId(id))
        .map_err(|e| {
            tracing::error!(error = %e, task_id = id, "Failed to get task");
            ServerError::Internal(format!("Failed to get task: {}", e))
        })?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    // Check if task is already in a terminal state
    if task.is_terminal() {
        return Err(ServerError::BadRequest(format!(
            "Cannot cancel task in '{}' status. Task is already in a terminal state.",
            task.status
        )));
    }

    // Update the status to cancelled
    let update_params = ah_local_db::models::UpdateLoopTaskParams {
        status: Some(LoopTaskStatus::Cancelled),
        ..Default::default()
    };

    let updated_task = store.update(LoopTaskId(id), &update_params).map_err(|e| {
        tracing::error!(error = %e, task_id = id, "Failed to cancel task");
        ServerError::Internal(format!("Failed to cancel task: {}", e))
    })?;

    // TODO: Also stop any running sessions associated with this task
    // This would require coordination with the task controller

    tracing::info!(task_id = id, "Cancelled task");

    Ok(Json(TaskControlResponse {
        id: task_id,
        status: db_to_api_status(updated_task.status),
        message: Some("Task cancelled successfully".to_string()),
    }))
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_api_to_db_loop_type_conversion() {
        assert_eq!(api_to_db_loop_type(ApiLoopType::OneOff), DbLoopType::OneOff);
        assert_eq!(
            api_to_db_loop_type(ApiLoopType::Planning),
            DbLoopType::Planning
        );
        assert_eq!(
            api_to_db_loop_type(ApiLoopType::Research),
            DbLoopType::Research
        );
        assert_eq!(api_to_db_loop_type(ApiLoopType::Custom), DbLoopType::Custom);
        assert_eq!(
            api_to_db_loop_type(ApiLoopType::SpecWriting),
            DbLoopType::SpecWriting
        );
    }

    #[test]
    fn test_db_to_api_loop_type_conversion() {
        assert_eq!(db_to_api_loop_type(DbLoopType::OneOff), ApiLoopType::OneOff);
        assert_eq!(
            db_to_api_loop_type(DbLoopType::Planning),
            ApiLoopType::Planning
        );
        assert_eq!(
            db_to_api_loop_type(DbLoopType::Research),
            ApiLoopType::Research
        );
        assert_eq!(db_to_api_loop_type(DbLoopType::Custom), ApiLoopType::Custom);
        assert_eq!(
            db_to_api_loop_type(DbLoopType::SpecWriting),
            ApiLoopType::SpecWriting
        );
    }

    #[test]
    fn test_db_to_api_status_conversion() {
        assert_eq!(
            db_to_api_status(LoopTaskStatus::Pending),
            ApiTaskStatus::Pending
        );
        assert_eq!(
            db_to_api_status(LoopTaskStatus::Running),
            ApiTaskStatus::Running
        );
        assert_eq!(
            db_to_api_status(LoopTaskStatus::Paused),
            ApiTaskStatus::Paused
        );
        assert_eq!(
            db_to_api_status(LoopTaskStatus::Completed),
            ApiTaskStatus::Completed
        );
        assert_eq!(
            db_to_api_status(LoopTaskStatus::Failed),
            ApiTaskStatus::Failed
        );
        assert_eq!(
            db_to_api_status(LoopTaskStatus::Cancelled),
            ApiTaskStatus::Cancelled
        );
    }

    #[test]
    fn test_parse_status_filter() {
        assert_eq!(
            parse_status_filter("pending"),
            Some(LoopTaskStatus::Pending)
        );
        assert_eq!(
            parse_status_filter("RUNNING"),
            Some(LoopTaskStatus::Running)
        );
        assert_eq!(parse_status_filter("Paused"), Some(LoopTaskStatus::Paused));
        assert_eq!(parse_status_filter("invalid"), None);
    }

    #[test]
    fn test_parse_loop_type_filter() {
        assert_eq!(parse_loop_type_filter("ONE_OFF"), Some(DbLoopType::OneOff));
        assert_eq!(parse_loop_type_filter("ONEOFF"), Some(DbLoopType::OneOff));
        assert_eq!(
            parse_loop_type_filter("planning"),
            Some(DbLoopType::Planning)
        );
        assert_eq!(
            parse_loop_type_filter("SPEC_WRITING"),
            Some(DbLoopType::SpecWriting)
        );
        assert_eq!(parse_loop_type_filter("invalid"), None);
    }

    #[test]
    fn test_create_task_links() {
        let links = create_task_links("123");
        assert_eq!(links.self_link, "/api/v1/tasks/123");
        assert_eq!(links.sessions, "/api/v1/tasks/123/sessions");
        assert_eq!(links.events, "/api/v1/tasks/123/events");
    }

    #[test]
    fn test_validate_workspace_path_no_prefixes_configured() {
        // When no prefixes are configured, all paths should be allowed
        let config = ExecutionConfig {
            allowed_workspace_prefixes: None,
            ..Default::default()
        };

        let result = validate_workspace_path("/any/path/here", &config);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), PathBuf::from("/any/path/here"));
    }

    #[test]
    fn test_validate_workspace_path_empty_prefixes() {
        // Empty prefix list should allow all paths
        let config = ExecutionConfig {
            allowed_workspace_prefixes: Some(vec![]),
            ..Default::default()
        };

        let result = validate_workspace_path("/any/path/here", &config);
        assert!(result.is_ok());
    }

    #[test]
    fn test_validate_workspace_path_allowed_prefix() {
        // Create a temporary directory for testing
        let temp_dir = std::env::temp_dir();
        let test_workspace = temp_dir.join("test-workspace-validate");
        std::fs::create_dir_all(&test_workspace).unwrap();

        let config = ExecutionConfig {
            allowed_workspace_prefixes: Some(vec![temp_dir.clone()]),
            ..Default::default()
        };

        let result = validate_workspace_path(test_workspace.to_str().unwrap(), &config);
        assert!(result.is_ok());

        // Cleanup
        std::fs::remove_dir(&test_workspace).ok();
    }

    #[test]
    fn test_validate_workspace_path_rejected() {
        // Path outside allowed prefixes should be rejected
        let config = ExecutionConfig {
            allowed_workspace_prefixes: Some(vec![
                PathBuf::from("/AH_test_zfs/"),
                PathBuf::from("/tmp/"),
            ]),
            ..Default::default()
        };

        // This path doesn't exist, so it should fail the existence check first
        let result = validate_workspace_path("/home/user/real-project", &config);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.contains("SAFETY:"));
    }

    #[test]
    fn test_validate_workspace_path_nonexistent() {
        // Non-existent paths should be rejected
        let config = ExecutionConfig {
            allowed_workspace_prefixes: Some(vec![PathBuf::from("/tmp/")]),
            ..Default::default()
        };

        let result = validate_workspace_path("/tmp/definitely-does-not-exist-12345678", &config);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("does not exist"));
    }
}
