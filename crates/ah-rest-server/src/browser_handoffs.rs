// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/browser-handoffs`: the measurements of an agent session's
//! browser handoffs (`ah browser handoffs list` inside a session;
//! `specs/Browser-Automation/Browser-Command.md` § "Handing the page to a
//! person", "From inside a sandbox").
//!
//! Inside an agent sandbox the notification store is hidden, so the session
//! reads its handoffs here, with its capability token
//! (`crate::data_auth::is_session_browser_route`, also on the token-only
//! session listener). A session cannot raise a handoff: the daemon's browser
//! host raises it for the session (`crate::browser_hosts`), with the remote
//! view it started itself. `POST` on this path is not a route
//! (`issues/2026-11-14-a-session-can-raise-a-handoff-whose-view-is-its-own-loopback-server.org`).

use axum::{
    Json,
    extract::{Query, State},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::data_auth::DataPrincipal;
use crate::error::ServerError;
use crate::state::AppState;
use ah_local_db::TenantContext;
use ah_notification_routing::session_handoff::{self, SessionHandoffError};

/// The default and the largest page of `GET /browser-handoffs`.
const DEFAULT_LIST_LIMIT: u32 = 50;
const MAX_LIST_LIMIT: u32 = 500;

/// The session the data-auth layer authenticated the token of.
pub(crate) fn session_of(
    principal: Option<axum::Extension<DataPrincipal>>,
) -> Result<(String, Vec<String>), ServerError> {
    match principal.map(|axum::Extension(principal)| principal) {
        Some(DataPrincipal::AgentSession {
            session_id,
            sources,
        }) if !session_id.is_empty() => Ok((session_id, sources)),
        _ => Err(ServerError::DataAuthRequired(
            "this route needs the session's capability token".to_string(),
        )),
    }
}

/// Query of `GET /api/v1/browser-handoffs`.
#[derive(Debug, Deserialize)]
pub struct ListQuery {
    since: Option<chrono::DateTime<chrono::Utc>>,
    limit: Option<u32>,
}

/// `GET /api/v1/browser-handoffs`.
pub async fn list(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, ServerError> {
    let (session, _) = session_of(principal)?;
    let store = state.notification_routes.clone().ok_or_else(|| {
        ServerError::ServiceUnavailable("this daemon has no notification store".to_string())
    })?;
    let limit = query.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT);
    let handoffs = session_handoff::list_session_handoffs(
        &store,
        tenant.org_id().as_str(),
        &session,
        query.since,
        limit,
    )
    .await
    .map_err(|SessionHandoffError::Router(error)| {
        ServerError::Internal(format!("browser handoffs: {error}"))
    })?;
    Ok(Json(json!({ "handoffs": handoffs })))
}
