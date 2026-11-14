// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `/api/v1/browser-handoffs`: an agent session's `ah browser` raises and
//! follows a browser handoff through the daemon
//! (`specs/Browser-Automation/Browser-Command.md` § "Handing the page to a
//! person", "From inside a sandbox").
//!
//! Inside an agent sandbox the notification store is hidden, so `ah
//! browser` cannot publish the handoff itself. These routes take only the
//! session's capability token (`crate::data_auth::is_session_handoff_route`,
//! also on the token-only session listener) and are thin: the rules live in
//! [`ah_notification_routing::session_handoff`], beside the store.
//!
//! | Route                                           | What                                                         |
//! | ----------------------------------------------- | ------------------------------------------------------------ |
//! | `POST /browser-handoffs`                        | Raise a person-answered request; answers the broker key once |
//! | `GET /browser-handoffs?since=&limit=`           | The measurements of this session's handoffs                  |
//! | `GET /browser-handoffs/{id}?wait_secs=`         | Wait for the answer (at most 20 s), then its status          |
//! | `POST /browser-handoffs/{id}/remote-view-answer`| The remote view's Done / Decline, with the press proof       |
//! | `PUT /browser-handoffs/{id}/measurements`       | Replace the handoff's measurements                           |
//! | `POST /browser-handoffs/{id}/end`               | Withdraw it if still open; remove the view URL               |
//!
//! Every per-handoff route requires the handoff to have been raised by the
//! token's session and the broker key in [`BROKER_KEY_HEADER`], so the agent
//! that runs `ah browser` (and holds the same session token) cannot answer,
//! withdraw or rewrite the person's request.

use std::time::Duration;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::data_auth::DataPrincipal;
use crate::error::ServerError;
use crate::state::AppState;
use ah_local_db::TenantContext;
use ah_notification_routing::session_handoff::{
    self, BROKER_KEY_HEADER, EndSessionHandoff, RaiseSessionHandoff, RemoteViewAnswer,
    SessionHandoffError,
};
use ah_notification_routing::{BasicNotificationRouter, NotificationStore, RouteResolver};

/// How often a status call re-reads the store while it waits.
const STATUS_POLL_INTERVAL: Duration = Duration::from_millis(200);
/// The default and the largest page of `GET /browser-handoffs`.
const DEFAULT_LIST_LIMIT: u32 = 50;
const MAX_LIST_LIMIT: u32 = 500;

/// The session the data-auth layer authenticated the token of.
fn session_of(principal: Option<axum::Extension<DataPrincipal>>) -> Result<String, ServerError> {
    match principal.map(|axum::Extension(principal)| principal) {
        Some(DataPrincipal::AgentSession { session_id, .. }) if !session_id.is_empty() => {
            Ok(session_id)
        }
        _ => Err(ServerError::DataAuthRequired(
            "a browser handoff needs the session's capability token".to_string(),
        )),
    }
}

fn store_of(state: &AppState) -> Result<std::sync::Arc<NotificationStore>, ServerError> {
    state.notification_routes.clone().ok_or_else(|| {
        ServerError::ServiceUnavailable(
            "this daemon has no notification store, so it cannot raise a handoff".to_string(),
        )
    })
}

fn org_of(tenant: &TenantContext) -> String {
    tenant.org_id().as_str().to_string()
}

fn broker_key(headers: &HeaderMap) -> Option<&str> {
    headers.get(BROKER_KEY_HEADER).and_then(|value| value.to_str().ok())
}

fn parse_id(raw: &str) -> Result<uuid::Uuid, ServerError> {
    uuid::Uuid::parse_str(raw)
        .map_err(|_| ServerError::BadRequest(format!("invalid handoff id: {raw}")))
}

/// Map a refusal to its status, as the module documentation lists them.
fn refusal(error: SessionHandoffError) -> ServerError {
    match error {
        SessionHandoffError::Invalid(message) => ServerError::BadRequest(message),
        SessionHandoffError::NotFound(id) => {
            ServerError::NotFound(format!("no handoff {id} raised by this session"))
        }
        error @ (SessionHandoffError::BrokerKey | SessionHandoffError::PressProof) => {
            ServerError::Forbidden(error.to_string())
        }
        SessionHandoffError::Ended => {
            ServerError::Conflict("the handoff already ended".to_string())
        }
        SessionHandoffError::Router(error) => {
            ServerError::Internal(format!("browser handoff: {error}"))
        }
    }
}

/// The daemon's router for organization `org`: its registered sinks and
/// routes, and the shared awaiters, as `/api/v1/notifications` publishes.
fn router_for(
    state: &AppState,
    store: std::sync::Arc<NotificationStore>,
    org: String,
) -> BasicNotificationRouter {
    let resolver = state
        .notification_resolver
        .clone()
        .unwrap_or_else(|| std::sync::Arc::new(RouteResolver::new(store.clone())));
    BasicNotificationRouter::with_resolver_and_awaiters(
        store,
        state.notification_sinks.clone(),
        resolver,
        state.notification_awaiters.clone(),
        org,
    )
}

/// `POST /api/v1/browser-handoffs`.
pub async fn raise(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
    Json(body): Json<RaiseSessionHandoff>,
) -> Result<Response, ServerError> {
    let session = session_of(principal)?;
    let store = store_of(&state)?;
    let router = router_for(&state, store, org_of(&tenant));
    let raised = session_handoff::raise_session_handoff(&router, &session, body)
        .await
        .map_err(refusal)?;
    Ok((StatusCode::CREATED, Json(raised)).into_response())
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
    let session = session_of(principal)?;
    let store = store_of(&state)?;
    let limit = query.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT);
    let handoffs = session_handoff::list_session_handoffs(
        &store,
        &org_of(&tenant),
        &session,
        query.since,
        limit,
    )
    .await
    .map_err(refusal)?;
    Ok(Json(json!({ "handoffs": handoffs })))
}

/// Query of `GET /api/v1/browser-handoffs/{id}`.
#[derive(Debug, Deserialize)]
pub struct StatusQuery {
    wait_secs: Option<u64>,
}

/// `GET /api/v1/browser-handoffs/{id}`.
pub async fn status(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<StatusQuery>,
) -> Result<Response, ServerError> {
    let session = session_of(principal)?;
    let store = store_of(&state)?;
    let org = org_of(&tenant);
    let id = parse_id(&id)?;
    let notification = session_handoff::authorize_session_handoff(
        &store,
        &org,
        id,
        &session,
        broker_key(&headers),
    )
    .await
    .map_err(refusal)?;
    let wait = Duration::from_secs(query.wait_secs.unwrap_or(0));
    let status = session_handoff::wait_session_handoff(
        &store,
        &org,
        &notification,
        wait,
        STATUS_POLL_INTERVAL,
    )
    .await
    .map_err(refusal)?;
    Ok(Json(status).into_response())
}

/// `POST /api/v1/browser-handoffs/{id}/remote-view-answer`.
pub async fn remote_view_answer(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<RemoteViewAnswer>,
) -> Result<StatusCode, ServerError> {
    let session = session_of(principal)?;
    let store = store_of(&state)?;
    let org = org_of(&tenant);
    let id = parse_id(&id)?;
    let notification = session_handoff::authorize_session_handoff(
        &store,
        &org,
        id,
        &session,
        broker_key(&headers),
    )
    .await
    .map_err(refusal)?;
    session_handoff::record_remote_view_press(
        &store,
        &state.notification_sinks,
        &org,
        &notification,
        &body,
    )
    .await
    .map_err(refusal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /api/v1/browser-handoffs/{id}/measurements`.
pub async fn measurements(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<StatusCode, ServerError> {
    let session = session_of(principal)?;
    let store = store_of(&state)?;
    let org = org_of(&tenant);
    let id = parse_id(&id)?;
    session_handoff::authorize_session_handoff(&store, &org, id, &session, broker_key(&headers))
        .await
        .map_err(refusal)?;
    session_handoff::set_session_handoff_measurements(&store, &org, id, body)
        .await
        .map_err(refusal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/browser-handoffs/{id}/end`.
pub async fn end(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    principal: Option<axum::Extension<DataPrincipal>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<EndSessionHandoff>,
) -> Result<Response, ServerError> {
    let session = session_of(principal)?;
    let store = store_of(&state)?;
    let org = org_of(&tenant);
    let id = parse_id(&id)?;
    session_handoff::authorize_session_handoff(&store, &org, id, &session, broker_key(&headers))
        .await
        .map_err(refusal)?;
    let ended = session_handoff::end_session_handoff(
        &store,
        &state.notification_sinks,
        &org,
        id,
        body.withdraw,
    )
    .await
    .map_err(refusal)?;
    Ok(Json(ended).into_response())
}
