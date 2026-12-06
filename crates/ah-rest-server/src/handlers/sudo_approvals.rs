// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sudo-approval REST endpoints (Configurable Sudo Broker — M6).
//!
//! Surfaces the per-session sudo broker's pending [`SudoApprovalRequest`]s and
//! the decision endpoint that resolves them, reusing the in-process broker↔REST
//! bridge ([`crate::sudo_approvals::SudoApprovalBridge`]) over the M2
//! `PendingRegistry` seam.
//!
//! Routes (tenant-scoped — the caller must own the session):
//!
//! - `GET /api/v1/sessions/{id}/sudo-approvals` →
//!   [`SudoApprovalListResponse`]: the session's currently-pending sudo
//!   approvals, ordered by request id.
//! - `POST /api/v1/sessions/{id}/sudo-approvals/{rid}/decision` ←
//!   [`ResolveSudoApprovalRequest`] (a [`SudoDecision`] plus an OPTIONAL
//!   transient credential for the fallback backend) → resolves the parked
//!   broker invocation via `PendingRegistry::resolve`.
//!
//! The transient credential is moved straight into the broker outcome and is
//! never persisted, logged, or audited.

use ah_local_db::TenantContext;
use ah_rest_api_contract::sudo::{
    ResolveSudoApprovalRequest, ResolveSudoApprovalResponse, SudoApprovalListResponse,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
};

use crate::error::{ServerError, ServerResult};
use crate::handlers::sessions::require_tenant_session_row;
use crate::state::AppState;

/// `GET /api/v1/sessions/{id}/sudo-approvals`
///
/// List the session's currently-pending sudo approvals. Requires the caller's
/// tenant to own the session. Returns an empty list when a broker is armed but
/// has no pending requests, and also when no broker is armed for the session
/// (so a polling client need not special-case the disarmed state).
pub async fn list_sudo_approvals(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<SudoApprovalListResponse>> {
    // Enforce tenant ownership of the session (404 on cross-tenant / unknown).
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;

    let items = state.sudo_approvals.list_pending(&session_id).unwrap_or_default();
    Ok(Json(SudoApprovalListResponse { items }))
}

/// `POST /api/v1/sessions/{id}/sudo-approvals/{rid}/decision`
///
/// Resolve a pending sudo approval by posting a [`SudoDecision`] (and optional
/// transient credential) to the broker. Requires the caller's tenant to own the
/// session.
///
/// A broker in this server's own process resolves at once. Otherwise the
/// request is the session's launcher's (`specs/Sandboxing/Sudo-Broker.md`
/// § Approval transport), and the decision goes down to its recorder
/// ([`crate::gate_decisions::decide_here`]).
///
/// - `404` when the request is not parked (unknown, decided, or the session
///   ended).
/// - `501` on a hub, for a session a daemon runs (the relay is not built).
/// - `503` when the session's recorder cannot be reached.
/// - `200` with `resolved: true` when the decision was handed on.
pub async fn resolve_sudo_approval(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, request_id)): Path<(String, u64)>,
    Json(body): Json<ResolveSudoApprovalRequest>,
) -> ServerResult<Json<ResolveSudoApprovalResponse>> {
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;

    // A request on this server's own bridge (a broker in its process).
    if let Ok(true) = state.sudo_approvals.resolve(&session_id, request_id, &body) {
        return Ok(Json(ResolveSudoApprovalResponse {
            id: request_id,
            resolved: true,
        }));
    }
    // A broker in the session's launcher: the decision goes down to it from
    // the server that runs the session. The hub's relay to the session's
    // daemon is not built yet.
    if crate::handlers::direct_sessions::direct_session(&state, &tenant_ctx, &session_id)
        .await?
        .is_some()
    {
        return Err(ServerError::NotImplemented(format!(
            "deciding session {session_id}'s request on this hub: the relay to the session's \
             daemon is not built yet; decide it on the daemon's own server"
        )));
    }
    crate::gate_decisions::decide_here(
        &state,
        &session_id,
        ah_rest_api_contract::InboxSecurityGate::Sudo,
        request_id,
        crate::gate_decisions::sudo_decision(request_id, &body),
    )
    .await?;
    Ok(Json(ResolveSudoApprovalResponse {
        id: request_id,
        resolved: true,
    }))
}
