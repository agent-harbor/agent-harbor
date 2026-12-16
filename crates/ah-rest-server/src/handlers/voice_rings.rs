// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ring routes (`specs/REST-Service/API.md` § Voice Input, TTS, and
//! Calls; the store is [`crate::voice_rings`]):
//!
//! - `POST /api/v1/manager/call-requests`: publish a call request; it rings.
//! - `POST /api/v1/manager/call-requests/{requestId}/accept` and `/decline`.
//! - `POST /api/v1/manager/urgent-calls`: place an urgent call; it rings.
//! - `POST /api/v1/manager/urgent-calls/{callId}/respond`.
//! - `GET /api/v1/voice/rings` and `GET /api/v1/voice/rings/events`
//!   (`?surface=<id>` refreshes when that surface was last seen).
//! - `PUT /api/v1/voice/surfaces/{surfaceId}` and `GET /api/v1/voice/surfaces`:
//!   the user's surfaces and their capabilities (VCP-M1i; the registry is
//!   [`crate::voice_surfaces`]). Every response to a ring declares its
//!   surface too.
//!
//! Every response names the surface that gives it, and only the first
//! response to a ringing ring wins; a later one gets `409` with the outcome
//! and the surface that gave it, so a WebUI tab can say "Answered on
//! <surface>" (WCALL-AREQ2).
//!
//! Not here yet: the urgent-call policy (the reason check against the budget,
//! the cooldown and the proposal path, VUC-C6), delivery beyond the ring
//! stream (VUC-C7), and the call engine that the answer opens (VCP-M1b). An
//! urgent call's reason is checked against the closed list only.

use std::convert::Infallible;
use std::time::Duration;

use ah_local_db::TenantContext;
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use futures::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

use crate::state::AppState;
use crate::voice_engine::EngineBrief;
use crate::voice_rings::{
    CallOrigin, Ring, RingDraft, RingEvent, RingKind, RingOutcome, RingRefusal, RingResponse,
    RingStartRefusal, Surface,
};
use crate::voice_surfaces::SurfaceCapabilities;

/// How often the ring stream says it is alive between frames.
const KEEP_ALIVE: Duration = Duration::from_secs(15);

/// The reasons an urgent call may name (`specs/Voice-Channel.md` § What
/// counts as urgent).
const URGENT_REASONS: [&str; 7] = [
    "irreversible_soon",
    "security_or_secret",
    "production_impact",
    "spend_running",
    "fleet_blocked",
    "deadline_at_risk",
    "asked_to_be_called",
];

/// The longest title, situation, Why now or question a ring carries, in
/// characters. A ring is read at a glance.
const MAX_LINE: usize = 2_000;
/// The longest brief, in bytes.
const MAX_BRIEF: usize = 256 * 1024;

fn tenant_key(tenant: &TenantContext) -> String {
    tenant.org_id().to_string()
}

/// A request this module refuses: its status and why. Kept small (the
/// helpers return it in their `Err`, where a whole `Response` would be large)
/// and turned into the JSON response only at the handler's boundary.
#[derive(Debug)]
pub(crate) struct Refusal {
    status: StatusCode,
    message: String,
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

fn unprocessable(message: impl Into<String>) -> Refusal {
    Refusal {
        status: StatusCode::UNPROCESSABLE_ENTITY,
        message: message.into(),
    }
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "no such ring" })),
    )
        .into_response()
}

/// Non-empty after trimming and no longer than [`MAX_LINE`].
fn required_line(field: &str, value: Option<String>) -> Result<String, Refusal> {
    let value = value.map(|value| value.trim().to_string()).unwrap_or_default();
    if value.is_empty() {
        return Err(unprocessable(format!("`{field}` is required")));
    }
    if value.chars().count() > MAX_LINE {
        return Err(unprocessable(format!(
            "`{field}` is longer than {MAX_LINE} characters"
        )));
    }
    Ok(value)
}

fn optional_line(field: &str, value: Option<String>) -> Result<Option<String>, Refusal> {
    match value.map(|value| value.trim().to_string()).filter(|value| !value.is_empty()) {
        None => Ok(None),
        Some(value) if value.chars().count() > MAX_LINE => Err(unprocessable(format!(
            "`{field}` is longer than {MAX_LINE} characters"
        ))),
        Some(value) => Ok(Some(value)),
    }
}

fn first_question(questions: &[String]) -> Result<Option<String>, Refusal> {
    optional_line(
        "questions",
        questions.iter().find(|question| !question.trim().is_empty()).cloned(),
    )
}

fn brief(value: Option<String>) -> Result<Option<String>, Refusal> {
    match value {
        Some(brief) if brief.len() > MAX_BRIEF => Err(unprocessable(format!(
            "`brief` is longer than {MAX_BRIEF} bytes"
        ))),
        other => Ok(other),
    }
}

/// `origin` as a create body names it (API.md): `{ "conversation": "<id>" }`
/// or `{ "session": "<id>" }`. Both fields are optional here so that every
/// malformed origin (neither, both, an unknown field) reaches
/// [`origin_checked`] and is refused there with the same `422`, rather than
/// as a JSON rejection whose status depends on how serde classifies it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginBody {
    #[serde(default)]
    pub conversation: Option<String>,
    #[serde(default)]
    pub session: Option<String>,
}

/// The origin a call names (API.md `origin`), exactly one of its two fields,
/// its id trimmed: an origin conversation must be one of the caller's, since
/// its confirmed verdict is posted there. A session origin is taken as named.
fn origin_checked(
    state: &AppState,
    tenant: &TenantContext,
    origin: Option<OriginBody>,
) -> Result<Option<CallOrigin>, Refusal> {
    let Some(origin) = origin else {
        return Ok(None);
    };
    let origin = match (origin.conversation, origin.session) {
        (Some(id), None) => CallOrigin::Conversation(id),
        (None, Some(id)) => CallOrigin::Session(id),
        _ => {
            return Err(unprocessable(
                "`origin` names exactly one of `conversation` or `session`",
            ));
        }
    };
    match origin {
        CallOrigin::Conversation(id) => {
            let id = required_line("origin.conversation", Some(id))?;
            if !state.config.manager_conversations.exists(Some(&tenant_key(tenant)), &id) {
                return Err(unprocessable(format!("no conversation `{id}`")));
            }
            Ok(Some(CallOrigin::Conversation(id)))
        }
        CallOrigin::Session(id) => Ok(Some(CallOrigin::Session(required_line(
            "origin.session",
            Some(id),
        )?))),
    }
}

pub(crate) fn surface_checked(surface: Surface) -> Result<Surface, Refusal> {
    let id = required_line("surface.id", Some(surface.id))?;
    let label = required_line("surface.label", Some(surface.label))?;
    Ok(Surface { id, label })
}

/// A surface as a response or a declaration names it: its id and label, and
/// any of its capabilities (`specs/Voice-Channel.md` § Surface capabilities).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclaredSurface {
    pub id: String,
    pub label: String,
    #[serde(flatten)]
    pub capabilities: SurfaceCapabilities,
}

/// Starts the ring, and asks the call engine to prepare it (VCP-M1b).
fn start(
    state: &AppState,
    tenant: &TenantContext,
    draft: RingDraft,
    questions: Vec<String>,
    talker: TalkerBrief,
) -> Result<Ring, Refusal> {
    let brief = EngineBrief {
        brief: draft.brief.clone(),
        summary: talker.summary,
        identifiers: talker.identifiers,
        questions: questions
            .into_iter()
            .map(|question| question.trim().to_string())
            .filter(|question| !question.is_empty())
            .collect(),
    };
    let tenant = tenant_key(tenant);
    let ring =
        state
            .voice_rings
            .rings
            .start(&tenant, draft)
            .map_err(|RingStartRefusal::TooMany| Refusal {
                status: StatusCode::TOO_MANY_REQUESTS,
                message: "too many calls are ringing".into(),
            })?;
    state.voice_rings.engine.prepare(&tenant, &ring, brief);
    Ok(ring)
}

/// The talker's part of a brief: its summary and the identifiers that are
/// the call's STT prompt.
struct TalkerBrief {
    summary: Option<String>,
    identifiers: Vec<String>,
}

/// The longest identifiers list a ring carries.
const MAX_IDENTIFIERS: usize = 200;

fn talker_brief(summary: Option<String>, identifiers: Vec<String>) -> Result<TalkerBrief, Refusal> {
    let summary = match summary
        .map(|summary| summary.trim().to_string())
        .filter(|summary| !summary.is_empty())
    {
        Some(summary) if summary.len() > MAX_BRIEF => {
            return Err(unprocessable(format!(
                "`summary` is longer than {MAX_BRIEF} bytes"
            )));
        }
        other => other,
    };
    if identifiers.len() > MAX_IDENTIFIERS {
        return Err(unprocessable(format!(
            "at most {MAX_IDENTIFIERS} `identifiers`"
        )));
    }
    let mut kept = Vec::with_capacity(identifiers.len());
    for identifier in identifiers {
        let identifier = identifier.trim().to_string();
        if identifier.chars().count() > MAX_LINE {
            return Err(unprocessable(format!(
                "an identifier is longer than {MAX_LINE} characters"
            )));
        }
        if !identifier.is_empty() {
            kept.push(identifier);
        }
    }
    Ok(TalkerBrief {
        summary,
        identifiers: kept,
    })
}

/// The body of `POST /api/v1/manager/call-requests`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallRequestCreate {
    /// The talker's summary of the brief (proposed in call-surfaces question 3).
    pub summary: Option<String>,
    /// The brief's identifiers: the call's STT prompt (proposed in call-surfaces question 3).
    #[serde(default)]
    pub identifiers: Vec<String>,
    pub title: Option<String>,
    pub situation: Option<String>,
    pub who_asks: Option<String>,
    #[serde(default)]
    pub questions: Vec<String>,
    pub brief: Option<String>,
    /// The conversation or session that raises it (approved 2026-12-05 by ZK).
    #[serde(default)]
    pub origin: Option<OriginBody>,
}

/// `POST /api/v1/manager/call-requests`: a call request, which rings.
pub async fn create_call_request(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(body): Json<CallRequestCreate>,
) -> Response {
    let questions = body.questions.clone();
    let talker = match talker_brief(body.summary.clone(), body.identifiers.clone()) {
        Ok(talker) => talker,
        Err(refusal) => return refusal.into_response(),
    };
    let origin = match origin_checked(&state, &tenant, body.origin.clone()) {
        Ok(origin) => origin,
        Err(refusal) => return refusal.into_response(),
    };
    let draft = (|| {
        Ok::<_, Refusal>(RingDraft {
            origin,
            kind: RingKind::CallRequest,
            title: required_line("title", body.title)?,
            situation: required_line("situation", body.situation)?,
            who_asks: optional_line("whoAsks", body.who_asks)?,
            reason: None,
            urgency: None,
            why_now: None,
            first_question: first_question(&body.questions)?,
            brief: brief(body.brief)?,
        })
    })();
    match draft.and_then(|draft| start(&state, &tenant, draft, questions, talker)) {
        Ok(ring) => (
            StatusCode::CREATED,
            Json(json!({ "requestId": ring.ring_id })),
        )
            .into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// The body of `POST /api/v1/manager/urgent-calls`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UrgentCallCreate {
    /// The talker's summary of the brief (proposed in call-surfaces question 3).
    pub summary: Option<String>,
    /// The brief's identifiers: the call's STT prompt (proposed in call-surfaces question 3).
    #[serde(default)]
    pub identifiers: Vec<String>,
    pub title: Option<String>,
    pub reason: Option<String>,
    pub urgency: Option<String>,
    pub why_now: Option<String>,
    pub situation: Option<String>,
    #[serde(default)]
    pub questions: Vec<String>,
    pub brief: Option<String>,
    /// The conversation or session that raises it (approved 2026-12-05 by ZK).
    #[serde(default)]
    pub origin: Option<OriginBody>,
}

/// `POST /api/v1/manager/urgent-calls`: an urgent call, which rings.
pub async fn create_urgent_call(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(body): Json<UrgentCallCreate>,
) -> Response {
    let questions = body.questions.clone();
    let talker = match talker_brief(body.summary.clone(), body.identifiers.clone()) {
        Ok(talker) => talker,
        Err(refusal) => return refusal.into_response(),
    };
    let origin = match origin_checked(&state, &tenant, body.origin.clone()) {
        Ok(origin) => origin,
        Err(refusal) => return refusal.into_response(),
    };
    let draft = (|| {
        let reason = required_line("reason", body.reason)?;
        if !URGENT_REASONS.contains(&reason.as_str()) {
            return Err(unprocessable(format!(
                "`reason` must be one of {}",
                URGENT_REASONS.join(", ")
            )));
        }
        let urgency = required_line("urgency", body.urgency)?.to_ascii_lowercase();
        if urgency != "high" && urgency != "critical" {
            return Err(unprocessable("`urgency` must be `high` or `critical`"));
        }
        Ok::<_, Refusal>(RingDraft {
            origin,
            kind: RingKind::UrgentCall,
            title: required_line("title", body.title)?,
            situation: required_line("situation", body.situation)?,
            who_asks: None,
            reason: Some(reason),
            urgency: Some(urgency),
            why_now: Some(required_line("whyNow", body.why_now)?),
            first_question: first_question(&body.questions)?,
            brief: brief(body.brief)?,
        })
    })();
    match draft.and_then(|draft| start(&state, &tenant, draft, questions, talker)) {
        Ok(ring) => (StatusCode::CREATED, Json(json!({ "callId": ring.ring_id }))).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// What a winning response returns.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RespondWon {
    outcome: RingOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    call_id: Option<String>,
}

async fn respond(
    state: &AppState,
    tenant: &TenantContext,
    ring_id: &str,
    kind: RingKind,
    response: RingResponse,
    declared: DeclaredSurface,
) -> Response {
    let surface = match surface_checked(Surface {
        id: declared.id,
        label: declared.label,
    }) {
        Ok(surface) => surface,
        Err(refusal) => return refusal.into_response(),
    };
    let tenant = tenant_key(tenant);
    // Every response declares the surface that gives it, won or not.
    state.voice_rings.surfaces.declare(
        &tenant,
        &surface.id,
        &surface.label,
        declared.capabilities,
        Utc::now(),
    );
    match state.voice_rings.rings.respond(&tenant, ring_id, kind, response, surface) {
        Ok(won) => {
            if won.call_id.is_some() {
                state.voice_rings.engine.bind_answered(&tenant, ring_id).await;
            }
            (
                StatusCode::OK,
                Json(RespondWon {
                    outcome: won.outcome,
                    call_id: won.call_id,
                }),
            )
                .into_response()
        }
        Err(RingRefusal::NotFound) => not_found(),
        Err(RingRefusal::NotOffered) => {
            unprocessable("a call request offers accept, decline and later, not text_me")
                .into_response()
        }
        Err(RingRefusal::Ended { outcome, by }) => (
            StatusCode::CONFLICT,
            Json(json!({ "outcome": outcome, "by": by })),
        )
            .into_response(),
    }
}

/// The body of `accept`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallRequestAccept {
    pub surface: DeclaredSurface,
}

/// `POST /api/v1/manager/call-requests/{requestId}/accept`.
pub async fn accept_call_request(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(request_id): Path<String>,
    Json(body): Json<CallRequestAccept>,
) -> Response {
    respond(
        &state,
        &tenant,
        &request_id,
        RingKind::CallRequest,
        RingResponse::Answer,
        body.surface,
    )
    .await
}

/// "Later" on a call request: until when.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Later {
    pub until: DateTime<Utc>,
}

/// The body of `decline`: with `later`, the request is deferred.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallRequestDecline {
    pub surface: DeclaredSurface,
    #[serde(default)]
    pub later: Option<Later>,
}

/// `POST /api/v1/manager/call-requests/{requestId}/decline`.
pub async fn decline_call_request(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(request_id): Path<String>,
    Json(body): Json<CallRequestDecline>,
) -> Response {
    let response = if body.later.is_some() {
        RingResponse::Later
    } else {
        RingResponse::Decline
    };
    respond(
        &state,
        &tenant,
        &request_id,
        RingKind::CallRequest,
        response,
        body.surface,
    )
    .await
}

/// The body of an urgent call's `respond`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UrgentCallRespond {
    pub response: RingResponse,
    pub surface: DeclaredSurface,
    /// For `later`: until when.
    #[serde(default)]
    pub later_until: Option<DateTime<Utc>>,
}

/// `POST /api/v1/manager/urgent-calls/{callId}/respond`.
pub async fn respond_urgent_call(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(call_id): Path<String>,
    Json(body): Json<UrgentCallRespond>,
) -> Response {
    respond(
        &state,
        &tenant,
        &call_id,
        RingKind::UrgentCall,
        body.response,
        body.surface,
    )
    .await
}

/// `GET /api/v1/voice/rings`: what rings now.
/// `GET /voice/call-records`'s query: the oldest ring time to list.
#[derive(Debug, Default, Deserialize)]
pub struct CallRecordsQuery {
    #[serde(default)]
    pub since: Option<DateTime<Utc>>,
}

/// The user's call records, newest first (API.md `GET /voice/call-records`).
pub async fn list_call_records(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<CallRecordsQuery>,
) -> Response {
    let since_ms = query.since.map_or(0, |since| since.timestamp_millis());
    match ah_local_db::CallRecordStore::for_database(&state.db)
        .list_since(
            &tenant_key(&tenant),
            since_ms,
            ah_local_db::MAX_CALL_RECORDS_PER_READ,
        )
        .await
    {
        Ok(records) => Json(json!({
            "records": records.iter().map(crate::call_records::record_json).collect::<Vec<_>>()
        }))
        .into_response(),
        Err(error) => {
            tracing::warn!(%error, "the call records could not be read");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": "the call records could not be read" })),
            )
                .into_response()
        }
    }
}

/// `POST /manager/urgent-calls/{callId}/mark`'s body.
#[derive(Debug, Deserialize)]
pub struct UrgentMark {
    pub mark: String,
}

/// The user's "was this urgent?" mark of an urgent call: `yes` or `no`
/// (Voice-Channel.md § Records; WebUI-PRD.md WCALL-AREQ7).
pub async fn mark_urgent_call(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(call_id): Path<String>,
    Json(body): Json<UrgentMark>,
) -> Response {
    if body.mark != "yes" && body.mark != "no" {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "mark must be yes or no" })),
        )
            .into_response();
    }
    match ah_local_db::CallRecordStore::for_database(&state.db)
        .set_urgent_mark(&tenant_key(&tenant), &call_id, &body.mark)
        .await
    {
        Ok(true) => Json(json!({ "recordId": call_id, "urgentMark": body.mark })).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "no such urgent call" })),
        )
            .into_response(),
        Err(error) => {
            tracing::warn!(%error, "the urgent call's mark was not written");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": "the mark could not be written" })),
            )
                .into_response()
        }
    }
}

/// The urgent-call records, newest first (API.md `GET /manager/urgent-calls`).
pub async fn list_urgent_calls(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<CallRecordsQuery>,
) -> Response {
    let since_ms = query.since.map_or(0, |since| since.timestamp_millis());
    match ah_local_db::CallRecordStore::for_database(&state.db)
        .list_since(
            &tenant_key(&tenant),
            since_ms,
            ah_local_db::MAX_CALL_RECORDS_PER_READ,
        )
        .await
    {
        Ok(records) => Json(json!({
            "records": records
                .iter()
                .filter(|record| record.kind == "urgent_call")
                .map(crate::call_records::record_json)
                .collect::<Vec<_>>()
        }))
        .into_response(),
        Err(error) => {
            tracing::warn!(%error, "the urgent-call records could not be read");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": "the urgent-call records could not be read" })),
            )
                .into_response()
        }
    }
}

pub async fn list_rings(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
) -> Response {
    Json(json!({ "rings": state.voice_rings.rings.ringing(&tenant_key(&tenant)) })).into_response()
}

fn frame(event: &RingEvent) -> Event {
    let name = match event {
        RingEvent::RingStarted { .. } => "ring_started",
        RingEvent::RingUpdated { .. } => "ring_updated",
        RingEvent::RingEnded { .. } => "ring_ended",
        RingEvent::Display { .. } => "display",
    };
    let mut data = serde_json::to_value(event).unwrap_or_else(|_| json!({}));
    if let Some(object) = data.as_object_mut() {
        object.remove("event");
    }
    Event::default().event(name).data(data.to_string())
}

/// The ring stream's query: the surface that subscribes, declared before.
#[derive(Debug, Default, Deserialize)]
pub struct RingStreamQuery {
    #[serde(default)]
    pub surface: Option<String>,
}

/// `GET /api/v1/voice/rings/events`: first a `ring_started` for every ring
/// still ringing, then every change of the caller's rings. A subscriber too
/// slow to keep up is disconnected; it reconnects and gets the snapshot.
/// `?surface=<id>` names the subscribing surface, which refreshes when it was
/// last seen and is online while the stream lasts; a surface not declared yet
/// is declared with `PUT /voice/surfaces/{surfaceId}` first.
pub async fn stream_ring_events(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<RingStreamQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let tenant = tenant_key(&tenant);
    // The subscription counts its surface online until the stream ends: the
    // guard lives in the stream's state and drops with it.
    let online = query.surface.as_deref().filter(|surface| !surface.is_empty()).map(|surface| {
        state.voice_rings.surfaces.seen(&tenant, surface, Utc::now());
        state.voice_rings.surfaces.open(&tenant, surface)
    });
    let (snapshot, receiver) = state.voice_rings.rings.subscribe(&tenant);
    let snapshot = snapshot.into_iter().map(|ring| Ok(frame(&RingEvent::RingStarted { ring })));
    let live = stream::unfold(
        (receiver, tenant, online),
        |(mut receiver, tenant, online)| async move {
            loop {
                match receiver.recv().await {
                    Ok(change) if change.tenant == tenant => {
                        return Some((Ok(frame(&change.event)), (receiver, tenant, online)));
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(missed)) => {
                        tracing::warn!(missed, "a ring stream subscriber fell behind; closing it");
                        return None;
                    }
                    Err(RecvError::Closed) => return None,
                }
            }
        },
    );
    Sse::new(stream::iter(snapshot).chain(live)).keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
}

/// The body of `PUT /api/v1/voice/surfaces/{surfaceId}`: the label and any of
/// the capabilities; an `id`, when given, is the path's.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SurfaceDeclaration {
    #[serde(default)]
    pub id: Option<String>,
    pub label: Option<String>,
    #[serde(flatten)]
    pub capabilities: SurfaceCapabilities,
}

/// `PUT /api/v1/voice/surfaces/{surfaceId}`: declare or correct a surface.
/// A capability left out keeps the one declared before.
pub async fn declare_surface(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(surface_id): Path<String>,
    Json(body): Json<SurfaceDeclaration>,
) -> Response {
    let checked = (|| {
        let id = required_line("surfaceId", Some(surface_id))?;
        if body.id.as_deref().is_some_and(|named| named.trim() != id) {
            return Err(unprocessable(
                "the body names another surface than the path",
            ));
        }
        let label = required_line("label", body.label)?;
        Ok::<_, Refusal>((id, label))
    })();
    match checked {
        Ok((id, label)) => {
            let surface = state.voice_rings.surfaces.declare(
                &tenant_key(&tenant),
                &id,
                &label,
                body.capabilities,
                Utc::now(),
            );
            Json(json!({ "surface": surface })).into_response()
        }
        Err(refusal) => refusal.into_response(),
    }
}

/// `GET /api/v1/voice/surfaces`: the user's surfaces, the one seen last first.
pub async fn list_surfaces(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
) -> Response {
    Json(json!({ "surfaces": state.voice_rings.surfaces.list(&tenant_key(&tenant)) }))
        .into_response()
}
