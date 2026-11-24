// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The usage summary routes (`specs/REST-Service/API.md` § Session Usage
//! Summary and § The usage-summary stream; milestone M12a of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`):
//!
//! - `GET /api/v1/sessions/{id}/usage-summary` answers the session's
//!   [`SessionUsageSummary`];
//! - `GET /api/v1/sessions/{id}/usage-summary/stream` pushes it as SSE
//!   `summary` frames, coalesced by [`SummaryStreamer`], then `end` for a
//!   session in a terminal status.
//!
//! **Records.** The summary folds the usage records the session's event
//! stream serves to the caller: the session's history (the store's events and
//! its `events.ahr`) and the remote proxy's records the hub holds for it
//! ([`crate::proxy_usage`]), each request id once.
//!
//! **Never part of the session event stream.** Nothing here writes: a summary
//! is derived when it is sent and is never published on the session's event
//! broadcaster (this module only *subscribes* to it, to learn when a record
//! was counted), never passed to the `AhrEventWriterRegistry`, never returned
//! by the event routes and never kept as a backlog. The stream is its own
//! response over its own subscription.
//!
//! **Authorization** is that of reading the session's usage records, as the
//! session event stream decides it: the session scope middleware admits the
//! caller to a session with a row under its ordinary rules (the remote proxy's
//! records are then pinned to the session's launcher on record), and, for a
//! session with no row, only the user its records are bound to. Every other
//! caller, another tenant's included, and a session that does not exist get
//! `404`; no credential is `401` (the authentication layer). A shared view
//! (`?view=shared`) gets `404`, as it does for the usage records on the event
//! stream.

use std::collections::HashMap;
use std::convert::Infallible;

use ah_local_db::TenantContext;
use ah_rest_api_contract::redaction::RedactionPolicy;
use ah_rest_api_contract::{
    SessionEvent, SessionUsageSummary, USAGE_SUMMARY_END_REASON_SESSION_ENDED,
    USAGE_SUMMARY_END_SSE_EVENT, USAGE_SUMMARY_SSE_EVENT, UsageSummaryEnd,
};
use axum::extract::{Path, Query, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::{Extension, Json};
use futures::StreamExt as _;
use futures::stream::{self, BoxStream};
use tokio_stream::wrappers::BroadcastStream;

use crate::error::{ServerError, ServerResult};
use crate::handlers::session_llm_traffic::recording_tail;
use crate::handlers::sessions::{
    SessionSseStream, history_has_terminal_status, load_session_events_with_ahr,
    request_extensions_admit_proxy_usage_only, require_tenant_session_row, session_launcher_in_org,
    usage_bound_to_caller, viewer_scope_redacts,
};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use crate::usage_summary::{SummaryStreamer, UsageSummaryFrame, UsageSummaryState, now_ms};

/// How often the stream looks at the session's recording for records the
/// recorder wrote there. The recording is read only when its size changed.
const RECORDING_POLL: std::time::Duration = std::time::Duration::from_millis(250);

/// What the caller may read of the session's usage records.
pub(crate) struct UsageAccess {
    /// The session has a row on this hub (its history is readable).
    has_row: bool,
    /// The user the remote proxy's records are pinned to: `Some(user)` when
    /// they are served to this caller (`user` is `None` for the single-user
    /// owner), `None` when there are none to serve.
    pinned: Option<Option<String>>,
    /// A remote proxy of the organization bound the session's records to the
    /// pinned user, so a usage source is attached though no record arrived.
    announced: bool,
}

/// The caller's access to `session_id`'s usage records, or `404`.
pub(crate) async fn authorize(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    query: &HashMap<String, String>,
    extensions: &axum::http::Extensions,
) -> ServerResult<UsageAccess> {
    // A shared view gets no usage record: they name the serving accounts.
    if !matches!(viewer_scope_redacts(query), RedactionPolicy::None) || query.contains_key("st") {
        return Err(ServerError::SessionNotFound(session_id.to_string()));
    }
    let org = tenant_ctx.org_id();
    let binding = state.proxy_usage.owner_of(org.as_str(), session_id);
    let caller_user = extensions
        .get::<AuthenticatedTenantPrincipal>()
        .and_then(|principal| principal.user_id.clone());
    // A session the hub holds no row for, admitted by the session scope
    // middleware only for the records its remote proxy bound to the caller.
    if request_extensions_admit_proxy_usage_only(extensions) {
        return Ok(UsageAccess {
            has_row: false,
            pinned: Some(caller_user),
            announced: true,
        });
    }
    match require_tenant_session_row(state, tenant_ctx, session_id).await {
        Ok(_) => {}
        Err(ServerError::SessionNotFound(missing)) => {
            return if usage_bound_to_caller(state, tenant_ctx, extensions, session_id) {
                Ok(UsageAccess {
                    has_row: false,
                    pinned: Some(caller_user),
                    announced: true,
                })
            } else {
                Err(ServerError::SessionNotFound(missing))
            };
        }
        Err(error) => return Err(error),
    }
    // A session with a row: the remote proxy's records are its launcher's
    // alone, whoever the binding was made for before the row existed. A
    // session the store reports but the database holds no launcher for (a
    // legacy recording) is pinned to its bound owner when that is the caller.
    let pinned = match session_launcher_in_org(state, org.as_str(), session_id).await? {
        Some(launcher) => Some(launcher),
        None => binding
            .as_ref()
            .filter(|_| usage_bound_to_caller(state, tenant_ctx, extensions, session_id))
            .map(|owner| owner.user_id.clone()),
    };
    let announced = match (&pinned, &binding) {
        (Some(pinned), Some(owner)) => &owner.user_id == pinned,
        _ => false,
    };
    Ok(UsageAccess {
        has_row: true,
        pinned,
        announced,
    })
}

/// The state a summary starts from: the session's history and the proxy's
/// records the hub holds, folded once each.
fn start_state(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    access: &UsageAccess,
    history: &[SessionEvent],
) -> UsageSummaryState {
    let mut summary = UsageSummaryState::new();
    for event in history {
        summary.fold(event);
    }
    if let Some(pinned) = &access.pinned {
        if access.announced {
            summary.announce();
        }
        for event in
            state
                .proxy_usage
                .backlog(tenant_ctx.org_id().as_str(), session_id, pinned.as_deref())
        {
            summary.fold(&event);
        }
    }
    summary
}

fn price_table() -> ServerResult<&'static ah_llm_cost::PriceTable> {
    crate::budget::price_table().map_err(ServerError::Internal)
}

/// `GET /api/v1/sessions/{id}/usage-summary`
///
/// The session's cost, spending rate and context occupancy, computed from its
/// usage records (see the module documentation).
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/usage-summary",
    params(("id" = String, Path, description = "The session")),
    responses(
        (status = 200, description = "The session's usage summary", body = SessionUsageSummary),
        (status = 401, description = "No credential"),
        (status = 404, description = "No such session, or the caller may not read its usage records")
    ),
    tag = "usage-summary"
)]
pub async fn get_usage_summary(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    extensions: axum::http::Extensions,
) -> ServerResult<Json<SessionUsageSummary>> {
    let access = authorize(&state, &tenant_ctx, &session_id, &query, &extensions).await?;
    let history = if access.has_row {
        load_session_events_with_ahr(&state, &session_id).await.events
    } else {
        Vec::new()
    };
    let folded = start_state(&state, &tenant_ctx, &session_id, &access, &history);
    Ok(Json(folded.summary(&session_id, now_ms(), price_table()?)))
}

/// The SSE frame of `frame`, or `None` when it cannot be encoded.
fn sse_frame(frame: &UsageSummaryFrame) -> Option<Event> {
    match frame {
        UsageSummaryFrame::Summary(summary) => {
            // No `id`: a client that reconnects gets a full summary again and
            // a `Last-Event-ID` it sends is ignored.
            Event::default().event(USAGE_SUMMARY_SSE_EVENT).json_data(summary).ok()
        }
        UsageSummaryFrame::End => Event::default()
            .event(USAGE_SUMMARY_END_SSE_EVENT)
            .json_data(UsageSummaryEnd {
                reason: USAGE_SUMMARY_END_REASON_SESSION_ENDED.to_string(),
            })
            .ok(),
    }
}

/// `GET /api/v1/sessions/{id}/usage-summary/stream`
///
/// The session's usage summary as it changes (see the module documentation
/// and [`SummaryStreamer`] for when a frame is sent).
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/usage-summary/stream",
    params(("id" = String, Path, description = "The session")),
    responses(
        (status = 200, description = "Server-sent events: `summary` (a complete SessionUsageSummary) frames and, for a session in a terminal status, a final `end`; a `: keep-alive` comment while quiet. Frames carry no id and Last-Event-ID is ignored; they are never part of the session event stream and never persisted.", content(
            (String = "text/event-stream")
        )),
        (status = 401, description = "No credential"),
        (status = 404, description = "No such session, or the caller may not read its usage records")
    ),
    tag = "usage-summary"
)]
pub async fn stream_usage_summary(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    extensions: axum::http::Extensions,
) -> ServerResult<Sse<SessionSseStream>> {
    let access = authorize(&state, &tenant_ctx, &session_id, &query, &extensions).await?;
    let table = price_table()?;

    // Subscribe before reading the history, as the session event stream does,
    // so nothing published in between is lost. The subscription only reads.
    let live = if access.has_row {
        state.session_store.subscribe_session_events(&session_id).await
    } else {
        None
    };
    let loaded = if access.has_row {
        load_session_events_with_ahr(&state, &session_id).await
    } else {
        Default::default()
    };
    let folded = start_state(&state, &tenant_ctx, &session_id, &access, &loaded.events);
    let ended = history_has_terminal_status(&loaded.events);

    // What tells the stream a record was counted: the store's live events, the
    // recording the recorder writes while the session runs, and the remote
    // proxy's records. None of them is written to.
    let mut sources: Vec<BoxStream<'static, SessionEvent>> = Vec::new();
    if !ended {
        if let Some(receiver) = live {
            sources.push(
                BroadcastStream::new(receiver)
                    .filter_map(|item| async move { item.ok() })
                    .boxed(),
            );
        }
        if access.has_row {
            let path = loaded.ahr_events_path.clone().or_else(|| {
                state
                    .config
                    .recordings_dir
                    .as_deref()
                    .map(|dir| crate::ahr_events::events_ahr_path(dir, &session_id))
            });
            if let Some(path) = path {
                sources.push(recording_tail(path, loaded.ahr_event_count, RECORDING_POLL).boxed());
            }
        }
        if let Some(pinned) = access.pinned.clone() {
            // A session with no row is served only while its binding holds:
            // when it goes the stream closes, and the client reconnects and is
            // admitted afresh, or refused.
            sources.push(state.proxy_usage.stream(
                tenant_ctx.org_id().as_str(),
                &session_id,
                pinned,
                !access.has_row,
            ));
        }
    }
    let sources = (!sources.is_empty()).then(|| stream::select_all(sources).boxed());
    let streamer = SummaryStreamer::new(session_id, folded, sources, table);
    let frames = stream::unfold(streamer, |mut streamer| async move {
        let frame = streamer.next_frame().await?;
        Some((frame, streamer))
    })
    .filter_map(|frame| async move { sse_frame(&frame).map(Ok::<Event, Infallible>) });
    let frames: SessionSseStream = Box::pin(frames);
    Ok(Sse::new(frames).keep_alive(
        KeepAlive::new()
            .interval(state.config.usage_summary_keep_alive())
            .text("keep-alive"),
    ))
}
