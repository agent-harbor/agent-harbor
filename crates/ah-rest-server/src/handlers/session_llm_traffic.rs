// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The LLM traffic visualizer's routes (`specs/LLM-Traffic-Visualizer.md`
//! § "REST API"):
//!
//! - `GET /api/v1/sessions/{id}/llm-traffic` — the exchanges and threads;
//! - `GET /api/v1/sessions/{id}/llm-traffic/exchanges/{exchangeId}` — one
//!   exchange's headers, bodies and parsed conversation;
//! - `GET /api/v1/sessions/{id}/llm-traffic/stream` — SSE: a `snapshot`, then
//!   `exchange` / `threads` / `cap_reached` updates while the session runs;
//! - `GET /api/v1/sessions/{id}/llm-traffic/export?format=har|jsonl`.
//!
//! The source is the session's events as every reader of its history sees
//! them (the store's merged with its AHR recording); the model is
//! [`ah_llm_traffic::TrafficView`], which redacts every body and header value
//! once more as it assembles them.
//!
//! The routes are owner-only. They take the ordinary session ownership rule
//! (tenant access to the session) and refuse a shared-viewer scope
//! (`?view=shared`, or a share capability token `?st=`) with `403
//! llm_traffic_owner_only`: the share redaction policy scrubs session event
//! text, but it was never designed for raw provider bodies.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::time::Duration;

use ah_llm_traffic::{TrafficFilter, TrafficLinks, TrafficUpdate, TrafficView, export};
use ah_local_db::TenantContext;
use ah_rest_api_contract::SessionEvent;
use axum::{
    Extension, Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures::{StreamExt as _, stream};
use tokio_stream::wrappers::BroadcastStream;

use crate::error::{ServerError, ServerResult};
use crate::handlers::sessions::{
    SessionSseStream, history_has_terminal_status, load_session_events_with_ahr,
    require_tenant_session_row,
};
use crate::state::AppState;

/// The stable code of the shared-scope refusal.
pub const OWNER_ONLY_CODE: &str = "llm_traffic_owner_only";

/// How often the no-broadcaster poll looks at the recording.
const RECORDING_POLL: Duration = Duration::from_secs(1);

/// The refusal of a shared-viewer scope, or `None` for the owner's.
fn shared_scope_refusal(scope: &HashMap<String, String>) -> Option<Response> {
    let shared = scope.get("view").is_some_and(|view| view == "shared") || scope.contains_key("st");
    shared.then(|| {
        (
            StatusCode::FORBIDDEN,
            Json(LlmTrafficOwnerOnly {
                code: OWNER_ONLY_CODE.to_string(),
                detail: "a session's LLM traffic is shown only to its owner, never under a share"
                    .to_string(),
            }),
        )
            .into_response()
    })
}

/// The `403` body of a traffic route under a shared-viewer scope.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct LlmTrafficOwnerOnly {
    /// Always `llm_traffic_owner_only`.
    pub code: String,
    /// One sentence saying why.
    pub detail: String,
}

/// Authorize the caller for `session_id` and load its traffic view.
async fn owned_view(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<(TrafficView, Vec<SessionEvent>, Option<std::path::PathBuf>)> {
    require_tenant_session_row(state, tenant_ctx, session_id).await?;
    let loaded = load_session_events_with_ahr(state, session_id, "llm_traffic_view").await;
    let mut view = TrafficView::from_event_list(&loaded.events);
    view.set_session_ended(history_has_terminal_status(&loaded.events));
    Ok((view, loaded.events, loaded.ahr_events_path))
}

/// `GET /api/v1/sessions/{id}/llm-traffic/availability`
///
/// What every source of the session's traffic held
/// (`specs/LLM-Traffic-Sources.md` § "Availability"). It reads the events in
/// one pass that parses no body, so the task page can ask it on load to
/// decide whether its "LLM traffic" button is enabled (LTS-AREQ2).
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/llm-traffic/availability",
    params(("id" = String, Path, description = "The session")),
    responses(
        (status = 200, description = "Per source, whether it was read and what it held; `none` only when it is established that there is no traffic", body = ah_llm_traffic::TrafficAvailability),
        (status = 403, description = "A shared-viewer scope", body = LlmTrafficOwnerOnly),
        (status = 404, description = "No such session for the caller")
    ),
    tag = "llm-traffic"
)]
pub async fn get_llm_traffic_availability(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(scope): Query<HashMap<String, String>>,
) -> ServerResult<Response> {
    if let Some(refusal) = shared_scope_refusal(&scope) {
        return Ok(refusal);
    }
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    let loaded =
        load_session_events_with_ahr(&state, &session_id, "llm_traffic_availability").await;
    let report = ah_llm_traffic::sources::SourceTally::of_events(&loaded.events).report(
        history_has_terminal_status(&loaded.events),
        &ah_credentials::traffic_redaction::TrafficRedactor::default(),
    );
    Ok(Json(report).into_response())
}

/// The WebUI pages of a session, absolute against the server's public origin.
fn links(state: &AppState, session_id: &str) -> TrafficLinks {
    let origin = ah_rest_api_contract::sharing::resolve_origins(
        state.config.public_base_url.as_deref(),
        state.config.sharing.share_base_url.as_deref(),
        state.server_port.unwrap_or_else(|| state.config.bind_addr.port()),
    )
    .ok()
    .map(|origins| origins.app_origin().as_str().trim_end_matches('/').to_string());
    let encoded = urlencoding::encode(session_id);
    TrafficLinks {
        web: origin.as_ref().map(|origin| format!("{origin}/traffic/{encoded}")),
        timeline: origin.map(|origin| format!("{origin}/tasks/{encoded}")),
    }
}

/// `GET /api/v1/sessions/{id}/llm-traffic`
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/llm-traffic",
    params(("id" = String, Path, description = "The session"), TrafficFilter),
    responses(
        (status = 200, description = "The exchanges that pass the filter, in time order, and every thread", body = ah_llm_traffic::TrafficList),
        (status = 400, description = "A malformed filter (for example `inference=yes`)"),
        (status = 403, description = "A shared-viewer scope (`view=shared`, `st=`)", body = LlmTrafficOwnerOnly),
        (status = 404, description = "No such session for the caller")
    ),
    tag = "llm-traffic"
)]
pub async fn get_llm_traffic(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(filter): Query<TrafficFilter>,
    Query(scope): Query<HashMap<String, String>>,
) -> ServerResult<Response> {
    if let Some(refusal) = shared_scope_refusal(&scope) {
        return Ok(refusal);
    }
    let (mut view, _, _) = owned_view(&state, &tenant_ctx, &session_id).await?;
    let list = view.list(&session_id, &filter, links(&state, &session_id));
    Ok(Json(list).into_response())
}

/// `GET /api/v1/sessions/{id}/llm-traffic/exchanges/{exchangeId}`
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/llm-traffic/exchanges/{exchangeId}",
    params(
        ("id" = String, Path, description = "The session"),
        ("exchangeId" = String, Path, description = "The exchange (`exchangeId`, or `llm-<hash>` for a metadata-only call)")
    ),
    responses(
        (status = 200, description = "The exchange's headers, redacted bodies and parsed conversation", body = ah_llm_traffic::ExchangeDetail),
        (status = 403, description = "A shared-viewer scope", body = LlmTrafficOwnerOnly),
        (status = 404, description = "No such session, or no such exchange in it")
    ),
    tag = "llm-traffic"
)]
pub async fn get_llm_traffic_exchange(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, exchange_id)): Path<(String, String)>,
    Query(scope): Query<HashMap<String, String>>,
) -> ServerResult<Response> {
    if let Some(refusal) = shared_scope_refusal(&scope) {
        return Ok(refusal);
    }
    let (mut view, _, _) = owned_view(&state, &tenant_ctx, &session_id).await?;
    match view.detail(&exchange_id) {
        Some(detail) => Ok(Json(detail).into_response()),
        None => Err(ServerError::NotFound(format!(
            "session {session_id} has no LLM exchange {exchange_id}"
        ))),
    }
}

/// `GET /api/v1/sessions/{id}/llm-traffic/export?format=har|jsonl`
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/llm-traffic/export",
    params(
        ("id" = String, Path, description = "The session"),
        ("format" = Option<String>, Query, description = "`har` (HAR 1.2, the default) or `jsonl` (claude-trace's request/response pairs)"),
        TrafficFilter
    ),
    responses(
        (status = 200, description = "A download of the exchanges that pass the filter, bodies redacted", content(
            (String = "application/json"),
            (String = "application/x-ndjson")
        )),
        (status = 400, description = "An unknown format, or a malformed filter"),
        (status = 403, description = "A shared-viewer scope", body = LlmTrafficOwnerOnly),
        (status = 404, description = "No such session for the caller")
    ),
    tag = "llm-traffic"
)]
pub async fn export_llm_traffic(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(filter): Query<TrafficFilter>,
    Query(scope): Query<HashMap<String, String>>,
) -> ServerResult<Response> {
    if let Some(refusal) = shared_scope_refusal(&scope) {
        return Ok(refusal);
    }
    let format = scope.get("format").map(String::as_str).unwrap_or("har");
    if !export::EXPORT_FORMATS.contains(&format) {
        return Err(ServerError::BadRequest(format!(
            "Unsupported export format: '{format}'. Supported formats: har, jsonl."
        )));
    }
    let (mut view, _, _) = owned_view(&state, &tenant_ctx, &session_id).await?;
    let details = view.details(&filter);
    let (body, content_type, extension) = match format {
        "jsonl" => (export::jsonl(&details), "application/x-ndjson", "jsonl"),
        _ => (
            serde_json::to_string_pretty(&export::har(&session_id, &details))
                .map_err(|error| ServerError::Internal(format!("encode HAR: {error}")))?,
            "application/json",
            "har",
        ),
    };
    let safe_name: String = session_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let disposition = format!("attachment; filename=\"llm-traffic-{safe_name}.{extension}\"");
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, HeaderValue::from_static(content_type))
        .header(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(&disposition)
                .map_err(|error| ServerError::Internal(format!("export header: {error}")))?,
        )
        .body(Body::from(body))
        .map_err(|error| ServerError::Internal(format!("build export response: {error}")))
}

fn update_event(update: &TrafficUpdate) -> Option<Result<Event, Infallible>> {
    match update.to_json() {
        Ok(data) => Some(Ok(Event::default().event(update.event_name()).data(data))),
        Err(error) => {
            tracing::warn!(%error, "LLM traffic SSE: could not encode an update");
            None
        }
    }
}

/// The session events appended to its recording since `seen` of them were
/// read: each poll, every `poll`, re-reads the file only when its size
/// changed.
pub(crate) fn recording_tail(
    path: std::path::PathBuf,
    seen: usize,
    poll: Duration,
) -> impl futures::Stream<Item = SessionEvent> + Send {
    stream::unfold(
        (path, seen, None::<u64>),
        move |(path, mut seen, mut last_len)| async move {
            loop {
                tokio::time::sleep(poll).await;
                let len = tokio::fs::metadata(&path).await.map(|meta| meta.len()).ok();
                if len.is_none() || len == last_len {
                    continue;
                }
                last_len = len;
                let read_path = path.clone();
                let events = tokio::task::spawn_blocking(move || {
                    crate::ahr_events::reconstruct_session_events(&read_path)
                })
                .await;
                let Ok(Ok(events)) = events else {
                    continue;
                };
                if events.len() > seen {
                    let fresh: Vec<SessionEvent> = events.into_iter().skip(seen).collect();
                    seen += fresh.len();
                    return Some((stream::iter(fresh), (path, seen, last_len)));
                }
            }
        },
    )
    .flatten()
}

/// `GET /api/v1/sessions/{id}/llm-traffic/stream`
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/llm-traffic/stream",
    params(("id" = String, Path, description = "The session")),
    responses(
        (status = 200, description = "Server-sent events: one `snapshot` (a TrafficList with no filter), then `exchange` (an ExchangeSummary upsert), `threads` (the TrafficThread list), `cap_reached` (a CapNotice) and, once the session has ended, `end`", content(
            (String = "text/event-stream")
        )),
        (status = 403, description = "A shared-viewer scope", body = LlmTrafficOwnerOnly),
        (status = 404, description = "No such session for the caller")
    ),
    tag = "llm-traffic"
)]
pub async fn stream_llm_traffic(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(scope): Query<HashMap<String, String>>,
) -> ServerResult<Response> {
    if let Some(refusal) = shared_scope_refusal(&scope) {
        return Ok(refusal);
    }
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    // Subscribe before reading the history, as the session events stream
    // does, so nothing broadcast in between is lost.
    let live = state.session_store.subscribe_session_events(&session_id).await;
    let loaded = load_session_events_with_ahr(&state, &session_id, "llm_traffic_stream").await;
    let mut view = TrafficView::from_event_list(&loaded.events);
    // As the list route does, so the snapshot's availability agrees with it.
    view.set_session_ended(history_has_terminal_status(&loaded.events));
    let snapshot = view.list(
        &session_id,
        &TrafficFilter::everything(),
        links(&state, &session_id),
    );
    let snapshot = Event::default()
        .event(ah_llm_traffic::SNAPSHOT_SSE_EVENT)
        .json_data(&snapshot)
        .map_err(|error| ServerError::Internal(format!("encode the snapshot: {error}")))?;
    let mut cursor = loaded.events.len() as u64;
    let ended = history_has_terminal_status(&loaded.events);

    // The live sources. The recorder writes a session's `LlmTraffic` chunks
    // (and the `LlmRequest`s it builds from proxy calls) to the AHR recording
    // only, so while the session runs the recording is tailed even when the
    // store has a broadcaster; the broadcaster carries what the executor
    // stores. The two overlap, and both overlap the history, so every event
    // is deduplicated by its hash.
    let mut sources: Vec<futures::stream::BoxStream<'static, SessionEvent>> = Vec::new();
    if let Some(receiver) = live {
        sources.push(
            BroadcastStream::new(receiver)
                .filter_map(|item| async move { item.ok() })
                .boxed(),
        );
    }
    if !ended {
        if let Some(path) = loaded.ahr_events_path.clone() {
            sources.push(recording_tail(path, loaded.ahr_event_count, RECORDING_POLL).boxed());
        }
    }
    let follows = !sources.is_empty() && !ended;
    let mut seen: HashSet<u64> = loaded.events.iter().filter_map(traffic_event_hash).collect();

    let updates = if follows {
        stream::select_all(sources)
            .flat_map(move |event| {
                let mut frames: Vec<Result<Event, Infallible>> = Vec::new();
                if let Some(hash) = traffic_event_hash(&event) {
                    if seen.insert(hash) {
                        cursor += 1;
                        frames.extend(view.push(cursor, &event).iter().filter_map(update_event));
                    }
                }
                if session_event_is_terminal(&event) {
                    frames.push(Ok(end_event()));
                }
                stream::iter(frames)
            })
            .boxed()
    } else {
        // Nothing more will come: say so, so a client stops reconnecting.
        stream::once(async { Ok(end_event()) }).boxed()
    };
    let stream: SessionSseStream = Box::pin(stream::once(async { Ok(snapshot) }).chain(updates));
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
        .into_response())
}

/// The `end` event: the session ended, and the stream sends nothing more.
fn end_event() -> Event {
    Event::default().event(ah_llm_traffic::END_SSE_EVENT).data("{}")
}

/// The hash a traffic event is deduplicated by; `None` for every other
/// event, which the view ignores.
fn traffic_event_hash(event: &SessionEvent) -> Option<u64> {
    (matches!(
        event,
        SessionEvent::LlmTraffic(_)
            | SessionEvent::LlmRequest(_)
            | SessionEvent::LlmTrafficCapReached(_)
    ) || ah_rest_api_contract::llm_traffic_sources::TrafficSourceEvent::from_event(event)
        .is_some())
    .then(|| serde_json::to_vec(event).ok())
    .flatten()
    .map(|json| ah_llm_traffic::threads::stable_hash(&json))
}

fn session_event_is_terminal(event: &SessionEvent) -> bool {
    matches!(event, SessionEvent::Status(status) if status.status.is_terminal())
}
