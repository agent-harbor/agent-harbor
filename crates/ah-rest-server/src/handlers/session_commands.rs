// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The actions of an `interactive_command` inbox item on the command it names
//! — the person's keys, kill and "Hand back to the agent" — and the command's
//! PTY stream (ICH1 D6; `specs/REST-Service/API.md` § Commands Handed to a
//! Person).
//!
//! A command the agent handed to a person is held by the session's recorder:
//! its background manager owns the command's terminal and its hand-over
//! state. These routes reach it the way `ah agent send-keys`, `kill` and
//! `ask-user` do, through the recorder's background control endpoint
//! (`ah_background_proc::control`), which answers each request at once with
//! what it did or why it refused. The recorder decides whether the command is
//! with a person in the same step as it acts, so the person's keys never
//! reach a command that is the agent's.
//!
//! The person's keys may be a password. This module writes them to the
//! control request and nowhere else: no log line, no tracing field and no
//! error message carries them, and a malformed body is refused without
//! echoing it (`PersonKeys`' debug form is its length alone).

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::error::ServerError;
use crate::handlers::sessions::require_tenant_session;
use crate::state::AppState;
use ah_local_db::TenantContext;

/// A refusal: its status and `{"code", "message"}`.
fn refused(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        axum::Json(json!({ "code": code, "message": message.into() })),
    )
        .into_response()
}

/// The refusal when the session is not one the caller may address:
/// `404 session_not_found` in this module's error shape, or the lookup's own
/// error; `None` when it is.
async fn refuse_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> Option<Response> {
    match require_tenant_session(state, tenant_ctx, session_id).await {
        Ok(_) => None,
        Err(ServerError::SessionNotFound(_)) => Some(refused(
            StatusCode::NOT_FOUND,
            "session_not_found",
            format!("no session {session_id}"),
        )),
        Err(error) => Some(error.into_response()),
    }
}

/// `POST /api/v1/sessions/{id}/commands/{commandId}/keys`: type the person's
/// keys into a command with a person.
pub async fn post_keys(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, command_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if let Some(response) = refuse_session(&state, &tenant_ctx, &session_id).await {
        return response;
    }
    let keys = match parse_keys(&body) {
        Ok(keys) => keys,
        Err(message) => return refused(StatusCode::BAD_REQUEST, "bad_request", message),
    };
    platform::post_keys(&session_id, command_id, keys).await
}

/// `POST /api/v1/sessions/{id}/commands/{commandId}/kill`: terminate a command
/// with a person.
pub async fn post_kill(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, command_id)): Path<(String, String)>,
) -> Response {
    if let Some(response) = refuse_session(&state, &tenant_ctx, &session_id).await {
        return response;
    }
    platform::post_kill(&session_id, command_id).await
}

/// `POST /api/v1/sessions/{id}/commands/{commandId}/hand-back`: "Hand back to
/// the agent".
pub async fn post_hand_back(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, command_id)): Path<(String, String)>,
) -> Response {
    if let Some(response) = refuse_session(&state, &tenant_ctx, &session_id).await {
        return response;
    }
    platform::post_hand_back(&session_id, command_id).await
}

/// `GET /api/v1/sessions/{id}/commands/{commandId}/pty`: the command's PTY
/// stream (SSE).
pub async fn stream_pty(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((session_id, command_id)): Path<(String, String)>,
) -> Response {
    if let Some(response) = refuse_session(&state, &tenant_ctx, &session_id).await {
        return response;
    }
    platform::stream_pty(&session_id, command_id).await
}

/// The keys of a `…/keys` body, `{"data": "<base64>"}` with 1 to
/// [`ah_background_proc::MAX_PERSON_KEYS_BYTES`] bytes.
///
/// A body that is not one is refused with a fixed message: a parser's error
/// can quote the value it could not read, and that value may be a password.
fn parse_keys(body: &[u8]) -> Result<ah_background_proc::PersonKeys, String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct KeysBody {
        data: ah_background_proc::PersonKeys,
    }
    const SHAPE: &str = "the body must be {\"data\": \"<base64>\"}: the keys' bytes, base64";
    let parsed: KeysBody = serde_json::from_slice(body).map_err(|_| SHAPE.to_string())?;
    let keys = parsed.data;
    if keys.is_empty() || keys.len() > ah_background_proc::MAX_PERSON_KEYS_BYTES {
        return Err(format!(
            "the keys must be 1 to {} bytes; these are {}",
            ah_background_proc::MAX_PERSON_KEYS_BYTES,
            keys.len()
        ));
    }
    Ok(keys)
}

#[cfg(unix)]
mod platform {
    use std::convert::Infallible;
    use std::time::Duration;

    use ah_background_proc::control::{self, ControlAnswer, ControlOp, WatchFrame, WatchOutcome};
    use ah_background_proc::{HandoverRefusal, PersonKeys};
    use axum::http::StatusCode;
    use axum::response::sse::{Event, KeepAlive, Sse};
    use axum::response::{IntoResponse, Response};
    use base64::Engine as _;
    use futures::StreamExt as _;
    use serde_json::json;

    use super::refused;

    /// `503 recorder_unreachable`, saying why.
    fn unreachable(session_id: &str, why: impl std::fmt::Display) -> Response {
        refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "recorder_unreachable",
            format!("no recorder of session {session_id} answered on this host: {why}"),
        )
    }

    /// Why no socket names the recorder of a session.
    const NO_SOCKET: &str =
        "the session id cannot name a control socket, or this host has no run directory";

    /// Ask the recorder of `session_id` to perform `op`, off the async
    /// runtime (the exchange is blocking socket I/O). The error is why no
    /// recorder answered.
    async fn ask(session_id: &str, op: ControlOp) -> Result<ControlAnswer, String> {
        // The recorders this server launches bind their socket under its
        // state base, which they inherit.
        let socket = control::socket_path(session_id).ok_or_else(|| NO_SOCKET.to_string())?;
        match tokio::task::spawn_blocking(move || control::request(&socket, op)).await {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(error)) => Err(error.to_string()),
            Err(error) => Err(error.to_string()),
        }
    }

    /// The response for an answer that is not the success the route expects:
    /// a refusal with its code, or what the recorder said.
    fn refusal(session_id: &str, answer: ControlAnswer) -> Response {
        match answer {
            ControlAnswer::HandoverRefused { refusal, message } => {
                let (status, code) = match refusal {
                    HandoverRefusal::Unknown => (StatusCode::NOT_FOUND, "command_not_found"),
                    HandoverRefusal::Ambiguous => (StatusCode::CONFLICT, "ambiguous_command"),
                    HandoverRefusal::Ended => (StatusCode::CONFLICT, "command_ended"),
                    HandoverRefusal::NoTerminal => (StatusCode::CONFLICT, "no_terminal"),
                    HandoverRefusal::NotWithPerson => (StatusCode::CONFLICT, "not_with_person"),
                    HandoverRefusal::AlreadyWithPerson => {
                        (StatusCode::CONFLICT, "already_with_person")
                    }
                };
                refused(status, code, message)
            }
            // A stream over the recorder's own limit for streams, which it
            // counts apart from keys, kill and hand-back: refused at once.
            ControlAnswer::TooManyWatchers { message, .. } => refused(
                StatusCode::SERVICE_UNAVAILABLE,
                "too_many_watchers",
                message,
            ),
            // The recorder could not serve it (its monitor stopped, a
            // protocol mismatch, a refused peer): it says why.
            ControlAnswer::Refused { message } => unreachable(session_id, message),
            other => unreachable(
                session_id,
                format!("the recorder gave an answer this route does not expect: {other:?}"),
            ),
        }
    }

    pub(super) async fn post_keys(
        session_id: &str,
        command_id: String,
        keys: PersonKeys,
    ) -> Response {
        let answer = match ask(
            session_id,
            ControlOp::PersonKeys {
                id: command_id,
                keys,
            },
        )
        .await
        {
            Ok(answer) => answer,
            Err(why) => return unreachable(session_id, why),
        };
        match answer {
            ControlAnswer::KeysSent { id, bytes } => {
                // The count, never the keys.
                tracing::info!(
                    component = "ah-rest-server",
                    operation = "session_command_keys",
                    session_id,
                    command_id = %id,
                    bytes,
                    "a person's keys reached a command with a person"
                );
                axum::Json(json!({ "commandId": id, "bytes": bytes })).into_response()
            }
            other => refusal(session_id, other),
        }
    }

    pub(super) async fn post_kill(session_id: &str, command_id: String) -> Response {
        let answer = match ask(session_id, ControlOp::PersonKill { id: command_id }).await {
            Ok(answer) => answer,
            Err(why) => return unreachable(session_id, why),
        };
        match answer {
            ControlAnswer::Killed { id, survivors } => {
                tracing::info!(
                    component = "ah-rest-server",
                    operation = "session_command_kill",
                    session_id,
                    command_id = %id,
                    survivors = survivors.len(),
                    "a person killed a command that was with them"
                );
                axum::Json(json!({ "commandId": id, "survivors": survivors })).into_response()
            }
            other => refusal(session_id, other),
        }
    }

    pub(super) async fn post_hand_back(session_id: &str, command_id: String) -> Response {
        let answer = match ask(session_id, ControlOp::HandBack { id: command_id }).await {
            Ok(answer) => answer,
            Err(why) => return unreachable(session_id, why),
        };
        match answer {
            ControlAnswer::HandedBack {
                id,
                handed_over_at_ms,
                auto_terminate_in_secs,
                ..
            } => {
                tracing::info!(
                    component = "ah-rest-server",
                    operation = "session_command_hand_back",
                    session_id,
                    command_id = %id,
                    handed_over_at_ms,
                    "a person handed a command back to the agent"
                );
                axum::Json(json!({
                    "commandId": id,
                    "handedOverAtMs": handed_over_at_ms,
                    "autoTerminateInSecs": auto_terminate_in_secs,
                }))
                .into_response()
            }
            other => refusal(session_id, other),
        }
    }

    /// How many SSE events may wait for a slow client before the relay
    /// stops reading the recorder (the recorder then drops the watcher once
    /// its own queue is full).
    const RELAY_QUEUE: usize = 64;

    fn now_ms() -> i64 {
        chrono::Utc::now().timestamp_millis()
    }

    fn pty_event(payload: serde_json::Value) -> Result<Event, Infallible> {
        Ok(Event::default().event("pty").data(payload.to_string()))
    }

    pub(super) async fn stream_pty(session_id: &str, command_id: String) -> Response {
        let Some(socket) = control::socket_path(session_id) else {
            return unreachable(session_id, NO_SOCKET);
        };
        let opened =
            tokio::task::spawn_blocking(move || control::watch(&socket, &command_id)).await;
        let (id, cols, rows, screen, mut frames) = match opened {
            Ok(Ok(WatchOutcome::Watching {
                id,
                cols,
                rows,
                screen,
                frames,
            })) => (id, cols, rows, screen, frames),
            Ok(Ok(WatchOutcome::Refused(answer))) => return refusal(session_id, answer),
            Ok(Err(error)) => return unreachable(session_id, error),
            Err(error) => return unreachable(session_id, error),
        };
        let first = futures::stream::iter([
            pty_event(json!({
                "type": "terminal_resize",
                "cols": cols,
                "rows": rows,
                "timestamp": now_ms(),
            })),
            pty_event(json!({
                "type": "terminal",
                "encoding": "base64",
                "data": base64::engine::general_purpose::STANDARD.encode(&screen),
                "snapshot": true,
                "timestamp": now_ms(),
            })),
        ]);
        let (events, received) = tokio::sync::mpsc::channel(RELAY_QUEUE);
        let ended_id = id.clone();
        // The watch is blocking socket I/O; it ends when the recorder closes
        // it (the terminal closed, or the watcher fell behind) or when this
        // client is gone (the next send fails; the recorder's keep-alive
        // makes one come within seconds).
        tokio::task::spawn_blocking(move || {
            while let Some(Ok(frame)) = frames.next_frame() {
                let event = match frame {
                    // Already base64, as the recorder sent it.
                    WatchFrame::Output { data } => pty_event(json!({
                        "type": "terminal",
                        "encoding": "base64",
                        "data": data,
                        "timestamp": now_ms(),
                    })),
                    WatchFrame::KeepAlive {} => {
                        if events.is_closed() {
                            return;
                        }
                        continue;
                    }
                    WatchFrame::Ended {} => {
                        let _ = events.blocking_send(Ok(Event::default()
                            .event("command_ended")
                            .data(json!({ "commandId": ended_id }).to_string())));
                        return;
                    }
                };
                if events.blocking_send(event).is_err() {
                    return;
                }
            }
        });
        let stream = first.chain(tokio_stream::wrappers::ReceiverStream::new(received));
        Sse::new(stream)
            .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
            .into_response()
    }
}

#[cfg(not(unix))]
mod platform {
    use ah_background_proc::PersonKeys;
    use axum::http::StatusCode;
    use axum::response::Response;

    use super::refused;

    fn unsupported(session_id: &str) -> Response {
        refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "recorder_unreachable",
            format!(
                "no recorder of session {session_id} answered on this host: a recorder's \
                 background control endpoint is a Unix socket, and this host is not Unix"
            ),
        )
    }

    pub(super) async fn post_keys(session_id: &str, _: String, _: PersonKeys) -> Response {
        unsupported(session_id)
    }

    pub(super) async fn post_kill(session_id: &str, _: String) -> Response {
        unsupported(session_id)
    }

    pub(super) async fn post_hand_back(session_id: &str, _: String) -> Response {
        unsupported(session_id)
    }

    pub(super) async fn stream_pty(session_id: &str, _: String) -> Response {
        unsupported(session_id)
    }
}
