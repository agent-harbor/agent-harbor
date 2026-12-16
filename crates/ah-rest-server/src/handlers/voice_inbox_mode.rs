// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inbox voice mode's routes (VCP-M1f; `crate::voice_inbox_mode`):
//!
//! - `POST /api/v1/voice/inbox-mode` `{ "surface": {…} }` turns the mode on
//!   for the caller's waiting items: `201 { "callId" }`; `409` when nothing
//!   waits or the mode is already on (with its `callId`); `503` without a
//!   call engine.
//! - `DELETE /api/v1/voice/inbox-mode` turns it off at once:
//!   `202 { "callId" }`, or `404` when it is not on.
//! - `GET /api/v1/manager/inbox-items/{itemId}/brief`: the brief the Manager
//!   wrote for the item, or `404` while none is written.

use ah_local_db::TenantContext;
use axum::Json;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use crate::handlers::voice_rings::{DeclaredSurface, surface_checked};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use crate::voice_inbox_mode::{self, StartRefused};
use crate::voice_rings::Surface;

/// The body of `POST /voice/inbox-mode`: the surface that turned it on,
/// which carries the call's audio.
#[derive(Debug, Deserialize)]
pub struct InboxModeStart {
    pub surface: DeclaredSurface,
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// `POST /api/v1/voice/inbox-mode`.
pub async fn start_inbox_mode(
    Extension(tenant): Extension<TenantContext>,
    Extension(team): Extension<ah_local_db::TeamContext>,
    principal: Option<Extension<AuthenticatedTenantPrincipal>>,
    State(state): State<AppState>,
    Json(body): Json<InboxModeStart>,
) -> Response {
    let surface = match surface_checked(Surface {
        id: body.surface.id,
        label: body.surface.label,
    }) {
        Ok(surface) => surface,
        Err(refusal) => return refusal.into_response(),
    };
    // The caller's inbox, as `GET /api/v1/inbox` lists it and in its order.
    let inbox = match crate::handlers::inbox::read_caller_inbox(
        &state,
        &tenant,
        &team,
        principal.as_deref(),
        crate::handlers::inbox::InboxQuery::default(),
    )
    .await
    {
        Ok(inbox) => inbox,
        Err(err) => {
            tracing::warn!(error = %err, "the inbox could not be read for the inbox voice mode");
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the inbox could not be read",
            );
        }
    };
    let tenant_key = tenant.org_id().to_string();
    match voice_inbox_mode::start(&state, &tenant_key, surface, &inbox.items) {
        Ok(call) => (StatusCode::CREATED, Json(json!({ "callId": call.call_id }))).into_response(),
        Err(StartRefused::AlreadyOn { call_id }) => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "the inbox voice mode is already on", "callId": call_id })),
        )
            .into_response(),
        Err(StartRefused::NothingWaits) => {
            error(StatusCode::CONFLICT, "nothing waits in the inbox")
        }
        Err(StartRefused::NoEngine) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "no call engine is configured",
        ),
    }
}

/// `DELETE /api/v1/voice/inbox-mode`.
pub async fn stop_inbox_mode(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
) -> Response {
    match voice_inbox_mode::stop(&state, tenant.org_id().as_ref()).await {
        Some(call_id) => (StatusCode::ACCEPTED, Json(json!({ "callId": call_id }))).into_response(),
        None => error(StatusCode::NOT_FOUND, "the inbox voice mode is not on"),
    }
}

/// `GET /api/v1/manager/inbox-items/{itemId}/brief`.
pub async fn get_inbox_item_brief(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(item_id): Path<String>,
) -> Response {
    match state.voice_rings.inbox_modes.brief_of(tenant.org_id().as_ref(), &item_id) {
        Some(brief) => Json(brief).into_response(),
        None => error(StatusCode::NOT_FOUND, "no brief is written for this item"),
    }
}
