// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An answered call's routes (VCP-M1b; `specs/REST-Service/API.md` § Voice
//! Input, TTS, and Calls; the bridge is [`crate::voice_engine`]):
//!
//! - `GET /api/v1/voice/calls/{callId}/events`: the call's events, replayed
//!   from the start, then live, until `done`.
//! - `GET /api/v1/voice/calls/{callId}/media?surface=<id>`: the WebSocket of
//!   the call's audio, for the surface that answered only. Binary frames are
//!   PCM16 mono, 16 kHz from the surface and 24 kHz to it; text frames carry
//!   only `ping`/`pong` and `player_stats`. Closing it ends the call
//!   (`client_closed`).
//! - `POST /api/v1/voice/calls/{callId}/hangup`: the user hangs up.
//! - `GET /api/v1/voice/calls/{callId}/verdicts`: the call's verdicts, each
//!   with its number, state and text (VCP-M1e, WCALL-AREQ5).
//! - `POST /api/v1/voice/calls/{callId}/verdicts/{n}`: `{ "action": "confirm"
//!   | "discard", "text"?: "...", "revision"?: n }`; `confirm` with `text`
//!   confirms the edited verdict, and a second confirm is a no-op. A confirm
//!   naming a `revision` the engine has since rewritten is `409` with the
//!   verdict as it is now. A verdict confirmed now goes
//!   back to the call's origin (`specs/Voice-Channel.md` § The Prepared
//!   Call): posted into an origin conversation as a Manager turn.

use std::convert::Infallible;
use std::time::Duration;

use ah_local_db::TenantContext;
use axum::{
    Extension, Json,
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::StatusCode,
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures::stream;
use futures::{SinkExt as _, StreamExt as _};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::broadcast::error::RecvError;

use crate::state::AppState;
use crate::voice_engine::{
    CallFrame, CallVerdict, EngineCall, ToSurface, VerdictAction, VerdictAnswerError, VerdictState,
};
use crate::voice_rings::CallOrigin;
use ah_rest_api_contract::areq_ledger::TurnAuthor;

const KEEP_ALIVE: Duration = Duration::from_secs(15);

fn no_such_call() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "no such call" })),
    )
        .into_response()
}

fn event(frame: &CallFrame) -> Event {
    Event::default().event(frame.event.as_str()).data(frame.data.to_string())
}

/// `GET /api/v1/voice/calls/{callId}/events`.
pub async fn stream_call_events(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(call_id): Path<String>,
) -> Response {
    let Some(call) = state.voice_rings.engine.call(tenant.org_id().as_ref(), &call_id) else {
        return no_such_call();
    };
    let (replay, receiver) = call.subscribe();
    let finished = replay.iter().any(|frame| frame.event == "done");
    let replay =
        stream::iter(replay.into_iter().map(|frame| Ok::<Event, Infallible>(event(&frame))));
    let live = stream::unfold(
        (receiver, finished),
        |(mut receiver, finished)| async move {
            if finished {
                return None;
            }
            // Every frame is the call's (each call has its own channel), so the
            // first one received is the next one sent.
            match receiver.recv().await {
                Ok(frame) => {
                    let done = frame.event == "done";
                    Some((Ok::<Event, Infallible>(event(&frame)), (receiver, done)))
                }
                Err(RecvError::Lagged(missed)) => {
                    tracing::warn!(missed, "a call events subscriber fell behind; closing it");
                    None
                }
                Err(RecvError::Closed) => None,
            }
        },
    );
    Sse::new(replay.chain(live))
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
        .into_response()
}

/// The media socket's query: which surface connects.
#[derive(Debug, Deserialize)]
pub struct MediaQuery {
    pub surface: String,
}

/// `GET /api/v1/voice/calls/{callId}/media?surface=<id>`.
pub async fn call_media(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(call_id): Path<String>,
    Query(query): Query<MediaQuery>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Some(call) = state.voice_rings.engine.call(tenant.org_id().as_ref(), &call_id) else {
        return no_such_call();
    };
    if call.surface_id != query.surface {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "only the surface that answered carries the call's audio" })),
        )
            .into_response();
    }
    let Some(to_surface) = call.attach_media().await else {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "the call's audio is already connected, or the call is over" })),
        )
            .into_response();
    };
    upgrade
        .max_message_size(1 << 20)
        .on_upgrade(move |socket| relay_media(socket, call, to_surface))
}

async fn relay_media(
    socket: WebSocket,
    call: Arc<EngineCall>,
    mut to_surface: tokio::sync::mpsc::Receiver<ToSurface>,
) {
    let (mut sink, mut stream) = socket.split();
    loop {
        tokio::select! {
            incoming = stream.next() => match incoming {
                Some(Ok(Message::Binary(pcm))) => call.audio_from_surface(pcm).await,
                Some(Ok(Message::Text(text))) => call.text_from_surface(text).await,
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                    // The surface went away: the call ends (`client_closed`).
                    call.hang_up("client_closed").await;
                    return;
                }
                Some(Ok(_)) => {}
            },
            outgoing = to_surface.recv() => match outgoing {
                Some(ToSurface::Audio(pcm)) => {
                    if sink.send(Message::Binary(pcm)).await.is_err() {
                        call.hang_up("client_closed").await;
                        return;
                    }
                }
                Some(ToSurface::Text(text)) => {
                    if sink.send(Message::Text(text)).await.is_err() {
                        call.hang_up("client_closed").await;
                        return;
                    }
                }
                // The call is over: the engine's connection closed.
                None => {
                    let _ = sink.close().await;
                    return;
                }
            },
        }
    }
}

/// `POST /api/v1/voice/calls/{callId}/hangup`.
pub async fn hang_up_call(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(call_id): Path<String>,
) -> Response {
    let Some(call) = state.voice_rings.engine.call(tenant.org_id().as_ref(), &call_id) else {
        return no_such_call();
    };
    if call.is_done() {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "the call is over" })),
        )
            .into_response();
    }
    call.hang_up("user_requested").await;
    (StatusCode::ACCEPTED, Json(json!({ "callId": call_id }))).into_response()
}

/// `POST /api/v1/voice/calls/{callId}/display`'s body: the surface to show it on.
#[derive(Debug, serde::Deserialize)]
pub struct ShowOn {
    pub surface: String,
}

/// Show on… (WebUI-PRD.md WCALL-AREQ9; API.md): tells the chosen surface, on
/// the user's ring stream, to show the call as its companion display. `202`,
/// since the hub cannot know that the page opened; `404` for an unknown call or
/// one that is over; `422` for a surface the hub does not know, one declared
/// with no screen, or the surface carrying the call's audio.
pub async fn show_call_on(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(call_id): Path<String>,
    Json(body): Json<ShowOn>,
) -> Response {
    let org = tenant.org_id().as_ref().to_string();
    let Some(call) = state.voice_rings.engine.call(&org, &call_id) else {
        return no_such_call();
    };
    // Over once it has ended, though its verdict may still wait for review.
    if call.has_ended() {
        return no_such_call();
    }
    let refuse = |why: &str| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": why })),
        )
            .into_response()
    };
    let Some(surface) =
        state.voice_rings.surfaces.list(&org).into_iter().find(|s| s.id == body.surface)
    else {
        return refuse("no such surface");
    };
    if surface.capabilities.screen == Some(crate::voice_surfaces::SurfaceScreen::None) {
        return refuse("that surface has no screen");
    }
    if surface.id == call.surface_id {
        return refuse("that surface carries the call's audio");
    }
    state
        .voice_rings
        .rings
        .announce_display(&org, &call_id, &call.title, &surface.id);
    (
        StatusCode::ACCEPTED,
        Json(json!({ "callId": call_id, "surface": surface.id })),
    )
        .into_response()
}

/// `GET /api/v1/voice/calls/{callId}/verdicts`.
pub async fn list_verdicts(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(call_id): Path<String>,
) -> Response {
    let Some(call) = state.voice_rings.engine.call(tenant.org_id().as_ref(), &call_id) else {
        return no_such_call();
    };
    Json(json!({ "verdicts": call.verdicts() })).into_response()
}

/// The body of `POST /api/v1/voice/calls/{callId}/verdicts/{n}`.
#[derive(Debug, Deserialize)]
pub struct VerdictAnswerBody {
    action: VerdictAction,
    #[serde(default)]
    text: Option<String>,
    /// The verdict's revision the user was shown (`CallVerdict::revision`).
    #[serde(default)]
    revision: Option<u64>,
}

/// `POST /api/v1/voice/calls/{callId}/verdicts/{n}`.
pub async fn answer_verdict(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((call_id, n)): Path<(String, u64)>,
    Json(body): Json<VerdictAnswerBody>,
) -> Response {
    let Some(call) = state.voice_rings.engine.call(tenant.org_id().as_ref(), &call_id) else {
        return no_such_call();
    };
    match call.answer_verdict(n, body.action, body.text, body.revision).await {
        Ok((verdict, changed)) => {
            if changed && verdict.state == VerdictState::Confirmed {
                relay_confirmed(&state, &call, &verdict);
            }
            Json(json!({ "verdict": verdict })).into_response()
        }
        Err(VerdictAnswerError::NotFound) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "no such verdict" })),
        )
            .into_response(),
        Err(VerdictAnswerError::Conflict(verdict_state)) => (
            StatusCode::CONFLICT,
            Json(json!({ "error": "the verdict is already decided", "state": verdict_state })),
        )
            .into_response(),
        Err(VerdictAnswerError::Stale(verdict)) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "the verdict was rewritten after it was shown; confirm it as it is now",
                "verdict": verdict,
            })),
        )
            .into_response(),
    }
}

/// The Manager turn a confirmed verdict becomes in its origin conversation.
fn relayed_turn(title: &str, verdict: &str) -> String {
    format!(
        "The user confirmed the verdict of the call \"{title}\":\n\n{}",
        verdict.trim()
    )
}

/// Relays a verdict the user just confirmed to the call's origin, once (the
/// caller relays only on the change to confirmed). In an origin conversation
/// it is a Manager turn. A session origin's owning manager has no delivery
/// from the hub yet, and a call without an origin keeps the verdict in its
/// record only; neither fails the confirm, nor does a conversation the post
/// cannot reach (logged).
fn relay_confirmed(state: &AppState, call: &EngineCall, verdict: &CallVerdict) {
    // An inbox voice mode call's verdicts go to the Manager only once the
    // call has ended (`crate::voice_inbox_mode`).
    if crate::voice_inbox_mode::verdict_confirmed(state, call, verdict) {
        return;
    }
    let Some(text) = verdict.text.as_deref() else {
        return;
    };
    match &call.origin {
        Some(CallOrigin::Conversation(conversation)) => {
            if let Err(error) = state.config.manager_conversations.post_turn(
                Some(&call.tenant),
                conversation,
                TurnAuthor::Manager,
                &relayed_turn(&call.title, text),
                None,
                chrono::Utc::now(),
            ) {
                tracing::warn!(call_id = %call.call_id, %conversation, %error, "the confirmed verdict could not be posted to its origin conversation");
            }
        }
        Some(CallOrigin::Session(session)) => {
            tracing::info!(call_id = %call.call_id, %session, "a confirmed verdict for a session origin is kept in the call's record; the hub does not deliver it to the session's owning manager yet");
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::relayed_turn;

    #[test]
    fn the_relayed_turn_names_the_call_and_says_it_was_confirmed() {
        assert_eq!(
            relayed_turn("A force-push to dev", "# Verdict\n\nHold the branch.\n"),
            "The user confirmed the verdict of the call \"A force-push to dev\":\n\n# Verdict\n\nHold the branch."
        );
    }
}
