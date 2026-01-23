// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Human Feedback REST API endpoints (STUB)
//!
//! NOTE: Loop-specific task management has been removed from the database layer.
//! Feedback endpoints are currently stubs pending redesign to be session-centric
//! rather than task-centric.
//!
//! Future design:
//! - POST /api/v1/sessions/{session_id}/feedback - Create feedback request
//! - GET /api/v1/sessions/{session_id}/feedback - List feedback requests
//! - GET /api/v1/feedback/{fid} - Get feedback request details (by ID only)
//! - POST /api/v1/feedback/{fid}/respond - Submit response
//! - DELETE /api/v1/feedback/{fid} - Withdraw request
//!
//! See: User feedback on layer separation in Long-Horizon Loop Driver spec

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use ah_rest_api_contract::{
    CreateFeedbackRequest, CreateFeedbackResponse, FeedbackFilterQuery, FeedbackListResponse,
    FeedbackResponse, RespondToFeedbackRequest, RespondToFeedbackResponse,
    WithdrawFeedbackResponse,
};
use axum::{
    Json,
    body::Body,
    extract::{Path, Query, State},
    response::Response,
};

// =============================================================================
// Feedback Endpoints (STUBS - Being redesigned as session-centric)
// =============================================================================

/// Create a feedback request for a task - STUB
///
/// POST /api/v1/tasks/{id}/feedback
pub async fn create_feedback_for_task(
    State(_state): State<AppState>,
    Path(_task_id): Path<String>,
    Json(_request): Json<CreateFeedbackRequest>,
) -> ServerResult<Json<CreateFeedbackResponse>> {
    Err(ServerError::NotImplemented(
        "Feedback endpoints are being redesigned to be session-centric. \
         Use the session-based feedback endpoints instead."
            .to_string(),
    ))
}

/// List feedback requests for a task - STUB
///
/// GET /api/v1/tasks/{id}/feedback
pub async fn list_feedback_for_task(
    State(_state): State<AppState>,
    Path(_task_id): Path<String>,
    Query(_filters): Query<FeedbackFilterQuery>,
) -> ServerResult<Json<FeedbackListResponse>> {
    Err(ServerError::NotImplemented(
        "Feedback endpoints are being redesigned to be session-centric.".to_string(),
    ))
}

/// Get a specific feedback request - STUB
///
/// GET /api/v1/tasks/{id}/feedback/{fid}
pub async fn get_feedback(
    State(_state): State<AppState>,
    Path((_task_id, _feedback_id)): Path<(String, String)>,
) -> ServerResult<Json<FeedbackResponse>> {
    Err(ServerError::NotImplemented(
        "Feedback endpoints are being redesigned to be session-centric.".to_string(),
    ))
}

/// Respond to a feedback request - STUB
///
/// POST /api/v1/tasks/{id}/feedback/{fid}/respond
pub async fn respond_to_feedback(
    State(_state): State<AppState>,
    Path((_task_id, _feedback_id)): Path<(String, String)>,
    Json(_request): Json<RespondToFeedbackRequest>,
) -> ServerResult<Json<RespondToFeedbackResponse>> {
    Err(ServerError::NotImplemented(
        "Feedback endpoints are being redesigned to be session-centric.".to_string(),
    ))
}

/// Withdraw a feedback request - STUB
///
/// DELETE /api/v1/tasks/{id}/feedback/{fid}
pub async fn withdraw_feedback(
    State(_state): State<AppState>,
    Path((_task_id, _feedback_id)): Path<(String, String)>,
) -> ServerResult<Json<WithdrawFeedbackResponse>> {
    Err(ServerError::NotImplemented(
        "Feedback endpoints are being redesigned to be session-centric.".to_string(),
    ))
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
            "Feedback content serving is being redesigned to be session-centric.",
        ))
        .unwrap()
}
