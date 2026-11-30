// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/notifications/stream?client_id=` (Notification-Routing
//! A.10d; `specs/Notification-Routing.md` § REST Surface → Notification
//! stream): the Server-Sent Events stream a live client reads its `Screen`
//! deliveries from.
//!
//! Events: `snapshot` on connect (the client's open deliveries, as a JSON
//! array), then `delivered` and `retracted` as they happen. A client answers
//! through `POST /api/v1/notifications/{id}/respond`.
//!
//! Whose stream: the authenticated caller's; on a single-user daemon the
//! request may name the user (`?user_id=`), else it is `local-user`, as for
//! the client attention reports.

use crate::attention_handlers::SINGLE_USER_ID;
use crate::handlers::{CallingUser, TenantId};
use crate::sinks::screen::{ScreenEvent, ScreenHub};
use axum::Router;
use axum::extract::{Extension, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;
use std::convert::Infallible;
use std::time::Duration;

/// State of the stream route.
#[derive(Clone)]
pub struct ScreenApiState {
    hub: ScreenHub,
}

impl ScreenApiState {
    pub fn new(hub: ScreenHub) -> Self {
        Self { hub }
    }
}

/// Build the router for `/notifications/stream`; mount under `/api/v1`.
pub fn screen_router(state: ScreenApiState) -> Router {
    Router::new().route("/notifications/stream", get(stream)).with_state(state)
}

#[derive(Debug, Deserialize)]
struct StreamQuery {
    client_id: String,
    user_id: Option<String>,
}

fn short_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)
}

fn to_event(event: &ScreenEvent) -> Event {
    let name = match event {
        ScreenEvent::Delivered { .. } => "delivered",
        ScreenEvent::Retracted { .. } => "retracted",
    };
    Event::default()
        .event(name)
        .json_data(event)
        .unwrap_or_else(|_| Event::default().event(name))
}

async fn stream(
    Extension(tenant): Extension<TenantId>,
    caller: Option<Extension<CallingUser>>,
    State(state): State<ScreenApiState>,
    Query(q): Query<StreamQuery>,
) -> Response {
    let caller = caller.map(|Extension(c)| c).unwrap_or_default();
    let user = match (caller.user_id, q.user_id) {
        (Some(me), Some(other)) if me != other => {
            return (
                StatusCode::FORBIDDEN,
                "a client reads only its own user's stream",
            )
                .into_response();
        }
        (Some(me), _) => me,
        (None, Some(named)) if short_id(&named) => named,
        (None, Some(_)) => return (StatusCode::BAD_REQUEST, "invalid user_id").into_response(),
        (None, None) => SINGLE_USER_ID.to_string(),
    };
    if !short_id(&q.client_id) {
        return (StatusCode::BAD_REQUEST, "invalid client_id").into_response();
    }
    let (snapshot, rx) = state.hub.subscribe(&tenant.0, &user, &q.client_id);
    let first = Event::default()
        .event("snapshot")
        .json_data(&snapshot)
        .unwrap_or_else(|_| Event::default().event("snapshot"));
    let head = futures::stream::once(async move { Ok::<_, Infallible>(first) });
    let tail = futures::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(event) => return Some((Ok::<_, Infallible>(to_event(&event)), rx)),
                // A slow client missed events; it resyncs from the snapshot
                // it gets when it reconnects.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(futures::StreamExt::chain(head, tail))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}
