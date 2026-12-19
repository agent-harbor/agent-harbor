// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/sessions/{id}/notifications`: an operator's tool appends one
//! pointer to a session's notification channel, without a turn
//! (`specs/Agent-Notification-Channel.md` ANC-AREQ8;
//! `specs/REST-Service/API.md` § Append a Notification to a Session's Channel).
//!
//! The route appends to the session's `AgentEventQueue` and does nothing
//! else. It does not touch the delivery inbox, `Session::deliver`, forks or
//! workspace snapshots, so a session whose last prompt delivery is
//! `delivery_uncertain` still receives the event. The append signals the
//! queue's waiters (`queue_signal`), so an attached `ah agent notifications`
//! writes the line at once.

use ah_local_db::TenantContext;
use ah_notification_routing::{
    OperatorToolNotification, OperatorToolRefusal, SessionQueueLookup,
    check_operator_tool_notification, operator_tool_queue, publish_operator_tool_notification,
    session_has_active_channel,
};
use ah_rest_api_contract::{SessionNotificationRequest, SessionNotificationResponse};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};

use crate::error::ServerError;
use crate::state::AppState;

#[utoipa::path(
    post,
    path = "/api/v1/sessions/{id}/notifications",
    params(("id" = String, Path, description = "The session whose channel receives the notification")),
    request_body = SessionNotificationRequest,
    responses(
        (status = 201, description = "Appended to the session's queue", body = SessionNotificationResponse),
        (status = 200, description = "The idempotency key named a live event; nothing was appended", body = SessionNotificationResponse),
        (status = 400, description = "An empty or malformed kind, an empty summary, a malformed source or idempotency key, or a payload over 4096 bytes"),
        (status = 403, description = "An agent's credential (session capability token, SDK token)"),
        (status = 404, description = "No session this server holds in the caller's organization"),
        (status = 422, description = "not_admitted: a kind other than fleet_ask.answered, fleet_ask.commented or fleet_ask.triage"),
        (status = 503, description = "This server has no notification store")
    ),
    tag = "sessions"
)]
/// Append a notification to a session's channel (ANC-AREQ8).
pub async fn notify_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    data_principal: Option<Extension<crate::data_auth::DataPrincipal>>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<SessionNotificationRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    match notify(
        &tenant_ctx,
        data_principal,
        &state,
        &session_id,
        &headers,
        body,
    )
    .await
    {
        Ok((status, answer)) => (status, Json(answer)).into_response(),
        Err(error) => error.into_response(),
    }
}

async fn notify(
    tenant_ctx: &TenantContext,
    data_principal: Option<Extension<crate::data_auth::DataPrincipal>>,
    state: &AppState,
    session_id: &str,
    headers: &HeaderMap,
    body: Result<Json<SessionNotificationRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<(StatusCode, SessionNotificationResponse), ServerError> {
    // An operator's tool, never an agent: a session messages another session
    // through the prompt route (ANC-AREQ7), whose sender the server records.
    if data_principal.is_some() || crate::data_auth::presents_agent_credential(headers) {
        return Err(ServerError::Forbidden(
            "an agent's credential cannot append to a session's notification channel: this \
             route is for the operator's own tools; a session messages another session with \
             `ah session prompt`"
                .to_string(),
        ));
    }
    let Json(request) = body.map_err(|rejection| {
        ServerError::BadRequest(format!("the body is not a notification: {rejection}"))
    })?;
    let checked = check_operator_tool_notification(OperatorToolNotification {
        kind: request.kind,
        summary: request.summary,
        follow_up: request.follow_up,
        payload: request.payload,
        source: request.source,
        idempotency_key: request.idempotency_key,
    })
    .map_err(|refusal| match refusal {
        OperatorToolRefusal::Invalid(reason) => ServerError::BadRequest(reason),
        OperatorToolRefusal::NotAdmitted(_) => {
            ServerError::UnprocessableEntity(format!("not_admitted: {refusal}"))
        }
    })?;

    crate::handlers::sessions::require_tenant_session(state, tenant_ctx, session_id).await?;
    let store = state.notification_routes.clone().ok_or_else(|| {
        ServerError::ServiceUnavailable("this server has no notification store".to_string())
    })?;
    let pool = store.pool().clone();
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let target =
        match ah_notification_routing::resolve_session_queue_in(pool.clone(), &org_id, session_id)
            .await
        {
            Ok(SessionQueueLookup::Found { target, .. }) => target,
            Ok(SessionQueueLookup::NoSuchSession | SessionQueueLookup::NoDatabase) => {
                return Err(ServerError::SessionNotFound(session_id.to_string()));
            }
            Err(error) => {
                return Err(ServerError::ServiceUnavailable(format!(
                    "the session's notification queue cannot be read: {error}"
                )));
            }
        };

    // The daemon owns the file: it appends directly, never through a
    // forwarder to itself.
    let queue = operator_tool_queue(pool.clone());
    let published = publish_operator_tool_notification(
        &queue,
        &target.org_id,
        &target.session_id,
        checked.event,
    )
    .await
    .map_err(|error| {
        ServerError::ServiceUnavailable(format!("the notification could not be appended: {error}"))
    })?;
    let reader_present = session_has_active_channel(
        &pool,
        &target.org_id,
        &target.session_id,
        chrono::Utc::now(),
    )
    .await
    .unwrap_or(false);
    tracing::info!(
        component = "ah-rest-server",
        operation = "session_notify",
        session_id = %target.session_id,
        kind = published.event.kind.as_str(),
        event_id = published.event.id,
        replayed = published.replayed,
        reader_present,
        "appended an operator tool's notification to the session's channel"
    );
    let status = if published.replayed {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((
        status,
        SessionNotificationResponse {
            event_id: published.event.id,
            session_id: target.session_id,
            kind: published.event.kind.as_str().to_string(),
            reader_present,
            replayed: published.replayed,
            payload: checked.payload,
        },
    ))
}
