// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Domain-approval REST endpoints (Configurable Egress Broker — EG1).
//!
//! The egress analog of [`crate::handlers::sudo_approvals`]. Surfaces the
//! per-session egress broker's pending `DomainApprovalRequest`s and the decision
//! endpoint that resolves them, reusing the in-process broker↔REST bridge
//! ([`crate::domain_approvals::DomainApprovalBridge`]) over the EG0
//! `PendingRegistry` seam.
//!
//! Routes (tenant-scoped — the caller must own the session):
//!
//! - `GET /api/v1/sessions/{id}/domain-approvals` →
//!   [`DomainApprovalListResponse`]: the session's currently-pending domain
//!   approvals, ordered by request id.
//! - `POST /api/v1/sessions/{id}/domain-approvals/{rid}/decision` ←
//!   [`ResolveDomainApprovalRequest`] (a [`DomainDecision`]; no credential) →
//!   resolves the parked broker invocation via `PendingRegistry::resolve`.

use ah_local_db::TenantContext;
use ah_rest_api_contract::domain::{
    DomainApprovalListResponse, ResolveDomainApprovalRequest, ResolveDomainApprovalResponse,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
};

use crate::error::{ServerError, ServerResult};
use crate::handlers::sessions::require_tenant_session_row;
use crate::state::AppState;

/// `GET /api/v1/sessions/{id}/domain-approvals`
///
/// List the session's currently-pending domain approvals. Requires the caller's
/// tenant to own the session. Returns an empty list when a broker is armed but
/// has no pending requests, and also when no broker is armed for the session (so
/// a polling client need not special-case the disarmed state).
pub async fn list_domain_approvals(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<DomainApprovalListResponse>> {
    // Enforce tenant ownership of the session (404 on cross-tenant / unknown).
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;

    let items = state.domain_approvals.list_pending(&session_id).unwrap_or_default();
    Ok(Json(DomainApprovalListResponse { items }))
}

/// `POST /api/v1/sessions/{id}/domain-approvals/{rid}/decision`
///
/// Resolve a pending domain approval by posting a [`DomainDecision`] to the
/// broker. Requires the caller's tenant to own the session.
///
/// - `404` when no broker is armed for the session.
/// - `404` when the request id is unknown / already resolved.
/// - `200` with `resolved: true` when the parked broker invocation was unblocked.
///
/// [`DomainDecision`]: ah_rest_api_contract::domain::DomainDecision
pub async fn resolve_domain_approval(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, request_id)): Path<(String, u64)>,
    Json(body): Json<ResolveDomainApprovalRequest>,
) -> ServerResult<Json<ResolveDomainApprovalResponse>> {
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;

    match state.domain_approvals.resolve(&session_id, request_id, &body) {
        Ok(true) => Ok(Json(ResolveDomainApprovalResponse {
            id: request_id,
            resolved: true,
        })),
        Ok(false) => Err(ServerError::NotFound(format!(
            "no pending domain approval with id {request_id} for session {session_id}"
        ))),
        Err(()) => Err(ServerError::NotFound(format!(
            "no egress broker armed for session {session_id}"
        ))),
    }
}
