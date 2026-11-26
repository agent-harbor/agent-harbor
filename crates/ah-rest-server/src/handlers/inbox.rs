// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/inbox`: the items waiting for the operator, in the next-item
//! selector's order (`specs/Inbox-Prioritization.md` § "Next-Item
//! Selector"). The order is computed here so that the WebUI, the TUI and the
//! CLI render one order instead of each computing its own; the collection
//! and the ranking live in [`crate::inbox`].

use ah_local_db::TenantContext;
use ah_rest_api_contract::{FilterQuery, InboxClaim, InboxClaimRequest, InboxResponse};
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::response::Json;

use crate::ServerResult;
use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::state::AppState;

/// The session list's scoping filters `GET /api/v1/inbox` accepts.
#[derive(Debug, Default, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct InboxQuery {
    /// Only sessions of this organization (as on `GET /api/v1/sessions`).
    pub org_id: Option<String>,
    /// Only sessions of this project.
    pub project_id: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/v1/inbox",
    params(InboxQuery),
    responses(
        (status = 200, description = "Every waiting item, in order, with its explanation", body = InboxResponse),
        (status = 500, description = "The sessions could not be read")
    ),
    tag = "sessions"
)]
pub async fn get_inbox(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<ah_local_db::TeamContext>,
    State(state): State<AppState>,
    Query(scope): Query<InboxQuery>,
) -> ServerResult<Json<InboxResponse>> {
    // The same scoping as the session list: the tenant's sessions, the
    // caller's team, and in single-user mode the sessions recorded without
    // a tenant; `org_id` and `project_id` narrow it as they narrow the list.
    let org_id = tenant_ctx.org_id().as_ref().to_string();
    let team = team_ctx.team().map(|team| team.as_str());
    let allow_unscoped = matches!(state.config.deployment_mode, DeploymentMode::SingleUser);
    // The filters name this server's organizations and projects, which a
    // connected server does not share: a filtered read is this server's own.
    let scoped = scope.org_id.is_some() || scope.project_id.is_some();
    let filters = FilterQuery {
        org_id: scope.org_id,
        project_id: scope.project_id,
        ..FilterQuery::default()
    };
    let inbox = crate::inbox::inbox_for(&state, &filters, &org_id, team, allow_unscoped)
        .await
        .map_err(|error| ServerError::Internal(format!("the inbox could not be read: {error}")))?;
    // A daemon with a fleet serves its servers' items too
    // (`specs/Inbox-Prioritization.md` § "A fleet's inbox through the local
    // daemon"); a server without one serves its own unchanged.
    if scoped {
        return Ok(Json(inbox));
    }
    Ok(Json(crate::inbox::with_fleet(&state, inbox).await))
}

/// `DELETE /api/v1/inbox/items/{itemId}/claim`'s query: who releases.
#[derive(Debug, Default, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct InboxClaimReleaseQuery {
    /// The session id of the Manager releasing its claim.
    pub claimant: String,
}

/// Whether `item_id` waits in this server's inbox, as the caller's inbox
/// lists it (the session list's scoping). A claim is for a waiting item: an
/// item that was answered, or never existed, has nothing to decide.
async fn item_is_waiting(
    state: &AppState,
    tenant_ctx: &TenantContext,
    team_ctx: &ah_local_db::TeamContext,
    item_id: &str,
) -> ServerResult<bool> {
    let org_id = tenant_ctx.org_id().as_ref().to_string();
    let team = team_ctx.team().map(|team| team.as_str());
    let allow_unscoped = matches!(state.config.deployment_mode, DeploymentMode::SingleUser);
    Box::pin(crate::inbox::item_waits(
        state,
        &FilterQuery::default(),
        &org_id,
        team,
        allow_unscoped,
        item_id,
    ))
    .await
    .map_err(|error| ServerError::Internal(format!("the inbox could not be read: {error}")))
}

/// The contract form of a claim.
fn claim_body(claim: &crate::inbox_claims::InboxClaim) -> InboxClaim {
    InboxClaim {
        claimant: claim.claimant.clone(),
        expires_at: i64::try_from(claim.expires_at_ms)
            .ok()
            .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
            .unwrap_or(chrono::DateTime::<chrono::Utc>::MAX_UTC),
    }
}

/// The server's time, in Unix milliseconds, on the clock the evaluation
/// scheduler runs by, so a claim lapses on the same time line the
/// scheduler plans on.
fn now_ms(state: &AppState) -> u64 {
    u64::try_from(state.cache_warmth.clock().now().timestamp_millis()).unwrap_or_default()
}

#[utoipa::path(
    post,
    path = "/api/v1/inbox/items/{itemId}/claim",
    params(("itemId" = String, Path, description = "The inbox item's id")),
    request_body = InboxClaimRequest,
    responses(
        (status = 200, description = "Claimed, or renewed by the same claimant", body = InboxClaim),
        (status = 400, description = "No claimant named"),
        (status = 404, description = "The item is not waiting"),
        (status = 409, description = "Another Manager holds the item", body = InboxClaim)
    ),
    tag = "sessions"
)]
/// Claim a waiting item for the Manager about to decide it
/// (`specs/REST-Service/API.md` § Claim an inbox item).
pub async fn claim_inbox_item(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<ah_local_db::TeamContext>,
    State(state): State<AppState>,
    Path(item_id): Path<String>,
    Json(request): Json<InboxClaimRequest>,
) -> ServerResult<(StatusCode, Json<InboxClaim>)> {
    let claimant = request.claimant.trim();
    if claimant.is_empty() {
        return Err(ServerError::BadRequest("a claim names its claimant".into()));
    }
    if !item_is_waiting(&state, &tenant_ctx, &team_ctx, &item_id).await? {
        return Err(ServerError::NotFound(format!(
            "inbox item {item_id} is not waiting"
        )));
    }
    match state.config.inbox_claims.claim(&item_id, claimant, now_ms(&state)) {
        Ok(claim) => {
            // The inbox stream's readers see the claim (HHP-M3).
            state.inbox.change_signal().notify_waiters();
            Ok((StatusCode::OK, Json(claim_body(&claim))))
        }
        Err(held) => Ok((StatusCode::CONFLICT, Json(claim_body(&held)))),
    }
}

#[utoipa::path(
    delete,
    path = "/api/v1/inbox/items/{itemId}/claim",
    params(("itemId" = String, Path, description = "The inbox item's id"), InboxClaimReleaseQuery),
    responses((status = 204, description = "The caller holds no claim on the item now")),
    tag = "sessions"
)]
/// Release the caller's claim on an item. Idempotent: releasing a claim the
/// caller does not hold (it lapsed, was released, or is another Manager's)
/// changes nothing and still answers `204`.
pub async fn release_inbox_item_claim(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<ah_local_db::TeamContext>,
    State(state): State<AppState>,
    Path(item_id): Path<String>,
    Query(query): Query<InboxClaimReleaseQuery>,
) -> ServerResult<StatusCode> {
    // Only an item in the caller's inbox is released, as only such an item
    // is claimed: a caller outside its scope cannot free another
    // organization's item for a second Manager.
    if item_is_waiting(&state, &tenant_ctx, &team_ctx, &item_id).await? {
        if state.config.inbox_claims.release(&item_id, query.claimant.trim()) {
            state.inbox.change_signal().notify_waiters();
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    put,
    path = "/api/v1/sessions/{id}/viewing",
    params(("id" = String, Path, description = "The session the operator is looking at")),
    responses(
        (status = 204, description = "The session's waiting item is held for 60 s more"),
        (status = 404, description = "No session the caller can see")
    ),
    tag = "sessions"
)]
/// The operator is looking at the session now (`specs/REST-Service/API.md` §
/// Viewing heartbeat): the evaluation scheduler holds the item the session
/// waits on until 60 s after the last heartbeat. It records nothing on the
/// session and is not an answer. Without a Manager there is nothing to hold,
/// and the heartbeat still answers `204`.
pub async fn put_session_viewing(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<StatusCode> {
    // The scoping every other per-session endpoint applies (`GET
    // /api/v1/sessions/{id}`): another tenant's session is not found.
    crate::handlers::sessions::require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    if let Some(setup) = state.config.manager_evaluation.get() {
        setup.holds.viewing(&session_id, now_ms(&state));
    }
    Ok(StatusCode::NO_CONTENT)
}
