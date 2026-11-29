// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET`/`PUT /api/v1/notification-preferences` (Notification-Routing
//! A.10b; `specs/Notification-Routing.md` § REST Surface → Notification
//! preferences): a user's reach order.
//!
//! Whose preferences: the authenticated caller's; on a single-user daemon,
//! which authenticates no user, the request names the user (`?user_id=`),
//! as the inbox and push routes do. An authenticated caller naming someone
//! else is refused.

use crate::handlers::{CallingUser, TenantId};
use crate::reach::{DEFAULT_REACH_ORDER, parse_reach_order};
use crate::store::NotificationStore;
use axum::extract::{Extension, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

/// State of the preference routes.
#[derive(Clone)]
pub struct PreferenceApiState {
    store: Arc<NotificationStore>,
}

impl PreferenceApiState {
    pub fn new(store: Arc<NotificationStore>) -> Self {
        Self { store }
    }
}

/// Build the router for `/notification-preferences`; mount under `/api/v1`.
pub fn preferences_router(state: PreferenceApiState) -> Router {
    Router::new()
        .route(
            "/notification-preferences",
            get(get_preferences).put(put_preferences),
        )
        .with_state(state)
}

fn error(status: StatusCode, code: &str, detail: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "error": code, "detail": detail.into() })),
    )
        .into_response()
}

#[derive(Debug, Deserialize, Default)]
struct UserQuery {
    user_id: Option<String>,
}

/// The user a request acts for, or the refusal (boxed: a `Response` is
/// large, and the error path is the rare one).
fn acting_user(
    caller: Option<Extension<CallingUser>>,
    named: Option<String>,
) -> Result<String, Box<Response>> {
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    match (caller.user_id, named) {
        (Some(me), Some(other)) if me != other => Err(Box::new(error(
            StatusCode::FORBIDDEN,
            "forbidden",
            "a user sets only their own preferences",
        ))),
        (Some(me), _) => Ok(me),
        (None, Some(named))
            if !named.is_empty() && named.len() <= 256 && !named.chars().any(char::is_control) =>
        {
            Ok(named)
        }
        (None, _) => Err(Box::new(error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "no user: this server does not authenticate users, so name one with ?user_id=",
        ))),
    }
}

async fn get_preferences(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<PreferenceApiState>,
    Query(q): Query<UserQuery>,
) -> Response {
    let user = match acting_user(caller, q.user_id) {
        Ok(user) => user,
        Err(resp) => return *resp,
    };
    match state.store.get_reach_preference(&tenant.0, &user).await {
        Ok(Some(order)) => Json(json!({ "reach_order": order, "default": false })).into_response(),
        Ok(None) => {
            Json(json!({ "reach_order": DEFAULT_REACH_ORDER, "default": true })).into_response()
        }
        Err(err) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            err.to_string(),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct PutBody {
    reach_order: Value,
}

async fn put_preferences(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<PreferenceApiState>,
    Query(q): Query<UserQuery>,
    Json(body): Json<PutBody>,
) -> Response {
    let user = match acting_user(caller, q.user_id) {
        Ok(user) => user,
        Err(resp) => return *resp,
    };
    if let Err(err) = parse_reach_order(&body.reach_order) {
        return error(StatusCode::BAD_REQUEST, "bad_request", err.to_string());
    }
    match state.store.set_reach_preference(&tenant.0, &user, &body.reach_order).await {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({ "reach_order": body.reach_order, "default": false })),
        )
            .into_response(),
        Err(err) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            err.to_string(),
        ),
    }
}
