// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Direct sessions and the local daemon's reverse stream
//! (`specs/REST-Service/API.md` `PUT /api/v1/sessions/{id}/direct`,
//! `GET /api/v1/daemon-channel`, `POST /api/v1/daemon-channel/{requestId}`;
//! `specs/Auto-Daemonization.md` § Daemon as local proxy items 5 and 6 and
//! § AHR streaming upstream; AD-AREQ1).
//!
//! * **Registration.** A machine's local daemon registers each session that
//!   runs on it, naming its device id in `X-AH-Device-Id`. The first
//!   registration writes the `sessions` row (no placement: nothing launches
//!   it here and no executor claims it) and the `direct_sessions` row that
//!   records the origin, in one tenant transaction. Later registrations by
//!   the same origin update the status and times; any other — another device,
//!   or a session this server placed or imported itself — is `409`.
//! * **Uploads.** The recording routes of a direct session admit only its
//!   origin ([`require_direct_upload_origin`]).
//! * **Reverse stream.** The daemon's `GET /api/v1/daemon-channel` carries the
//!   attach and diff requests for its sessions ([`crate::daemon_channel`]);
//!   it answers on `POST /api/v1/daemon-channel/{requestId}`.
//!
//! Served by single-user servers; a multi-tenant server answers `404`, as it
//! does for any route it does not serve.

use std::convert::Infallible;
use std::time::Duration;

use ah_local_db::{DirectSessionRecord, DirectSessions, SessionRecord, TenantContext};
use ah_rest_api_contract::{
    DAEMON_ANSWER_MAX_BYTES, DAEMON_ATTACH_STREAM_CONTENT_TYPE, DAEMON_CHANNEL_REQUEST_EVENT,
    DIRECT_SESSION_ORIGIN_HEADER, DaemonDiffAnswer, DirectSessionRegistered,
    DirectSessionRegistration, SessionStatus,
};
use axum::{
    Extension, Json,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures::StreamExt;
use serde_json::json;
use tracing::{info, warn};

use crate::config::DeploymentMode;
use crate::daemon_channel::AttachDelivery;
use crate::error::ServerError;
use crate::state::AppState;

/// The longest device id accepted.
const MAX_DEVICE_ID_LEN: usize = 128;
/// The longest agent name accepted.
const MAX_AGENT_LEN: usize = 64;

/// The origin a request names in `X-AH-Device-Id`, validated.
#[allow(clippy::result_large_err)] // The refusal is the response itself, as in `recording.rs`.
fn origin_header(headers: &HeaderMap) -> Result<String, Response> {
    let value = headers
        .get(DIRECT_SESSION_ORIGIN_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .unwrap_or_default();
    let valid = !value.is_empty()
        && value.len() <= MAX_DEVICE_ID_LEN
        && value.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !valid {
        return Err(ServerError::BadRequest(
            "the X-AH-Device-Id header must name the calling machine's device id".to_string(),
        )
        .into_response());
    }
    Ok(value.to_string())
}

#[allow(clippy::result_large_err)]
fn single_user_only(state: &AppState) -> Result<(), Response> {
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    Ok(())
}

fn internal(error: ah_local_db::Error) -> Response {
    ServerError::Database(error).into_response()
}

fn conflict() -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "code": "session_conflict",
            "message": "this session id belongs to a session this server did not get from this machine",
        })),
    )
        .into_response()
}

/// The direct-session row of `session_id` in `tenant`, if it is one. Always
/// `None` on a multi-tenant server.
pub async fn direct_session(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
) -> Result<Option<DirectSessionRecord>, ServerError> {
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        return Ok(None);
    }
    let org_id = tenant.org_id().as_str();
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    let row = DirectSessions::get(tx.as_mut(), org_id, session_id).await?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    Ok(row)
}

/// Refuse, as `403`, a recording upload of a direct session that does not
/// name the session's origin. Uploads of any other session are not affected.
pub async fn require_direct_upload_origin(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
    headers: &HeaderMap,
) -> Result<(), Response> {
    let Some(row) = direct_session(state, tenant, session_id)
        .await
        .map_err(IntoResponse::into_response)?
    else {
        return Ok(());
    };
    let named = headers
        .get(DIRECT_SESSION_ORIGIN_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim);
    if named == Some(row.origin_device_id.as_str()) {
        return Ok(());
    }
    warn!(
        target: "ah_audit",
        event = "direct_session_upload_refused",
        session_id = %session_id,
        "a recording upload of a direct session did not come from the session's origin"
    );
    Err(ServerError::Forbidden(
        "this session's recording is uploaded only by the machine that registered it".to_string(),
    )
    .into_response())
}

/// Validate a registration's agent name.
#[allow(clippy::result_large_err)]
fn valid_agent(agent: Option<&str>) -> Result<(), Response> {
    let Some(agent) = agent else { return Ok(()) };
    let valid = !agent.is_empty()
        && agent.len() <= MAX_AGENT_LEN
        && agent.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if valid {
        Ok(())
    } else {
        Err(ServerError::BadRequest(
            "agent must be 1-64 ASCII letters, digits, '-', '_' or '.'".to_string(),
        )
        .into_response())
    }
}

/// A direct session is never queued here: nothing on this server would run
/// it, so a status that would make an executor claim it is stored as running.
fn stored_status(status: &SessionStatus) -> SessionStatus {
    match status {
        SessionStatus::Queued | SessionStatus::Provisioning => SessionStatus::Running,
        other => other.clone(),
    }
}

/// The `agent_config` of a new direct session, so the API's `Session.agent`
/// names its agent; `None` for an agent the server does not know by name.
fn agent_config(agent: Option<&str>) -> Option<String> {
    let software = ah_domain_types::AgentSoftware::from_str_flexible(agent?)?;
    let choice = ah_domain_types::AgentChoice {
        agent: ah_domain_types::AgentSoftwareBuild {
            software,
            version: "unknown".to_string(),
        },
        model: String::new(),
        count: 1,
        settings: Default::default(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    };
    serde_json::to_string(&choice).ok()
}

fn session_record(session_id: &str, registration: &DirectSessionRegistration) -> SessionRecord {
    let started_at = registration.started_at.unwrap_or_else(chrono::Utc::now);
    SessionRecord {
        id: session_id.to_string(),
        task_id: None,
        role: None,
        project_id: None,
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: crate::models::DatabaseSessionStore::session_status_to_string(stored_status(
            &registration.status,
        )),
        log_path: None,
        // Never disclosed: the server learns no working directory.
        workspace_path: None,
        started_at: started_at.to_rfc3339(),
        ended_at: registration.ended_at.map(|at| at.to_rfc3339()),
        agent_config: agent_config(registration.agent.as_deref()),
        runtime_config: None,
        parent_session_ids: None,
        continues_from: None,
        forked_from_session_id: None,
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
        associated_account: None,
        associated_provider: None,
        account_lineage: Vec::new(),
        effective_allowed_providers: None,
        effective_allowed_accounts: None,
        history_exposed_repositories: Vec::new(),
        priority: Default::default(),
        governing_data_sources: Vec::new(),
    }
}

/// `PUT /api/v1/sessions/{id}/direct`.
pub async fn register_direct_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Json(registration): Json<DirectSessionRegistration>,
) -> Result<Response, Response> {
    single_user_only(&state)?;
    let origin = origin_header(&headers)?;
    if !crate::ahr_events::is_safe_session_id_component(&session_id) {
        return Err(ServerError::BadRequest("invalid session id".to_string()).into_response());
    }
    valid_agent(registration.agent.as_deref())?;
    let org_id = tenant_ctx.org_id().as_str().to_string();

    let created = match direct_session(&state, &tenant_ctx, &session_id)
        .await
        .map_err(IntoResponse::into_response)?
    {
        Some(row) if row.origin_device_id != origin => return Err(conflict()),
        Some(_) => false,
        None => {
            // A session this server holds that is not a direct one (placed,
            // imported, or created here) is never taken over.
            let existing = ah_local_db::SessionStore::for_database(&state.db, &tenant_ctx)
                .get(&session_id)
                .await
                .map_err(internal)?;
            if existing.is_some() {
                return Err(conflict());
            }
            let record = session_record(&session_id, &registration);
            let mut tx = state.db.begin_tenant_tx(&org_id).await.map_err(internal)?;
            let inserted = match ah_local_db::SessionStore::new(state.db.pool(), &tenant_ctx)
                .insert_on(tx.as_mut(), &record)
                .await
            {
                Ok(()) => DirectSessions::insert(
                    tx.as_mut(),
                    &org_id,
                    &session_id,
                    &origin,
                    registration.agent.as_deref(),
                )
                .await
                .map_err(internal)?,
                // A concurrent registration wrote the row first.
                Err(_) => false,
            };
            if !inserted {
                drop(tx);
                return match direct_session(&state, &tenant_ctx, &session_id)
                    .await
                    .map_err(IntoResponse::into_response)?
                {
                    Some(row) if row.origin_device_id == origin => {
                        update_registered(&state, &tenant_ctx, &session_id, &origin, &registration)
                            .await?;
                        Ok(registered(StatusCode::OK, &session_id, &origin))
                    }
                    _ => Err(conflict()),
                };
            }
            tx.commit().await.map_err(|e| internal(e.into()))?;
            info!(
                target: "ah_audit",
                event = "direct_session_registered",
                session_id = %session_id,
                "registered a session that runs on another machine"
            );
            true
        }
    };
    if !created {
        update_registered(&state, &tenant_ctx, &session_id, &origin, &registration).await?;
    }
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok(registered(status, &session_id, &origin))
}

fn registered(status: StatusCode, session_id: &str, origin: &str) -> Response {
    (
        status,
        Json(DirectSessionRegistered {
            session_id: session_id.to_string(),
            origin: origin.to_string(),
        }),
    )
        .into_response()
}

/// Apply a re-registration: the origin's status and times are authoritative
/// for its session.
async fn update_registered(
    state: &AppState,
    tenant: &TenantContext,
    session_id: &str,
    origin: &str,
    registration: &DirectSessionRegistration,
) -> Result<(), Response> {
    let org_id = tenant.org_id().as_str();
    let mut tx = state.db.begin_tenant_tx(org_id).await.map_err(internal)?;
    DirectSessions::touch(
        tx.as_mut(),
        org_id,
        session_id,
        origin,
        registration.agent.as_deref(),
    )
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(|e| internal(e.into()))?;
    // The status and end time only, on the row: never through the session
    // store's lifecycle write, which records a status event of the server's
    // own in the session's recording. A direct session's recording is its
    // origin's, record for record; an event the server added would take a
    // sequence number the origin's next upload needs, and that upload would
    // be dropped as already held.
    let status = crate::models::DatabaseSessionStore::session_status_to_string(stored_status(
        &registration.status,
    ));
    let ended_at = registration.ended_at.map(|at| at.to_rfc3339());
    ah_local_db::SessionStore::for_database(&state.db, tenant)
        .update_status(session_id, &status, ended_at.as_deref())
        .await
        .map_err(internal)?;
    // The session ended on its origin: release the writer its uploads were
    // appended through (Auto-Daemonization.md § "Event writer lifetime"). A
    // later upload reopens it.
    if registration.status.is_terminal() {
        if let Some(writers) = state.ahr_event_writers.as_ref() {
            writers.finalize_session(session_id);
        }
    }
    Ok(())
}

/// `GET /api/v1/daemon-channel`: the reverse stream of the calling daemon.
pub async fn daemon_channel_stream(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    single_user_only(&state)?;
    let origin = origin_header(&headers)?;
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let opened = state.daemon_channels.open(&org_id, &origin);
    info!(
        component = "daemon-channel",
        "a local daemon opened its reverse stream"
    );
    let guard = opened.guard;
    let stream = futures::stream::unfold(
        (opened.requests, guard),
        |(mut requests, guard)| async move {
            let request = requests.recv().await?;
            let event = Event::default()
                .event(DAEMON_CHANNEL_REQUEST_EVENT)
                .json_data(&request)
                .unwrap_or_else(|_| Event::default().comment("unencodable request"));
            Some((Ok::<Event, Infallible>(event), (requests, guard)))
        },
    );
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
        .into_response())
}

/// `POST /api/v1/daemon-channel/{requestId}`: a daemon's answer.
pub async fn daemon_channel_answer(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(request_id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, Response> {
    single_user_only(&state)?;
    let origin = origin_header(&headers)?;
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    if content_type.starts_with(DAEMON_ATTACH_STREAM_CONTENT_TYPE) {
        let (done, finished) = tokio::sync::oneshot::channel();
        let body: crate::daemon_channel::AttachBody =
            Box::pin(body.into_data_stream().map(|chunk| chunk.map_err(|err| err.to_string())));
        if state
            .daemon_channels
            .answer_attach(&org_id, &origin, &request_id, AttachDelivery { body, done })
            .is_err()
        {
            return Err(StatusCode::NOT_FOUND.into_response());
        }
        // The body is the attachment: hold this request open until the relay
        // is done with it (the client detached, or the daemon ended it).
        let _ = finished.await;
        return Ok(StatusCode::OK.into_response());
    }
    let bytes = axum::body::to_bytes(body, DAEMON_ANSWER_MAX_BYTES)
        .await
        .map_err(|_| ServerError::BadRequest("unreadable answer".to_string()).into_response())?;
    let answer: DaemonDiffAnswer = serde_json::from_slice(&bytes).map_err(|err| {
        ServerError::BadRequest(format!("malformed answer: {err}")).into_response()
    })?;
    if !state.daemon_channels.answer_json(&org_id, &origin, &request_id, answer) {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    Ok(StatusCode::OK.into_response())
}

/// The `503 origin_unreachable` (or no-answer) refusal of a request for a
/// direct session whose machine cannot be reached.
pub fn origin_unreachable_response(error: &crate::daemon_channel::ChannelError) -> Response {
    let code = match error {
        crate::daemon_channel::ChannelError::OriginUnreachable => "origin_unreachable",
        crate::daemon_channel::ChannelError::NoAnswer => "origin_no_answer",
        crate::daemon_channel::ChannelError::Malformed(_) => "origin_malformed_answer",
    };
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({ "code": code, "message": error.to_string() })),
    )
        .into_response()
}
