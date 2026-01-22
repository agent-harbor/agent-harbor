// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Human Feedback REST API endpoints (M11)
//!
//! These endpoints provide asynchronous human feedback during loop execution.
//! Feedback uses HTML for rich content (images, videos, diagrams, live previews)
//! to help users make informed decisions.
//!
//! Endpoints:
//! - POST /api/v1/loop-tasks/{id}/feedback - Create feedback request
//! - GET /api/v1/loop-tasks/{id}/feedback - List feedback requests
//! - GET /api/v1/loop-tasks/{id}/feedback/{fid} - Get feedback request details
//! - POST /api/v1/loop-tasks/{id}/feedback/{fid}/respond - Submit response
//! - DELETE /api/v1/loop-tasks/{id}/feedback/{fid} - Withdraw request
//! - GET /api/v1/loop-tasks/{id}/feedback/{fid}/content/* - Serve feedback HTML content
//!
//! See: specs/Public/Long-Horizon-Loop-Driver.status.org M11

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use ah_local_db::models::{
    CreateFeedbackRequestParams, FeedbackRequestFilter, FeedbackRequestId, FeedbackRequestStore,
    FeedbackStatus as DbFeedbackStatus, FeedbackType as DbFeedbackType, LoopTaskId, LoopTaskStore,
};
use ah_rest_api_contract::{
    CreateFeedbackRequest, CreateFeedbackResponse, FeedbackFilterQuery, FeedbackLinks,
    FeedbackListResponse, FeedbackOption, FeedbackResponse, FeedbackStatus as ApiFeedbackStatus,
    FeedbackType as ApiFeedbackType, RespondToFeedbackRequest, RespondToFeedbackResponse,
    WithdrawFeedbackResponse,
};
use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use std::path::PathBuf;
use tokio::fs;

// =============================================================================
// Type Conversion Helpers
// =============================================================================

/// Convert API feedback type to database feedback type
fn api_to_db_feedback_type(api_type: ApiFeedbackType) -> DbFeedbackType {
    match api_type {
        ApiFeedbackType::Question => DbFeedbackType::Question,
        ApiFeedbackType::Options => DbFeedbackType::Options,
        ApiFeedbackType::Confirmation => DbFeedbackType::Confirmation,
        ApiFeedbackType::Information => DbFeedbackType::Information,
    }
}

/// Convert database feedback type to API feedback type
fn db_to_api_feedback_type(db_type: DbFeedbackType) -> ApiFeedbackType {
    match db_type {
        DbFeedbackType::Question => ApiFeedbackType::Question,
        DbFeedbackType::Options => ApiFeedbackType::Options,
        DbFeedbackType::Confirmation => ApiFeedbackType::Confirmation,
        DbFeedbackType::Information => ApiFeedbackType::Information,
    }
}

/// Convert database feedback status to API status
fn db_to_api_feedback_status(db_status: DbFeedbackStatus) -> ApiFeedbackStatus {
    match db_status {
        DbFeedbackStatus::Pending => ApiFeedbackStatus::Pending,
        DbFeedbackStatus::Answered => ApiFeedbackStatus::Answered,
        DbFeedbackStatus::Expired => ApiFeedbackStatus::Expired,
        DbFeedbackStatus::Withdrawn => ApiFeedbackStatus::Withdrawn,
    }
}

/// Parse string status to database status
fn parse_feedback_status_filter(s: &str) -> Option<DbFeedbackStatus> {
    match s.to_lowercase().as_str() {
        "pending" => Some(DbFeedbackStatus::Pending),
        "answered" => Some(DbFeedbackStatus::Answered),
        "expired" => Some(DbFeedbackStatus::Expired),
        "withdrawn" => Some(DbFeedbackStatus::Withdrawn),
        _ => None,
    }
}

/// Parse string feedback type to database feedback type
fn parse_feedback_type_filter(s: &str) -> Option<DbFeedbackType> {
    match s.to_lowercase().as_str() {
        "question" => Some(DbFeedbackType::Question),
        "options" => Some(DbFeedbackType::Options),
        "confirmation" => Some(DbFeedbackType::Confirmation),
        "information" => Some(DbFeedbackType::Information),
        _ => None,
    }
}

/// Create links for a feedback request
fn create_feedback_links(task_id: &str, feedback_id: &str, has_content: bool) -> FeedbackLinks {
    FeedbackLinks {
        self_link: format!("/api/v1/loop-tasks/{}/feedback/{}", task_id, feedback_id),
        respond: format!(
            "/api/v1/loop-tasks/{}/feedback/{}/respond",
            task_id, feedback_id
        ),
        content: if has_content {
            Some(format!(
                "/api/v1/loop-tasks/{}/feedback/{}/content/",
                task_id, feedback_id
            ))
        } else {
            None
        },
    }
}

/// Guess the content type based on file extension.
///
/// Returns an appropriate MIME type for common web content types.
fn guess_content_type(path: &str) -> &'static str {
    let path_lower = path.to_lowercase();

    if path_lower.ends_with(".html") || path_lower.ends_with(".htm") {
        "text/html; charset=utf-8"
    } else if path_lower.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if path_lower.ends_with(".js") || path_lower.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if path_lower.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if path_lower.ends_with(".png") {
        "image/png"
    } else if path_lower.ends_with(".jpg") || path_lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if path_lower.ends_with(".gif") {
        "image/gif"
    } else if path_lower.ends_with(".svg") {
        "image/svg+xml"
    } else if path_lower.ends_with(".webp") {
        "image/webp"
    } else if path_lower.ends_with(".ico") {
        "image/x-icon"
    } else if path_lower.ends_with(".woff") {
        "font/woff"
    } else if path_lower.ends_with(".woff2") {
        "font/woff2"
    } else if path_lower.ends_with(".ttf") {
        "font/ttf"
    } else if path_lower.ends_with(".eot") {
        "application/vnd.ms-fontobject"
    } else if path_lower.ends_with(".xml") {
        "application/xml"
    } else if path_lower.ends_with(".txt") {
        "text/plain; charset=utf-8"
    } else if path_lower.ends_with(".md") {
        "text/markdown; charset=utf-8"
    } else if path_lower.ends_with(".mp4") {
        "video/mp4"
    } else if path_lower.ends_with(".webm") {
        "video/webm"
    } else if path_lower.ends_with(".mp3") {
        "audio/mpeg"
    } else if path_lower.ends_with(".ogg") {
        "audio/ogg"
    } else if path_lower.ends_with(".pdf") {
        "application/pdf"
    } else {
        // Default to binary for unknown types
        "application/octet-stream"
    }
}

/// Convert a FeedbackRequestRecord to FeedbackResponse
fn record_to_response(
    record: ah_local_db::models::FeedbackRequestRecord,
    task_id: &str,
) -> FeedbackResponse {
    let feedback_id = record.id.0.to_string();
    let has_content = record.content_dir.is_some();

    // Convert options from JSON to Vec<FeedbackOption>
    let options: Option<Vec<FeedbackOption>> =
        record.options.and_then(|v| serde_json::from_value(v).ok());

    FeedbackResponse {
        id: feedback_id.clone(),
        task_id: task_id.to_string(),
        session_id: record.session_id,
        feedback_type: db_to_api_feedback_type(record.feedback_type),
        question: record.question,
        options,
        content_dir: record.content_dir.clone(),
        status: db_to_api_feedback_status(record.status),
        response: record.response,
        created_at: record.created_at,
        updated_at: record.updated_at,
        expires_at: record.expires_at,
        links: create_feedback_links(task_id, &feedback_id, has_content),
    }
}

// =============================================================================
// API Handlers
// =============================================================================

/// Create a new feedback request
///
/// POST /api/v1/loop-tasks/{id}/feedback
#[utoipa::path(
    post,
    path = "/api/v1/loop-tasks/{id}/feedback",
    request_body = CreateFeedbackRequest,
    params(
        ("id" = i64, Path, description = "Loop task ID")
    ),
    responses(
        (status = 201, description = "Feedback request created successfully", body = CreateFeedbackResponse),
        (status = 400, description = "Invalid request"),
        (status = 404, description = "Loop task not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn create_feedback(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(request): Json<CreateFeedbackRequest>,
) -> ServerResult<(StatusCode, Json<CreateFeedbackResponse>)> {
    let id: i64 = task_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid task ID: {}", task_id)))?;

    // Validate question is not empty
    if request.question.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "Question cannot be empty".to_string(),
        ));
    }

    // Validate options for Options type
    if request.feedback_type == ApiFeedbackType::Options && request.options.is_none() {
        return Err(ServerError::BadRequest(
            "Options are required when feedback type is 'options'".to_string(),
        ));
    }

    let conn =
        state.db.connection().lock().map_err(|e| {
            ServerError::Internal(format!("Failed to get database connection: {}", e))
        })?;

    // Verify the task exists
    let task_store = LoopTaskStore::new(&conn);
    let _task = task_store
        .get(LoopTaskId(id))
        .map_err(|e| {
            tracing::error!(error = %e, task_id = id, "Failed to get loop task");
            ServerError::Internal(format!("Failed to get loop task: {}", e))
        })?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    // Convert options to JSON
    let options_json = request
        .options
        .map(serde_json::to_value)
        .transpose()
        .map_err(|e| ServerError::Internal(format!("Failed to serialize options: {}", e)))?;

    // Create the feedback request
    let feedback_store = FeedbackRequestStore::new(&conn);
    let params = CreateFeedbackRequestParams {
        loop_task_id: id,
        session_id: request.session_id,
        feedback_type: api_to_db_feedback_type(request.feedback_type),
        question: request.question,
        options: options_json,
        content_dir: request.content_dir.clone(),
        expires_at: request.expires_at,
    };

    let feedback = feedback_store.create(&params).map_err(|e| {
        tracing::error!(error = %e, "Failed to create feedback request");
        ServerError::Internal(format!("Failed to create feedback request: {}", e))
    })?;

    let feedback_id = feedback.id.0.to_string();
    let has_content = feedback.content_dir.is_some();

    tracing::info!(
        task_id = id,
        feedback_id = feedback.id.0,
        feedback_type = %feedback.feedback_type,
        "Created feedback request"
    );

    Ok((
        StatusCode::CREATED,
        Json(CreateFeedbackResponse {
            id: feedback_id.clone(),
            task_id: task_id.clone(),
            status: db_to_api_feedback_status(feedback.status),
            links: create_feedback_links(&task_id, &feedback_id, has_content),
        }),
    ))
}

/// List feedback requests for a loop task
///
/// GET /api/v1/loop-tasks/{id}/feedback
#[utoipa::path(
    get,
    path = "/api/v1/loop-tasks/{id}/feedback",
    params(
        ("id" = i64, Path, description = "Loop task ID")
    ),
    responses(
        (status = 200, description = "List of feedback requests", body = FeedbackListResponse),
        (status = 404, description = "Loop task not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn list_feedback(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Query(filters): Query<FeedbackFilterQuery>,
) -> ServerResult<Json<FeedbackListResponse>> {
    let id: i64 = task_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid task ID: {}", task_id)))?;

    let conn =
        state.db.connection().lock().map_err(|e| {
            ServerError::Internal(format!("Failed to get database connection: {}", e))
        })?;

    // Verify the task exists
    let task_store = LoopTaskStore::new(&conn);
    let _task = task_store
        .get(LoopTaskId(id))
        .map_err(|e| {
            tracing::error!(error = %e, task_id = id, "Failed to get loop task");
            ServerError::Internal(format!("Failed to get loop task: {}", e))
        })?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    // Build filter from query params
    let filter = FeedbackRequestFilter {
        loop_task_id: Some(id),
        session_id: filters.session_id,
        status: filters.status.as_ref().and_then(|s| parse_feedback_status_filter(s)),
        feedback_type: filters.feedback_type.as_ref().and_then(|s| parse_feedback_type_filter(s)),
        limit: filters.limit,
        offset: filters.offset,
    };

    // Get feedback requests
    let feedback_store = FeedbackRequestStore::new(&conn);
    let requests = feedback_store.list(&filter).map_err(|e| {
        tracing::error!(error = %e, task_id = id, "Failed to list feedback requests");
        ServerError::Internal(format!("Failed to list feedback requests: {}", e))
    })?;

    let total = requests.len() as i64;
    let items: Vec<FeedbackResponse> =
        requests.into_iter().map(|r| record_to_response(r, &task_id)).collect();

    Ok(Json(FeedbackListResponse {
        task_id: task_id.clone(),
        items,
        total,
    }))
}

/// Get a specific feedback request
///
/// GET /api/v1/loop-tasks/{id}/feedback/{fid}
#[utoipa::path(
    get,
    path = "/api/v1/loop-tasks/{id}/feedback/{fid}",
    params(
        ("id" = i64, Path, description = "Loop task ID"),
        ("fid" = i64, Path, description = "Feedback request ID")
    ),
    responses(
        (status = 200, description = "Feedback request details", body = FeedbackResponse),
        (status = 404, description = "Loop task or feedback request not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn get_feedback(
    State(state): State<AppState>,
    Path((task_id, feedback_id)): Path<(String, String)>,
) -> ServerResult<Json<FeedbackResponse>> {
    let tid: i64 = task_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid task ID: {}", task_id)))?;

    let fid: i64 = feedback_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid feedback ID: {}", feedback_id)))?;

    let conn =
        state.db.connection().lock().map_err(|e| {
            ServerError::Internal(format!("Failed to get database connection: {}", e))
        })?;

    // Verify the task exists
    let task_store = LoopTaskStore::new(&conn);
    let _task = task_store
        .get(LoopTaskId(tid))
        .map_err(|e| {
            tracing::error!(error = %e, task_id = tid, "Failed to get loop task");
            ServerError::Internal(format!("Failed to get loop task: {}", e))
        })?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    // Get the feedback request
    let feedback_store = FeedbackRequestStore::new(&conn);
    let feedback = feedback_store
        .get(FeedbackRequestId(fid))
        .map_err(|e| {
            tracing::error!(error = %e, feedback_id = fid, "Failed to get feedback request");
            ServerError::Internal(format!("Failed to get feedback request: {}", e))
        })?
        .ok_or_else(|| ServerError::FeedbackNotFound(feedback_id.clone()))?;

    // Verify the feedback belongs to this task
    if feedback.loop_task_id != tid {
        return Err(ServerError::FeedbackNotFound(feedback_id));
    }

    Ok(Json(record_to_response(feedback, &task_id)))
}

/// Submit a response to a feedback request
///
/// POST /api/v1/loop-tasks/{id}/feedback/{fid}/respond
#[utoipa::path(
    post,
    path = "/api/v1/loop-tasks/{id}/feedback/{fid}/respond",
    request_body = RespondToFeedbackRequest,
    params(
        ("id" = i64, Path, description = "Loop task ID"),
        ("fid" = i64, Path, description = "Feedback request ID")
    ),
    responses(
        (status = 200, description = "Response submitted successfully", body = RespondToFeedbackResponse),
        (status = 400, description = "Invalid request or feedback already answered"),
        (status = 404, description = "Loop task or feedback request not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn respond_to_feedback(
    State(state): State<AppState>,
    Path((task_id, feedback_id)): Path<(String, String)>,
    Json(request): Json<RespondToFeedbackRequest>,
) -> ServerResult<Json<RespondToFeedbackResponse>> {
    let tid: i64 = task_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid task ID: {}", task_id)))?;

    let fid: i64 = feedback_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid feedback ID: {}", feedback_id)))?;

    let conn =
        state.db.connection().lock().map_err(|e| {
            ServerError::Internal(format!("Failed to get database connection: {}", e))
        })?;

    // Verify the task exists
    let task_store = LoopTaskStore::new(&conn);
    let _task = task_store
        .get(LoopTaskId(tid))
        .map_err(|e| {
            tracing::error!(error = %e, task_id = tid, "Failed to get loop task");
            ServerError::Internal(format!("Failed to get loop task: {}", e))
        })?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    // Get the feedback request and verify it belongs to this task
    let feedback_store = FeedbackRequestStore::new(&conn);
    let feedback = feedback_store
        .get(FeedbackRequestId(fid))
        .map_err(|e| {
            tracing::error!(error = %e, feedback_id = fid, "Failed to get feedback request");
            ServerError::Internal(format!("Failed to get feedback request: {}", e))
        })?
        .ok_or_else(|| ServerError::FeedbackNotFound(feedback_id.clone()))?;

    if feedback.loop_task_id != tid {
        return Err(ServerError::FeedbackNotFound(feedback_id));
    }

    // Submit the response
    let updated =
        feedback_store.respond(FeedbackRequestId(fid), request.response).map_err(|e| {
            tracing::error!(error = %e, feedback_id = fid, "Failed to submit feedback response");
            // Check if it's a status error
            let msg = e.to_string();
            if msg.contains("Cannot respond") {
                ServerError::BadRequest(msg)
            } else {
                ServerError::Internal(format!("Failed to submit feedback response: {}", e))
            }
        })?;

    tracing::info!(
        task_id = tid,
        feedback_id = fid,
        "Feedback response submitted"
    );

    Ok(Json(RespondToFeedbackResponse {
        id: feedback_id,
        task_id,
        status: db_to_api_feedback_status(updated.status),
        message: Some("Feedback response submitted successfully".to_string()),
    }))
}

/// Withdraw a feedback request
///
/// DELETE /api/v1/loop-tasks/{id}/feedback/{fid}
#[utoipa::path(
    delete,
    path = "/api/v1/loop-tasks/{id}/feedback/{fid}",
    params(
        ("id" = i64, Path, description = "Loop task ID"),
        ("fid" = i64, Path, description = "Feedback request ID")
    ),
    responses(
        (status = 200, description = "Feedback request withdrawn successfully", body = WithdrawFeedbackResponse),
        (status = 400, description = "Feedback request already in terminal state"),
        (status = 404, description = "Loop task or feedback request not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn withdraw_feedback(
    State(state): State<AppState>,
    Path((task_id, feedback_id)): Path<(String, String)>,
) -> ServerResult<Json<WithdrawFeedbackResponse>> {
    let tid: i64 = task_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid task ID: {}", task_id)))?;

    let fid: i64 = feedback_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid feedback ID: {}", feedback_id)))?;

    let conn =
        state.db.connection().lock().map_err(|e| {
            ServerError::Internal(format!("Failed to get database connection: {}", e))
        })?;

    // Verify the task exists
    let task_store = LoopTaskStore::new(&conn);
    let _task = task_store
        .get(LoopTaskId(tid))
        .map_err(|e| {
            tracing::error!(error = %e, task_id = tid, "Failed to get loop task");
            ServerError::Internal(format!("Failed to get loop task: {}", e))
        })?
        .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

    // Get the feedback request and verify it belongs to this task
    let feedback_store = FeedbackRequestStore::new(&conn);
    let feedback = feedback_store
        .get(FeedbackRequestId(fid))
        .map_err(|e| {
            tracing::error!(error = %e, feedback_id = fid, "Failed to get feedback request");
            ServerError::Internal(format!("Failed to get feedback request: {}", e))
        })?
        .ok_or_else(|| ServerError::FeedbackNotFound(feedback_id.clone()))?;

    if feedback.loop_task_id != tid {
        return Err(ServerError::FeedbackNotFound(feedback_id));
    }

    // Check if already terminal
    if feedback.is_terminal() {
        return Err(ServerError::BadRequest(format!(
            "Cannot withdraw feedback request in '{}' status",
            feedback.status
        )));
    }

    // Withdraw the request
    let updated = feedback_store.withdraw(FeedbackRequestId(fid)).map_err(|e| {
        tracing::error!(error = %e, feedback_id = fid, "Failed to withdraw feedback request");
        ServerError::Internal(format!("Failed to withdraw feedback request: {}", e))
    })?;

    tracing::info!(
        task_id = tid,
        feedback_id = fid,
        "Feedback request withdrawn"
    );

    Ok(Json(WithdrawFeedbackResponse {
        id: feedback_id,
        task_id,
        status: db_to_api_feedback_status(updated.status),
        message: Some("Feedback request withdrawn successfully".to_string()),
    }))
}

/// Serve feedback HTML content
///
/// GET /api/v1/loop-tasks/{id}/feedback/{fid}/content/*path
///
/// Serves static files from the feedback content directory. The content directory
/// is typically at `.ah/feedback/{task_id}/{feedback_id}/`.
///
/// Security: Paths are validated to prevent directory traversal attacks.
pub async fn serve_feedback_content(
    State(state): State<AppState>,
    Path((task_id, feedback_id, file_path)): Path<(String, String, String)>,
) -> ServerResult<Response> {
    let tid: i64 = task_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid task ID: {}", task_id)))?;

    let fid: i64 = feedback_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("Invalid feedback ID: {}", feedback_id)))?;

    // Resolve the file path within a synchronous block to avoid holding the lock across await
    let (canonical_file, final_path) = {
        let conn = state.db.connection().lock().map_err(|e| {
            ServerError::Internal(format!("Failed to get database connection: {}", e))
        })?;

        // Get the feedback request to find the content directory
        let feedback_store = FeedbackRequestStore::new(&conn);
        let feedback = feedback_store
            .get(FeedbackRequestId(fid))
            .map_err(|e| {
                tracing::error!(error = %e, feedback_id = fid, "Failed to get feedback request");
                ServerError::Internal(format!("Failed to get feedback request: {}", e))
            })?
            .ok_or_else(|| ServerError::FeedbackNotFound(feedback_id.clone()))?;

        // Verify the feedback belongs to this task
        if feedback.loop_task_id != tid {
            return Err(ServerError::FeedbackNotFound(feedback_id));
        }

        // Get the content directory
        let content_dir = feedback.content_dir.ok_or_else(|| {
            ServerError::BadRequest("This feedback request has no content directory".to_string())
        })?;

        // Build the full path to the content directory
        // The content_dir is relative to .ah/feedback/ or can be absolute
        let base_path = if PathBuf::from(&content_dir).is_absolute() {
            PathBuf::from(&content_dir)
        } else {
            // Use workspace path from the task if available, otherwise use current dir
            let task_store = LoopTaskStore::new(&conn);
            let task = task_store
                .get(LoopTaskId(tid))
                .map_err(|e| ServerError::Internal(format!("Failed to get loop task: {}", e)))?
                .ok_or_else(|| ServerError::TaskNotFound(task_id.clone()))?;

            let workspace = task.workspace_path.unwrap_or_else(|| ".".to_string());
            PathBuf::from(workspace).join(".ah").join("feedback").join(&content_dir)
        };

        // Security: Validate the file path to prevent directory traversal
        // Remove any leading slashes and normalize the path
        let sanitized_path = file_path.trim_start_matches('/').replace("..", "");

        // If the sanitized path is empty, default to index.html
        let final_path = if sanitized_path.is_empty() || sanitized_path == "/" {
            "index.html".to_string()
        } else {
            sanitized_path
        };

        // Check if the base path exists
        if !base_path.exists() {
            tracing::warn!(
                feedback_id = fid,
                content_dir = %base_path.display(),
                "Feedback content directory does not exist"
            );
            return Err(ServerError::BadRequest(format!(
                "Content directory does not exist: {}",
                base_path.display()
            )));
        }

        // Build the full file path
        let full_path = base_path.join(&final_path);

        // Security: Ensure the resolved path is within the content directory
        let canonical_base = base_path.canonicalize().map_err(|e| {
            ServerError::Internal(format!("Failed to canonicalize base path: {}", e))
        })?;

        let canonical_file = full_path.canonicalize().map_err(|_| {
            // File doesn't exist
            ServerError::FeedbackNotFound(format!("Content file not found: {}", final_path))
        })?;

        if !canonical_file.starts_with(&canonical_base) {
            tracing::warn!(
                feedback_id = fid,
                requested_path = %final_path,
                "Directory traversal attempt blocked"
            );
            return Err(ServerError::BadRequest("Invalid content path".to_string()));
        }

        (canonical_file, final_path)
    }; // Lock is dropped here

    // Read the file contents asynchronously (lock is no longer held)
    let file_contents = fs::read(&canonical_file).await.map_err(|e| {
        tracing::error!(
            feedback_id = fid,
            file_path = %canonical_file.display(),
            error = %e,
            "Failed to read feedback content file"
        );
        ServerError::Internal(format!("Failed to read file: {}", e))
    })?;

    // Determine the content type based on the file extension
    let content_type = guess_content_type(&final_path);

    // Build the response with appropriate headers
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, file_contents.len())
        // Cache control for static assets
        .header(header::CACHE_CONTROL, "public, max-age=3600")
        .body(Body::from(file_contents))
        .map_err(|e| ServerError::Internal(format!("Failed to build response: {}", e)))?;

    Ok(response.into_response())
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_api_to_db_feedback_type_conversion() {
        assert_eq!(
            api_to_db_feedback_type(ApiFeedbackType::Question),
            DbFeedbackType::Question
        );
        assert_eq!(
            api_to_db_feedback_type(ApiFeedbackType::Options),
            DbFeedbackType::Options
        );
        assert_eq!(
            api_to_db_feedback_type(ApiFeedbackType::Confirmation),
            DbFeedbackType::Confirmation
        );
        assert_eq!(
            api_to_db_feedback_type(ApiFeedbackType::Information),
            DbFeedbackType::Information
        );
    }

    #[test]
    fn test_db_to_api_feedback_type_conversion() {
        assert_eq!(
            db_to_api_feedback_type(DbFeedbackType::Question),
            ApiFeedbackType::Question
        );
        assert_eq!(
            db_to_api_feedback_type(DbFeedbackType::Options),
            ApiFeedbackType::Options
        );
        assert_eq!(
            db_to_api_feedback_type(DbFeedbackType::Confirmation),
            ApiFeedbackType::Confirmation
        );
        assert_eq!(
            db_to_api_feedback_type(DbFeedbackType::Information),
            ApiFeedbackType::Information
        );
    }

    #[test]
    fn test_db_to_api_feedback_status_conversion() {
        assert_eq!(
            db_to_api_feedback_status(DbFeedbackStatus::Pending),
            ApiFeedbackStatus::Pending
        );
        assert_eq!(
            db_to_api_feedback_status(DbFeedbackStatus::Answered),
            ApiFeedbackStatus::Answered
        );
        assert_eq!(
            db_to_api_feedback_status(DbFeedbackStatus::Expired),
            ApiFeedbackStatus::Expired
        );
        assert_eq!(
            db_to_api_feedback_status(DbFeedbackStatus::Withdrawn),
            ApiFeedbackStatus::Withdrawn
        );
    }

    #[test]
    fn test_parse_feedback_status_filter() {
        assert_eq!(
            parse_feedback_status_filter("pending"),
            Some(DbFeedbackStatus::Pending)
        );
        assert_eq!(
            parse_feedback_status_filter("ANSWERED"),
            Some(DbFeedbackStatus::Answered)
        );
        assert_eq!(
            parse_feedback_status_filter("Expired"),
            Some(DbFeedbackStatus::Expired)
        );
        assert_eq!(parse_feedback_status_filter("invalid"), None);
    }

    #[test]
    fn test_parse_feedback_type_filter() {
        assert_eq!(
            parse_feedback_type_filter("question"),
            Some(DbFeedbackType::Question)
        );
        assert_eq!(
            parse_feedback_type_filter("OPTIONS"),
            Some(DbFeedbackType::Options)
        );
        assert_eq!(parse_feedback_type_filter("invalid"), None);
    }

    #[test]
    fn test_create_feedback_links() {
        let links = create_feedback_links("123", "456", true);
        assert_eq!(links.self_link, "/api/v1/loop-tasks/123/feedback/456");
        assert_eq!(links.respond, "/api/v1/loop-tasks/123/feedback/456/respond");
        assert_eq!(
            links.content,
            Some("/api/v1/loop-tasks/123/feedback/456/content/".to_string())
        );

        let links_no_content = create_feedback_links("123", "456", false);
        assert!(links_no_content.content.is_none());
    }
}
