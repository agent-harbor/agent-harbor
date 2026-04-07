// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Human Feedback REST API endpoints
//!
//! Provides CRUD operations for feedback requests scoped to tasks.
//!
//! Routes:
//! - POST /api/v1/tasks/{id}/feedback - Create feedback request
//! - GET /api/v1/tasks/{id}/feedback - List feedback requests
//! - GET /api/v1/tasks/{id}/feedback/{fid} - Get feedback request details
//! - POST /api/v1/tasks/{id}/feedback/{fid}/respond - Submit response
//! - DELETE /api/v1/tasks/{id}/feedback/{fid} - Withdraw request
//! - GET /api/v1/tasks/{id}/feedback/{fid}/content/*path - Serve feedback content (stub)

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use ah_local_db::{
    CreateFeedbackRequestParams, FeedbackRequestFilter, FeedbackRequestId, FeedbackRequestRecord,
    FeedbackRequestStore, TenantContext,
};
use ah_rest_api_contract::{
    CreateFeedbackRequest, CreateFeedbackResponse, FeedbackFilterQuery, FeedbackLinks,
    FeedbackListResponse, FeedbackResponse, RespondToFeedbackRequest, RespondToFeedbackResponse,
    WithdrawFeedbackResponse,
};
use axum::{
    Extension, Json,
    body::Body,
    extract::{Path, Query, State},
    response::Response,
};

// =============================================================================
// Type conversions between ah_rest_api_contract and ah_local_db
// =============================================================================

/// Convert contract FeedbackType to db FeedbackType
fn contract_to_db_feedback_type(
    ft: &ah_rest_api_contract::FeedbackType,
) -> ah_local_db::FeedbackType {
    match ft {
        ah_rest_api_contract::FeedbackType::Question => ah_local_db::FeedbackType::Question,
        ah_rest_api_contract::FeedbackType::Options => ah_local_db::FeedbackType::Options,
        ah_rest_api_contract::FeedbackType::Confirmation => {
            ah_local_db::FeedbackType::Confirmation
        }
        ah_rest_api_contract::FeedbackType::Information => ah_local_db::FeedbackType::Information,
    }
}

/// Convert db FeedbackType to contract FeedbackType
fn db_to_contract_feedback_type(
    ft: &ah_local_db::FeedbackType,
) -> ah_rest_api_contract::FeedbackType {
    match ft {
        ah_local_db::FeedbackType::Question => ah_rest_api_contract::FeedbackType::Question,
        ah_local_db::FeedbackType::Options => ah_rest_api_contract::FeedbackType::Options,
        ah_local_db::FeedbackType::Confirmation => {
            ah_rest_api_contract::FeedbackType::Confirmation
        }
        ah_local_db::FeedbackType::Information => ah_rest_api_contract::FeedbackType::Information,
    }
}

/// Convert db FeedbackStatus to contract FeedbackStatus
fn db_to_contract_status(s: &ah_local_db::FeedbackStatus) -> ah_rest_api_contract::FeedbackStatus {
    match s {
        ah_local_db::FeedbackStatus::Pending => ah_rest_api_contract::FeedbackStatus::Pending,
        ah_local_db::FeedbackStatus::Answered => ah_rest_api_contract::FeedbackStatus::Answered,
        ah_local_db::FeedbackStatus::Expired => ah_rest_api_contract::FeedbackStatus::Expired,
        ah_local_db::FeedbackStatus::Withdrawn => ah_rest_api_contract::FeedbackStatus::Withdrawn,
    }
}

// =============================================================================
// Helper functions
// =============================================================================

/// Build FeedbackLinks for a feedback request.
fn build_feedback_links(task_id: &str, feedback_id: &str, content_dir: &Option<String>) -> FeedbackLinks {
    let base = format!("/api/v1/tasks/{}/feedback/{}", task_id, feedback_id);
    FeedbackLinks {
        self_link: base.clone(),
        respond: format!("{}/respond", base),
        content: content_dir
            .as_ref()
            .map(|_| format!("{}/content", base)),
    }
}

/// Convert a FeedbackRequestRecord to a FeedbackResponse.
fn record_to_response(record: &FeedbackRequestRecord) -> FeedbackResponse {
    let id_str = record.id.0.to_string();
    let links = build_feedback_links(&record.task_id, &id_str, &record.content_dir);

    // Convert db options (serde_json::Value) to contract options (Vec<FeedbackOption>)
    let options = record.options.as_ref().and_then(|v| {
        serde_json::from_value::<Vec<ah_rest_api_contract::FeedbackOption>>(v.clone()).ok()
    });

    FeedbackResponse {
        id: id_str,
        task_id: record.task_id.clone(),
        session_id: None, // session_id is not stored in the DB record
        feedback_type: db_to_contract_feedback_type(&record.feedback_type),
        question: record.question.clone(),
        options,
        content_dir: record.content_dir.clone(),
        status: db_to_contract_status(&record.status),
        response: record.response.clone(),
        created_at: record.created_at.clone(),
        updated_at: record.updated_at.clone(),
        expires_at: record.expires_at.clone(),
        links,
    }
}

/// Parse a feedback ID string into a FeedbackRequestId.
fn parse_feedback_id(feedback_id: &str) -> ServerResult<FeedbackRequestId> {
    feedback_id
        .parse::<i64>()
        .map(FeedbackRequestId)
        .map_err(|_| {
            ServerError::BadRequest(format!("Invalid feedback ID: '{}'", feedback_id))
        })
}

// =============================================================================
// Feedback Endpoints
// =============================================================================

/// Create a feedback request for a task.
///
/// POST /api/v1/tasks/{id}/feedback
pub async fn create_feedback_for_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Json(request): Json<CreateFeedbackRequest>,
) -> ServerResult<Json<CreateFeedbackResponse>> {
    if request.question.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "Question cannot be empty".to_string(),
        ));
    }

    // Convert options from Vec<FeedbackOption> to serde_json::Value
    let options_json = request
        .options
        .as_ref()
        .map(|opts| serde_json::to_value(opts))
        .transpose()
        .map_err(|e| ServerError::Internal(format!("Failed to serialize options: {}", e)))?;

    let params = CreateFeedbackRequestParams {
        task_id: task_id.clone(),
        feedback_type: contract_to_db_feedback_type(&request.feedback_type),
        question: request.question.clone(),
        options: options_json,
        content_dir: request.content_dir.clone(),
        expires_at: request.expires_at.clone(),
    };

    let store = FeedbackRequestStore::new(state.db.pool(), &tenant_ctx);
    let record = store.create(&params).await?;

    let id_str = record.id.0.to_string();
    let links = build_feedback_links(&task_id, &id_str, &record.content_dir);

    Ok(Json(CreateFeedbackResponse {
        id: id_str,
        task_id,
        status: db_to_contract_status(&record.status),
        links,
    }))
}

/// List feedback requests for a task.
///
/// GET /api/v1/tasks/{id}/feedback
pub async fn list_feedback_for_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    Query(filters): Query<FeedbackFilterQuery>,
) -> ServerResult<Json<FeedbackListResponse>> {
    let store = FeedbackRequestStore::new(state.db.pool(), &tenant_ctx);

    // Parse filter status and feedback_type strings into db enum types
    let status_filter = filters
        .status
        .as_ref()
        .and_then(|s| s.parse::<ah_local_db::FeedbackStatus>().ok());

    let type_filter = filters
        .feedback_type
        .as_ref()
        .and_then(|s| s.parse::<ah_local_db::FeedbackType>().ok());

    let filter = FeedbackRequestFilter {
        task_id: Some(task_id.clone()),
        status: status_filter,
        feedback_type: type_filter,
        limit: filters.limit,
        offset: filters.offset,
    };

    let records = store.list(&filter).await?;
    let total = records.len() as i64;
    let items: Vec<FeedbackResponse> = records.iter().map(record_to_response).collect();

    Ok(Json(FeedbackListResponse {
        task_id,
        items,
        total,
    }))
}

/// Get a specific feedback request.
///
/// GET /api/v1/tasks/{id}/feedback/{fid}
pub async fn get_feedback(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, feedback_id)): Path<(String, String)>,
) -> ServerResult<Json<FeedbackResponse>> {
    let fid = parse_feedback_id(&feedback_id)?;
    let store = FeedbackRequestStore::new(state.db.pool(), &tenant_ctx);

    let record = store
        .get(fid)
        .await?
        .ok_or_else(|| ServerError::FeedbackNotFound(feedback_id.clone()))?;

    // Verify the feedback belongs to the specified task
    if record.task_id != task_id {
        return Err(ServerError::FeedbackNotFound(feedback_id));
    }

    Ok(Json(record_to_response(&record)))
}

/// Respond to a feedback request.
///
/// POST /api/v1/tasks/{id}/feedback/{fid}/respond
pub async fn respond_to_feedback(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, feedback_id)): Path<(String, String)>,
    Json(request): Json<RespondToFeedbackRequest>,
) -> ServerResult<Json<RespondToFeedbackResponse>> {
    let fid = parse_feedback_id(&feedback_id)?;
    let store = FeedbackRequestStore::new(state.db.pool(), &tenant_ctx);

    // Verify the feedback exists and belongs to this task
    let existing = store
        .get(fid)
        .await?
        .ok_or_else(|| ServerError::FeedbackNotFound(feedback_id.clone()))?;

    if existing.task_id != task_id {
        return Err(ServerError::FeedbackNotFound(feedback_id));
    }

    if !existing.is_pending() {
        return Err(ServerError::BadRequest(format!(
            "Cannot respond to feedback request in '{}' status",
            existing.status
        )));
    }

    let record = store.respond(fid, request.response).await?;

    Ok(Json(RespondToFeedbackResponse {
        id: record.id.0.to_string(),
        task_id: record.task_id,
        status: db_to_contract_status(&record.status),
        message: Some("Feedback response recorded successfully".to_string()),
    }))
}

/// Withdraw a feedback request.
///
/// DELETE /api/v1/tasks/{id}/feedback/{fid}
pub async fn withdraw_feedback(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((task_id, feedback_id)): Path<(String, String)>,
) -> ServerResult<Json<WithdrawFeedbackResponse>> {
    let fid = parse_feedback_id(&feedback_id)?;
    let store = FeedbackRequestStore::new(state.db.pool(), &tenant_ctx);

    // Verify the feedback exists and belongs to this task
    let existing = store
        .get(fid)
        .await?
        .ok_or_else(|| ServerError::FeedbackNotFound(feedback_id.clone()))?;

    if existing.task_id != task_id {
        return Err(ServerError::FeedbackNotFound(feedback_id));
    }

    if existing.is_terminal() {
        return Err(ServerError::BadRequest(format!(
            "Cannot withdraw feedback request in '{}' status",
            existing.status
        )));
    }

    let record = store.withdraw(fid).await?;

    Ok(Json(WithdrawFeedbackResponse {
        id: record.id.0.to_string(),
        task_id: record.task_id,
        status: db_to_contract_status(&record.status),
        message: Some("Feedback request withdrawn successfully".to_string()),
    }))
}

/// Serve feedback HTML content - STUB
///
/// GET /api/v1/tasks/{id}/feedback/{fid}/content/*path
pub async fn serve_feedback_content(
    State(_state): State<AppState>,
    Path((_task_id, _feedback_id, _path)): Path<(String, String, String)>,
) -> Response<Body> {
    Response::builder()
        .status(501)
        .body(Body::from(
            "Feedback content serving is not yet implemented.",
        ))
        .unwrap()
}
