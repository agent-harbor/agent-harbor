// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Endpoint-approval REST routes (Sensitive Data Sources SDS10): the human
//! side of an endpoint's `allow-dynamic` requests, over the session's
//! Approval Bus registry ([`crate::endpoint_brokers::EndpointApprovalBridge`]).
//!
//! - `GET /api/v1/sessions/{id}/endpoint-approvals` →
//!   [`EndpointApprovalListResponse`]
//! - `POST /api/v1/sessions/{id}/endpoint-approvals/{rid}/decision` ←
//!   [`ResolveEndpointApprovalRequest`] → [`ResolveEndpointApprovalResponse`]
//!
//! Both are human-UI-only (`crate::data_auth::is_human_ui_route`): the
//! data-auth layer admits a GUI token or the signed-in WebUI and nothing
//! else, so an agent cannot answer its own request.

use ah_local_db::TenantContext;
use ah_rest_api_contract::endpoint::{
    EndpointApprovalListResponse, ResolveEndpointApprovalRequest, ResolveEndpointApprovalResponse,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
};

use crate::error::{ServerError, ServerResult};
use crate::handlers::sessions::require_tenant_session_row;
use crate::state::AppState;

/// `GET /api/v1/sessions/{id}/endpoint-approvals`: the session's pending
/// requests (empty when it has none, or no endpoint broker).
pub async fn list_endpoint_approvals(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<EndpointApprovalListResponse>> {
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    let items = state
        .data_access
        .endpoint_approvals()
        .list_pending(&session_id)
        .unwrap_or_default();
    Ok(Json(EndpointApprovalListResponse { items }))
}

/// `POST /api/v1/sessions/{id}/endpoint-approvals/{rid}/decision`: answer
/// one pending request. `404` when the session has no endpoint broker or no
/// such pending request (unknown, answered, or timed out).
pub async fn resolve_endpoint_approval(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, request_id)): Path<(String, u64)>,
    Json(body): Json<ResolveEndpointApprovalRequest>,
) -> ServerResult<Json<ResolveEndpointApprovalResponse>> {
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    match state
        .data_access
        .endpoint_approvals()
        .resolve(&session_id, request_id, body.decision)
    {
        Ok(true) => Ok(Json(ResolveEndpointApprovalResponse {
            id: request_id,
            resolved: true,
        })),
        Ok(false) => Err(ServerError::NotFound(format!(
            "no pending endpoint approval with id {request_id} for session {session_id}"
        ))),
        Err(()) => Err(ServerError::NotFound(format!(
            "no endpoint broker runs for session {session_id}"
        ))),
    }
}
