// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/inbox`: the items waiting for the operator, in the next-item
//! selector's order (`specs/Inbox-Prioritization.md` § "Next-Item
//! Selector"). The order is computed here so that the WebUI, the TUI and the
//! CLI render one order instead of each computing its own; the collection
//! and the ranking live in [`crate::inbox`].

use ah_local_db::TenantContext;
use ah_rest_api_contract::{FilterQuery, InboxResponse};
use axum::extract::{Extension, Query, State};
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
