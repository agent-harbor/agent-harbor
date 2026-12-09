// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `PUT`/`DELETE /api/v1/ui/clients/{client_id}`: client attention reports
//! (Notification-Routing A.10a, UI-Broker M1a;
//! `specs/UI-Introspection-and-Steering-Broker.md` § Client Attention
//! Reports). Each report feeds the live [`InMemoryScreens`] the
//! `PresenceTracker` and the `presence_state` filter read.
//!
//! Whose report: the authenticated caller's. On a single-user daemon, which
//! authenticates no user, the request may name the user (`?user_id=`), as the
//! inbox, push and preference routes do; without one it counts for
//! [`SINGLE_USER_ID`].

use crate::handlers::{CallingUser, TenantId};
use crate::presence::{ClientAttention, InMemoryScreens};
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::put;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;

/// The user an unauthenticated report counts for on a single-user daemon.
pub const SINGLE_USER_ID: &str = "local-user";

/// How long a report holds (spec: 60 s).
pub const ATTENTION_LEASE_SECS: i64 = 60;
/// How often a client re-reports (spec: 20 s).
pub const ATTENTION_REPORT_EVERY_SECS: i64 = 20;

/// State of the attention routes.
#[derive(Clone)]
pub struct AttentionApiState {
    screens: InMemoryScreens,
}

impl AttentionApiState {
    pub fn new(screens: InMemoryScreens) -> Self {
        Self { screens }
    }
}

/// Build the router for `/ui/clients/*`; mount under `/api/v1`.
pub fn attention_router(state: AttentionApiState) -> Router {
    Router::new()
        .route("/ui/clients/:client_id", put(report).delete(withdraw))
        .with_state(state)
}

/// The report body. Unknown fields are refused: a report carries no
/// document, path or title (spec § Client Attention Reports, Privacy).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    device_id: String,
    device_label: Option<String>,
    surface: Surface,
    front_end_id: String,
    visible: bool,
    focused: bool,
    /// `null` where the client cannot tell (ah-background under Wayland).
    last_input_at: Option<DateTime<Utc>>,
    locked: Option<bool>,
    push_subscription_id: Option<String>,
    /// ah-background's OS login session, when the client is linked (A.12).
    #[serde(default)]
    os_session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Surface {
    Webui,
    Gui,
    Tui,
    Pwa,
    Native,
    Background,
}

#[derive(Debug, Deserialize, Default)]
struct UserQuery {
    user_id: Option<String>,
}

fn error(status: StatusCode, detail: impl Into<String>) -> Response {
    let code = if status == StatusCode::FORBIDDEN {
        "forbidden"
    } else {
        "bad_request"
    };
    (
        status,
        Json(json!({ "error": code, "detail": detail.into() })),
    )
        .into_response()
}

fn short_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)
}

fn acting_user(
    caller: Option<Extension<CallingUser>>,
    named: Option<String>,
) -> Result<String, Box<Response>> {
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    match (caller.user_id, named) {
        (Some(me), Some(other)) if me != other => Err(Box::new(error(
            StatusCode::FORBIDDEN,
            "a client reports only for its own user",
        ))),
        (Some(me), _) => Ok(me),
        (None, Some(named)) if short_id(&named) => Ok(named),
        (None, Some(_)) => Err(Box::new(error(StatusCode::BAD_REQUEST, "invalid user_id"))),
        // A single-user daemon authenticates nobody; its one user is
        // `local-user`, the id its other unauthenticated paths use (the
        // approvals handler), so a reporter works without configuration.
        (None, None) => Ok(SINGLE_USER_ID.to_string()),
    }
}

async fn report(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<AttentionApiState>,
    Path(client_id): Path<String>,
    Query(q): Query<UserQuery>,
    Json(body): Json<Report>,
) -> Response {
    let user = match acting_user(caller, q.user_id) {
        Ok(user) => user,
        Err(resp) => return *resp,
    };
    if !short_id(&client_id) || !short_id(&body.device_id) {
        return error(
            StatusCode::BAD_REQUEST,
            "client_id and device_id are 1 to 256 printable characters",
        );
    }
    if body.front_end_id.is_empty()
        || body.front_end_id.len() > 64
        || body.front_end_id.chars().any(char::is_control)
    {
        return error(
            StatusCode::BAD_REQUEST,
            "front_end_id must be a front-end descriptor id",
        );
    }
    let now = Utc::now();
    // A client clock running ahead must not keep a device "present" into the
    // future; input is never later than now.
    let last_input_at = body.last_input_at.map(|at| at.min(now));
    let _ = (&body.device_label, &body.push_subscription_id, body.focused);
    // ah-background is never itself a screen; its lock and input apply to the
    // clients of its OS login session (A.12, `InMemoryScreens::present_at`).
    let background = matches!(body.surface, Surface::Background);
    let visible = body.visible && !background;
    state.screens.report(
        &tenant.0,
        &user,
        ClientAttention {
            client_id,
            device_id: body.device_id,
            visible,
            focused: body.focused,
            last_input_at,
            locked: body.locked,
            lease_until: now + chrono::Duration::seconds(ATTENTION_LEASE_SECS),
            os_session_id: body.os_session_id.filter(|s| short_id(s)),
            background,
        },
    );
    Json(json!({ "lease_secs": ATTENTION_LEASE_SECS, "report_every_secs": ATTENTION_REPORT_EVERY_SECS }))
        .into_response()
}

async fn withdraw(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<AttentionApiState>,
    Path(client_id): Path<String>,
    Query(q): Query<UserQuery>,
) -> Response {
    let user = match acting_user(caller, q.user_id) {
        Ok(user) => user,
        Err(resp) => return *resp,
    };
    state.screens.forget(&tenant.0, &user, &client_id);
    StatusCode::NO_CONTENT.into_response()
}
