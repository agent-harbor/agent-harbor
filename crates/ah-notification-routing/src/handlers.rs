// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! axum handlers for the `/api/v1/notification-routes` REST surface.
//!
//! Wiring is performed by [`router`] which produces an
//! `axum::Router<NotificationRoutesState>` ready to be `nest`-ed under
//! `/api/v1` by the ah-rest-server.
//!
//! Tenant scoping: every handler extracts the tenant id from a
//! request-extension value of type [`TenantId`].  ah-rest-server inserts
//! that extension via its existing tenant-isolation middleware
//! (`TenantContext`); see `wire.rs` in the rest-server crate for the
//! glue that converts `TenantContext` → `TenantId`.

use crate::model::{
    NewNotificationRoute, NotificationRoute, NotificationRoutePatch, OwnerScope, RouteId,
};
use crate::store::{ListRoutesFilter, NotificationStore, StoreError};
use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

/// Tenant id pulled out of the request's auth context.  ah-rest-server
/// inserts this into request extensions via the tenant middleware; in
/// this crate it's intentionally a plain newtype so we don't take a
/// build-time dep on `ah-local-db::TenantContext`.
#[derive(Debug, Clone)]
pub struct TenantId(pub String);

/// Identifier of the AH user making the request, when available.
/// `None` in single-user mode or when the auth source doesn't expose a
/// user id.  Required for tighter authorization on `User`-scoped
/// routes; `Tenant`-scoped routes only need the tenant id.
#[derive(Debug, Clone, Default)]
pub struct CallingUser {
    pub user_id: Option<String>,
}

/// Application state held by the notification-routes handlers.
#[derive(Clone)]
pub struct NotificationRoutesState {
    pub store: Arc<NotificationStore>,
}

impl NotificationRoutesState {
    pub fn new(store: Arc<NotificationStore>) -> Self {
        Self { store }
    }
}

/// Build the `Router` exposing the A.1 endpoints.  Mount under
/// `/api/v1` from the rest-server's router builder.
pub fn router(state: NotificationRoutesState) -> Router {
    Router::new()
        .route("/notification-routes", post(create_route))
        .route("/notification-routes", get(list_routes))
        .route("/notification-routes/:id", get(get_route))
        .route("/notification-routes/:id", patch(update_route))
        .route("/notification-routes/:id", delete(delete_route))
        .with_state(state)
}

// ============================================================================
// Error envelope
// ============================================================================

/// JSON error body returned to the caller.  Mirrors the
/// `application/problem+json` shape the rest-server uses elsewhere so
/// existing client tooling can deserialize it without a special case.
#[derive(Debug, Serialize)]
struct ErrorBody {
    error: &'static str,
    detail: String,
}

#[derive(Debug, thiserror::Error)]
enum HandlerError {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("internal: {0}")]
    Internal(String),
}

impl IntoResponse for HandlerError {
    fn into_response(self) -> Response {
        let (status, code, detail) = match self {
            Self::NotFound(d) => (StatusCode::NOT_FOUND, "not_found", d),
            Self::Forbidden(d) => (StatusCode::FORBIDDEN, "forbidden", d),
            Self::BadRequest(d) => (StatusCode::BAD_REQUEST, "bad_request", d),
            Self::Internal(d) => (StatusCode::INTERNAL_SERVER_ERROR, "internal", d),
        };
        let body = ErrorBody {
            error: code,
            detail,
        };
        (status, Json(body)).into_response()
    }
}

impl From<StoreError> for HandlerError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::RouteNotFound(id) => Self::NotFound(format!("route {id} not found")),
            StoreError::RouteTenantMismatch(_) => {
                // Don't disclose existence to other tenants; surface as 404
                // here.  Cross-tenant attempts to MODIFY (PATCH/DELETE) go
                // through a separate code path below that surfaces as 403
                // after a successful tenant-scoped lookup.
                Self::NotFound("route not found".to_string())
            }
            StoreError::UnknownSinkKind(s) => Self::BadRequest(format!("unknown sink_kind: {s}")),
            StoreError::UnknownFanout(s) => Self::BadRequest(format!("unknown fanout: {s}")),
            StoreError::UnknownOwnerScope(s) => {
                Self::BadRequest(format!("unknown owner_scope: {s}"))
            }
            StoreError::Blob(msg) => Self::Internal(format!("blob (de)serialization: {msg}")),
            StoreError::Db(e) => Self::Internal(format!("database: {e}")),
        }
    }
}

// ============================================================================
// Authorization helpers
// ============================================================================

/// Enforce CRUD authorization on a route body for the calling user.
///
///   * `User` scope: `owner_id` must equal the calling user id; in
///     single-user mode (no user id), all `User` routes are allowed
///     (back-compat with the existing single-user surface).
///   * `Tenant` scope: any caller in the tenant may CRUD (admin gating
///     lives at the middleware layer; A.1 doesn't introduce a new
///     role).
///   * `DelegatedAgent` scope: the calling user must own the delegated
///     agent.  The full ownership check requires the Delegated-Agent
///     layer; until then any caller in the tenant may CRUD (the spec
///     notes the deeper check arrives with that layer).
///   * `BuiltInDefault` scope: NOT writable from REST — built-ins are
///     shipped in code (see A.3).
fn authorize_route_mutation(
    scope: OwnerScope,
    owner_id: &str,
    caller: &CallingUser,
) -> Result<(), HandlerError> {
    match scope {
        OwnerScope::User => {
            if let Some(uid) = caller.user_id.as_deref() {
                if uid != owner_id {
                    return Err(HandlerError::Forbidden(
                        "cannot modify another user's route".to_string(),
                    ));
                }
            }
            Ok(())
        }
        OwnerScope::Tenant | OwnerScope::DelegatedAgent => {
            // Tenant gate is enforced by the tenant middleware; deeper
            // delegated-agent ownership check lands with the Delegated
            // Agent layer.
            Ok(())
        }
        OwnerScope::BuiltInDefault => Err(HandlerError::Forbidden(
            "BuiltInDefault routes are not writable via REST".to_string(),
        )),
    }
}

// ============================================================================
// Handlers
// ============================================================================

#[derive(Debug, Deserialize)]
pub struct ListRoutesQuery {
    /// `scope=user|tenant|delegated_agent|builtin`
    pub scope: Option<String>,
    pub owner_id: Option<String>,
    pub enabled: Option<bool>,
}

async fn create_route(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<NotificationRoutesState>,
    Json(body): Json<NewNotificationRoute>,
) -> Result<(StatusCode, Json<NotificationRoute>), HandlerError> {
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    if body.owner_id.is_empty() {
        return Err(HandlerError::BadRequest(
            "owner_id must not be empty".to_string(),
        ));
    }
    authorize_route_mutation(body.owner_scope, &body.owner_id, &caller)?;
    let created = state.store.create_route(&tenant.0, body).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn list_routes(
    Extension(tenant): Extension<TenantId>,
    State(state): State<NotificationRoutesState>,
    Query(q): Query<ListRoutesQuery>,
) -> Result<Json<Vec<NotificationRoute>>, HandlerError> {
    let owner_scope = match q.scope.as_deref() {
        None => None,
        Some(s) => Some(
            OwnerScope::from_str_db(s)
                .ok_or_else(|| HandlerError::BadRequest(format!("unknown scope: {s}")))?,
        ),
    };
    let filter = ListRoutesFilter {
        owner_scope,
        owner_id: q.owner_id,
        enabled: q.enabled,
    };
    let routes = state.store.list_routes(&tenant.0, &filter).await?;
    Ok(Json(routes))
}

async fn get_route(
    Extension(tenant): Extension<TenantId>,
    State(state): State<NotificationRoutesState>,
    Path(id_str): Path<String>,
) -> Result<Json<NotificationRoute>, HandlerError> {
    let id = parse_route_id(&id_str)?;
    let route = state.store.get_route(&tenant.0, id).await?;
    Ok(Json(route))
}

async fn update_route(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<NotificationRoutesState>,
    Path(id_str): Path<String>,
    Json(patch): Json<NotificationRoutePatch>,
) -> Result<Json<NotificationRoute>, HandlerError> {
    let id = parse_route_id(&id_str)?;
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    // Load existing for the auth check.  Map tenant mismatch → 403
    // (existence WAS confirmed in another tenant).
    let existing = match state.store.get_route(&tenant.0, id).await {
        Ok(r) => r,
        Err(StoreError::RouteTenantMismatch(_)) => {
            return Err(HandlerError::Forbidden(
                "route belongs to another tenant".to_string(),
            ));
        }
        Err(e) => return Err(HandlerError::from(e)),
    };
    authorize_route_mutation(existing.owner_scope, &existing.owner_id, &caller)?;
    let updated = state.store.update_route(&tenant.0, id, patch).await?;
    Ok(Json(updated))
}

async fn delete_route(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<NotificationRoutesState>,
    Path(id_str): Path<String>,
) -> Result<StatusCode, HandlerError> {
    let id = parse_route_id(&id_str)?;
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    let existing = match state.store.get_route(&tenant.0, id).await {
        Ok(r) => r,
        Err(StoreError::RouteTenantMismatch(_)) => {
            return Err(HandlerError::Forbidden(
                "route belongs to another tenant".to_string(),
            ));
        }
        Err(e) => return Err(HandlerError::from(e)),
    };
    authorize_route_mutation(existing.owner_scope, &existing.owner_id, &caller)?;
    state.store.delete_route(&tenant.0, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn parse_route_id(s: &str) -> Result<RouteId, HandlerError> {
    Uuid::parse_str(s).map_err(|_| HandlerError::BadRequest(format!("invalid route id: {s}")))
}
